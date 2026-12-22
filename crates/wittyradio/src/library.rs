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
use std::collections::{BTreeMap, HashMap};
use witty::{
    HostClient,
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
const MOST_PICTURES: usize = 25;
/// The biggest picture kept.
const MAX_PICTURE: usize = 2 << 20;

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
        ("downloaded", json!(!e.file.is_empty())),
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
            }
        })
        .collect()
}

/// Makes a library.
pub async fn create(host: &HostClient, name: &str, kind: &str) -> Res<String> {
    Ok(host.create_library(&LibraryNew { name: name.into(), kind: kind.into(), folder: None }).await?.id)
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
    let ids = host.put_library_items(library, &entries).await?;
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
async fn fetch_picture(client: &Client, url: &str) -> Option<(&'static str, Vec<u8>)> {
    let task = async {
        let mut res = client.get(url, &[("User-Agent", crate::feed::USER_AGENT)]).await.ok()?;
        if res.status != 200 {
            return None;
        }
        let (body, more) = res.read_limited(MAX_PICTURE).await.ok()?;
        (!more).then_some(body)
    };
    let body = tokio::time::timeout(std::time::Duration::from_secs(20), task).await.ok()??;
    picture_type(&body).map(|t| (t, body))
}

/// Gives items the pictures their feeds and stations name, a few at a time: the rest come with the
/// next. Pictures already given are left alone.
pub async fn pictures(host: &HostClient, client: &Client, store: &Store, library: &str) {
    let mut wanted: Vec<(String, String, bool, i64, String)> = Vec::new();
    store.read(|s| {
        for p in s.podcasts.iter().filter(|p| p.library == library) {
            for e in store.episodes(p.id) {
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
        let Some(Some((ct, data))) = seen.get(&url) else { continue };
        if host.put_item_picture(&item, "poster", ct, data.clone()).await.is_err() {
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

/// Notes that a person played an item: the server keeps it as their history, which is what "last
/// played" is. A failure is only logged; nobody's listening waits on it.
pub async fn note_play(host: &HostClient, item: &str, person: &str) {
    let put = host::HistoryPut { person: person.to_owned(), position: Some(0.0), done: None };
    if let Err(e) = host.put_history(item, &put).await {
        eprintln!("wittyradio: a play couldn't be noted: {}", e.title);
    }
}

/// When this person last played each of these items (seconds since 1970): only theirs, and only
/// those they have played.
pub async fn last_played(me: &HostClient, person: &str, ids: &[String]) -> HashMap<String, i64> {
    let mut out = HashMap::new();
    for chunk in ids.chunks(500) {
        let q = ListItemsParams {
            ids: Some(chunk.join(",")),
            limit: Some(500),
            watched_by: Some(person.to_string()),
            ..ListItemsParams::default()
        };
        if let Ok(page) = me.list_items(&q).await {
            for i in page.items {
                if let Some(at) = i.watched.iter().find(|w| w.person == person).and_then(|w| w.at) {
                    out.insert(i.id, at.as_second());
                }
            }
        }
    }
    out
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
                    "/favicon.ico" => reply("image/vnd.microsoft.icon", [&[0u8, 0, 1, 0, 1, 0][..], &[0; 64]].concat()),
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
        let (ct, bytes) = fetch_picture(&client, &format!("http://{at}/favicon.ico")).await.unwrap();
        assert_eq!((ct, bytes.len()), ("image/x-icon", 70));
        // With the real client, a logo can't lead onto this machine.
        private.store(0, Ordering::SeqCst);
        assert!(fetch_picture(&Client::new(), &format!("http://{at}/private.png")).await.is_none());
        assert_eq!(private.load(Ordering::SeqCst), 0, "reached this machine");
    }
}
