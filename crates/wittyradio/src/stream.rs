// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! Reading a station's stream. Everything a station sends is hostile until it is shown otherwise:
//! its playlists, its headers and the song titles inside its audio. Every request goes through the
//! safe client, so a playlist or a redirect can't lead the server into the private network.

use crate::{
    directory::clean_homepage,
    hls::{self, HlsError},
    net::{Client, NetError, Response},
    playlist,
    text::{clean, valid_stream_url},
};
use std::{fmt, time::Duration};
use url::Url;

/// A playlist that wraps a stream.
pub const MAX_STATION_PLAYLIST: usize = 256 << 10;
/// An HLS playlist.
pub const MAX_HLS_PLAYLIST: usize = 2 << 20;
/// A playlist pointing at a playlist, at a playlist...
pub const MAX_HOPS: usize = 4;
/// The most audio between two metadata blocks.
pub const MAX_ICY_META_INT: usize = 1 << 20;
/// What this server calls itself to stations.
pub const USER_AGENT: &str = "WittyMediaServer";

/// How long things may take; tests shorten them.
#[derive(Debug, Clone, Copy)]
pub struct Times {
    /// A station answering, playlists and all; a stream then runs for as long as someone listens.
    pub open: Duration,
    /// A check: opening and hearing some sound.
    pub probe: Duration,
}

impl Default for Times {
    fn default() -> Self {
        Self { open: Duration::from_secs(20), probe: Duration::from_secs(15) }
    }
}

/// Why a station can't be played.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StationError {
    /// The address gave something other than sound.
    NotAudio,
    /// The stream's sound is encrypted, which is never undone here.
    Encrypted,
    /// It didn't answer, or this server wasn't let to reach it.
    Unreachable(String),
    /// Something else, in plain words.
    Other(String),
}

impl fmt::Display for StationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotAudio => f.write_str("that address isn't an audio stream"),
            Self::Encrypted => f.write_str("that stream is encrypted, so it can't be played"),
            Self::Unreachable(d) if d.starts_with("can't be reached") => f.write_str(d),
            Self::Unreachable(d) => write!(f, "can't be reached: {d}"),
            Self::Other(d) => f.write_str(d),
        }
    }
}
impl std::error::Error for StationError {}

impl From<HlsError> for StationError {
    fn from(e: HlsError) -> Self {
        match e {
            HlsError::NotAudio => Self::NotAudio,
            HlsError::Encrypted => Self::Encrypted,
        }
    }
}

/// An opened station: audio to relay, or an HLS playlist.
pub struct StationStream {
    /// Where it ended up, after playlists and redirects.
    pub url: Url,
    /// Its content type, or nothing for HLS.
    pub content_type: String,
    /// Bytes of audio between ICY metadata blocks; 0 for none.
    pub meta_int: usize,
    /// What it said about itself.
    pub headers: hyper::HeaderMap,
    /// The playlist, for HLS stations.
    pub hls: Option<Vec<u8>>,
    /// The audio, as it arrives.
    pub body: Option<Response>,
}

enum Opened {
    Stream(Box<StationStream>),
    Next(String),
}

/// What an answer is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Not sound, not a playlist.
    Refused,
    /// Sound.
    Audio,
    /// A playlist.
    Playlist,
}

/// The type of an answer, without its parameters.
fn media_type(ct: &str) -> String {
    ct.split(';').next().unwrap_or("").trim().to_ascii_lowercase()
}

/// A type that carries sound. Anything else isn't relayed, so a station's address can't serve up
/// a web page from this site.
pub fn audio_type(ct: &str) -> bool {
    let ct = ct.to_ascii_lowercase();
    ct.starts_with("audio/")
        || ct.starts_with("application/ogg")
        || ct.starts_with("video/mp2t")
        || ct == "application/octet-stream"
        || ct.is_empty()
}

/// Whether the first bytes are needed to tell what an answer is.
fn needs_head(ct: &str) -> bool {
    matches!(ct, "application/octet-stream" | "binary/octet-stream" | "") || ct.starts_with("text/")
}

/// Decides what a station's answer is. A declared audio type is believed; a type that says nothing
/// is checked against the first bytes.
pub fn classify(ct: &str, path: &str, head: &[u8]) -> Kind {
    if matches!(
        ct,
        "application/vnd.apple.mpegurl"
            | "application/x-mpegurl"
            | "audio/mpegurl"
            | "audio/x-mpegurl"
            | "audio/x-scpls"
            | "audio/scpls"
            | "application/pls+xml"
            | "application/x-scpls"
    ) {
        return Kind::Playlist;
    }
    if !needs_head(ct) {
        return if audio_type(ct) { Kind::Audio } else { Kind::Refused };
    }
    let text = String::from_utf8_lossy(head);
    let text = text.trim_start_matches('\u{feff}').trim().to_ascii_lowercase();
    if ["#extm3u", "[playlist]", "http://", "https://"].iter().any(|p| text.starts_with(p)) {
        return Kind::Playlist;
    }
    if ct.starts_with("text/") || text.starts_with('<') {
        return Kind::Refused;
    }
    let ext = path.to_ascii_lowercase();
    if [".m3u", ".m3u8", ".pls"].iter().any(|e| ext.ends_with(e)) { Kind::Playlist } else { Kind::Audio }
}

fn unreachable(e: NetError) -> StationError {
    StationError::Unreachable(e.0)
}

async fn open_once(client: &Client, raw: &str) -> Result<Opened, StationError> {
    if !valid_stream_url(raw) {
        return Err(StationError::NotAudio);
    }
    let mut res = client.get(raw.trim(), &[("User-Agent", USER_AGENT), ("Icy-MetaData", "1")]).await.map_err(unreachable)?;
    if res.status != 200 {
        return Err(StationError::Other(format!("the station answered {}", res.status)));
    }
    let ct = media_type(res.header("content-type"));
    let base = res.url.clone();
    let head = if needs_head(&ct) { res.peek(512).await.map_err(unreachable)?.to_vec() } else { Vec::new() };
    match classify(&ct, base.path(), &head) {
        Kind::Playlist => {
            let (body, more) = res
                .read_limited(MAX_HLS_PLAYLIST)
                .await
                .map_err(|_| StationError::Other("that station's playlist can't be read".into()))?;
            if more {
                return Err(StationError::Other("that station's playlist can't be read".into()));
            }
            if body.windows(7).any(|w| w == b"#EXT-X-") {
                return Ok(Opened::Stream(Box::new(StationStream {
                    url: base,
                    content_type: String::new(),
                    meta_int: 0,
                    headers: res.headers.clone(),
                    hls: Some(body),
                    body: None,
                })));
            }
            if body.len() > MAX_STATION_PLAYLIST {
                return Err(StationError::Other("that station's playlist is too long".into()));
            }
            let text = String::from_utf8_lossy(&body);
            if let Some(s) = playlist::parse(&text).into_iter().next() {
                return Ok(Opened::Next(s.url));
            }
            // Addresses relative to the playlist.
            for line in text.lines() {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') || line.starts_with('[') {
                    continue;
                }
                if let Ok(u) = base.join(line)
                    && valid_stream_url(u.as_str())
                {
                    return Ok(Opened::Next(u.to_string()));
                }
            }
            Err(StationError::Other("that station's playlist has no stream in it".into()))
        }
        Kind::Audio => {
            let mut meta_int = 0;
            let v = res.header("icy-metaint").trim();
            if !v.is_empty() {
                match v.parse::<i64>() {
                    Ok(n) if n > 0 && n as usize <= MAX_ICY_META_INT => meta_int = n as usize,
                    _ => return Err(StationError::Other("that station's stream can't be read".into())),
                }
            }
            let headers = res.headers.clone();
            Ok(Opened::Stream(Box::new(StationStream { url: base, content_type: ct, meta_int, headers, hls: None, body: Some(res) })))
        }
        Kind::Refused => Err(StationError::NotAudio),
    }
}

/// Connects to a station, unwrapping `.pls` and `.m3u` playlists. It waits a limited time for the
/// station to answer; the stream then goes on for as long as it is read.
pub async fn open(client: &Client, raw: &str, times: &Times) -> Result<StationStream, StationError> {
    let mut raw = raw.to_owned();
    for _ in 0..MAX_HOPS {
        let opened = tokio::time::timeout(times.open, open_once(client, &raw))
            .await
            .map_err(|_| StationError::Unreachable("it didn't answer in time".into()))??;
        match opened {
            Opened::Stream(s) => return Ok(*s),
            Opened::Next(u) => raw = u,
        }
    }
    Err(StationError::Other("that station's playlists lead nowhere".into()))
}

/// What a station says about itself in its answer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Facts {
    /// Its name.
    pub name: String,
    /// Its genre.
    pub genre: String,
    /// What it says it is.
    pub description: String,
    /// Its web page.
    pub homepage: String,
    /// MP3, AAC, Opus, Ogg or FLAC.
    pub codec: String,
    /// Kilobits a second.
    pub bitrate: i64,
    /// The stream is HLS.
    pub hls: bool,
}

fn codec_of_type(ct: &str) -> &'static str {
    if ct.contains("mpeg") && !ct.contains("url") {
        "MP3"
    } else if ct.contains("aac") || ct.contains("mp4") {
        "AAC"
    } else if ct.contains("opus") {
        "Opus"
    } else if ct.contains("ogg") {
        "Ogg"
    } else if ct.contains("flac") {
        "FLAC"
    } else {
        ""
    }
}

/// Reads an opened station's headers. They are the station's own words, so they only fill gaps and
/// are cleaned like anything else from outside.
pub fn facts_of(st: &StationStream) -> Facts {
    let first = |keys: &[&str]| -> String {
        keys.iter().find_map(|k| st.headers.get(*k).and_then(|v| v.to_str().ok()).filter(|v| !v.is_empty())).unwrap_or("").to_owned()
    };
    let br = first(&["icy-br", "ice-bitrate"]);
    let bitrate = br.split(',').next().and_then(|n| n.trim().parse::<i64>().ok()).filter(|n| *n > 0 && *n < 100_000).unwrap_or(0);
    Facts {
        hls: st.hls.is_some(),
        name: clean(&first(&["icy-name", "ice-name"]), 200),
        genre: clean(&first(&["icy-genre", "ice-genre"]), 80),
        description: clean(&first(&["icy-description", "ice-description"]), 500),
        codec: codec_of_type(&st.content_type).into(),
        homepage: clean_homepage(&first(&["icy-url", "ice-url"])),
        bitrate,
    }
}

/// Opens a station and waits for some sound, then hangs up.
pub async fn probe(client: &Client, raw: &str, times: &Times) -> Result<Facts, StationError> {
    tokio::time::timeout(times.probe, async {
        let mut st = open(client, raw, times).await?;
        if let Some(h) = &st.hls {
            hls::rewrite(h, &st.url, &|a| a.to_owned())?;
            return Ok(facts_of(&st));
        }
        let mut heard = 0;
        if let Some(body) = st.body.as_mut() {
            while heard < 4096 {
                match body.chunk().await {
                    Ok(Some(c)) => heard += c.len(),
                    _ => break,
                }
            }
        }
        if heard == 0 {
            return Err(StationError::Other("the station sends no sound".into()));
        }
        Ok(facts_of(&st))
    })
    .await
    .map_err(|_| StationError::Unreachable("it didn't answer in time".into()))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::serve;
    use axum::{
        Router,
        body::Body,
        http::{Uri, header},
        response::Response as Reply,
    };
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    fn reply(ct: &str, body: impl Into<Body>) -> Reply {
        Reply::builder().header(header::CONTENT_TYPE, ct).body(body.into()).unwrap()
    }

    async fn rest(st: &mut StationStream) -> Vec<u8> {
        match st.body.take() {
            Some(mut b) => b.read_limited(1 << 20).await.unwrap().0,
            None => Vec::new(),
        }
    }

    /// Stations of every kind, which say where they are from where the test put them.
    async fn kinds() -> std::net::SocketAddr {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = l.local_addr().unwrap();
        let base = format!("http://{at}");
        let app = Router::new().fallback(move |uri: Uri| {
            let base = base.clone();
            async move {
                match uri.path() {
                    "/audio" => reply("audio/mpeg; charset=x", "mp3"),
                    "/unlabelled" => reply("application/octet-stream", &b"\xff\xfbmp3"[..]),
                    "/page" => reply("text/html", "<html>"),
                    "/page-as-bytes" => reply("application/octet-stream", "<html><script>x</script>"),
                    "/video" => reply("video/mp4", "mp4"),
                    "/json" => reply("application/json", "{}"),
                    "/a.pls" => reply("audio/x-scpls", format!("[playlist]\nNumberOfEntries=1\nFile1={base}/audio\nTitle1=A\n")),
                    "/plain.pls" => reply("text/plain", format!("[Playlist]\nFile1={base}/audio\n")),
                    "/a.m3u" => reply("audio/mpegurl", format!("#EXTM3U\n#EXTINF:-1,A\n{base}/audio\n")),
                    "/relative.m3u" => reply("audio/mpegurl", "#EXTM3U\naudio\n"),
                    "/loop.m3u" => reply("audio/mpegurl", format!("{base}/loop.m3u\n")),
                    "/empty.pls" => reply("audio/x-scpls", "[playlist]\nNumberOfEntries=0\n"),
                    "/huge.m3u" => reply("audio/mpegurl", "#comment line\n".repeat(300_000)),
                    "/live.m3u8" => reply("application/vnd.apple.mpegurl", "#EXTM3U\n#EXT-X-TARGETDURATION:6\n#EXTINF:6,\nseg1.aac\n"),
                    "/bad-metaint" => {
                        Reply::builder().header(header::CONTENT_TYPE, "audio/mpeg").header("icy-metaint", "-5").body(Body::empty()).unwrap()
                    }
                    _ => Reply::builder().status(404).body(Body::empty()).unwrap(),
                }
            }
        });
        tokio::spawn(async move { drop(axum::serve(l, app).await) });
        at
    }

    #[tokio::test]
    async fn stations_of_every_kind_are_opened_or_refused() {
        let at = kinds().await;
        let client = Client::allowing(&[at]);
        let times = Times::default();
        for (path, hls, ok) in [
            ("/audio", false, true),
            ("/unlabelled", false, true),
            ("/a.pls", false, true),
            ("/plain.pls", false, true),
            ("/a.m3u", false, true),
            ("/relative.m3u", false, true),
            ("/live.m3u8", true, true),
            ("/page", false, false),
            ("/page-as-bytes", false, false),
            ("/video", false, false),
            ("/json", false, false),
            ("/loop.m3u", false, false),
            ("/empty.pls", false, false),
            ("/huge.m3u", false, false),
            ("/gone", false, false),
            ("/bad-metaint", false, false),
        ] {
            let opened = open(&client, &format!("http://{at}{path}"), &times).await;
            assert_eq!(ok, opened.is_ok(), "{path}: {:?}", opened.as_ref().err());
            let Ok(mut st) = opened else { continue };
            assert_eq!(st.hls.is_some(), hls, "{path}: HLS");
            if !hls {
                assert!(rest(&mut st).await.windows(3).any(|w| w == b"mp3"), "{path}");
            }
        }
        for raw in ["file:///etc/passwd", "ftp://x.example/s", "javascript:alert(1)", ""] {
            assert!(open(&client, raw, &times).await.is_err(), "{raw} was opened");
        }
    }

    #[tokio::test]
    async fn redirects_and_playlists_cannot_reach_the_private_network() {
        let hits = Arc::new(AtomicUsize::new(0));
        let h = hits.clone();
        let inner = serve(Router::new().fallback(move || {
            let h = h.clone();
            async move {
                h.fetch_add(1, Ordering::SeqCst);
                reply("audio/mpeg", "secret")
            }
        }))
        .await;
        // The outer server stands in for a station on the internet: only it is let through.
        let outer = serve(Router::new().fallback(move |uri: Uri| async move {
            match uri.path() {
                "/redirect" => {
                    Reply::builder().status(302).header(header::LOCATION, format!("http://{inner}/admin")).body(Body::empty()).unwrap()
                }
                "/list.pls" => reply("audio/x-scpls", format!("[playlist]\nFile1=http://{inner}/admin\n")),
                _ => reply("audio/x-mpegurl", format!("#EXTM3U\nhttp://{inner}/admin\n")),
            }
        }))
        .await;
        let client = Client::allowing(&[outer]);
        for path in ["/redirect", "/list.pls", "/list.m3u"] {
            assert!(open(&client, &format!("http://{outer}{path}"), &Times::default()).await.is_err(), "{path}: opened");
            assert!(probe(&client, &format!("http://{outer}{path}"), &Times::default()).await.is_err(), "{path}: probed");
        }
        assert_eq!(hits.load(Ordering::SeqCst), 0, "the private network was reached");
    }

    #[tokio::test]
    async fn an_old_server_that_answers_icy_is_understood() {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = l.local_addr().unwrap();
        tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            while let Ok((mut c, _)) = l.accept().await {
                tokio::spawn(async move {
                    let mut buf = [0u8; 2048];
                    drop(c.read(&mut buf).await);
                    drop(c.write_all(b"ICY 200 OK\r\nicy-name:Old <b>Station</b>\r\nicy-br:128\r\nicy-genre:Rock\r\ncontent-type:audio/mpeg\r\n\r\nmp3 bytes").await);
                });
            }
        });
        let client = Client::allowing(&[at]);
        let mut st = open(&client, &format!("http://{at}/"), &Times::default()).await.unwrap();
        assert_eq!(rest(&mut st).await, b"mp3 bytes");
        let f = facts_of(&st);
        assert_eq!((f.name.as_str(), f.bitrate, f.genre.as_str(), f.codec.as_str()), ("Old Station", 128, "Rock", "MP3"), "{f:?}");
    }
}
