// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The relay: stations and episodes reach listeners through this module, so a person on any device
//! gets them with one sign-in whatever the address looks like, and never contacts the station
//! themselves. It reaches the internet only (never this network), only while someone listens, and
//! checks what it gets, so an address can't serve up a web page. Song titles inside a stream are
//! taken out of the audio and shown by the station's "now playing". An HLS station answers with a
//! playlist whose every address leads back here, sealed so only this module can read which address
//! it means.

use crate::{
    app::App,
    fail::{Fail, Res},
    hls,
    icy::{IcyFilter, NowPlaying, segment_title, split_now_playing},
    library::Hosts,
    net::Response as Upstream,
    store::{Episode, Station, fail_text},
    stream::{self, StationError},
    text::valid_stream_url,
};
use aes_gcm::{
    Aes256Gcm, KeyInit,
    aead::{Aead, Payload, generic_array::GenericArray},
};
use base64::{Engine, prelude::BASE64_URL_SAFE_NO_PAD};
use bytes::Bytes;
use hmac::{Hmac, Mac};
use sha2::Sha256;
use std::{
    collections::HashMap,
    io::SeekFrom,
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use witty::web::{Body, Response, StatusCode, header};

/// How many stations this server relays at once: each holds a connection to the station.
pub const STREAMS_AT_ONCE: usize = 32;
/// How many of those one person may have: a person may have a few devices going.
pub const STREAMS_PER_USER: usize = 4;
/// An HLS station with no requests has lost its listeners.
const LINGER: Duration = Duration::from_secs(120);
/// The most stations whose titles are kept.
const MOST_LIVE: usize = 1024;
/// A listener that takes nothing for this long has gone.
pub const STALL: Duration = Duration::from_secs(60);
/// A station that sends nothing for this long has stopped.
pub const SILENCE: Duration = Duration::from_secs(30);
/// How long a part of an HLS station may take to start.
const PART_TIME: Duration = Duration::from_secs(45);
/// The most a part of an HLS station may be.
const MAX_PART: usize = 64 << 20;
/// The most of an HLS playlist that is read.
const MAX_PLAYLIST: usize = 2 << 20;

#[derive(Default)]
struct Title {
    title: String,
    since: i64,
    listeners: usize,
    seen: Option<Instant>,
}

#[derive(Default)]
struct Inner {
    streams: usize,
    per_user: HashMap<String, usize>,
    titles: HashMap<i64, Title>,
    hls_seen: HashMap<(String, i64), Instant>,
}

/// What is happening right now, in memory: the streams open, and what each station says it is
/// playing. Entries leave when nobody is listening, so it stays small.
#[derive(Default)]
pub struct Live {
    inner: Mutex<Inner>,
    key: OnceLock<[u8; 32]>,
}

impl Live {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Whether anyone is listening through the module now.
    pub fn listening(&self) -> bool {
        let i = self.lock();
        i.streams > 0 || i.titles.values().any(|t| t.listeners > 0 || t.seen.is_some_and(|s| s.elapsed() < LINGER))
    }

    fn entry(i: &mut Inner, id: i64) -> &mut Title {
        if i.titles.len() >= MOST_LIVE {
            i.titles.retain(|_, e| e.listeners > 0 || e.seen.is_some_and(|s| s.elapsed() < LINGER));
        }
        let e = i.titles.entry(id).or_default();
        e.seen = Some(Instant::now());
        e
    }

    /// Takes a place for a stream; none when this server or this person has too many.
    pub fn take_stream(&self, user: &str) -> bool {
        let mut i = self.lock();
        if i.streams >= STREAMS_AT_ONCE || i.per_user.get(user).copied().unwrap_or(0) >= STREAMS_PER_USER {
            return false;
        }
        i.streams += 1;
        *i.per_user.entry(user.to_owned()).or_default() += 1;
        true
    }

    /// Gives a place back.
    pub fn drop_stream(&self, user: &str) {
        let mut i = self.lock();
        i.streams = i.streams.saturating_sub(1);
        if let Some(n) = i.per_user.get_mut(user) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                i.per_user.remove(user);
            }
        }
    }

    /// Someone starts listening to a station through a long stream.
    pub fn begin(&self, id: i64) {
        Self::entry(&mut self.lock(), id).listeners += 1;
    }

    /// They stop.
    pub fn end(&self, id: i64) {
        let mut i = self.lock();
        if let Some(e) = i.titles.get_mut(&id) {
            e.listeners = e.listeners.saturating_sub(1);
            if e.listeners == 0 {
                i.titles.remove(&id);
            }
        }
    }

    /// What a station says it is playing now.
    pub fn set_title(&self, id: i64, title: &str) {
        let mut i = self.lock();
        let e = Self::entry(&mut i, id);
        if e.title != title {
            e.title = title.to_owned();
            e.since = crate::store::now();
        }
    }

    /// What a station says it is playing, while someone listens; nothing when nobody does.
    pub fn now(&self, id: i64) -> NowPlaying {
        let mut i = self.lock();
        let Some(e) = i.titles.get(&id) else { return NowPlaying::default() };
        if e.listeners == 0 && e.seen.is_none_or(|s| s.elapsed() > LINGER) {
            i.titles.remove(&id);
            return NowPlaying::default();
        }
        let mut n = split_now_playing(&e.title);
        (n.since, n.live) = (e.since, true);
        n
    }

    /// Notes an HLS request: true when this is a new listen.
    pub fn hls_tick(&self, user: &str, id: i64) -> bool {
        let mut i = self.lock();
        Self::entry(&mut i, id);
        if i.hls_seen.len() >= MOST_LIVE {
            i.hls_seen.retain(|_, s| s.elapsed() < LINGER);
        }
        let key = (user.to_owned(), id);
        let first = i.hls_seen.get(&key).is_none_or(|s| s.elapsed() > LINGER);
        i.hls_seen.insert(key, Instant::now());
        first
    }

    fn key(&self) -> &[u8; 32] {
        self.key.get_or_init(|| {
            let mut k = [0u8; 32];
            // A key that can't be made means every part is refused, never that one is guessable.
            let _ = getrandom::fill(&mut k);
            k
        })
    }

    /// A part of a station as its players see it: only this module can read which address it
    /// means, and only for that station. The same address seals the same way, so a player sees a
    /// part it already has as that part.
    pub fn seal(&self, id: i64, abs: &str) -> String {
        let key = self.key();
        let mut nonce = [0u8; 12];
        let mut m = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("any key length");
        m.update(format!("{id}\n{abs}").as_bytes());
        nonce.copy_from_slice(&m.finalize().into_bytes()[..12]);
        let aead = Aes256Gcm::new(GenericArray::from_slice(key));
        let sealed = aead
            .encrypt(GenericArray::from_slice(&nonce), Payload { msg: abs.as_bytes(), aad: id.to_string().as_bytes() })
            .unwrap_or_default();
        let mut out = nonce.to_vec();
        out.extend(sealed);
        BASE64_URL_SAFE_NO_PAD.encode(out)
    }

    /// The address a sealed part means, if this module sealed it for this station.
    pub fn unseal(&self, id: i64, sealed: &str) -> Option<String> {
        let raw = BASE64_URL_SAFE_NO_PAD.decode(sealed).ok().filter(|r| r.len() > 12)?;
        let aead = Aes256Gcm::new(GenericArray::from_slice(self.key()));
        let open = aead.decrypt(GenericArray::from_slice(&raw[..12]), Payload { msg: &raw[12..], aad: id.to_string().as_bytes() }).ok()?;
        String::from_utf8(open).ok()
    }
}

/// Holds a place for a stream, and gives it back when the stream ends.
pub struct Listening {
    app: Arc<App>,
    user: String,
    station: Option<i64>,
}

impl Drop for Listening {
    fn drop(&mut self) {
        self.app.live.drop_stream(&self.user);
        if let Some(id) = self.station {
            self.app.live.end(id);
        }
    }
}

// ---------------------------------------------------------------------------
// Answers
// ---------------------------------------------------------------------------

fn put(r: &mut Response, name: &'static str, value: &str) {
    if let Ok(v) = header::HeaderValue::from_str(value) {
        r.headers_mut().insert(header::HeaderName::from_static(name), v);
    }
}

/// An answer that is never treated as a page.
fn answer(status: u16, ct: &str, body: Body) -> Response {
    let mut r = Response::new(body);
    *r.status_mut() = StatusCode::from_u16(status).unwrap_or(StatusCode::OK);
    put(&mut r, "content-type", ct);
    put(&mut r, "cache-control", "no-store");
    put(&mut r, "content-security-policy", "default-src 'none'; sandbox");
    put(&mut r, "x-content-type-options", "nosniff");
    r
}

/// An error in words fit to show, without the station's address.
pub fn error_text(e: &StationError) -> String {
    match e {
        StationError::NotAudio => "that address isn't an audio stream; if it's a playlist, import it instead".into(),
        StationError::Encrypted => e.to_string(),
        StationError::Unreachable(_) => "the station can't be reached".into(),
        StationError::Other(_) => fail_text(e),
    }
}

/// A type an episode may be sent as: only sound or video, never a page.
pub fn episode_type(ct: &str) -> String {
    let mt = ct.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    if mt.starts_with("audio/") || mt.starts_with("video/") || mt == "application/ogg" { mt } else { "application/octet-stream".into() }
}

/// What a part of an HLS station may be. The whole of it is checked again by whatever plays it; a
/// web page never gets this far.
fn segment_type(ct: &str) -> bool {
    matches!(
        ct,
        "" | "application/octet-stream"
            | "binary/octet-stream"
            | "video/mp2t"
            | "video/mp4"
            | "video/iso.segment"
            | "application/mp4"
            | "application/ogg"
    ) || ct.starts_with("audio/")
}

type OnTitle = Box<dyn Fn(&str) + Send>;

struct Pump {
    up: Upstream,
    filter: Option<(IcyFilter, OnTitle)>,
    left: usize,
    last: Instant,
    _hold: Option<Listening>,
}

/// The body of an answer as it arrives from the other end, ending when the listener stops taking
/// it, the other end goes quiet, or `limit` bytes have gone. What `hold` keeps is let go of then.
fn pump(up: Upstream, filter: Option<(IcyFilter, OnTitle)>, limit: usize, hold: Option<Listening>) -> Body {
    let s = Pump { up, filter, left: limit, last: Instant::now(), _hold: hold };
    Body::from_stream(futures_util::stream::unfold(s, |mut s| async move {
        loop {
            // The listener took nothing for too long: it has gone.
            if s.left == 0 || s.last.elapsed() > STALL {
                return None;
            }
            let chunk = match tokio::time::timeout(SILENCE, s.up.chunk()).await {
                Ok(Ok(Some(c))) => c,
                _ => return None,
            };
            let mut out = match s.filter.as_mut() {
                Some((f, on_title)) => {
                    let mut audio = Vec::with_capacity(chunk.len());
                    f.push(&chunk, &mut audio, &mut |t| on_title(&t));
                    audio
                }
                None => chunk.to_vec(),
            };
            out.truncate(s.left);
            s.left -= out.len();
            if out.is_empty() {
                continue;
            }
            s.last = Instant::now();
            return Some((Ok::<Bytes, std::io::Error>(Bytes::from(out)), s));
        }
    }))
}

// ---------------------------------------------------------------------------
// Stations
// ---------------------------------------------------------------------------

/// A station this person may see: its item answers to them.
pub async fn visible_station(app: &App, h: &Hosts, id: i64) -> Res<Station> {
    let st = app.store.read(|s| s.station(id).cloned()).ok_or_else(|| Fail::new(404, "not found"))?;
    if st.item.is_empty() || h.me.get_item(&st.item, &witty::host::GetItemParams::default()).await.is_err() {
        return Err(Fail::new(404, "not found"));
    }
    Ok(st)
}

/// `under` is where the parts are, from the address the playlist was asked at.
fn serve_playlist(
    app: &App,
    user: &str,
    id: i64,
    body: &[u8],
    base: &url::Url,
    ticket: Option<&str>,
    under: &str,
) -> Res<(Response, bool)> {
    let suffix =
        ticket.map(|t| format!("&ticket={}", url::form_urlencoded::byte_serialize(t.as_bytes()).collect::<String>())).unwrap_or_default();
    let (out, title) = match hls::rewrite(body, base, &|abs| format!("{under}?u={}{suffix}", app.live.seal(id, abs))) {
        Ok(v) => v,
        Err(e) => {
            let e = StationError::from(e);
            app.result(id, Some(&e));
            return Err(Fail::new(502, error_text(&e)));
        }
    };
    let first = app.live.hls_tick(user, id);
    if !title.is_empty() {
        app.live.set_title(id, &title);
    }
    Ok((answer(200, "application/vnd.apple.mpegurl", Body::from(out)), first))
}

/// Relays a station: sound that goes on for as long as it is read, or an HLS playlist whose every
/// address leads back here.
pub async fn station_stream(app: &Arc<App>, user: &str, h: &Hosts, id: i64, ticket: Option<&str>) -> Res<Response> {
    let st = visible_station(app, h, id).await?;
    if !app.live.take_stream(user) {
        return Err(Fail {
            retry_after: Some(30),
            ..Fail::new(503, "too many stations are playing right now. Close one, or try again in a moment")
        });
    }
    let mut guard = Listening { app: app.clone(), user: user.to_owned(), station: None };
    let mut opened = match stream::open(&app.client, &st.url, &app.tuning.times).await {
        Ok(s) => s,
        Err(e) => {
            eprintln!("wittyradio: a station can't be played: {}", fail_text(&e));
            app.result(id, Some(&e));
            return Err(Fail::new(502, error_text(&e)));
        }
    };
    let facts = stream::facts_of(&opened);
    if let Some(body) = opened.hls.take() {
        // A player asks for this every few seconds; it is written down once per listen.
        let (r, first) = serve_playlist(app, user, id, &body, &opened.url, ticket, "stream/hls")?;
        if first {
            app.result(id, None);
            app.store.with(|s| s.apply_facts(id, &facts));
            crate::library::note_play(&h.module, &st.item, user, 0.0).await;
        }
        return Ok(r);
    }
    app.result(id, None);
    app.store.with(|s| s.apply_facts(id, &facts));
    crate::library::note_play(&h.module, &st.item, user, 0.0).await;
    app.live.begin(id);
    guard.station = Some(id);
    let ct = match opened.content_type.as_str() {
        "" | "application/octet-stream" | "binary/octet-stream" => "audio/mpeg".to_owned(),
        c => c.to_owned(),
    };
    let up = opened.body.take().ok_or_else(|| Fail::new(502, "the station sends no sound"))?;
    let filter = (opened.meta_int > 0).then(|| {
        let me = app.clone();
        (IcyFilter::new(opened.meta_int), Box::new(move |t: &str| me.live.set_title(id, t)) as OnTitle)
    });
    Ok(answer(200, &ct, pump(up, filter, usize::MAX, Some(guard))))
}

/// What a station says it is playing, from its own stream, while someone is listening through this
/// module. Asks nobody else.
pub async fn station_now(app: &App, h: &Hosts, id: i64) -> Res<NowPlaying> {
    visible_station(app, h, id).await?;
    Ok(app.live.now(id))
}

/// A part of an HLS station. Only addresses this module's own playlist gave out for this station
/// are fetched.
pub async fn station_part(
    app: &Arc<App>,
    user: &str,
    h: &Hosts,
    id: i64,
    sealed: &str,
    range: Option<&str>,
    ticket: Option<&str>,
) -> Res<Response> {
    visible_station(app, h, id).await?;
    let abs =
        app.live.unseal(id, sealed).filter(|a| valid_stream_url(a)).ok_or_else(|| Fail::new(403, "that isn't part of this station"))?;
    let mut headers = vec![("User-Agent", stream::USER_AGENT)];
    if let Some(r) = range {
        headers.push(("Range", r)); // HLS can address part of a file
    }
    let mut up = match tokio::time::timeout(PART_TIME, app.client.get(&abs, &headers)).await {
        Ok(Ok(r)) => r,
        _ => return Err(Fail::new(502, "the station can't be reached")),
    };
    if up.status != 200 && up.status != 206 {
        return Err(Fail::new(502, format!("the station answered {}", up.status)));
    }
    let ct = up.header("content-type").split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    let head = up.peek(16).await.map_err(|_| Fail::new(502, "the station can't be reached"))?.to_vec();
    if ct.contains("mpegurl") || head.starts_with(b"#EXTM3U") {
        let base = up.url.clone();
        let (body, more) = up.read_limited(MAX_PLAYLIST).await.map_err(|_| Fail::new(502, "that station's playlist can't be read"))?;
        if more {
            return Err(Fail::new(502, "that station's playlist can't be read"));
        }
        return serve_playlist(app, user, id, &body, &base, ticket, "hls").map(|(r, _)| r);
    }
    if !segment_type(&ct) || head.starts_with(b"<") {
        return Err(Fail::new(502, "that address isn't audio"));
    }
    let mut title = String::new();
    if head.starts_with(b"ID3") || (head.len() >= 8 && &head[4..8] == b"emsg") {
        // The song is in its first bytes.
        title = segment_title(up.peek(64 << 10).await.unwrap_or(&[]));
    }
    app.live.hls_tick(user, id);
    if !title.is_empty() {
        app.live.set_title(id, &title);
    }
    let (status, range_back) = (up.status, up.header("content-range").to_owned());
    let mut r = answer(status, if ct.is_empty() { "application/octet-stream" } else { &ct }, pump(up, None, MAX_PART, None));
    if !range_back.is_empty() {
        put(&mut r, "content-range", &range_back);
    }
    Ok(r)
}

// ---------------------------------------------------------------------------
// Episodes
// ---------------------------------------------------------------------------

/// What an episode's file says it is, by its name.
fn file_type(name: &str) -> &'static str {
    match name.rsplit('.').next().unwrap_or("").to_ascii_lowercase().as_str() {
        "m4a" | "mp4" => "audio/mp4",
        "aac" => "audio/aac",
        "ogg" | "oga" | "opus" => "audio/ogg",
        "flac" => "audio/flac",
        "wav" => "audio/wav",
        _ => "audio/mpeg",
    }
}

/// `bytes=a-b`, `a-` or `-n` against a file's length: where to read, or nothing when it can't be.
fn byte_range(spec: &str, len: u64) -> Option<(u64, u64)> {
    let r = spec.trim().strip_prefix("bytes=")?;
    let (a, b) = r.split_once('-')?;
    let (start, end) = if a.is_empty() {
        let n: u64 = b.trim().parse().ok()?;
        (len.saturating_sub(n), len.checked_sub(1)?)
    } else {
        let start: u64 = a.trim().parse().ok()?;
        let end = if b.trim().is_empty() { len.checked_sub(1)? } else { b.trim().parse::<u64>().ok()?.min(len.checked_sub(1)?) };
        (start, end)
    };
    (start <= end && start < len).then_some((start, end))
}

async fn serve_file(path: &std::path::Path, range: Option<&str>) -> Res<Response> {
    let mut f = tokio::fs::File::open(path).await.map_err(|_| Fail::new(404, "not found"))?;
    let len = f.metadata().await.map_err(|_| Fail::new(404, "not found"))?.len();
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let ct = file_type(&name);
    let (status, start, end) = match range {
        Some(spec) => match byte_range(spec, len) {
            Some((a, b)) => (206, a, b),
            None => {
                let mut r = answer(416, ct, Body::empty());
                put(&mut r, "content-range", &format!("bytes */{len}"));
                return Ok(r);
            }
        },
        None => (200, 0, len.saturating_sub(1)),
    };
    let size = if len == 0 { 0 } else { end - start + 1 };
    f.seek(SeekFrom::Start(start)).await.map_err(|_| Fail::new(500, "the episode can't be read"))?;
    let body = Body::from_stream(futures_util::stream::unfold((f, size), |(mut f, left)| async move {
        if left == 0 {
            return None;
        }
        let mut buf = vec![0u8; usize::try_from(left.min(64 << 10)).unwrap_or(64 << 10)];
        match f.read(&mut buf).await {
            Ok(n) if n > 0 => {
                buf.truncate(n);
                Some((Ok::<Bytes, std::io::Error>(Bytes::from(buf)), (f, left - n as u64)))
            }
            _ => None,
        }
    }));
    let mut r = answer(status, ct, body);
    put(&mut r, "content-length", &size.to_string());
    put(&mut r, "accept-ranges", "bytes");
    if status == 206 {
        put(&mut r, "content-range", &format!("bytes {start}-{end}/{len}"));
    }
    Ok(r)
}

/// An episode: the file when it was downloaded, otherwise the show's own server through this one
/// (private, works for old http:// feeds on https pages), passing Range so seeking works.
pub async fn episode_stream(app: &App, user: &str, h: &Hosts, podcast: i64, hash: &str, range: Option<&str>) -> Res<Response> {
    let e: Episode = app.store.episodes(podcast).into_iter().find(|e| e.hash == hash).ok_or_else(|| Fail::new(404, "not found"))?;
    if e.item.is_empty() || h.me.get_item(&e.item, &witty::host::GetItemParams::default()).await.is_err() {
        return Err(Fail::new(404, "not found"));
    }
    // A play starts with the first bytes; a seek or a resume is the same play.
    if range.is_none_or(|r| r.starts_with("bytes=0-")) {
        // Where the person had got to stays: only a player knows how far this play goes.
        let ids = std::slice::from_ref(&e.item);
        let before = crate::library::mine(&h.me, user, ids).await.remove(&e.item).filter(|m| !m.done).map_or(0.0, |m| m.position);
        crate::library::note_play(&h.module, &e.item, user, before).await;
    }
    if !e.file.is_empty() {
        let path = app.store.dir().join(&e.file);
        if path.is_file() {
            return serve_file(&path, range).await;
        }
    }
    let mut headers = vec![("User-Agent", crate::feed::USER_AGENT)];
    if let Some(r) = range {
        headers.push(("Range", r));
    }
    let up = match app.client.get(&e.enclosure, &headers).await {
        Ok(r) => r,
        Err(err) => {
            eprintln!("wittyradio: an episode can't be fetched: {err}");
            return Err(Fail::new(502, "the podcast server did not answer"));
        }
    };
    if !matches!(up.status, 200 | 206 | 416) {
        return Err(Fail::new(502, format!("the podcast server answered {}", up.status)));
    }
    let status = up.status;
    let pass: Vec<(&'static str, String)> = ["content-length", "content-range", "accept-ranges", "last-modified", "etag"]
        .into_iter()
        .map(|n| (n, up.header(n).to_owned()))
        .filter(|(_, v)| !v.is_empty())
        .collect();
    let ct = episode_type(up.header("content-type"));
    let mut r = answer(status, &ct, pump(up, None, usize::MAX, None));
    for (n, v) in pass {
        put(&mut r, n, &v);
    }
    Ok(r)
}

/// A picture a directory's entry names, fetched by this module: only one whose address this module
/// itself sealed for a page.
pub async fn found_picture(app: &App, sealed: &str) -> Res<Response> {
    let gone = || Fail::new(404, "not found");
    let url = app.live.unseal(crate::sources::PICTURES, sealed).filter(|a| valid_stream_url(a)).ok_or_else(gone)?;
    let (ct, bytes) = crate::library::fetch_picture(&app.client, &url).await.ok_or_else(gone)?;
    let mut r = answer(200, ct, Body::from(bytes));
    put(&mut r, "cache-control", "private, max-age=86400");
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_range_is_read_against_the_files_length() {
        assert_eq!(byte_range("bytes=0-9", 100), Some((0, 9)));
        assert_eq!(byte_range("bytes=90-", 100), Some((90, 99)));
        assert_eq!(byte_range("bytes=-10", 100), Some((90, 99)));
        assert_eq!(byte_range("bytes=50-500", 100), Some((50, 99)));
        for bad in ["bytes=100-", "bytes=9-3", "chars=0-1", "bytes=a-b", "bytes=0-1", ""] {
            if bad == "bytes=0-1" {
                assert_eq!(byte_range(bad, 0), None);
            } else {
                assert_eq!(byte_range(bad, 100), None, "{bad}");
            }
        }
    }

    #[test]
    fn only_sound_and_video_are_sent_as_episodes() {
        assert_eq!(episode_type("audio/mpeg; charset=x"), "audio/mpeg");
        assert_eq!(episode_type("video/mp4"), "video/mp4");
        assert_eq!(episode_type("application/ogg"), "application/ogg");
        for page in ["text/html", "application/json", "", "image/svg+xml", "application/javascript"] {
            assert_eq!(episode_type(page), "application/octet-stream", "{page}");
        }
    }

    #[test]
    fn a_sealed_part_opens_only_for_its_own_station_and_only_here() {
        let l = Live::default();
        let a = l.seal(1, "https://s.example/seg1.aac");
        assert_eq!(l.unseal(1, &a).as_deref(), Some("https://s.example/seg1.aac"));
        assert_eq!(l.unseal(2, &a), None, "another station's part");
        assert_eq!(a, l.seal(1, "https://s.example/seg1.aac"), "the same part seals the same way");
        assert_ne!(a, l.seal(1, "https://s.example/seg2.aac"));
        assert_eq!(l.unseal(1, "not sealed"), None);
        assert_eq!(l.unseal(1, &format!("{a}x")), None);
        assert_eq!(Live::default().unseal(1, &a), None, "another run's key");
        assert!(!a.contains("s.example"));
    }

    #[test]
    fn streams_are_counted_at_once_and_for_each_person() {
        let l = Live::default();
        for _ in 0..STREAMS_PER_USER {
            assert!(l.take_stream("7"));
        }
        assert!(!l.take_stream("7"), "a fifth for one person");
        assert!(l.take_stream("8"));
        l.drop_stream("7");
        assert!(l.take_stream("7"));
        for u in 100..200 {
            while l.take_stream(&u.to_string()) {}
        }
        assert!(!l.take_stream("9"), "too many at once");
    }

    #[test]
    fn what_a_station_plays_is_known_only_while_someone_listens() {
        let l = Live::default();
        assert!(!l.now(1).live);
        l.begin(1);
        l.set_title(1, "Band - Song");
        let n = l.now(1);
        assert!(n.live && n.artist == "Band" && n.track == "Song" && n.since > 0);
        l.end(1);
        assert!(!l.now(1).live && !l.listening());
        assert!(l.hls_tick("3", 2), "the first request of a listen");
        assert!(!l.hls_tick("3", 2));
        assert!(l.listening());
    }
}
