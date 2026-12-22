// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The station directory: a free community database with an open API. It is contacted only when an
//! administrator searches or adds from it, and now and then for stations that came from it, unless
//! the `radioDirectory` setting is off. Every answer is treated as hostile: addresses are checked,
//! text is cleaned, and sizes and times are limited. A logo is never fetched by a viewer's browser,
//! only by this module.

use crate::{
    net::{Client, public_host},
    text::{clean, first_non_empty, valid_stream_url},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fmt,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

/// Names the directory on stations that came from it.
pub const SOURCE: &str = "radio-browser";
/// What this server calls itself to the directory.
pub const USER_AGENT: &str = "WittyMediaServer/0.5 (internet radio)";
const MAX_ANSWER: usize = 4 << 20;
/// How long one server may take.
pub const ASK_TIME: Duration = Duration::from_secs(8);
/// How many servers are tried before giving up.
pub const TRIES: usize = 3;
const SEARCH_TTL: Duration = Duration::from_secs(10 * 60);
const FACETS_TTL: Duration = Duration::from_secs(12 * 3600);
const MAX_CACHED: usize = 128;
/// The most stations one search gives.
pub const MAX_RESULTS: usize = 50;
const MAX_OFFSET: usize = 5000;
/// Where the directory's servers are, when none is given: its own name for all of them. A module
/// in the sandbox can't ask DNS which servers there are, so it uses the name that stands for them.
pub const DEFAULT_SERVERS: &[&str] = &["https://all.api.radio-browser.info"];

/// Why the directory gave no answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DirError {
    /// What was asked can't be.
    Bad(&'static str),
    /// No directory server gave a usable answer.
    Unavailable,
}

impl fmt::Display for DirError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bad(s) => f.write_str(s),
            Self::Unavailable => f.write_str("the station directory isn't answering; try again later, or add the station by its address"),
        }
    }
}
impl std::error::Error for DirError {}

/// A station as the directory lists it, already cleaned.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct DirStation {
    /// The directory's own id.
    pub id: String,
    /// Its name.
    pub name: String,
    /// Where it streams.
    pub url: String,
    /// Its web page.
    pub homepage: String,
    /// Its logo's address.
    pub logo: String,
    /// What it plays, at most eight.
    pub tags: Vec<String>,
    /// Its country.
    pub country: String,
    /// Its country's two-letter code.
    pub country_code: String,
    /// Its first language.
    pub language: String,
    /// Its codec, in capitals.
    pub codec: String,
    /// Kilobits a second.
    pub bitrate: i64,
    /// The stream is HLS.
    pub hls: bool,
    /// Votes.
    pub votes: i64,
    /// The directory's own latest check reached it.
    pub working: bool,
}

/// One entry of a browse list, with how many stations it has.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Count {
    /// Its name.
    pub name: String,
    /// A country's code.
    pub code: String,
    /// How many stations.
    pub stations: i64,
}

/// What the directory can be browsed by.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Facets {
    /// Countries, by name.
    pub countries: Vec<Count>,
    /// Genres.
    pub tags: Vec<Count>,
    /// Languages.
    pub languages: Vec<Count>,
}

/// A search of the directory.
#[derive(Debug, Clone, Default)]
pub struct Query {
    /// Words in the name.
    pub text: String,
    /// A genre.
    pub tag: String,
    /// A two-letter code.
    pub country: String,
    /// A language.
    pub language: String,
    /// How many; 0 for the usual.
    pub limit: usize,
    /// How many to skip.
    pub offset: usize,
}

/// The directory's own form, read loosely: only what is used.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Raw {
    stationuuid: String,
    name: String,
    url: String,
    url_resolved: String,
    homepage: String,
    favicon: String,
    tags: String,
    country: String,
    countrycode: String,
    language: String,
    codec: String,
    bitrate: i64,
    hls: i64,
    lastcheckok: i64,
    votes: i64,
}

/// A directory's id for a station: a UUID.
pub fn valid_id(id: &str) -> bool {
    let parts: Vec<&str> = id.split('-').collect();
    parts.len() == 5 && [8, 4, 4, 4, 12].iter().zip(&parts).all(|(n, p)| p.len() == *n && p.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn country_code(s: &str) -> bool {
    s.len() == 2 && s.bytes().all(|b| b.is_ascii_alphabetic())
}

/// Keeps a station address from a directory only if it is a web address on the internet, with
/// nothing hidden in it.
pub fn clean_stream_address(raw: &str) -> String {
    let raw = raw.trim();
    if !valid_stream_url(raw) || raw.contains([' ', '\t', '\r', '\n', '\\']) {
        return String::new();
    }
    match url::Url::parse(raw) {
        Ok(u) if u.username().is_empty() && u.password().is_none() && u.host_str().is_some_and(public_host) => raw.to_owned(),
        _ => String::new(),
    }
}

/// Keeps a link that is safe to show and open.
pub fn clean_homepage(raw: &str) -> String {
    let raw = clean_stream_address(raw);
    if raw.len() > 500 { String::new() } else { raw }
}

fn first_listed(s: &str) -> String {
    clean(s.split(',').next().unwrap_or(""), 40)
}

impl Raw {
    /// Makes the directory's entry safe to use; `None` when it can't be played.
    fn clean(&self) -> Option<DirStation> {
        let addr = clean_stream_address(first_non_empty(&[&self.url_resolved, &self.url]));
        if addr.is_empty() || !valid_id(&self.stationuuid) {
            return None;
        }
        let host = url::Url::parse(&addr).ok()?.host_str().unwrap_or("").to_owned();
        let name = clean(&self.name, 200);
        let mut st = DirStation {
            id: self.stationuuid.to_ascii_lowercase(),
            name: if name.is_empty() { host } else { name },
            url: addr,
            homepage: clean_homepage(&self.homepage),
            logo: clean_homepage(&self.favicon),
            country: clean(&self.country, 80),
            language: first_listed(&self.language),
            codec: clean(&self.codec.to_uppercase(), 16),
            hls: self.hls != 0,
            votes: self.votes.max(0),
            working: self.lastcheckok != 0,
            ..DirStation::default()
        };
        if st.codec.eq_ignore_ascii_case("UNKNOWN") {
            st.codec.clear();
        }
        if country_code(&self.countrycode) {
            st.country_code = self.countrycode.to_uppercase();
        }
        if self.bitrate > 0 && self.bitrate < 100_000 {
            st.bitrate = self.bitrate;
        }
        for t in self.tags.split(',') {
            let t = clean(t, 40);
            if !t.is_empty() && st.tags.len() < 8 && !st.tags.iter().any(|x| x.eq_ignore_ascii_case(&t)) {
                st.tags.push(t);
            }
        }
        Some(st)
    }
}

fn clean_all(raw: &[Raw]) -> Vec<DirStation> {
    raw.iter().filter_map(Raw::clean).take(MAX_RESULTS).collect()
}

fn unique(input: Vec<DirStation>, limit: usize) -> Vec<DirStation> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::with_capacity(input.len());
    for st in input {
        if !seen.contains(&st.id) && !seen.contains(&st.url) && out.len() < limit {
            seen.insert(st.id.clone());
            seen.insert(st.url.clone());
            out.push(st);
        }
    }
    out
}

#[derive(Default)]
struct Cache {
    searches: HashMap<String, (Instant, Vec<DirStation>)>,
    facets: Option<(Instant, Facets)>,
}

/// The directory, as this module asks it.
pub struct Directory {
    client: Arc<Client>,
    servers: Vec<String>,
    cache: Mutex<Cache>,
}

fn encode(pairs: &[(&str, String)]) -> String {
    let mut s = url::form_urlencoded::Serializer::new(String::new());
    for (k, v) in pairs {
        s.append_pair(k, v);
    }
    s.finish()
}

/// A shuffle that needs no more than a few random bytes.
fn shuffled(mut v: Vec<String>) -> Vec<String> {
    let mut b = [0u8; 8];
    if v.len() > 1 && getrandom::fill(&mut b).is_ok() {
        let mut x = u64::from_le_bytes(b) | 1;
        for i in (1..v.len()).rev() {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            v.swap(i, (x % (i as u64 + 1)) as usize);
        }
    }
    v
}

impl Directory {
    /// A directory reached through this client, at these servers (tried in a random order).
    pub fn new(client: Arc<Client>, servers: Vec<String>) -> Self {
        Self { client, servers, cache: Mutex::new(Cache::default()) }
    }

    /// Forgets what it was told.
    #[cfg(test)]
    pub fn forget(&self) {
        *self.cache.lock().unwrap() = Cache::default();
    }

    async fn ask<T: for<'de> Deserialize<'de>>(&self, address: &str) -> Result<T, ()> {
        tokio::time::timeout(ASK_TIME, async {
            let mut res = self.client.get(address, &[("User-Agent", USER_AGENT), ("Accept", "application/json")]).await.map_err(drop)?;
            if res.status != 200 {
                return Err(());
            }
            let (body, more) = res.read_limited(MAX_ANSWER).await.map_err(drop)?;
            if more {
                return Err(());
            }
            serde_json::from_slice(&body).map_err(drop)
        })
        .await
        .map_err(drop)?
    }

    /// Asks the directory, moving on to another server when one fails.
    async fn get<T: for<'de> Deserialize<'de>>(&self, path: &str, q: &[(&str, String)]) -> Result<T, DirError> {
        let target = if q.is_empty() { path.to_owned() } else { format!("{path}?{}", encode(q)) };
        for base in shuffled(self.servers.clone()).into_iter().take(TRIES) {
            if let Ok(v) = self.ask(&format!("{base}{target}")).await {
                return Ok(v);
            }
        }
        Err(DirError::Unavailable)
    }

    async fn find(&self, q: &Query, name: &str) -> Result<Vec<DirStation>, DirError> {
        let mut v = vec![
            ("hidebroken", "true".to_owned()),
            ("order", "clickcount".to_owned()),
            ("reverse", "true".to_owned()),
            ("limit", q.limit.to_string()),
            ("offset", q.offset.to_string()),
        ];
        if !name.is_empty() {
            v.push(("name", name.to_owned()));
        }
        if !q.tag.is_empty() {
            v.push(("tag", q.tag.clone()));
        }
        if !q.country.is_empty() {
            v.push(("countrycode", q.country.to_uppercase()));
        }
        if !q.language.is_empty() {
            v.push(("language", q.language.clone()));
        }
        let raw: Vec<Raw> = self.get("/json/stations/search", &v).await?;
        Ok(clean_all(&raw))
    }

    /// Searches the directory. Answers are kept for a few minutes, so typing and paging back don't
    /// ask it the same thing twice.
    pub async fn search(&self, mut q: Query) -> Result<Vec<DirStation>, DirError> {
        (q.text, q.tag, q.language) = (clean(&q.text, 100), clean(&q.tag, 60), clean(&q.language, 60));
        if !q.country.is_empty() && !country_code(&q.country) {
            return Err(DirError::Bad("that isn't a country code"));
        }
        if q.limit == 0 || q.limit > MAX_RESULTS {
            q.limit = 30;
        }
        q.offset = q.offset.min(MAX_OFFSET);
        let key = [&q.text, &q.tag, &q.country.to_uppercase(), &q.language, &q.limit.to_string(), &q.offset.to_string()]
            .map(String::as_str)
            .join("\0");
        if let Some((at, r)) = self.cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner).searches.get(&key)
            && at.elapsed() < SEARCH_TTL
        {
            return Ok(r.clone());
        }
        let mut results = self.find(&q, &q.text).await?;
        // A word that names few stations may be a genre: "jazz" matches the tag too.
        if !q.text.is_empty() && q.tag.is_empty() && q.offset == 0 && results.len() < 10 {
            let by_tag = Query { tag: q.text.clone(), ..q.clone() };
            if let Ok(more) = self.find(&by_tag, "").await {
                results.extend(more);
            }
        }
        let results = unique(results, q.limit);
        let mut cache = self.cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if cache.searches.len() >= MAX_CACHED {
            cache.searches.clear();
        }
        cache.searches.insert(key, (Instant::now(), results.clone()));
        Ok(results)
    }

    /// Reads stations by their ids; ones the directory no longer has are simply not in the answer.
    pub async fn by_id(&self, ids: &[String]) -> Result<Vec<DirStation>, DirError> {
        if ids.iter().any(|i| !valid_id(i)) {
            return Err(DirError::Bad("that isn't a station in the directory"));
        }
        let raw: Vec<Raw> = self.get("/json/stations/byuuid", &[("uuids", ids.join(","))]).await?;
        Ok(clean_all(&raw))
    }

    /// Finds a station by its exact address.
    pub async fn by_url(&self, address: &str) -> Result<Vec<DirStation>, DirError> {
        let raw: Vec<Raw> = self.get("/json/stations/byurl", &[("url", address.to_owned())]).await?;
        Ok(clean_all(&raw))
    }

    /// Tells the directory a station was chosen, which it asks of apps, so its popular lists mean
    /// something. It is counted once, when a station is added; what anyone listens to afterwards
    /// isn't reported.
    pub fn click(self: &Arc<Self>, id: &str) -> tokio::task::JoinHandle<()> {
        let (me, id) = (self.clone(), id.to_owned());
        tokio::spawn(async move {
            let r: Result<serde_json::Value, DirError> = me.get(&format!("/json/url/{id}"), &[]).await;
            drop(r);
        })
    }

    /// What the directory can be browsed by, kept for hours: these lists barely change.
    pub async fn browse(&self) -> Result<Facets, DirError> {
        if let Some((at, f)) = &self.cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner).facets
            && at.elapsed() < FACETS_TTL
        {
            return Ok(f.clone());
        }
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct Counted {
            name: String,
            iso_3166_1: String,
            stationcount: i64,
        }
        let list = |path: &'static str, limit: usize| async move {
            let q = [
                ("hidebroken", "true".to_owned()),
                ("order", "stationcount".to_owned()),
                ("reverse", "true".to_owned()),
                ("limit", limit.to_string()),
            ];
            self.get::<Vec<Counted>>(path, &q).await
        };
        let tidy = |raw: Vec<Counted>, with_code: bool, limit: usize| -> Vec<Count> {
            let mut out = Vec::new();
            for c in raw {
                let name = clean(&c.name, 40);
                if name.is_empty() || c.stationcount < 1 || out.len() == limit {
                    continue;
                }
                let mut e = Count { name, stations: c.stationcount, ..Count::default() };
                if with_code {
                    if !country_code(&c.iso_3166_1) {
                        continue;
                    }
                    e.code = c.iso_3166_1.to_uppercase();
                }
                out.push(e);
            }
            out
        };
        let (countries, tags, langs) =
            (list("/json/countries", 250).await?, list("/json/tags", 80).await?, list("/json/languages", 80).await?);
        let mut f = Facets { countries: tidy(countries, true, 250), tags: tidy(tags, false, 60), languages: tidy(langs, false, 60) };
        f.countries.sort_by(|a, b| a.name.cmp(&b.name));
        self.cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner).facets = Some((Instant::now(), f.clone()));
        Ok(f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::FakeDirectory;
    use std::sync::atomic::Ordering;

    #[tokio::test]
    async fn the_directorys_answers_are_cleaned() {
        let f = FakeDirectory::start().await;
        let d = f.directory();
        let got = d.search(Query { text: "al".into(), ..Query::default() }).await.unwrap();
        assert_eq!(got.len(), 2, "private, loopback, file, password and bad-ID entries should be dropped: {got:?}");
        let a = &got[0];
        assert_eq!((a.id.as_str(), a.name.as_str(), a.url.as_str()), (crate::testkit::DIR_A, "Alpha", "https://cdn.example/Alpha.mp3"));
        assert_eq!(
            (a.country.as_str(), a.country_code.as_str(), a.language.as_str(), a.codec.as_str(), a.bitrate, a.working),
            ("Netherlands", "NL", "dutch", "MP3", 128, true)
        );
        assert_eq!(a.tags.join(","), "jazz,smooth,funk");
        let b = &got[1];
        assert!(
            !b.name.contains(['<', '>', '\u{202e}'])
                && b.logo.is_empty()
                && b.homepage.is_empty()
                && b.codec.is_empty()
                && b.bitrate == 0
                && b.country_code.is_empty(),
            "hostile entry: {b:?}"
        );
        // The same question isn't asked twice.
        let n = f.searches.load(Ordering::SeqCst);
        d.search(Query { text: "al".into(), ..Query::default() }).await.unwrap();
        assert_eq!(f.searches.load(Ordering::SeqCst), n, "not kept");
        // Few by name: also looks for it as a genre.
        d.search(Query { text: "none".into(), ..Query::default() }).await.unwrap();
        assert!(f.last_query().contains("tag=none"), "no genre search: {}", f.last_query());
        assert!(d.search(Query { country: "../..".into(), ..Query::default() }).await.is_err(), "a bad country code was sent on");
        d.search(Query { tag: "jazz".into(), country: "nl".into(), language: "dutch".into(), ..Query::default() }).await.unwrap();
        let q = f.last_query();
        assert!(q.contains("countrycode=NL") && q.contains("language=dutch") && q.contains("tag=jazz"), "filters: {q}");
        assert!(q.contains("hidebroken=true"));
        assert!(!f.bad_agent.load(Ordering::SeqCst), "no descriptive User-Agent");
        let fc = d.browse().await.unwrap();
        assert_eq!((fc.countries.len(), fc.countries[0].name.as_str(), fc.tags.len(), fc.languages.len()), (2, "Austria", 1, 1));
    }

    #[tokio::test]
    async fn the_directory_is_limited_in_size_servers_and_patience() {
        let huge = crate::testkit::serve_huge_directory().await;
        let garbage = crate::testkit::serve_text("<html>not json", 200).await;
        let down = crate::testkit::serve_text("", 500).await;
        let (calls_a, calls_b, calls_c) = (huge.1.clone(), garbage.1.clone(), down.1.clone());
        let servers = [huge.0, garbage.0, down.0, down.0].map(|a| format!("http://{a}")).to_vec();
        let client = Client::allowing(&[huge.0, garbage.0, down.0]);
        let d = Directory::new(client, servers);
        // Servers are tried in any order, and only as many as it takes three of.
        let r = d.search(Query { text: "x".into(), ..Query::default() }).await;
        assert_eq!(r.err(), Some(DirError::Unavailable));
        let asked = calls_a.load(Ordering::SeqCst) + calls_b.load(Ordering::SeqCst) + calls_c.load(Ordering::SeqCst);
        assert_eq!(asked, TRIES, "asked {asked} servers, not {TRIES}");
        // A silent server doesn't hold things up for ever.
        let slow = crate::testkit::serve_silent().await;
        let d = Directory::new(Client::allowing(&[slow]), vec![format!("http://{slow}")]);
        let r = tokio::time::timeout(Duration::from_millis(200), d.search(Query { text: "y".into(), ..Query::default() })).await;
        assert!(r.is_err(), "no end from a silent server");
    }

    #[test]
    fn addresses_from_a_directory_are_kept_only_when_they_are_the_internets() {
        assert!(clean_stream_address("http://a.example/x y").is_empty());
        assert!(clean_stream_address("http://u:p@a.example/").is_empty());
        assert!(clean_stream_address("ftp://a.example/").is_empty());
        assert!(clean_stream_address("http://192.168.1.1/admin").is_empty());
        assert!(clean_stream_address("http://localhost/x").is_empty());
        assert_eq!(clean_stream_address(" https://a.example/s "), "https://a.example/s");
        assert!(valid_id("11111111-1111-1111-1111-111111111111") && !valid_id("../../etc/passwd"));
    }

    #[tokio::test]
    async fn stations_are_found_by_id_and_by_address_and_clicked_once() {
        let f = FakeDirectory::start().await;
        let d = Arc::new(f.directory());
        let got = d.by_id(&[crate::testkit::DIR_A.to_owned()]).await.unwrap();
        assert_eq!(got.len(), 1);
        assert!(d.by_id(&["not-an-id".to_owned()]).await.is_err());
        assert!(d.by_id(&[crate::testkit::DIR_C.to_owned()]).await.unwrap().is_empty());
        assert_eq!(d.by_url("http://by.example/stream").await.unwrap().len(), 1);
        assert!(d.by_url("http://other.example/").await.unwrap().is_empty());
        d.click(crate::testkit::DIR_A).await.unwrap();
        assert_eq!(f.clicks.load(Ordering::SeqCst), 1);
    }
}
