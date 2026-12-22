// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The data behind the screens (screens.json), which every app draws, a television's included:
//! shows and their episodes, stations and how they are doing, the directory, and the controls of the
//! forms. What a person sees of shows and stations is what the server lets them see: an item that
//! answers to them. No row of a person who isn't an administrator holds an address.

use crate::{
    app::App,
    directory::{DirStation, Query},
    library::{self, Hosts},
    settings::{Settings, Who},
    store::{Episode, Station, now},
};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use witty::module::{SourceAnswer, SourceRequest};

/// The shows a person can see.
pub const PODCASTS: &str = "wittyradio.podcasts";
/// The episodes of one show.
pub const EPISODES: &str = "wittyradio.episodes";
/// The stations a person can see.
pub const STATIONS: &str = "wittyradio.stations";
/// One station: how it is, what it plays, what can be done.
pub const STATION: &str = "wittyradio.station";
/// Stations found in the directory.
pub const DIRECTORY: &str = "wittyradio.directory";
/// What the directory can be browsed by.
pub const FACETS: &str = "wittyradio.facets";
/// The libraries of shows and stations.
pub const LIBRARIES: &str = "wittyradio.libraries";
/// The controls that follow a show.
pub const SUBSCRIBE_FORM: &str = "wittyradio.subscribeForm";
/// The controls that add a station by its address.
pub const STATION_FORM: &str = "wittyradio.stationForm";
/// The controls that add stations from a playlist.
pub const IMPORT_FORM: &str = "wittyradio.importForm";
/// The controls that search the directory.
pub const SEARCH_FORM: &str = "wittyradio.searchForm";
/// The controls that make a library.
pub const LIBRARY_FORM: &str = "wittyradio.libraryForm";
/// What an administrator can do to one show.
pub const SHOW: &str = "wittyradio.show";
/// The controls that change how one show is kept.
pub const SHOW_FORM: &str = "wittyradio.showForm";

/// Shows found in the podcast directory.
pub const PODCAST_SEARCH: &str = "wittyradio.podcastSearch";
/// The control that searches for a show.
pub const SHOW_SEARCH_FORM: &str = "wittyradio.showSearchForm";

/// The page of one show.
pub const PAGE_PODCAST: &str = "wittyradio-podcast";
/// The page that searches for a show.
pub const PAGE_FIND_SHOW: &str = "wittyradio-find-show";
/// The page of one station.
pub const PAGE_STATION: &str = "wittyradio-station";
/// The page that searches the directory.
pub const PAGE_DIRECTORY: &str = "wittyradio-directory";

/// Every source the module gives.
pub const NAMES: [&str; 16] = [
    PODCASTS,
    EPISODES,
    STATIONS,
    STATION,
    DIRECTORY,
    FACETS,
    LIBRARIES,
    SUBSCRIBE_FORM,
    STATION_FORM,
    IMPORT_FORM,
    SEARCH_FORM,
    LIBRARY_FORM,
    SHOW_FORM,
    SHOW,
    PODCAST_SEARCH,
    SHOW_SEARCH_FORM,
];

/// A row.
pub type Row = BTreeMap<String, Value>;

fn row(id: &str, title: &str, subtitle: &str, icon: &str) -> Row {
    let mut r: Row = [("id", json!(id)), ("kind", json!("view")), ("title", json!(title)), ("icon", json!(icon))]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect();
    if !subtitle.is_empty() {
        r.insert("subtitle".into(), json!(subtitle));
    }
    r
}

fn trailing(mut r: Row, t: &str) -> Row {
    if !t.is_empty() {
        r.insert("trailing".into(), json!(t));
    }
    r
}

/// A row that runs a command; `with` names more of its parameters.
fn command(mut r: Row, op: &str, item: &str, confirm: &str, with: &[(&str, Value)]) -> Row {
    let mut params = serde_json::Map::new();
    for (k, v) in with {
        params.insert((*k).to_owned(), v.clone());
    }
    let mut a = json!({ "type": "command", "op": op, "item": item, "params": params });
    if !confirm.is_empty() {
        a["confirm"] = json!(confirm);
    }
    r.insert("action".into(), a);
    r
}

/// A page of rows, from where the request's cursor says.
pub fn page(req: &SourceRequest, all: Vec<Row>) -> SourceAnswer {
    let start = req.cursor.as_deref().and_then(|c| c.parse::<usize>().ok()).unwrap_or(0).min(all.len());
    let left = all.len() - start;
    let take = match req.limit {
        Some(l) if l > 0 => usize::try_from(l).map_or(left, |l| l.min(left)),
        _ => left,
    };
    let total = all.len();
    let items: Vec<Row> = all.into_iter().skip(start).take(take).collect();
    let end = start + items.len();
    SourceAnswer {
        next: (end < total).then(|| end.to_string()),
        items,
        total: Some(i64::try_from(total).unwrap_or(i64::MAX)),
        ..SourceAnswer::default()
    }
}

fn escape(s: &str) -> String {
    s.bytes().fold(String::new(), |mut o, b| {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            o.push(char::from(b));
        } else {
            o.push_str(&format!("%{b:02X}"));
        }
        o
    })
}

fn param(req: &SourceRequest, k: &str) -> String {
    match req.params.get(k) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

fn field(name: &str, title: &str, sub: &str, icon: &str, value: &str) -> Row {
    let mut r = row(name, title, sub, icon);
    r.insert("control".into(), json!({ "type": "field", "name": name, "value": value }));
    r
}

fn minutes(seconds: f64) -> String {
    if seconds < 60.0 {
        return String::new();
    }
    let m = (seconds / 60.0).round() as i64;
    if m >= 60 { format!("{} h {:02} min", m / 60, m % 60) } else { format!("{m} min") }
}

/// What a station's status is called to a person.
pub fn status_label(status: &str) -> &'static str {
    match status {
        "ok" => "On air",
        "trouble" => "Having trouble",
        "dead" => "Off air",
        _ => "Unknown",
    }
}

fn station_row(s: &Station) -> Row {
    let st = s.status(now());
    let mut bits: Vec<String> = Vec::new();
    bits.extend(s.genres.iter().take(3).cloned());
    if !s.country.is_empty() {
        bits.push(s.country.clone());
    }
    let sub = bits.join(", ");
    let r = row(&s.id.to_string(), &s.title, &sub, "radio");
    let mut r = trailing(r, status_label(st.status));
    r.insert("route".into(), json!(format!("/page/{PAGE_STATION}?item={}&name={}", s.id, escape(&s.title))));
    r
}

fn directory_row(d: &DirStation, added: bool) -> Row {
    let mut bits: Vec<String> = Vec::new();
    bits.extend(d.tags.iter().take(3).cloned());
    for x in [&d.country, &d.codec] {
        if !x.is_empty() {
            bits.push(x.clone());
        }
    }
    if d.bitrate > 0 {
        bits.push(format!("{} kbit/s", d.bitrate));
    }
    let r = row(&d.id, &d.name, &bits.join(", "), "radio");
    if added { trailing(r, "Added") } else { command(trailing(r, "Add"), "wittyradio:directory.add", &d.id, "", &[]) }
}

impl App {
    /// The shows this person may see.
    async fn visible_podcasts(&self, who: &Who, h: &Hosts) -> Vec<crate::store::Podcast> {
        let all = self.store.read(|s| s.podcasts.clone());
        if who.admin {
            return all;
        }
        let mut out = Vec::new();
        for p in all {
            let ids: Vec<String> = self.store.episodes(p.id).into_iter().map(|e| e.item).filter(|i| !i.is_empty()).collect();
            if !library::seen_items(&h.me, &ids).await.is_empty() {
                out.push(p);
            }
        }
        out
    }

    async fn visible_stations(&self, who: &Who, h: &Hosts) -> Vec<Station> {
        let all = self.store.read(|s| s.stations.clone());
        if who.admin {
            return all;
        }
        let ids: Vec<String> = all.iter().map(|s| s.item.clone()).filter(|i| !i.is_empty()).collect();
        let seen = library::seen_items(&h.me, &ids).await;
        all.into_iter().filter(|s| seen.contains(&s.item)).collect()
    }

    /// The rows of a source for the person looking.
    pub async fn rows(&self, who: &Who, set: &Settings, h: &Hosts, name: &str, req: &SourceRequest) -> Vec<Row> {
        match name {
            PODCASTS => self.podcast_rows(who, h).await,
            EPISODES => self.episode_rows(who, h, req).await,
            STATIONS => self.visible_stations(who, h).await.iter().map(station_row).collect(),
            STATION => self.station_rows(who, h, req).await,
            DIRECTORY if who.admin => self.directory_rows(set, req).await,
            FACETS if who.admin => self.facet_rows(set).await,
            LIBRARIES if who.admin => self.library_rows(),
            SUBSCRIBE_FORM if who.admin => vec![
                field("url", "Feed address", "The address of the show's RSS feed.", "globe", ""),
                field("library", "Library", "Left empty, the first library of shows is used (and made when there is none).", "folder", ""),
            ],
            STATION_FORM if who.admin => vec![
                field("url", "Stream address", "Where the station streams, as http or https.", "globe", ""),
                field("name", "Name", "What to call it.", "radio", ""),
                field("genre", "Genre", "What it plays.", "filter", ""),
                field("library", "Library", "Left empty, the first radio library is used (and made when there is none).", "folder", ""),
            ],
            IMPORT_FORM if who.admin => vec![
                field("playlist", "Playlist", "The text of an M3U or PLS playlist: every station in it is added.", "list", ""),
                field("library", "Library", "Left empty, the first radio library is used.", "folder", ""),
            ],
            SEARCH_FORM if who.admin => vec![field("q", "Search", "Words in a station's name, or a genre.", "search", &param(req, "q"))],
            LIBRARY_FORM if who.admin => vec![
                field("name", "Name", "What to call it.", "folder", ""),
                field("kind", "Kind", "podcasts or radio", "settings", "podcasts"),
            ],
            SHOW_SEARCH_FORM if who.admin => vec![field("q", "Search", "Words in a show's name.", "search", &param(req, "q"))],
            SHOW_FORM if who.admin => self.show_form(req),
            SHOW if who.admin => match param(req, "podcast").parse::<i64>() {
                Ok(id) if self.store.read(|s| s.podcast(id).is_some()) => vec![
                    command(
                        row("refresh", "Read it again", "Look for new episodes now.", "history"),
                        "wittyradio:feed.refresh",
                        &id.to_string(),
                        "",
                        &[],
                    ),
                    command(
                        row("stop", "Stop following", "Downloaded episodes stay.", "close"),
                        "wittyradio:feed.unsubscribe",
                        &id.to_string(),
                        "Stop following this show?",
                        &[],
                    ),
                ],
                _ => Vec::new(),
            },
            _ => Vec::new(),
        }
    }

    async fn podcast_rows(&self, who: &Who, h: &Hosts) -> Vec<Row> {
        self.visible_podcasts(who, h)
            .await
            .iter()
            .map(|p| {
                let n = self.store.episodes(p.id).len();
                let sub = if p.author.is_empty() { format!("{n} episodes") } else { format!("{}, {n} episodes", p.author) };
                let mut r = row(&p.id.to_string(), &p.title, &sub, "podcast");
                r.insert("route".into(), json!(format!("/page/{PAGE_PODCAST}?item={}&name={}", p.id, escape(&p.title))));
                r
            })
            .collect()
    }

    async fn episode_rows(&self, who: &Who, h: &Hosts, req: &SourceRequest) -> Vec<Row> {
        let Ok(id) = param(req, "podcast").parse::<i64>() else { return Vec::new() };
        let Some(p) = self.store.read(|s| s.podcast(id).cloned()) else { return Vec::new() };
        let mut eps: Vec<Episode> = self.store.episodes(id);
        eps.sort_by(|a, b| b.published.cmp(&a.published));
        if !who.admin {
            let ids: Vec<String> = eps.iter().map(|e| e.item.clone()).filter(|i| !i.is_empty()).collect();
            let seen = library::seen_items(&h.me, &ids).await;
            eps.retain(|e| seen.contains(&e.item));
        }
        eps.iter()
            .map(|e| {
                let mut bits = vec![e.published.clone()];
                let m = minutes(e.runtime);
                if !m.is_empty() {
                    bits.push(m);
                }
                if !e.file.is_empty() {
                    bits.push("downloaded".into());
                }
                let r = row(&e.hash, &e.title, &bits.join(", "), "music");
                if who.admin && e.file.is_empty() {
                    command(trailing(r, "Download"), "wittyradio:episode.download", &format!("{}:{}", p.id, e.hash), "", &[])
                } else {
                    r
                }
            })
            .collect()
    }

    async fn station_rows(&self, who: &Who, h: &Hosts, req: &SourceRequest) -> Vec<Row> {
        let Ok(id) = param(req, "station").parse::<i64>() else { return Vec::new() };
        let Some(s) = self.visible_stations(who, h).await.into_iter().find(|s| s.id == id) else { return Vec::new() };
        let st = s.status(now());
        let sid = s.id.to_string();
        let mut out = vec![trailing(row("status", "Status", &st.reason, "info"), status_label(st.status))];
        let n = self.live.now(s.id);
        if n.live && !n.title.is_empty() {
            out.push(row("now", "Playing now", &n.title, "music"));
        }
        for (k, label, v) in
            [("country", "Country", s.country.clone()), ("language", "Language", s.language.clone()), ("codec", "Codec", s.codec.clone())]
        {
            if !v.is_empty() {
                out.push(trailing(row(k, label, "", "info"), &v));
            }
        }
        if s.bitrate > 0 {
            out.push(trailing(row("bitrate", "Bitrate", "", "info"), &format!("{} kbit/s", s.bitrate)));
        }
        if who.admin {
            out.push(command(
                row("check", "Check it now", "Try the stream and record how it is.", "history"),
                "wittyradio:station.check",
                &sid,
                "",
                &[],
            ));
            out.push(command(
                row("lookup", "Look it up in the directory", "Fill in what the directory knows.", "search"),
                "wittyradio:station.lookup",
                &sid,
                "",
                &[],
            ));
            out.push(command(row("remove", "Remove it", "", "close"), "wittyradio:station.remove", &sid, "Remove this station?", &[]));
        }
        out
    }

    /// Shows of the podcast directory, each with Follow; administrators only.
    pub async fn podcast_search_rows(&self, who: &Who, keys: Option<(String, String)>, req: &SourceRequest) -> Vec<Row> {
        let words = param(req, "q");
        if !who.admin || words.trim().is_empty() {
            return Vec::new();
        }
        let keys = keys.as_ref().map(|(k, s)| (k.as_str(), s.as_str()));
        match self.find_shows(&words, keys).await {
            Ok(found) => found
                .into_iter()
                .map(|(h, on)| {
                    let sub =
                        [h.author.as_str(), h.genre.as_str()].iter().filter(|x| !x.is_empty()).copied().collect::<Vec<_>>().join(", ");
                    let r = row(&h.feed, &h.title, &sub, "podcast");
                    if on {
                        trailing(r, "Followed")
                    } else {
                        command(trailing(r, "Follow"), "wittyradio:feed.subscribe", &h.feed, "", &[("url", json!(h.feed))])
                    }
                })
                .collect(),
            Err(e) => vec![row("error", "The podcast directory can't be searched now", &e.message, "warning")],
        }
    }

    async fn directory_rows(&self, set: &Settings, req: &SourceRequest) -> Vec<Row> {
        if !set.directory {
            return vec![row("off", "The directory is turned off", "An administrator can turn it on in the module's settings.", "warning")];
        }
        let text = param(req, "q");
        let library = param(req, "library");
        if text.trim().is_empty() {
            return Vec::new();
        }
        let q = Query { text, ..Query::default() };
        match self.directory_search(set, q, &library).await {
            Ok(found) => found.iter().map(|(d, added)| directory_row(d, *added)).collect(),
            Err(e) => vec![row("error", "The directory can't be searched now", &e.message, "warning")],
        }
    }

    async fn facet_rows(&self, set: &Settings) -> Vec<Row> {
        let Ok(f) = self.directory_browse(set).await else { return Vec::new() };
        f.tags
            .iter()
            .take(30)
            .map(|c| {
                let mut r = trailing(row(&format!("tag-{}", c.name), &c.name, "", "filter"), &c.stations.to_string());
                r.insert("route".into(), json!(format!("/page/{PAGE_DIRECTORY}?name={}", escape(&c.name))));
                r
            })
            .collect()
    }

    fn library_rows(&self) -> Vec<Row> {
        self.store.read(|s| {
            s.libraries
                .iter()
                .flat_map(|l| {
                    let r = trailing(
                        row(&l.id, &l.name, &l.kind, if l.kind == "radio" { "radio" } else { "podcast" }),
                        if l.read_only { "Read-only" } else { "" },
                    );
                    let first = if l.kind == "podcasts" {
                        command(r, "wittyradio:library.readonly", &l.id, "", &[("readOnly", json!(!l.read_only))])
                    } else {
                        r
                    };
                    let check = (l.kind == "radio").then(|| {
                        command(
                            row(
                                &format!("check-{}", l.id),
                                &format!("Check every station in {}", l.name),
                                "Tries each one in turn and records how it is.",
                                "history",
                            ),
                            "wittyradio:library.check",
                            &l.id,
                            "",
                            &[],
                        )
                    });
                    let gone = command(
                        row(&format!("remove-{}", l.id), &format!("Remove {}", l.name), "With every show or station in it.", "close"),
                        "wittyradio:library.remove",
                        &l.id,
                        "Remove this library and everything in it?",
                        &[],
                    );
                    [Some(first), check, Some(gone)].into_iter().flatten()
                })
                .collect()
        })
    }

    fn show_form(&self, req: &SourceRequest) -> Vec<Row> {
        let Ok(id) = param(req, "podcast").parse::<i64>() else { return Vec::new() };
        let Some(p) = self.store.read(|s| s.podcast(id).cloned()) else { return Vec::new() };
        vec![field(
            "autoDownload",
            "Keep the newest episodes",
            "How many of the newest episodes are downloaded, 0 to 50; 0 only streams.",
            "download",
            &p.auto_download.to_string(),
        )]
    }
}

/// A show as the route lists it. Only an administrator is told where its feed is.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PodcastView {
    id: i64,
    title: String,
    author: String,
    episodes: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    feed: Option<String>,
}

/// A station as the route lists it. Only an administrator is told where it streams.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StationView {
    id: i64,
    title: String,
    status: &'static str,
    reason: String,
    genres: Vec<String>,
    country: String,
    codec: String,
    bitrate: i64,
    hls: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    address: Option<String>,
    /// When the person asking last played it; nobody else's.
    #[serde(skip_serializing_if = "Option::is_none")]
    last_played: Option<i64>,
}

impl App {
    /// The shows this person may see.
    pub async fn podcast_views(&self, who: &Who, h: &Hosts) -> Vec<PodcastView> {
        self.visible_podcasts(who, h)
            .await
            .into_iter()
            .map(|p| PodcastView {
                id: p.id,
                episodes: self.store.episodes(p.id).len(),
                title: p.title,
                author: p.author,
                feed: who.admin.then_some(p.url),
            })
            .collect()
    }

    /// The stations this person may see.
    pub async fn station_views(&self, who: &Who, h: &Hosts) -> Vec<StationView> {
        let at = now();
        let seen = self.visible_stations(who, h).await;
        let ids: Vec<String> = seen.iter().map(|s| s.item.clone()).filter(|i| !i.is_empty()).collect();
        let played = library::last_played(&h.me, &who.id, &ids).await;
        seen.into_iter()
            .map(|s| {
                let st = s.status(at);
                StationView {
                    id: s.id,
                    status: st.status,
                    reason: st.reason,
                    title: s.title,
                    genres: s.genres,
                    country: s.country,
                    codec: s.codec,
                    bitrate: s.bitrate,
                    hls: s.hls,
                    last_played: played.get(&s.item).copied(),
                    address: who.admin.then_some(s.url),
                }
            })
            .collect()
    }
}
