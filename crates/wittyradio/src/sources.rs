// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The data behind the screens (screens.json), which every app draws, a television's included:
//! shows and their episodes, stations and how they are doing, the directory, and the controls of the
//! forms. What a person sees of shows and stations is what the server lets them see: an item that
//! answers to them. No row of a person who isn't an administrator holds an address, and what is
//! liked, played or half heard is only ever the person's own.

use crate::{
    app::{App, Download},
    directory::{Count, DirStation, Query},
    fail::{Fail, Res},
    library::{self, Hosts, Mine},
    settings::{Settings, Who},
    store::{Episode, Podcast, Station, now},
};
use chrono::Datelike;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use witty::module::{SourceAnswer, SourceRequest};

/// The shows a person can see.
pub const PODCASTS: &str = "wittyradio.podcasts";
/// The episodes of one show.
pub const EPISODES: &str = "wittyradio.episodes";
/// The episodes a person is part-way through.
pub const CONTINUE: &str = "wittyradio.continue";
/// The newest episodes of every show.
pub const LATEST: &str = "wittyradio.latest";
/// One episode's switches, and what an administrator can do to it.
pub const EPISODE: &str = "wittyradio.episode";
/// The stations a person can see.
pub const STATIONS: &str = "wittyradio.stations";
/// One station: how it is, what it plays, what can be done.
pub const STATION: &str = "wittyradio.station";
/// The genres of one station, each opening its library's stations of that genre.
pub const STATION_GENRES: &str = "wittyradio.stationGenres";
/// The one card a station's, a show's or an episode's page starts with.
pub const ABOUT: &str = "wittyradio.about";
/// What a library's stations can be narrowed to.
pub const CHOICES: &str = "wittyradio.choices";
/// What there is to know about a library: empty, nothing matches, off the air, being added.
pub const NOTES: &str = "wittyradio.notes";
/// Stations found in the directory.
pub const DIRECTORY: &str = "wittyradio.directory";
/// The libraries of shows and stations.
pub const LIBRARIES: &str = "wittyradio.libraries";
/// The controls that follow a show.
pub const SUBSCRIBE_FORM: &str = "wittyradio.subscribeForm";
/// The controls that follow the shows of an OPML text.
pub const SHOWS_FORM: &str = "wittyradio.showsForm";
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

/// The page that searches for a show, or follows one by its address.
pub const PAGE_FIND_SHOW: &str = "wittyradio-find-show";
/// The page of one episode.
pub const PAGE_EPISODE: &str = "wittyradio-episode";
/// The page that adds stations.
pub const PAGE_ADD: &str = "wittyradio-add";

/// Every source the module gives.
pub const NAMES: [&str; 23] = [
    PODCASTS,
    EPISODES,
    CONTINUE,
    LATEST,
    EPISODE,
    STATIONS,
    STATION,
    STATION_GENRES,
    ABOUT,
    CHOICES,
    NOTES,
    DIRECTORY,
    LIBRARIES,
    SUBSCRIBE_FORM,
    SHOWS_FORM,
    STATION_FORM,
    IMPORT_FORM,
    SEARCH_FORM,
    LIBRARY_FORM,
    SHOW_FORM,
    SHOW,
    PODCAST_SEARCH,
    SHOW_SEARCH_FORM,
];

/// How many of a show's newest episodes are looked at for what a person is part-way through.
const LOOKED_AT: usize = 500;
/// The most cards of the rows that say what is new or half heard.
const ROW_CARDS: usize = 40;
/// Stations recently played, and stations like one, at most.
const FEW: usize = 12;
/// Genres, countries or languages offered, at most.
const MOST_CHOICES: usize = 40;
/// Results of the directory in one page.
const DIRECTORY_PAGE: usize = 30;
/// How soon a page that shows something changing is asked for again.
const SOON: i64 = 5;
/// The same for what a station plays.
const SONG: i64 = 15;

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

fn with(mut r: Row, key: &str, value: impl Into<Value>) -> Row {
    r.insert(key.to_owned(), value.into());
    r
}

fn trailing(r: Row, t: &str) -> Row {
    if t.is_empty() { r } else { with(r, "trailing", t) }
}

/// A command's action; `with` names more of its parameters.
fn act(op: &str, item: &str, confirm: &str, with: &[(&str, Value)]) -> Value {
    let params: serde_json::Map<String, Value> = with.iter().map(|(k, v)| ((*k).to_owned(), v.clone())).collect();
    let mut a = json!({ "type": "command", "op": format!("wittyradio:{op}"), "item": item, "params": params });
    if !confirm.is_empty() {
        a["confirm"] = json!(confirm);
    }
    a
}

/// A row that runs a command.
fn command(r: Row, op: &str, item: &str, confirm: &str, params: &[(&str, Value)]) -> Row {
    with(r, "action", act(op, item, confirm, params))
}

fn button(id: &str, label: &str, icon: &str, action: Value) -> Value {
    json!({ "id": id, "label": label, "icon": icon, "action": action })
}

fn pictures(r: Row, path: &str) -> Row {
    if path.is_empty() { r } else { with(r, "images", json!({ "logo": path, "square": path })) }
}

/// A page of rows, from where the request's cursor says.
pub fn page(req: &SourceRequest, all: Vec<Row>) -> SourceAnswer {
    let start = offset(req).min(all.len());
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

fn offset(req: &SourceRequest) -> usize {
    req.cursor.as_deref().and_then(|c| c.parse().ok()).unwrap_or(0)
}

/// Text as part of an address.
pub fn escape(s: &str) -> String {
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

/// A row with a control in it.
fn control(name: &str, title: &str, sub: &str, icon: &str, control: Value) -> Row {
    let mut c = control;
    c["name"] = json!(name);
    with(row(name, title, sub, icon), "control", c)
}

fn field(name: &str, title: &str, sub: &str, icon: &str, value: &str, most: i64) -> Row {
    control(name, title, sub, icon, json!({ "type": "field", "value": value, "maxLength": most }))
}

/// A row that asks for a web address.
fn address(title: &str, sub: &str, value: &str) -> Row {
    let c = json!({ "type": "field", "input": "url", "value": value, "placeholder": "https://", "maxLength": 2000, "required": true });
    control("url", title, sub, "globe", c)
}

/// A row that asks for the text of a file.
fn pasted(name: &str, title: &str, sub: &str) -> Row {
    control(name, title, sub, "list", json!({ "type": "field", "value": "", "multiline": true, "maxLength": 200_000, "required": true }))
}

fn select(name: &str, title: &str, sub: &str, icon: &str, value: &str, options: Vec<Value>) -> Row {
    control(name, title, sub, icon, json!({ "type": "select", "value": value, "options": options }))
}

fn option(value: &str, label: &str) -> Value {
    json!({ "value": value, "label": label })
}

fn minutes(seconds: f64) -> String {
    if seconds < 60.0 {
        return String::new();
    }
    let m = (seconds / 60.0).round() as i64;
    if m >= 60 { format!("{} h {:02} min", m / 60, m % 60) } else { format!("{m} min") }
}

/// How long ago something was, to a person.
fn ago(then: i64, now: i64) -> String {
    let s = (now - then).max(0);
    let (n, unit) = match s {
        0..=119 => return "just now".into(),
        120..=7_199 => (s / 60, "minutes"),
        7_200..=172_799 => (s / 3600, "hours"),
        _ => (s / 86_400, "days"),
    };
    format!("{n} {unit} ago")
}

fn count(n: usize, one: &str, many: &str) -> String {
    if n == 1 { format!("1 {one}") } else { format!("{n} {many}") }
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

fn station_route(s: &Station) -> String {
    format!("/radio/{}?name={}", s.id, escape(&s.title))
}

fn show_route(p: &Podcast) -> String {
    format!("/podcast/{}?name={}", p.id, escape(&p.title))
}

fn episode_id(podcast: i64, hash: &str) -> String {
    format!("{podcast}:{hash}")
}

/// The show and the episode an episode's id names.
pub fn episode_of(id: &str) -> Option<(i64, &str)> {
    let (p, hash) = id.split_once(':')?;
    let ok = !hash.is_empty() && hash.len() <= 40 && hash.bytes().all(|b| b.is_ascii_alphanumeric());
    Some((p.trim().parse().ok()?, hash)).filter(|_| ok)
}

fn favourite(s: &Station, liked: bool) -> Value {
    let (label, icon) = if liked { ("Remove from favourites", "close") } else { ("Add to favourites", "heart") };
    button("favourite", label, icon, act("station.favourite", &s.id.to_string(), "", &[("on", json!(!liked))]))
}

/// A station as a card or a row: a press opens its page, and its own buttons play it.
/// `list` is the list the card is in, as [`List::encode`] says it.
fn station_card(app: &App, s: &Station, mine: &Mine, list: &str) -> Row {
    let st = s.status(now());
    let mut bits: Vec<String> = s.genres.iter().take(3).cloned().collect();
    if !s.country.is_empty() {
        bits.push(s.country.clone());
    }
    let sub = match st.status {
        "ok" | "unknown" => bits.join(", "),
        other => status_label(other).to_owned(),
    };
    let sid = s.id.to_string();
    let r = with(row(&sid, &s.title, &sub, "radio"), "kind", "channel");
    let mut r = with(pictures(trailing(r, status_label(st.status)), &mine.picture), "route", station_route(s));
    r = with(
        r,
        "actions",
        json!([button("play", "Play", "play", act("station.play", &sid, "", &[("list", json!(list))])), favourite(s, mine.liked)]),
    );
    let n = app.live.now(s.id);
    if n.live && !n.title.is_empty() {
        r = with(r, "now", json!({ "title": n.title }));
    }
    if st.status == "dead" { with(r, "dim", true) } else { r }
}

/// What a person has heard of an episode.
fn heard(e: &Episode, mine: &HashMap<String, Mine>) -> Mine {
    mine.get(&e.item).cloned().unwrap_or_default()
}

/// How much of an episode has been heard, from 0 to 1.
fn progress(e: &Episode, m: &Mine) -> f64 {
    if e.runtime > 0.0 && !m.done { (m.position / e.runtime).clamp(0.0, 1.0) } else { 0.0 }
}

/// A day such as `2025-10-14` as people write it, `14 Oct 2025`, without the year when it is this one.
fn written(day: &str, this_year: i32) -> String {
    match chrono::NaiveDate::parse_from_str(day, "%Y-%m-%d") {
        Ok(d) if d.year() == this_year => d.format("%-d %b").to_string(),
        Ok(d) => d.format("%-d %b %Y").to_string(),
        Err(_) => day.to_owned(),
    }
}

fn episode_card(p: &Podcast, e: &Episode, m: &Mine, show: bool) -> Row {
    // The date first: it is what tells a show's episodes apart, and a narrow card cuts the end off.
    let mut bits: Vec<String> = Vec::new();
    if !e.published.is_empty() {
        bits.push(written(&e.published, chrono::DateTime::<chrono::Utc>::from(std::time::SystemTime::now()).year()));
    }
    if show {
        bits.push(p.title.clone());
    }
    let left = if m.position > 0.0 && !m.done { minutes(e.runtime - m.position) } else { String::new() };
    bits.push(if left.is_empty() { minutes(e.runtime) } else { format!("{left} left") });
    if e.downloaded() {
        bits.push("downloaded".into());
    }
    bits.retain(|b| !b.is_empty());
    let id = episode_id(p.id, &e.hash);
    let r = with(row(&id, &e.title, &bits.join(", "), "podcast"), "kind", "podcast");
    let mut r = pictures(trailing(r, if m.done { "Played" } else { "" }), &m.picture);
    r.insert("showTitle".into(), json!(p.title));
    r.insert("runtimeSec".into(), json!(e.runtime));
    r.insert("watched".into(), json!(m.done));
    r.insert("progress".into(), json!(progress(e, m)));
    if m.position > 0.0 && !m.done {
        r.insert("resumeSec".into(), json!(m.position));
    }
    for (k, v) in [("episode", e.episode), ("season", e.season)] {
        if let Some(n) = v {
            r.insert(k.into(), json!(n));
        }
    }
    r.insert("route".into(), json!(format!("/page/{PAGE_EPISODE}?item={}&name={}", escape(&id), escape(&e.title))));
    r.insert("actions".into(), json!(episode_buttons(&id, m)));
    r
}

fn episode_buttons(id: &str, m: &Mine) -> Vec<Value> {
    let part = m.position > 0.0 && !m.done;
    let mut out = vec![button("play", if part { "Continue" } else { "Play" }, "play", act("episode.play", id, "", &[]))];
    if part {
        out.push(button("restart", "Start again", "history", act("episode.play", id, "", &[("restart", json!(true))])));
    }
    let label = if m.done { "Mark as not played" } else { "Mark as played" };
    out.push(button("played", label, "check", act("episode.played", id, "", &[("done", json!(!m.done))])));
    out
}

/// What a library's page is narrowed to, as its address says it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Narrow {
    /// Words in a station's name, its genres or its country.
    pub search: String,
    /// A genre.
    pub genre: String,
    /// A country.
    pub country: String,
    /// A language.
    pub language: String,
}

impl Narrow {
    /// From the filters the server passes on: `search`, `genre`, and `tag`, which holds
    /// `country:<name>` and `language:<name>` with a bar between them.
    pub fn of(req: &SourceRequest) -> Self {
        let tag = param(req, "tag");
        let part = |k: &str| tag.split('|').find_map(|t| t.strip_prefix(k)).unwrap_or("").trim().to_owned();
        Self {
            search: param(req, "search").trim().to_owned(),
            genre: param(req, "genre").trim().to_owned(),
            country: part("country:"),
            language: part("language:"),
        }
    }

    /// Whether it narrows anything.
    pub fn any(&self) -> bool {
        *self != Self::default()
    }

    /// Whether a station is in it.
    pub fn takes(&self, s: &Station) -> bool {
        let same = |want: &str, have: &str| want.is_empty() || want.eq_ignore_ascii_case(have);
        let words = self.search.to_lowercase();
        let has = |t: &str| t.to_lowercase().contains(&words);
        same(&self.country, &s.country)
            && same(&self.language, &s.language)
            && (self.genre.is_empty() || s.genres.iter().any(|g| g.eq_ignore_ascii_case(&self.genre)))
            && (words.is_empty() || has(&s.title) || has(&s.country) || s.genres.iter().any(|g| has(g)))
    }

    /// The address of a library's page narrowed like this.
    pub fn route(&self, library: &str) -> String {
        let tag = [("country:", &self.country), ("language:", &self.language)]
            .iter()
            .filter(|(_, v)| !v.is_empty())
            .map(|(k, v)| format!("{k}{v}"))
            .collect::<Vec<_>>()
            .join("|");
        let q: Vec<String> = [("search", &self.search), ("genre", &self.genre), ("tag", &tag)]
            .iter()
            .filter(|(_, v)| !v.is_empty())
            .map(|(k, v)| format!("{k}={}", escape(v)))
            .collect();
        let path = format!("/library/{}", escape(library));
        if q.is_empty() { path } else { format!("{path}?{}", q.join("&")) }
    }
}

/// Which list of stations one is played from, so previous and next go through it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct List {
    /// The library, or every one.
    pub library: String,
    /// `favourites`, `recent`, `like` or all of them.
    pub show: String,
    /// The station the others are like.
    pub like: Option<i64>,
    /// What all of them are narrowed to.
    pub narrow: Narrow,
}

impl List {
    /// The list a source's request asks for.
    pub fn of(req: &SourceRequest) -> Self {
        Self { library: param(req, "library"), show: param(req, "show"), like: param(req, "station").parse().ok(), narrow: Narrow::of(req) }
    }

    /// Every station of a library.
    pub fn library(id: &str) -> Self {
        Self { library: id.to_owned(), ..Self::default() }
    }

    /// As a query, which a play action's key carries.
    pub fn encode(&self) -> String {
        let like = self.like.map(|i| i.to_string()).unwrap_or_default();
        let n = &self.narrow;
        [
            ("library", &self.library),
            ("show", &self.show),
            ("like", &like),
            ("search", &n.search),
            ("genre", &n.genre),
            ("country", &n.country),
            ("language", &n.language),
        ]
        .iter()
        .filter(|(_, v)| !v.is_empty())
        .map(|(k, v)| format!("{k}={}", escape(v)))
        .collect::<Vec<_>>()
        .join("&")
    }

    /// What [`encode`](Self::encode) wrote.
    pub fn decode(query: &str) -> Self {
        let mut l = Self::default();
        for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
            let v = v.into_owned();
            match &*k {
                "library" => l.library = v,
                "show" => l.show = v,
                "like" => l.like = v.parse().ok(),
                "search" => l.narrow.search = v,
                "genre" => l.narrow.genre = v,
                "country" => l.narrow.country = v,
                "language" => l.narrow.language = v,
                _ => {}
            }
        }
        l
    }
}

/// Now, in seconds since 1970.
pub fn now_seconds() -> i64 {
    now()
}

impl App {
    /// The shows this person may see, of one library or of all.
    async fn visible_podcasts(&self, who: &Who, h: &Hosts, library: &str) -> Vec<Podcast> {
        let all =
            self.store.read(|s| s.podcasts.iter().filter(|p| library.is_empty() || p.library == library).cloned().collect::<Vec<_>>());
        if who.admin {
            return all;
        }
        let mut out = Vec::new();
        for p in all {
            let ids: Vec<String> = self.store.episodes(p.id).into_iter().map(|e| e.item).filter(|i| !i.is_empty()).collect();
            if library::sees_any(&h.me, &ids).await {
                out.push(p);
            }
        }
        out
    }

    /// The stations this person may see, each with what it is to them.
    async fn visible_stations(&self, who: &Who, h: &Hosts, library: &str) -> Vec<(Station, Mine)> {
        let all =
            self.store.read(|s| s.stations.iter().filter(|x| library.is_empty() || x.library == library).cloned().collect::<Vec<_>>());
        let ids: Vec<String> = all.iter().map(|s| s.item.clone()).filter(|i| !i.is_empty()).collect();
        let mut seen = library::mine(&h.me, &who.id, &ids).await;
        all.into_iter()
            .filter_map(|s| match seen.remove(&s.item) {
                Some(m) => Some((s, m)),
                None => who.admin.then(|| (s, Mine::default())),
            })
            .collect()
    }

    /// These episodes, those this person may see, each with what it is to them.
    async fn heard(&self, who: &Who, h: &Hosts, eps: Vec<Episode>) -> Vec<(Episode, Mine)> {
        let ids: Vec<String> = eps.iter().map(|e| e.item.clone()).filter(|i| !i.is_empty()).collect();
        let mine = library::mine(&h.me, &who.id, &ids).await;
        eps.into_iter()
            .filter(|e| who.admin || mine.contains_key(&e.item))
            .map(|e| {
                let m = heard(&e, &mine);
                (e, m)
            })
            .collect()
    }

    fn newest(&self, podcast: i64) -> Vec<Episode> {
        let mut eps = self.store.episodes(podcast);
        eps.sort_by(|a, b| b.published.cmp(&a.published));
        eps
    }

    /// What a source answers the person looking.
    pub async fn answer(
        &self,
        who: &Who,
        set: &Settings,
        h: &Hosts,
        keys: Option<(String, String)>,
        name: &str,
        req: &SourceRequest,
    ) -> Res<SourceAnswer> {
        let mut a = match name {
            DIRECTORY if who.admin => return self.directory_page(set, req).await,
            PODCAST_SEARCH => page(req, self.podcast_search_rows(who, keys, req).await?),
            _ => page(req, self.rows(who, set, h, name, req).await?),
        };
        a.refresh_sec = self.changing(name, who, req);
        Ok(a)
    }

    /// How soon to ask again for something that is changing now.
    fn changing(&self, name: &str, who: &Who, req: &SourceRequest) -> Option<i64> {
        let checking = self.checking.load(std::sync::atomic::Ordering::SeqCst);
        match name {
            STATION | ABOUT => param(req, "station").parse().ok().filter(|id| self.live.now(*id).live).map(|_| SONG),
            NOTES if who.admin => (checking || self.import_state().left > 0).then_some(SOON),
            EPISODE if who.admin => {
                let id = param(req, "episode");
                let (p, hash) = episode_of(&id)?;
                (self.download_of(p, hash) == Some(Download::Running)).then_some(SOON)
            }
            _ => None,
        }
    }

    /// The rows of a source for the person looking.
    pub async fn rows(&self, who: &Who, set: &Settings, h: &Hosts, name: &str, req: &SourceRequest) -> Res<Vec<Row>> {
        Ok(match name {
            PODCASTS => self.podcast_rows(who, h, &param(req, "library")).await,
            EPISODES => self.episode_rows(who, h, req).await,
            CONTINUE => self.continue_rows(who, h, &param(req, "library")).await,
            LATEST => self.latest_rows(who, h, &param(req, "library")).await,
            EPISODE => self.episode_page(who, h, req).await,
            STATIONS => self.station_cards(who, h, req).await,
            STATION => self.station_rows(who, set, h, req).await,
            STATION_GENRES => self.station_genres(who, h, req).await,
            ABOUT => self.about(who, h, req).await,
            CHOICES => self.choices(who, h, req).await,
            NOTES => self.notes(who, h, req).await,
            _ if !who.admin => Vec::new(),
            DIRECTORY => self.directory_page(set, req).await?.items,
            LIBRARIES => self.library_rows(),
            SUBSCRIBE_FORM => self.with_library(
                library::PODCASTS,
                vec![address(
                    "Web address",
                    "The address of the show's feed. A show's own site usually calls it RSS.",
                    &self.typed(&who.id),
                )],
            ),
            SHOWS_FORM => self.with_library(
                library::PODCASTS,
                vec![pasted("opml", "List of shows", "The text of an OPML file from another podcast app.")],
            ),
            STATION_FORM => self.with_library(
                library::RADIO,
                vec![
                    address("Stream address", "Where the station streams, as http or https.", ""),
                    field("name", "Name", "Left empty, the station's own name is used.", "radio", "", 200),
                    field("genre", "Genre", "What it plays.", "filter", "", 80),
                ],
            ),
            IMPORT_FORM => self.with_library(
                library::RADIO,
                vec![pasted("playlist", "Playlist", "The text of an M3U or PLS playlist: every station in it is added.")],
            ),
            SEARCH_FORM => self.search_form(set, req).await?,
            LIBRARY_FORM => vec![
                field("name", "Name", "What to call it.", "folder", "", 80),
                select(
                    "kind",
                    "Kind",
                    "",
                    "settings",
                    library::PODCASTS,
                    vec![option(library::PODCASTS, "Podcasts"), option(library::RADIO, "Radio stations")],
                ),
            ],
            SHOW_SEARCH_FORM => vec![control(
                "q",
                "Search",
                "Words in a show's name, or the web address of its feed.",
                "search",
                json!({ "type": "field", "input": "search", "value": param(req, "q"), "maxLength": 2000, "required": true }),
            )],
            SHOW_FORM => self.show_form(req),
            SHOW => self.show_rows(req),
            _ => Vec::new(),
        })
    }

    /// A form's rows, and which library what it adds goes into when there is a choice.
    fn with_library(&self, kind: &str, mut rows: Vec<Row>) -> Vec<Row> {
        let all: Vec<(String, String)> =
            self.store.read(|s| s.libraries.iter().filter(|l| l.kind == kind).map(|l| (l.id.clone(), l.name.clone())).collect());
        if all.len() > 1 {
            let first = all[0].0.clone();
            rows.push(select("library", "Library", "Where it goes.", "folder", &first, all.iter().map(|(v, l)| option(v, l)).collect()));
        }
        rows
    }

    async fn podcast_rows(&self, who: &Who, h: &Hosts, library: &str) -> Vec<Row> {
        let mut shows = self.visible_podcasts(who, h, library).await;
        shows.sort_by_key(|p| p.title.to_lowercase());
        // A show's picture is the server's of its newest episode: no app is sent to the feed for it.
        let newest: Vec<Vec<Episode>> = shows.iter().map(|p| self.newest(p.id)).collect();
        let faces: Vec<String> = newest.iter().flat_map(|e| e.iter().take(3)).map(|e| e.item.clone()).filter(|i| !i.is_empty()).collect();
        let mine = library::mine(&h.me, &who.id, &faces).await;
        shows
            .iter()
            .zip(&newest)
            .map(|(p, eps)| {
                let n = count(eps.len(), "episode", "episodes");
                let sub = if p.author.is_empty() { n } else { format!("{}, {n}", p.author) };
                let face = eps
                    .iter()
                    .take(3)
                    .filter_map(|e| mine.get(&e.item))
                    .map(|m| m.picture.clone())
                    .find(|x| !x.is_empty())
                    .unwrap_or_default();
                let r = with(row(&p.id.to_string(), &p.title, &sub, "podcast"), "kind", "podcast");
                let r = with(pictures(r, &face), "route", show_route(p));
                if p.unfollowed { trailing(r, "Not followed") } else { r }
            })
            .collect()
    }

    async fn episode_rows(&self, who: &Who, h: &Hosts, req: &SourceRequest) -> Vec<Row> {
        let Ok(id) = param(req, "podcast").parse::<i64>() else { return Vec::new() };
        let Some(p) = self.store.read(|s| s.podcast(id).cloned()) else { return Vec::new() };
        let mut eps = self.newest(id);
        let show = param(req, "show");
        if show == "downloaded" {
            eps.retain(Episode::downloaded);
        }
        self.heard(who, h, eps)
            .await
            .iter()
            .filter(|(_, m)| show != "unplayed" || !m.done)
            .map(|(e, m)| episode_card(&p, e, m, false))
            .collect()
    }

    async fn continue_rows(&self, who: &Who, h: &Hosts, library: &str) -> Vec<Row> {
        let mut out: Vec<(i64, Row)> = Vec::new();
        let shows = self.visible_podcasts(who, h, library).await;
        // With one show, its name on every card says nothing.
        let named = shows.len() > 1;
        for p in shows {
            let eps: Vec<Episode> = self.newest(p.id).into_iter().take(LOOKED_AT).collect();
            for (e, m) in self.heard(who, h, eps).await {
                if m.position > 0.0 && !m.done {
                    // It goes on with a press: that is what this row is for.
                    let r = command(episode_card(&p, &e, &m, named), "episode.play", &episode_id(p.id, &e.hash), "", &[]);
                    out.push((m.at, r));
                }
            }
        }
        out.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
        out.into_iter().take(ROW_CARDS).map(|(_, r)| r).collect()
    }

    async fn latest_rows(&self, who: &Who, h: &Hosts, library: &str) -> Vec<Row> {
        let shows = self.visible_podcasts(who, h, library).await;
        let mut all: Vec<(usize, Episode)> = Vec::new();
        for (i, p) in shows.iter().enumerate().filter(|(_, p)| !p.unfollowed) {
            all.extend(self.newest(p.id).into_iter().take(ROW_CARDS).map(|e| (i, e)));
        }
        all.sort_by(|a, b| b.1.published.cmp(&a.1.published));
        // Some of the newest may not be for this person, so more are asked about than are shown.
        all.truncate(ROW_CARDS * 5);
        let of: HashMap<String, usize> = all.iter().map(|(i, e)| (episode_id(shows[*i].id, &e.hash), *i)).collect();
        let mut out = Vec::new();
        let named = shows.iter().filter(|p| !p.unfollowed).count() > 1;
        let eps: Vec<Episode> = all.into_iter().map(|(_, e)| e).collect();
        for (e, m) in self.heard(who, h, eps).await {
            let show = shows.iter().enumerate().find(|(i, p)| of.get(&episode_id(p.id, &e.hash)) == Some(i));
            if let Some((_, p)) = show
                && !m.done
                && out.len() < ROW_CARDS
            {
                out.push(episode_card(p, &e, &m, named));
            }
        }
        out
    }

    /// The stations of a list this person may see, in the order it shows them.
    pub(crate) async fn listed(&self, who: &Who, h: &Hosts, list: &List) -> Vec<(Station, Mine)> {
        let at = now();
        let mut all = self.visible_stations(who, h, &list.library).await;
        match list.show.as_str() {
            "favourites" => {
                all.retain(|(_, m)| m.liked);
                all.sort_by_key(|(s, _)| s.title.to_lowercase());
            }
            "recent" => {
                all.retain(|(_, m)| m.at > 0);
                all.sort_by_key(|(_, m)| std::cmp::Reverse(m.at));
                all.truncate(FEW);
            }
            "like" => {
                let Some(id) = list.like else { return Vec::new() };
                let Some(this) = all.iter().find(|(s, _)| s.id == id).map(|(s, _)| s.clone()) else { return Vec::new() };
                let shared = |s: &Station| s.genres.iter().filter(|g| this.genres.iter().any(|t| t.eq_ignore_ascii_case(g))).count();
                all.retain(|(s, _)| s.id != id && s.library == this.library && shared(s) > 0);
                all.sort_by_key(|(s, _)| (s.status(at).status == "dead", std::cmp::Reverse(shared(s)), s.title.to_lowercase()));
                all.truncate(FEW);
            }
            _ => {
                all.retain(|(s, _)| list.narrow.takes(s));
                all.sort_by_key(|(s, _)| (s.status(at).status == "dead", s.title.to_lowercase()));
            }
        }
        all
    }

    async fn station_cards(&self, who: &Who, h: &Hosts, req: &SourceRequest) -> Vec<Row> {
        let list = List::of(req);
        let all = self.listed(who, h, &list).await;
        // Every station is a list too, so previous and next go through it.
        let list = match list.encode() {
            e if e.is_empty() => "show=all".to_owned(),
            e => e,
        };
        all.iter().map(|(s, m)| station_card(self, s, m, &list)).collect()
    }

    /// The genres, countries or languages of a library's stations, the most used first. Choosing
    /// the one that is chosen takes it away again.
    async fn choices(&self, who: &Who, h: &Hosts, req: &SourceRequest) -> Vec<Row> {
        let library = param(req, "library");
        if library.is_empty() {
            return Vec::new();
        }
        let (by, narrow) = (param(req, "by"), Narrow::of(req));
        let mut counts: HashMap<String, (String, usize)> = HashMap::new();
        for (s, _) in self.visible_stations(who, h, &library).await {
            let has: Vec<String> = match by.as_str() {
                "country" => vec![s.country],
                "language" => vec![s.language],
                _ => s.genres,
            };
            for v in has.into_iter().filter(|v| !v.is_empty() && !v.contains('|')) {
                counts.entry(v.to_lowercase()).or_insert_with(|| (v, 0)).1 += 1;
            }
        }
        let chosen = match by.as_str() {
            "country" => &narrow.country,
            "language" => &narrow.language,
            _ => &narrow.genre,
        }
        .to_lowercase();
        // One choice is none.
        if counts.len() < 2 && chosen.is_empty() {
            return Vec::new();
        }
        let mut all: Vec<(String, String, usize)> = counts.into_iter().map(|(k, (v, n))| (k, v, n)).collect();
        all.sort_by_key(|(k, _, n)| (*k != chosen, std::cmp::Reverse(*n), k.clone()));
        all.into_iter()
            .take(MOST_CHOICES)
            .map(|(k, label, _)| {
                let on = k == chosen;
                let mut to = narrow.clone();
                let value = if on { String::new() } else { label.clone() };
                match by.as_str() {
                    "country" => to.country = value,
                    "language" => to.language = value,
                    _ => to.genre = value,
                }
                let title = if on { format!("Clear {label}") } else { label };
                let r = with(row(&format!("{by}-{k}"), &title, "", if on { "close" } else { "filter" }), "kind", "genre");
                with(r, "route", to.route(&library))
            })
            .collect()
    }

    async fn notes(&self, who: &Who, h: &Hosts, req: &SourceRequest) -> Vec<Row> {
        let library = param(req, "library");
        let mut out = Vec::new();
        if who.admin {
            let i = self.import_state();
            if i.left > 0 {
                out.push(row(
                    "import",
                    &format!("Adding {}", count(i.left, "more show", "more shows")),
                    "They appear as their feeds are read.",
                    "clock",
                ));
            } else if !i.failed.is_empty() {
                let names: Vec<String> = i.failed.iter().take(5).cloned().collect();
                let sub =
                    format!("Their feeds can't be read now: {}{}", names.join(", "), if i.failed.len() > 5 { " and more" } else { "" });
                let r = row("import", &format!("{} not added", count(i.failed.len(), "show was", "shows were")), &sub, "warning");
                out.push(command(trailing(r, "Dismiss"), "feed.dismiss", "", "", &[]));
            }
        }
        let kind = self.store.read(|s| s.library(&library).map(|l| l.kind.clone())).unwrap_or_default();
        if kind == library::PODCASTS {
            if self.visible_podcasts(who, h, &library).await.is_empty() {
                out.push(if who.admin {
                    let r = row(
                        "empty",
                        "No podcasts yet",
                        "Search for a show, type its feed's address, or bring your shows from another app.",
                        "podcast",
                    );
                    with(trailing(r, "Find a show"), "route", format!("/page/{PAGE_FIND_SHOW}"))
                } else {
                    row("empty", "No podcasts yet", "An administrator can follow shows. Their episodes appear here.", "podcast")
                });
            }
            return out;
        }
        if kind != library::RADIO {
            return out;
        }
        let (at, narrow) = (now(), Narrow::of(req));
        let all = self.visible_stations(who, h, &library).await;
        if who.admin && self.checking.load(std::sync::atomic::Ordering::SeqCst) {
            out.push(row("checking", "Checking the stations", "Each is tried in turn. How they are shows as they answer.", "clock"));
        }
        if all.is_empty() {
            out.push(if who.admin {
                let r = row(
                    "empty",
                    "No stations yet",
                    "Search the free station directory, type a stream's address, or bring a playlist.",
                    "radio",
                );
                with(trailing(r, "Add stations"), "route", format!("/page/{PAGE_ADD}"))
            } else {
                row("empty", "No stations yet", "An administrator can add stations. They appear here.", "radio")
            });
            return out;
        }
        if narrow.any() && !all.iter().any(|(s, _)| narrow.takes(s)) {
            let r = row("none", "No stations match", "Clear the search and the filters to see every station.", "search");
            out.push(with(trailing(r, "Clear filters"), "route", Narrow::default().route(&library)));
        }
        let off = all.iter().filter(|(s, _)| s.status(at).status == "dead").count();
        if off > 0 {
            let title = format!("{} off the air", count(off, "station is", "stations are"));
            out.push(row("off", &title, "They are at the end of the list. A station's page says why.", "info"));
        }
        out
    }

    /// The first card of a page about one thing: its picture, what it is about, and its buttons.
    async fn about(&self, who: &Who, h: &Hosts, req: &SourceRequest) -> Vec<Row> {
        if let Ok(id) = param(req, "station").parse::<i64>() {
            let all = self.visible_stations(who, h, "").await;
            let Some((s, m)) = all.into_iter().find(|(s, _)| s.id == id) else { return Vec::new() };
            let list = List::library(&s.library).encode();
            let card = station_card(self, &s, &m, &list);
            let mut r = command(card, "station.play", &id.to_string(), "", &[("list", json!(list))]);
            r.remove("route");
            r.insert("overview".into(), json!(s.overview));
            r.insert("genres".into(), json!(s.genres));
            return vec![r];
        }
        let id = param(req, "episode");
        if let Some((p, hash)) = episode_of(&id) {
            let Some(p) = self.store.read(|s| s.podcast(p).cloned()) else { return Vec::new() };
            let eps: Vec<Episode> = self.store.episodes(p.id).into_iter().filter(|e| e.hash == hash).collect();
            let Some((e, m)) = self.heard(who, h, eps).await.into_iter().next() else { return Vec::new() };
            let mut r = command(episode_card(&p, &e, &m, true), "episode.play", &id, "", &[]);
            r.remove("route");
            r.insert("overview".into(), json!(crate::text::cut(&e.summary, 4000)));
            return vec![r];
        }
        let Ok(id) = param(req, "podcast").parse::<i64>() else { return Vec::new() };
        let Some(p) = self.store.read(|s| s.podcast(id).cloned()) else { return Vec::new() };
        let eps: Vec<Episode> = self.newest(id).into_iter().take(LOOKED_AT).collect();
        let seen = self.heard(who, h, eps).await;
        if seen.is_empty() && !who.admin {
            return Vec::new();
        }
        let face = seen.iter().map(|(_, m)| m.picture.clone()).find(|x| !x.is_empty()).unwrap_or_default();
        let r = with(row(&id.to_string(), &p.title, &p.author, "podcast"), "kind", "podcast");
        let mut r = pictures(r, &face);
        r.insert("overview".into(), json!(crate::text::cut(&p.description, 4000)));
        // What Play means for a show: go on with the one half heard, else the newest not played.
        let half = seen.iter().filter(|(_, m)| m.position > 0.0 && !m.done).max_by_key(|(_, m)| m.at);
        if let Some((e, m)) = half.or_else(|| seen.iter().find(|(_, m)| !m.done)).or_else(|| seen.first()) {
            let play = act("episode.play", &episode_id(id, &e.hash), "", &[]);
            let label = if m.position > 0.0 && !m.done { "Continue" } else { "Play the newest" };
            r.insert("action".into(), play.clone());
            r.insert("actions".into(), json!([button("play", label, "play", play)]));
        }
        vec![r]
    }

    /// What an episode's page says besides its card.
    async fn episode_page(&self, who: &Who, h: &Hosts, req: &SourceRequest) -> Vec<Row> {
        let gone = || {
            vec![with(trailing(row("gone", "This episode can't be found", "It may have been removed.", "info"), "Go home"), "route", "/")]
        };
        let id = param(req, "episode");
        let Some((p, hash)) = episode_of(&id) else { return gone() };
        let Some(p) = self.store.read(|s| s.podcast(p).cloned()) else { return gone() };
        let eps: Vec<Episode> = self.store.episodes(p.id).into_iter().filter(|e| e.hash == hash).collect();
        let Some((e, m)) = self.heard(who, h, eps).await.into_iter().next() else { return gone() };
        let part = m.position > 0.0 && !m.done;
        let mut out = vec![command(
            row(
                "play",
                if part { "Continue" } else { "Play" },
                &if part { minutes(e.runtime - m.position) } else { minutes(e.runtime) },
                "play",
            ),
            "episode.play",
            &id,
            "",
            &[],
        )];
        if part {
            out.push(command(row("restart", "Start again", "", "history"), "episode.play", &id, "", &[("restart", json!(true))]));
        }
        out.push(control(
            "done",
            "Played",
            "",
            "check",
            json!({ "type": "switch", "value": m.done, "save": act("episode.played", &id, "", &[]) }),
        ));
        if who.admin {
            out.push(match (e.downloaded(), self.download_of(p.id, hash)) {
                (true, _) => {
                    let r = row(
                        "download",
                        "Remove the download",
                        &format!("It still plays from the show's own server. {}", size(e.size)),
                        "close",
                    );
                    command(r, "episode.remove", &id, "Remove the downloaded file?", &[])
                }
                (false, Some(Download::Running)) => {
                    trailing(row("download", "Downloading", "It goes on if you leave this page.", "download"), "Now")
                }
                (false, Some(Download::Failed(why))) => {
                    let r = trailing(row("download", "The download stopped", &why, "warning"), "Try again");
                    command(r, "episode.download", &id, "", &[])
                }
                (false, None) => {
                    command(row("download", "Download", "Keep it in the library's folder.", "download"), "episode.download", &id, "", &[])
                }
            });
        }
        out.push(with(row("show", &format!("More of {}", p.title), "", "podcast"), "route", show_route(&p)));
        out
    }

    async fn station_genres(&self, who: &Who, h: &Hosts, req: &SourceRequest) -> Vec<Row> {
        let Ok(id) = param(req, "station").parse::<i64>() else { return Vec::new() };
        let Ok(s) = self.station_for(who.admin, &h.me, id).await else { return Vec::new() };
        s.genres
            .iter()
            .map(|g| {
                let r = with(row(&format!("genre-{g}"), g, "", "filter"), "kind", "genre");
                with(r, "route", Narrow { genre: g.clone(), ..Narrow::default() }.route(&s.library))
            })
            .collect()
    }

    async fn station_rows(&self, who: &Who, set: &Settings, h: &Hosts, req: &SourceRequest) -> Vec<Row> {
        let found = match param(req, "station").parse::<i64>() {
            Ok(id) => self.visible_stations(who, h, "").await.into_iter().find(|(s, _)| s.id == id),
            Err(_) => None,
        };
        let Some((s, m)) = found else {
            let r = row("gone", "This station can't be found", "It may have been removed.", "info");
            return vec![with(trailing(r, "Go home"), "route", "/")];
        };
        let at = now();
        let st = s.status(at);
        let sid = s.id.to_string();
        let last = if s.last_ok > 0 { format!("It last answered {}.", ago(s.last_ok, at)) } else { String::new() };
        let mut out = Vec::new();
        let n = self.live.now(s.id);
        if n.live && !n.title.is_empty() {
            let (title, sub) = if n.track.is_empty() { (n.title, String::new()) } else { (n.track, n.artist) };
            out.push(trailing(row("now", &title, &sub, "music"), "Playing now"));
        }
        out.push(match st.status {
            "dead" => row("status", "This station is off the air", format!("{} {last}", st.reason).trim(), "warning"),
            "trouble" => row("status", "This station is having trouble", format!("{} {last}", st.reason).trim(), "warning"),
            _ => trailing(row("status", "Status", &last, "info"), status_label(st.status)),
        });
        let list = [("list", json!(List::library(&s.library).encode()))];
        out.push(command(trailing(row("play", "Play", "", "play"), ""), "station.play", &sid, "", &list));
        out.push(control(
            "on",
            "Favourite",
            "",
            "heart",
            json!({ "type": "switch", "value": m.liked, "save": act("station.favourite", &sid, "", &[]) }),
        ));
        let site = crate::directory::clean_homepage(&s.homepage);
        if !site.is_empty() {
            out.push(with(row("site", "Website", "", "globe"), "action", json!({ "type": "external", "url": site })));
        }
        let quality = quality(&s.codec, s.bitrate);
        for (k, label, v) in [("country", "Country", &s.country), ("language", "Language", &s.language), ("quality", "Quality", &quality)] {
            if !v.is_empty() {
                out.push(trailing(row(k, label, "", "info"), v));
            }
        }
        if who.admin {
            out.push(command(
                row("check", "Check it now", "Try the stream and record how it is.", "history"),
                "station.check",
                &sid,
                "",
                &[],
            ));
            if set.directory {
                out.push(if s.source_id.is_empty() {
                    let r = row("lookup", "Look it up in the directory", "Fill in what the directory knows.", "search");
                    command(r, "station.lookup", &sid, "", &[])
                } else {
                    let r = row("lookup", "Update from the directory", "Read its details there again.", "search");
                    command(r, "station.lookup", &sid, "", &[])
                });
            }
            let ask = format!("Remove {}?", crate::text::cut(&s.title, 80));
            out.push(command(row("remove", "Remove it", "", "close"), "station.remove", &sid, &ask, &[]));
        }
        let name = self.store.read(|x| x.library(&s.library).map(|l| l.name.clone())).unwrap_or_else(|| "Radio".into());
        out.push(with(row("back", &format!("Back to {name}"), "", "radio"), "route", Narrow::default().route(&s.library)));
        out
    }

    /// Shows of the podcast directory, each with Follow; administrators only.
    pub async fn podcast_search_rows(&self, who: &Who, keys: Option<(String, String)>, req: &SourceRequest) -> Res<Vec<Row>> {
        let words = param(req, "q");
        if !who.admin || words.trim().is_empty() {
            return Ok(Vec::new());
        }
        let keys = keys.as_ref().map(|(k, s)| (k.as_str(), s.as_str()));
        let found = self.find_shows(&words, keys).await.map_err(|e| said("The podcast directory can't be searched now", &e))?;
        Ok(found
            .into_iter()
            .map(|(h, on)| {
                let sub = [h.author.as_str(), h.genre.as_str()].iter().filter(|x| !x.is_empty()).copied().collect::<Vec<_>>().join(", ");
                let r = pictures(with(row(&h.feed, &h.title, &sub, "podcast"), "kind", "podcast"), &self.picture_route(&h.image));
                if on {
                    trailing(r, "Following")
                } else {
                    command(trailing(r, "Follow"), "feed.subscribe", &h.feed, "", &[("url", json!(h.feed)), ("stay", json!(true))])
                }
            })
            .collect())
    }

    /// The path a picture found in a directory is drawn from: this module fetches it, so no app
    /// ever asks the stranger who has it. Only this module can read which picture it is.
    fn picture_route(&self, url: &str) -> String {
        if url.is_empty() { String::new() } else { format!("{}/picture?u={}", witty::routes_base(), self.live.seal(PICTURES, url)) }
    }

    /// A page of what the station directory has: 30 at a time, as it is asked for.
    async fn directory_page(&self, set: &Settings, req: &SourceRequest) -> Res<SourceAnswer> {
        if !set.directory {
            let r = row("off", "The station directory is turned off", "It can be turned on in WittyRadio's settings.", "info");
            return Ok(page(req, vec![r]));
        }
        let q = Query {
            text: param(req, "q"),
            tag: param(req, "genre"),
            country: place(req).0,
            language: place(req).1,
            limit: DIRECTORY_PAGE,
            offset: offset(req),
        };
        if [&q.text, &q.tag, &q.country, &q.language].iter().all(|x| x.trim().is_empty()) {
            return Ok(SourceAnswer::default());
        }
        let at = q.offset;
        let found = self
            .directory_search(set, q, &param(req, "library"))
            .await
            .map_err(|e| said("The station directory can't be searched now", &e))?;
        let n = found.len();
        // Entries that can't be used are left out of a page, so a short one isn't always the last.
        let more = n >= DIRECTORY_PAGE / 2;
        Ok(SourceAnswer {
            items: found.iter().map(|(d, added)| self.directory_row(d, *added)).collect(),
            next: more.then(|| (at + DIRECTORY_PAGE).to_string()),
            ..SourceAnswer::default()
        })
    }

    fn directory_row(&self, d: &DirStation, added: bool) -> Row {
        let mut bits: Vec<String> = d.tags.iter().take(3).cloned().collect();
        bits.extend([d.country.clone(), quality(&d.codec, d.bitrate)]);
        bits.retain(|b| !b.is_empty());
        let r = pictures(with(row(&d.id, &d.name, &bits.join(", "), "radio"), "kind", "channel"), &self.picture_route(&d.logo));
        if added { trailing(r, "Added") } else { command(trailing(r, "Add"), "directory.add", &d.id, "", &[]) }
    }

    async fn search_form(&self, set: &Settings, req: &SourceRequest) -> Res<Vec<Row>> {
        let words = json!({ "type": "field", "input": "search", "value": param(req, "q"), "maxLength": 100 });
        let mut out = vec![control("q", "Search", "Words in a station's name.", "search", words)];
        // Without the lists it can still be searched by name.
        let Ok(f) = self.directory_browse(set).await else { return Ok(out) };
        let (country, language) = place(req);
        let any = |all: &[Count], by_code: bool, now: &str| {
            let mut v = vec![option("", "Any")];
            v.extend(all.iter().map(|c| option(if by_code { &c.code } else { &c.name }, &c.name)));
            // One that was chosen and isn't in the list stays chosen.
            if !now.is_empty() && !v.iter().any(|o| o["value"] == now) {
                v.push(option(now, now));
            }
            v
        };
        let genre = param(req, "genre");
        out.push(select("genre", "Genre", "", "filter", &genre, any(&f.tags, false, &genre)));
        out.push(select("country", "Country", "", "globe", &country, any(&f.countries, true, &country)));
        out.push(select("language", "Language", "", "globe", &language, any(&f.languages, false, &language)));
        Ok(out)
    }

    fn library_rows(&self) -> Vec<Row> {
        self.store.read(|s| {
            s.libraries
                .iter()
                .flat_map(|l| {
                    let shows = l.kind == library::PODCASTS;
                    let n = if shows {
                        count(s.podcasts.iter().filter(|p| p.library == l.id).count(), "show", "shows")
                    } else {
                        count(s.stations.iter().filter(|x| x.library == l.id).count(), "station", "stations")
                    };
                    let open =
                        with(row(&l.id, &l.name, &n, if shows { "podcast" } else { "radio" }), "route", Narrow::default().route(&l.id));
                    let keeps = shows.then(|| {
                        control(
                            &format!("readonly-{}", l.id),
                            &format!("{} is read-only", l.name),
                            "It keeps no downloaded episodes.",
                            "download",
                            json!({ "type": "switch", "value": l.read_only, "save": act("library.readonly", &l.id, "", &[]) }),
                        )
                    });
                    let check = (!shows).then(|| {
                        let title = format!("Check every station in {}", l.name);
                        command(
                            row(&format!("check-{}", l.id), &title, "Tries each one in turn and records how it is.", "history"),
                            "library.check",
                            &l.id,
                            "",
                            &[],
                        )
                    });
                    let what = if shows { "With every show in it and every downloaded episode." } else { "With every station in it." };
                    let gone = command(
                        row(&format!("remove-{}", l.id), &format!("Remove {}", l.name), what, "close"),
                        "library.remove",
                        &l.id,
                        &format!("Remove {} and everything in it?", crate::text::cut(&l.name, 60)),
                        &[],
                    );
                    [Some(open), keeps, check, Some(gone)].into_iter().flatten()
                })
                .collect()
        })
    }

    fn show_form(&self, req: &SourceRequest) -> Vec<Row> {
        let Ok(id) = param(req, "podcast").parse::<i64>() else { return Vec::new() };
        let Some(p) = self.store.read(|s| s.podcast(id).filter(|p| !p.unfollowed).cloned()) else { return Vec::new() };
        let mut choices: Vec<i64> = vec![0, 1, 3, 5, 10, 25, 50];
        if !choices.contains(&p.auto_download) {
            choices.push(p.auto_download);
            choices.sort_unstable();
        }
        let label = |n: i64| match n {
            0 => "Off".to_owned(),
            1 => "The newest episode".to_owned(),
            n => format!("The newest {n} episodes"),
        };
        vec![
            select(
                "autoDownload",
                "Download by itself",
                "New episodes are downloaded when the feed is read, every two hours.",
                "download",
                &p.auto_download.to_string(),
                choices.into_iter().map(|n| option(&n.to_string(), &label(n))).collect(),
            ),
            control(
                "tidy",
                "Remove older ones",
                "An episode downloaded by itself goes when it is no longer one of the newest. One you downloaded stays.",
                "close",
                json!({ "type": "switch", "value": p.tidy }),
            ),
        ]
    }

    fn show_rows(&self, req: &SourceRequest) -> Vec<Row> {
        let Ok(id) = param(req, "podcast").parse::<i64>() else { return Vec::new() };
        let Some(p) = self.store.read(|s| s.podcast(id).cloned()) else { return Vec::new() };
        let sid = id.to_string();
        if p.unfollowed {
            let r = row("follow", "Follow it again", "Only its downloaded episodes are here now.", "plus");
            return vec![command(r, "feed.follow", &sid, "", &[])];
        }
        let read = if p.last_checked > 0 { format!("Last read {}.", ago(p.last_checked, now())) } else { String::new() };
        let ask = format!("Stop following {}?", crate::text::cut(&p.title, 80));
        vec![
            command(row("refresh", "Check for new episodes", &read, "history"), "feed.refresh", &sid, "", &[]),
            command(row("stop", "Stop following", "Downloaded episodes stay.", "close"), "feed.unsubscribe", &sid, &ask, &[]),
        ]
    }
}

/// What seals a picture's address: no station has this number.
pub const PICTURES: i64 = -1;

/// The country and the language a directory page's address holds, with a bar between them.
fn place(req: &SourceRequest) -> (String, String) {
    let p = param(req, "place");
    let (c, l) = p.split_once('|').unwrap_or((p.as_str(), ""));
    (c.trim().to_owned(), l.trim().to_owned())
}

/// A failure of someone else's, as the section says it: the server shows a module's words only for
/// a refusal, and offers Try again.
fn said(what: &str, e: &Fail) -> Fail {
    let mut why = e.message.trim_end_matches('.').to_owned();
    if let Some(c) = why.get(..1).map(str::to_uppercase) {
        why.replace_range(..1, &c);
    }
    Fail::new(409, format!("{what}. {why}."))
}

fn quality(codec: &str, bitrate: i64) -> String {
    let rate = if bitrate > 0 { format!("{bitrate} kbit/s") } else { String::new() };
    [codec, &rate].iter().filter(|x| !x.is_empty()).copied().collect::<Vec<_>>().join(" ")
}

fn size(bytes: i64) -> String {
    if bytes <= 0 { String::new() } else { format!("{} MB.", (bytes as f64 / 1_000_000.0).ceil() as i64) }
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
    /// The person asking has it as a favourite; nobody else's.
    favourite: bool,
    /// When the person asking last played it; nobody else's.
    #[serde(skip_serializing_if = "Option::is_none")]
    last_played: Option<i64>,
}

impl App {
    /// The shows this person may see.
    pub async fn podcast_views(&self, who: &Who, h: &Hosts) -> Vec<PodcastView> {
        self.visible_podcasts(who, h, "")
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
        let seen = self.visible_stations(who, h, "").await;
        seen.into_iter()
            .map(|(s, m)| {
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
                    favourite: m.liked,
                    last_played: (m.at > 0).then_some(m.at),
                    address: who.admin.then_some(s.url),
                }
            })
            .collect()
    }
}
