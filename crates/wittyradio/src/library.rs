// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! What this module asks of the server about the libraries it holds: one per podcasts library and
//! one per radio library, with an item for each episode or station. The server decides who sees
//! them; this only keeps them as the feeds and the stations say. No item says where its audio is:
//! a feed's or a station's address can be a password.

use crate::{
    fail::{Fail, Res},
    net::Client,
    store::{Episode, Podcast, State, Store, now},
    text::cut,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    path::Path,
};
use witty::{
    HostClient,
    files::Written,
    host::{self, LibraryEntry, LibraryNew, ListItemsParams},
};

/// The kind of library of followed shows (declared in witty.json).
pub const PODCASTS: &str = "podcasts";
/// The kind of library of stations.
pub const RADIO: &str = "radio";
/// The kind of item an episode is.
pub const EPISODE: &str = "audio";
/// The kind of item a station is.
pub const STATION: &str = "radio";
/// The most items a held library may have.
const MOST_ITEMS: usize = 20_000;
/// The most pictures fetched in one go: more come in the next.
const MOST_PICTURES: usize = 60;
/// The biggest picture the server keeps.
const MAX_PICTURE: usize = 2 << 20;
/// The biggest picture read from outside: a show's cover is often far larger than what is kept.
const MAX_FETCHED: usize = 12 << 20;
/// The longest side of a picture that had to be made again.
const SIDE: u32 = 1200;

/// The module and the person it acts for, as the host knows each: what only the module may do (keep
/// libraries) goes through `module`, and what a person may see is asked as that person through `me`.
#[derive(Clone)]
pub struct Hosts {
    /// As the module itself.
    pub module: HostClient,
    /// As the person asking.
    pub me: HostClient,
}

/// The path of an episode: unique in its library, and naming nothing on disk or network.
pub fn episode_path(podcast: i64, hash: &str) -> String {
    format!("wittyradio://episode/{podcast}/{hash}")
}

/// The path of a station.
pub fn station_path(id: i64) -> String {
    format!("wittyradio://station/{id}")
}

fn fields(pairs: Vec<(&str, Value)>) -> BTreeMap<String, Value> {
    pairs.into_iter().map(|(k, v)| (format!("wittyradio.{k}"), v)).collect()
}

/// The items of a podcasts library: each episode of each show in it, newest first.
pub fn episode_entries(state: &State, store: &Store, library: &str) -> Vec<LibraryEntry> {
    let mut all: Vec<(String, LibraryEntry)> = Vec::new();
    for p in state.podcasts.iter().filter(|p| p.library == library) {
        for e in store.episodes(p.id) {
            all.push((e.published.clone(), episode_entry(p, &e)));
        }
    }
    all.sort_by(|a, b| b.0.cmp(&a.0));
    all.into_iter().take(MOST_ITEMS).map(|(_, e)| e).collect()
}

fn episode_entry(p: &Podcast, e: &Episode) -> LibraryEntry {
    let mut f = vec![
        ("podcast", json!(p.id)),
        ("hash", json!(e.hash)),
        ("show", json!(p.title)),
        ("author", json!(p.author)),
        ("published", json!(e.published)),
        ("runtime", json!(e.runtime)),
        ("summary", json!(cut(&e.summary, 4000))),
        ("explicit", json!(e.explicit)),
        ("downloaded", json!(e.downloaded())),
        ("codec", json!(e.codec)),
    ];
    if let Some(n) = e.episode {
        f.push(("episode", json!(n)));
    }
    if let Some(n) = e.season {
        f.push(("season", json!(n)));
    }
    if e.explicit {
        // Explicit episodes are hidden from Kids and Guest profiles.
        f.push(("contentRating", json!("TV-MA")));
    }
    LibraryEntry {
        path: episode_path(p.id, &e.hash),
        kind: EPISODE.into(),
        title: if e.title.is_empty() { "Episode".to_owned() } else { cut(&e.title, 500) },
        tags: vec![cut(&p.title, 64)],
        fields: fields(f),
        // The same age, as the server holds every item to a person's limit.
        rating: e.explicit.then(|| host::RatingValue { system: "us-tv".into(), value: "TV-MA".into() }),
        // A downloaded episode is this item's file, not an item of its own.
        file: Some(e.kept.clone()).filter(|k| !k.is_empty()),
        ..LibraryEntry::default()
    }
}

/// The items of a radio library: each station, without its address.
pub fn station_entries(state: &State, library: &str) -> Vec<LibraryEntry> {
    let at = now();
    state
        .stations
        .iter()
        .filter(|s| s.library == library)
        .take(MOST_ITEMS)
        .map(|s| {
            let st = s.status(at);
            LibraryEntry {
                path: station_path(s.id),
                kind: STATION.into(),
                title: cut(&s.title, 500),
                tags: s.genres.iter().take(8).map(|g| cut(g, 64)).collect(),
                fields: fields(vec![
                    ("station", json!(s.id)),
                    ("status", json!(st.status)),
                    ("reason", json!(st.reason)),
                    ("country", json!(s.country)),
                    ("countryCode", json!(s.country_code)),
                    ("language", json!(s.language)),
                    ("codec", json!(s.codec)),
                    ("bitrate", json!(s.bitrate)),
                    ("hls", json!(s.hls)),
                    ("homepage", json!(s.homepage)),
                    ("overview", json!(cut(&s.overview, 1000))),
                ]),
                rating: None,
                ..LibraryEntry::default()
            }
        })
        .collect()
}

/// Makes a library. One of shows has a folder, which downloaded episodes go into.
pub async fn create(host: &HostClient, name: &str, kind: &str) -> Res<String> {
    let folder = (kind == PODCASTS).then_some(true);
    Ok(host.create_library(&LibraryNew { name: name.into(), kind: kind.into(), folder }).await?.id)
}

/// Where a downloaded episode ended up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kept {
    /// In the library's folder, at this path.
    Library(String),
    /// Nowhere: this server keeps no files for a module.
    Unsupported,
}

/// The most names tried for a file whose name is taken.
const MOST_NAMES: usize = 50;

/// Puts a file into a library's folder, in the folder of its show. It never replaces one: a name
/// that is taken gets a number.
pub async fn keep_file(host: &HostClient, library: &str, folder: &str, name: &str, from: &Path) -> Res<Kept> {
    let (stem, ext) = name.rsplit_once('.').unwrap_or((name, "mp3"));
    for n in 1..=MOST_NAMES {
        let path = if n == 1 { format!("{folder}/{name}") } else { format!("{folder}/{stem} ({n}).{ext}") };
        match witty::files::write_from(host, library, &path, from).await {
            Ok(Written::Added(_) | Written::Pending) => return Ok(Kept::Library(path)),
            Err(p) if p.code == "WM4043" => {}
            Err(p) => {
                return match (p.code.as_str(), p.status) {
                    (_, 501) => Ok(Kept::Unsupported),
                    ("WM4044", _) => Err(Fail::new(403, "this library's folder can't be written to")),
                    ("WM4045", _) => Err(Fail::new(507, "the disk is nearly full")),
                    ("WM4046", _) => Err(Fail::new(502, "that episode is too big")),
                    _ => Err(p.into()),
                };
            }
        }
    }
    Err(Fail::new(409, "there are too many files of that name already"))
}

/// Takes a file out of a library's folder. One that is gone already is as good.
pub async fn drop_file(host: &HostClient, library: &str, path: &str) -> Res<()> {
    match host.delete_library_file(library, path).await {
        Ok(()) => Ok(()),
        Err(p) if p.status == 404 => Ok(()),
        Err(p) => Err(p.into()),
    }
}

/// Removes a library with its items. One that is gone already is as good.
pub async fn delete(host: &HostClient, id: &str) -> Res<()> {
    match host.delete_library(id).await {
        Ok(()) => Ok(()),
        Err(p) if p.status == 404 => Ok(()),
        Err(p) => Err(p.into()),
    }
}

/// Puts a library's items on the server, and says which item each is: path to id.
pub async fn put(host: &HostClient, library: &str, entries: Vec<LibraryEntry>) -> Res<HashMap<String, String>> {
    let ids = match host.put_library_items(library, &entries).await {
        // A file that is named and no longer there refuses the whole set. The items go without
        // their files rather than not at all.
        Err(p) if p.code == "WM4059" => {
            let bare: Vec<LibraryEntry> = entries.into_iter().map(|e| LibraryEntry { file: None, ..e }).collect();
            host.put_library_items(library, &bare).await?
        }
        other => other?,
    };
    Ok(ids.into_iter().map(|i| (i.path, i.id)).collect())
}

/// What kind of picture bytes are, by their first bytes: never an SVG, which can carry script.
fn picture_type(b: &[u8]) -> Option<&'static str> {
    if b.starts_with(&[0x89, b'P', b'N', b'G']) {
        Some("image/png")
    } else if b.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("image/jpeg")
    } else if b.starts_with(b"GIF8") {
        Some("image/gif")
    } else if b.len() > 12 && &b[..4] == b"RIFF" && &b[8..12] == b"WEBP" {
        Some("image/webp")
    } else if b.starts_with(&[0, 0, 1, 0]) {
        Some("image/x-icon")
    } else {
        None
    }
}

/// Fetches a picture from the internet, only if it is one.
pub async fn fetch_picture(client: &Client, url: &str) -> Option<(&'static str, Vec<u8>)> {
    let task = async {
        let mut res = client.get(url, &[("User-Agent", crate::feed::USER_AGENT)]).await.ok()?;
        if res.status != 200 {
            return None;
        }
        let (body, more) = res.read_limited(MAX_FETCHED).await.ok()?;
        (!more).then_some(body)
    };
    let body = tokio::time::timeout(std::time::Duration::from_secs(20), task).await.ok()??;
    tokio::task::spawn_blocking(move || keepable(body)).await.ok().flatten()
}

/// A picture as the server takes it (PNG, JPEG or WebP, at most 2 MB): as it came when it already is
/// one, else made again, smaller. Nothing else is ever handed on.
fn keepable(body: Vec<u8>) -> Option<(&'static str, Vec<u8>)> {
    let kind = picture_type(&body)?;
    if matches!(kind, "image/png" | "image/jpeg" | "image/webp") && body.len() <= MAX_PICTURE {
        return Some((kind, body));
    }
    let mut reader = image::ImageReader::new(std::io::Cursor::new(&body)).with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    (limits.max_image_width, limits.max_image_height, limits.max_alloc) = (Some(6000), Some(6000), Some(96 << 20));
    reader.limits(limits);
    let mut picture = reader.decode().ok()?;
    if picture.width() > SIDE || picture.height() > SIDE {
        picture = picture.thumbnail(SIDE, SIDE);
    }
    // A logo with see-through parts stays see-through.
    let (format, kind) =
        if picture.color().has_alpha() { (image::ImageFormat::Png, "image/png") } else { (image::ImageFormat::Jpeg, "image/jpeg") };
    let picture = if picture.color().has_alpha() { picture.to_rgba8().into() } else { image::DynamicImage::from(picture.to_rgb8()) };
    let mut out = std::io::Cursor::new(Vec::new());
    picture.write_to(&mut out, format).ok()?;
    let out = out.into_inner();
    (out.len() <= MAX_PICTURE).then_some((kind, out))
}

/// Gives items the pictures their feeds and stations name, a few at a time: the rest come with the
/// next. Pictures already given are left alone.
pub async fn pictures(host: &HostClient, client: &Client, store: &Store, library: &str) {
    let mut wanted: Vec<(String, String, bool, i64, String)> = Vec::new();
    // A show's own picture, for an episode whose own can't be had.
    let mut covers: HashMap<i64, String> = HashMap::new();
    store.read(|s| {
        for p in s.podcasts.iter().filter(|p| p.library == library) {
            covers.insert(p.id, p.image.clone());
            // The newest first: they are what people see.
            let mut eps = store.episodes(p.id);
            eps.sort_by(|a, b| b.published.cmp(&a.published));
            for e in eps {
                let url = if e.image.is_empty() { p.image.clone() } else { e.image.clone() };
                if !url.is_empty() && !e.item.is_empty() && e.art != url {
                    wanted.push((e.item.clone(), url, true, p.id, e.hash.clone()));
                }
            }
        }
        for st in s.stations.iter().filter(|x| x.library == library) {
            if !st.poster.is_empty() && !st.item.is_empty() && st.art != st.poster {
                wanted.push((st.item.clone(), st.poster.clone(), false, st.id, String::new()));
            }
        }
    });
    let mut seen: HashMap<String, Option<(&'static str, Vec<u8>)>> = HashMap::new();
    let mut done = 0;
    for (item, url, episode, id, hash) in wanted {
        if !seen.contains_key(&url) {
            if done >= MOST_PICTURES {
                continue;
            }
            done += 1;
            let got = fetch_picture(client, &url).await;
            seen.insert(url.clone(), got);
        }
        let mut found = seen.get(&url).cloned().flatten();
        if found.is_none()
            && let Some(cover) = covers.get(&id).filter(|c| episode && !c.is_empty() && **c != url)
        {
            if !seen.contains_key(cover) {
                let got = fetch_picture(client, cover).await;
                seen.insert(cover.clone(), got);
            }
            found = seen.get(cover).cloned().flatten();
        }
        let Some((ct, data)) = found else { continue };
        if let Err(e) = host.put_item_picture(&item, "poster", ct, data).await {
            eprintln!("wittyradio: a picture couldn't be kept: {}", e.title);
            continue;
        }
        if episode {
            let mut eps = store.episodes(id);
            if let Some(e) = eps.iter_mut().find(|e| e.hash == hash) {
                e.art = url;
                store.set_episodes(id, &eps);
            }
        } else {
            store.with(|s| {
                if let Some(x) = s.station_mut(id) {
                    x.art = url;
                }
            });
        }
    }
}

/// Puts every item of a library on the server, and what comes back is kept: which item is which.
pub async fn sync(host: &HostClient, client: &Client, store: &Store, library: &str) -> Res<()> {
    let (kind, entries) = store
        .read(|s| match s.library(library) {
            Some(l) if l.kind == PODCASTS => Some((PODCASTS, episode_entries(s, store, library))),
            Some(_) => Some((RADIO, station_entries(s, library))),
            None => None,
        })
        .ok_or_else(|| Fail::new(404, "not found"))?;
    let ids = put(host, library, entries).await?;
    if kind == PODCASTS {
        let podcasts: Vec<i64> = store.read(|s| s.podcasts.iter().filter(|p| p.library == library).map(|p| p.id).collect());
        for id in podcasts {
            let mut eps = store.episodes(id);
            let mut changed = false;
            for e in &mut eps {
                if let Some(i) = ids.get(&episode_path(id, &e.hash))
                    && e.item != *i
                {
                    e.item.clone_from(i);
                    e.art.clear();
                    changed = true;
                }
            }
            if changed {
                store.set_episodes(id, &eps);
            }
        }
    } else {
        store.with(|s| {
            for st in s.stations.iter_mut().filter(|x| x.library == library) {
                if let Some(i) = ids.get(&station_path(st.id))
                    && st.item != *i
                {
                    st.item.clone_from(i);
                    st.art.clear();
                }
            }
        });
    }
    pictures(host, client, store, library).await;
    Ok(())
}

/// Which of these items this person may see (the server answers for them, up to 500 at a time).
pub async fn seen_items(me: &HostClient, ids: &[String]) -> std::collections::HashSet<String> {
    let mut seen = std::collections::HashSet::new();
    for chunk in ids.chunks(500) {
        let q = ListItemsParams { ids: Some(chunk.join(",")), limit: Some(500), ..ListItemsParams::default() };
        if let Ok(page) = me.list_items(&q).await {
            seen.extend(page.items.into_iter().map(|i| i.id));
        }
    }
    seen
}

/// Whether this person may see any of these items: it stops at the first that says so.
pub async fn sees_any(me: &HostClient, ids: &[String]) -> bool {
    for chunk in ids.chunks(500) {
        if !seen_items(me, chunk).await.is_empty() {
            return true;
        }
    }
    false
}

/// What an item is to one person: nobody else's likes or plays are ever in it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Mine {
    /// They liked it.
    pub liked: bool,
    /// They played it to the end, or said so.
    pub done: bool,
    /// How far they got, in seconds.
    pub position: f64,
    /// When they last played it, in seconds since 1970; 0 for never.
    pub at: i64,
    /// Its picture's path on this server; empty when it has none.
    pub picture: String,
}

/// What the person sees of these items, and what each is to them. An item they may not see isn't
/// in the answer, and neither is one the server didn't answer about: nothing is shown on a guess.
pub async fn mine(me: &HostClient, person: &str, ids: &[String]) -> HashMap<String, Mine> {
    let mut out = HashMap::new();
    for chunk in ids.chunks(500) {
        let mut q = ListItemsParams {
            ids: Some(chunk.join(",")),
            limit: Some(500),
            watched_by: Some(person.to_owned()),
            ..ListItemsParams::default()
        };
        let mut got = me.list_items(&q).await;
        if got.is_err() {
            // A server that can't say what was played can still say what is there.
            q.watched_by = None;
            got = me.list_items(&q).await;
        }
        let Ok(page) = got else { continue };
        for i in page.items {
            let w = i.watched.iter().find(|w| w.person == person);
            out.insert(
                i.id,
                Mine {
                    liked: i.reaction == Some(1),
                    done: w.is_some_and(|w| w.done),
                    position: w.and_then(|w| w.position).unwrap_or(0.0),
                    at: w.and_then(|w| w.at).map_or(0, |at| at.as_second()),
                    picture: i
                        .pictures
                        .and_then(|p| p.poster)
                        .filter(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b)))
                        .map(|p| format!("/api/v2/pictures/{p}"))
                        .unwrap_or_default(),
                },
            );
        }
    }
    out
}

/// Notes that a person started an item, from where they had got to: the server keeps it as their
/// history, which is what "last played" is. A failure is only logged; nobody's listening waits on it.
pub async fn note_play(host: &HostClient, item: &str, person: &str, position: f64) {
    let put = host::HistoryPut { person: person.to_owned(), position: Some(position.max(0.0)), done: None };
    if let Err(e) = host.put_history(item, &put).await {
        eprintln!("wittyradio: a play couldn't be noted: {}", e.title);
    }
}

/// Marks an item played or not for one person.
pub async fn set_played(host: &HostClient, item: &str, person: &str, done: bool) -> Res<()> {
    let put = host::HistoryPut { person: person.to_owned(), position: Some(0.0), done: Some(done) };
    Ok(host.put_history(item, &put).await?)
}

/// Makes an item a favourite of the person the call acts for, or takes that back.
pub async fn set_favourite(me: &HostClient, item: &str, on: bool) -> Res<()> {
    match me.put_item_reaction(item, &host::ItemReaction { value: i64::from(on) }).await {
        Err(p) if p.status == 501 => Err(Fail::new(501, "This server can't keep favorites for a module yet.")),
        r => Ok(r?),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::serve;
    use axum::{
        Router,
        body::Body,
        http::{Uri, header},
        response::Response,
    };
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    fn reply(ct: &str, body: impl Into<Body>) -> Response {
        Response::builder().header(header::CONTENT_TYPE, ct).body(body.into()).unwrap()
    }

    #[test]
    fn a_picture_is_known_by_its_bytes_and_never_by_its_label() {
        assert_eq!(picture_type(b"\x89PNG\r\n"), Some("image/png"));
        assert_eq!(picture_type(b"\xff\xd8\xffxx"), Some("image/jpeg"));
        assert_eq!(picture_type(b"GIF89a"), Some("image/gif"));
        assert_eq!(picture_type(b"RIFF\0\0\0\0WEBPVP8 "), Some("image/webp"));
        assert_eq!(picture_type(&[0, 0, 1, 0, 1, 0]), Some("image/x-icon"));
        for hostile in
            [&b"<svg xmlns=\"http://www.w3.org/2000/svg\" onload=\"alert(1)\"/>"[..], b"<html><script>alert(1)</script>", b"", b"MZ"]
        {
            assert_eq!(picture_type(hostile), None, "{hostile:?}");
        }
    }

    #[tokio::test]
    async fn a_logo_goes_through_the_same_checks_as_a_stream() {
        let private = Arc::new(AtomicUsize::new(0));
        let p = private.clone();
        let at = serve(Router::new().fallback(move |uri: Uri| {
            let p = p.clone();
            async move {
                match uri.path() {
                    "/logo.svg" => reply("image/svg+xml", "<svg xmlns=\"http://www.w3.org/2000/svg\" onload=\"alert(1)\"/>"),
                    "/page.png" => reply("image/png", "<html><script>alert(1)</script>"),
                    "/favicon.ico" => {
                        let mut ico = std::io::Cursor::new(Vec::new());
                        image::DynamicImage::new_rgba8(16, 16).write_to(&mut ico, image::ImageFormat::Ico).unwrap();
                        reply("image/vnd.microsoft.icon", ico.into_inner())
                    }
                    "/huge.png" => reply("image/png", [&b"\x89PNG"[..], &vec![0u8; 3 << 20]].concat()),
                    _ => {
                        p.fetch_add(1, Ordering::SeqCst);
                        reply("image/png", "\u{89}PNG")
                    }
                }
            }
        }))
        .await;
        let client = Client::allowing(&[at]);
        for bad in ["/logo.svg", "/page.png", "/huge.png", "/missing"] {
            assert!(fetch_picture(&client, &format!("http://{at}{bad}")).await.is_none(), "{bad}");
        }
        for bad in ["javascript:alert(1)", "file:///etc/passwd", "data:image/png;base64,AAAA"] {
            assert!(fetch_picture(&client, bad).await.is_none(), "{bad}");
        }
        // The server takes no icon files, so one is made into a PNG.
        let (ct, bytes) = fetch_picture(&client, &format!("http://{at}/favicon.ico")).await.unwrap();
        assert_eq!((ct, picture_type(&bytes)), ("image/png", Some("image/png")));
        // With the real client, a logo can't lead onto this machine.
        private.store(0, Ordering::SeqCst);
        assert!(fetch_picture(&Client::new(), &format!("http://{at}/private.png")).await.is_none());
        assert_eq!(private.load(Ordering::SeqCst), 0, "reached this machine");
    }
}
