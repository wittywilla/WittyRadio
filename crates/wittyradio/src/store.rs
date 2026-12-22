// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! What the module keeps: its libraries, the podcasts followed, the stations known and what is known
//! about each. A server follows a few dozen shows and knows some hundreds of stations, so the list
//! lives in memory and is written (beside, then moved into place) when it changes: no database,
//! nothing to start, and a crash leaves the old file. Episodes are in a file for each show, read
//! when a show is, since a show can have thousands.

use crate::{
    directory::{DirStation, SOURCE},
    stream::{Facts, StationError},
    text::{clean, cut, safe_name},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fmt, io,
    path::{Path, PathBuf},
    sync::Mutex,
};

/// The file's name in the module's folder.
pub const FILE: &str = "wittyradio.json";

/// Failures this many times in a row, each a gap apart, mark a station dead.
pub const DEAD_AFTER: i64 = 3;
/// A success this recent counts as the station being on the air.
pub const RECENT_OK: i64 = 7 * 24 * 3600;
/// How often a station that came from the directory is read again.
pub const DIR_REFRESH: i64 = 20 * 3600;
/// How often a station is checked.
pub const CHECK_EVERY: i64 = 7 * 24 * 3600;
/// The most stations in one round of checks.
pub const MAX_CHECKS: usize = 200;
/// The most stations in one batch asked of the directory.
pub const DIR_BATCH: usize = 50;

/// The time now, in seconds.
pub fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(0))
}

/// A library the module holds on the server.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Lib {
    /// The server's id for it.
    pub id: String,
    /// `podcasts` or `radio`.
    pub kind: String,
    /// Its name.
    pub name: String,
    /// It keeps no downloaded episodes.
    #[serde(default)]
    pub read_only: bool,
}

/// One subscription.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Podcast {
    /// Its number.
    pub id: i64,
    /// The library it is in.
    pub library: String,
    /// The feed's address. It stays here: a private feed's address is a password.
    pub url: String,
    /// The show's title.
    pub title: String,
    /// Who makes it.
    pub author: String,
    /// Its picture's web address.
    pub image: String,
    /// What it is about.
    pub description: String,
    /// When its feed was last read.
    pub last_checked: i64,
    /// The newest this many episodes are downloaded; 0 streams only.
    pub auto_download: i64,
    /// An episode downloaded that way goes again once it isn't one of the newest.
    pub tidy: bool,
    /// When it was followed.
    pub added: i64,
    /// It is no longer followed; its downloaded episodes stay.
    pub unfollowed: bool,
}

/// One episode of a show.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Episode {
    /// What identifies it across reads.
    pub guid: String,
    /// The audio's web address. It stays here.
    pub enclosure: String,
    /// Its title.
    pub title: String,
    /// `YYYY-MM-DD`.
    pub published: String,
    /// Seconds.
    pub runtime: f64,
    /// Its notes.
    pub summary: String,
    /// Its number.
    pub episode: Option<i64>,
    /// Its season.
    pub season: Option<i64>,
    /// Marked explicit.
    pub explicit: bool,
    /// Its picture.
    pub image: String,
    /// mp3, aac or opus.
    pub codec: String,
    /// Its item on the server, once it has one.
    pub item: String,
    /// The file it was downloaded to in the module's own folder, for what can't go into the
    /// library's: an explicit episode (a file there can't carry a rating), or any on a server that
    /// keeps no files for a module.
    pub file: String,
    /// The file it was downloaded to in the library's folder.
    pub kept: String,
    /// The item the server made of that file, which the app's own player plays.
    pub kept_item: String,
    /// It was downloaded because it was one of the newest, not because somebody asked.
    pub auto: bool,
    /// The picture's address last given to its item.
    pub art: String,
    /// Its size on disk.
    pub size: i64,
    /// A hash of the guid: how it is named in an item's path.
    pub hash: String,
}

impl Episode {
    /// The short name that stands for a guid.
    pub fn hash_of(guid: &str) -> String {
        Sha256::digest(guid.as_bytes())[..8].iter().map(|b| format!("{b:02x}")).collect()
    }

    /// Whether it is on disk, here or in the library's folder.
    pub fn downloaded(&self) -> bool {
        !self.file.is_empty() || !self.kept.is_empty()
    }
}

/// A station and what is known about it.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Station {
    /// Its number.
    pub id: i64,
    /// The library it is in.
    pub library: String,
    /// Where it streams. Only an administrator sees it.
    pub url: String,
    /// Its name.
    pub title: String,
    /// Its genres.
    pub genres: Vec<String>,
    /// Its logo's address.
    pub poster: String,
    /// What it says it is.
    pub overview: String,
    /// When it was added.
    pub added: i64,
    /// Its item on the server, once it has one.
    pub item: String,
    /// The logo's address last given to its item.
    pub art: String,
    /// The directory it came from; empty when added by address.
    pub source: String,
    /// Its id there.
    pub source_id: String,
    /// Its web page.
    pub homepage: String,
    /// Its country.
    pub country: String,
    /// Its country's code.
    pub country_code: String,
    /// Its language.
    pub language: String,
    /// Its codec.
    pub codec: String,
    /// Kilobits a second.
    pub bitrate: i64,
    /// The stream is HLS.
    pub hls: bool,
    /// The directory's own check reached it: 1 yes, 0 no, -1 never said.
    pub dir_ok: i64,
    /// The directory no longer lists it.
    pub dir_gone: bool,
    /// When the directory was last asked about it.
    pub dir_checked: i64,
    /// Failures in a row, each a gap apart.
    pub fail_count: i64,
    /// The last time it answered.
    pub last_ok: i64,
    /// The last time it was tried.
    pub last_check: i64,
    /// Why it failed, in plain words.
    pub last_error: String,
}

/// How a station is doing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Status {
    /// `ok`, `trouble`, `dead` or `unknown`.
    pub status: &'static str,
    /// Why it isn't ok, in plain words.
    pub reason: String,
}

impl Station {
    /// How it is doing: its record here first, the directory's checks where this server hasn't heard
    /// from it lately.
    pub fn status(&self, now: i64) -> Status {
        let recent = self.last_ok > now - RECENT_OK && self.fail_count == 0;
        let say = |s, r: &str| Status { status: s, reason: r.to_owned() };
        let or = |a: &str, b: &str| if a.is_empty() { b.to_owned() } else { a.to_owned() };
        if self.fail_count >= DEAD_AFTER {
            Status { status: "dead", reason: or(&self.last_error, "It hasn't answered lately.") }
        } else if self.dir_ok == 0 && !recent {
            say("dead", "The directory's own checks can't reach it.")
        } else if self.dir_gone && !recent {
            say("trouble", "The directory no longer lists it.")
        } else if self.fail_count > 0 {
            Status { status: "trouble", reason: or(&self.last_error, "It didn't answer last time.") }
        } else if self.last_ok > 0 || self.dir_ok == 1 {
            say("ok", "")
        } else {
            say("unknown", "")
        }
    }
}

/// What is asked can't be done as it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BadInput(pub &'static str);

impl fmt::Display for BadInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

/// Everything but the episodes.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    /// The last number given.
    pub next: i64,
    /// The libraries held.
    pub libraries: Vec<Lib>,
    /// The shows followed.
    pub podcasts: Vec<Podcast>,
    /// The stations known.
    pub stations: Vec<Station>,
}

/// An error's plain words, never the address it may quote.
pub fn fail_text(err: &StationError) -> String {
    match err {
        StationError::NotAudio => "That address isn't sending audio.".into(),
        StationError::Encrypted => "Its stream is encrypted, so it can't be played.".into(),
        e if e.to_string().starts_with("can't be reached") => "It can't be reached.".into(),
        e => clean(&e.to_string(), 120),
    }
}

impl State {
    fn give(&mut self) -> i64 {
        self.next += 1;
        self.next
    }

    /// A station by its number.
    pub fn station(&self, id: i64) -> Option<&Station> {
        self.stations.iter().find(|s| s.id == id)
    }

    /// A station by its number, to change.
    pub fn station_mut(&mut self, id: i64) -> Option<&mut Station> {
        self.stations.iter_mut().find(|s| s.id == id)
    }

    /// A show by its number.
    pub fn podcast(&self, id: i64) -> Option<&Podcast> {
        self.podcasts.iter().find(|p| p.id == id)
    }

    /// A library by its server id.
    pub fn library(&self, id: &str) -> Option<&Lib> {
        self.libraries.iter().find(|l| l.id == id)
    }

    /// Adds a station. Adding the same address again renames it, and what is known about it stays.
    pub fn add_station(&mut self, library: &str, name: &str, url: &str, genre: &str, at: i64) -> Result<i64, BadInput> {
        let (name, url, genre) = (clean(name, 201), url.trim().to_owned(), clean(genre, 81));
        if !crate::text::valid_stream_url(&url) {
            return Err(BadInput("a station needs a web address (http or https)"));
        }
        let parsed = url::Url::parse(&url).ok();
        let name = if name.is_empty() { parsed.as_ref().and_then(url::Url::host_str).unwrap_or("").to_owned() } else { name };
        if name.chars().count() > 200 || genre.chars().count() > 80 {
            return Err(BadInput("that name is too long"));
        }
        // So the first play already knows how; playing it corrects this if it's wrong.
        let hls = parsed.is_some_and(|u| u.path().to_ascii_lowercase().ends_with(".m3u8"));
        if let Some(s) = self.stations.iter_mut().find(|s| s.library == library && s.url == url) {
            s.title = name;
            if !genre.is_empty() {
                s.genres = vec![genre];
            }
            s.hls |= hls;
            return Ok(s.id);
        }
        let id = self.give();
        self.stations.push(Station {
            id,
            library: library.to_owned(),
            url,
            title: name,
            genres: if genre.is_empty() { Vec::new() } else { vec![genre] },
            added: at,
            hls,
            dir_ok: -1,
            ..Station::default()
        });
        Ok(id)
    }

    /// Removes a station, and what is known about it.
    pub fn remove_station(&mut self, id: i64) -> bool {
        let before = self.stations.len();
        self.stations.retain(|s| s.id != id);
        self.stations.len() != before
    }

    /// Records whether a station answered. Failures close together count once, so it takes a real
    /// outage to mark a station dead.
    pub fn radio_result(&mut self, id: i64, failure: Option<&StationError>, at: i64, gap: i64) {
        let Some(s) = self.station_mut(id) else { return };
        match failure {
            None => (s.last_ok, s.last_check, s.fail_count, s.last_error) = (at, at, 0, String::new()),
            Some(e) => {
                if at - s.last_check >= gap || s.fail_count == 0 {
                    s.fail_count += 1;
                }
                s.last_check = at;
                s.last_error = fail_text(e);
            }
        }
    }

    /// Fills what a station says about itself into the gaps of what is known. It never overwrites.
    pub fn apply_facts(&mut self, id: i64, f: &Facts) {
        let Some(s) = self.station_mut(id) else { return };
        s.hls = f.hls;
        if s.homepage.is_empty() {
            s.homepage.clone_from(&f.homepage);
        }
        if s.codec.is_empty() {
            s.codec.clone_from(&f.codec);
        }
        if s.bitrate == 0 && f.bitrate > 0 {
            s.bitrate = f.bitrate;
        }
        // A station added by its address alone is still called by its host name.
        let host = url::Url::parse(&s.url).ok().and_then(|u| u.host_str().map(str::to_owned)).unwrap_or_default();
        if s.title == host && !f.name.is_empty() {
            s.title.clone_from(&f.name);
        }
        if s.overview.is_empty() {
            s.overview.clone_from(&f.description);
        }
        if s.genres.is_empty() && !f.genre.is_empty() {
            s.genres = vec![f.genre.clone()];
        }
    }

    /// Saves a station of the directory, keeping the one already there for the same address.
    pub fn save_directory_station(&mut self, library: &str, st: &DirStation, at: i64) -> i64 {
        let id = match self.stations.iter().find(|s| s.library == library && s.url == st.url) {
            Some(s) => s.id,
            None => {
                let id = self.give();
                self.stations.push(Station { id, library: library.to_owned(), url: st.url.clone(), added: at, ..Station::default() });
                id
            }
        };
        if let Some(s) = self.station_mut(id) {
            s.title.clone_from(&st.name);
            s.genres.clone_from(&st.tags);
            s.poster.clone_from(&st.logo);
        }
        self.save_directory_meta(id, st, at);
        id
    }

    /// What the directory knows of a station.
    pub fn save_directory_meta(&mut self, id: i64, st: &DirStation, at: i64) {
        let Some(s) = self.station_mut(id) else { return };
        s.source = SOURCE.into();
        s.source_id.clone_from(&st.id);
        s.homepage.clone_from(&st.homepage);
        s.country.clone_from(&st.country);
        s.country_code.clone_from(&st.country_code);
        s.language.clone_from(&st.language);
        s.codec.clone_from(&st.codec);
        s.bitrate = st.bitrate;
        s.hls = st.hls;
        s.dir_ok = i64::from(st.working);
        s.dir_gone = false;
        s.dir_checked = at;
    }

    /// Takes what a re-read of the directory says: new logos and details, and an address that moved
    /// once the station stopped answering here. A station that works keeps its address: nobody asked
    /// for it to change.
    pub fn apply_directory_refresh(&mut self, id: i64, st: &DirStation, at: i64) {
        self.save_directory_meta(id, st, at);
        let Some(cur) = self.station(id).cloned() else { return };
        let moved = cur.fail_count > 0 && st.url != cur.url;
        // The new address may already be another station of this library.
        let taken = moved && self.stations.iter().any(|o| o.id != id && o.library == cur.library && o.url == st.url);
        let new_url = if moved && !taken { st.url.clone() } else { cur.url.clone() };
        let genres = if st.tags.is_empty() { cur.genres.clone() } else { st.tags.clone() };
        let logo = if st.logo.is_empty() { cur.poster.clone() } else { st.logo.clone() };
        if let Some(s) = self.station_mut(id) {
            (s.url, s.genres, s.poster) = (new_url, genres, logo);
        }
    }

    /// Stations this server hasn't tried for a while, the longest ago first.
    pub fn stations_due(&self, at: i64) -> Vec<i64> {
        let cutoff = at - CHECK_EVERY;
        let mut due: Vec<&Station> = self.stations.iter().filter(|s| s.last_check < cutoff).collect();
        due.sort_by_key(|s| (s.last_check, s.id));
        due.into_iter().take(MAX_CHECKS).map(|s| s.id).collect()
    }

    /// The stations of the directory that are due to be read again: id and the directory's id.
    pub fn directory_due(&self, at: i64) -> Vec<(i64, String)> {
        let cutoff = at - DIR_REFRESH;
        self.stations
            .iter()
            .filter(|s| s.source == SOURCE && !s.source_id.is_empty() && s.dir_checked < cutoff)
            .map(|s| (s.id, s.source_id.clone()))
            .collect()
    }

    /// Which directory stations and addresses a library already has.
    pub fn radio_addresses(&self, library: &str) -> std::collections::HashSet<String> {
        let mut out = std::collections::HashSet::new();
        for s in self.stations.iter().filter(|s| s.library == library) {
            out.insert(s.url.clone());
            if !s.source_id.is_empty() {
                out.insert(s.source_id.clone());
            }
        }
        out
    }
}

/// The list kept in the module's folder.
#[derive(Debug)]
pub struct Store {
    dir: PathBuf,
    state: Mutex<State>,
}

impl Store {
    /// Opens (or starts) the list in `dir`.
    pub fn open(dir: &Path) -> io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        let state = match std::fs::read(dir.join(FILE)) {
            Ok(b) => serde_json::from_slice(&b).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("{FILE}: {e}")))?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => State::default(),
            Err(e) => return Err(e),
        };
        Ok(Self { dir: dir.to_owned(), state: Mutex::new(state) })
    }

    /// The module's folder.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Looks at the list.
    pub fn read<R>(&self, f: impl FnOnce(&State) -> R) -> R {
        f(&self.lock())
    }

    /// Changes the list, and keeps what it came to.
    pub fn with<R>(&self, f: impl FnOnce(&mut State) -> R) -> R {
        let mut s = self.lock();
        let r = f(&mut s);
        let tmp = self.dir.join(format!("{FILE}.tmp"));
        let saved = serde_json::to_vec(&*s)
            .map_err(io::Error::other)
            .and_then(|b| std::fs::write(&tmp, b))
            .and_then(|()| std::fs::rename(&tmp, self.dir.join(FILE)));
        if let Err(e) = saved {
            eprintln!("wittyradio: the list can't be kept: {e}");
        }
        r
    }

    fn episodes_file(&self, podcast: i64) -> PathBuf {
        self.dir.join(format!("episodes-{podcast}.json"))
    }

    /// A show's episodes, newest first.
    pub fn episodes(&self, podcast: i64) -> Vec<Episode> {
        std::fs::read(self.episodes_file(podcast)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    /// Keeps a show's episodes.
    pub fn set_episodes(&self, podcast: i64, episodes: &[Episode]) {
        let (path, tmp) = (self.episodes_file(podcast), self.dir.join(format!("episodes-{podcast}.json.tmp")));
        let saved = serde_json::to_vec(episodes)
            .map_err(io::Error::other)
            .and_then(|b| std::fs::write(&tmp, b))
            .and_then(|()| std::fs::rename(&tmp, path));
        if let Err(e) = saved {
            eprintln!("wittyradio: a show's episodes can't be kept: {e}");
        }
    }

    /// Changes one episode of a show, and says whether it is there.
    pub fn change_episode(&self, podcast: i64, hash: &str, f: impl FnOnce(&mut Episode)) -> bool {
        let mut eps = self.episodes(podcast);
        let Some(e) = eps.iter_mut().find(|e| e.hash == hash) else { return false };
        f(e);
        self.set_episodes(podcast, &eps);
        true
    }

    /// Forgets a show's episodes.
    pub fn drop_episodes(&self, podcast: i64) {
        drop(std::fs::remove_file(self.episodes_file(podcast)));
    }

    /// The folder of a show's downloads, by its name.
    pub fn show_folder(podcast_title: &str) -> String {
        safe_name(&cut(podcast_title, 100))
    }

    /// Where an episode is while it is being downloaded.
    pub fn parts(&self) -> PathBuf {
        self.dir.join("downloads")
    }

    /// Where the module's own downloaded episodes of a show are.
    pub fn downloads(&self, podcast_title: &str) -> PathBuf {
        self.parts().join(Self::show_folder(podcast_title))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::directory::DirStation;

    fn state_with_station(url: &str) -> (State, i64) {
        let mut s = State::default();
        let id = s.add_station("L1", "A", url, "", 1000).unwrap();
        (s, id)
    }

    #[test]
    fn a_stations_status_comes_from_its_own_record_then_the_directorys() {
        let (mut s, id) = state_with_station("https://a.example/s");
        let at = 1_000_000;
        assert_eq!(s.station(id).unwrap().status(at).status, "unknown");
        // Failures close together count once.
        let e503 = StationError::Other("the station answered 503".into());
        for _ in 0..5 {
            s.radio_result(id, Some(&e503), at, 600);
        }
        let m = s.station(id).unwrap().status(at);
        assert!(m.status == "trouble" && m.reason.contains("503"), "{m:?}");
        // Spread out, they mark it dead.
        s.radio_result(id, Some(&StationError::NotAudio), at, -1);
        s.radio_result(id, Some(&StationError::NotAudio), at, -1);
        let m = s.station(id).unwrap().status(at);
        assert!(m.status == "dead" && m.reason.contains("audio"), "{m:?}");
        // One good answer brings it back.
        s.radio_result(id, None, at, -1);
        let st = s.station(id).unwrap();
        assert!(st.status(at).status == "ok" && st.status(at).reason.is_empty() && st.last_ok != 0);
        // The directory's own word counts where this server hasn't heard from it.
        let st = Station { dir_ok: 0, ..Station::default() };
        assert_eq!(st.status(at), Status { status: "dead", reason: "The directory's own checks can't reach it.".into() });
        let st = Station { dir_ok: 1, dir_gone: true, ..Station::default() };
        assert_eq!(st.status(at).status, "trouble");
        let st = Station { dir_ok: 1, ..Station::default() };
        assert_eq!(st.status(at).status, "ok");
        // An address that can't be reached is said in plain words, without the address.
        s.radio_result(id, Some(&StationError::Unreachable("refusing to connect (not on the internet)".into())), at, -1);
        assert_eq!(s.station(id).unwrap().last_error, "It can't be reached.");
    }

    #[test]
    fn facts_fill_gaps_only_and_a_bare_station_takes_the_name_it_gives() {
        let (mut s, id) = state_with_station("https://a.example/s");
        s.radio_result(id, None, 5, 600);
        let facts = Facts {
            name: "Ignored".into(),
            genre: "Rock".into(),
            description: "About".into(),
            homepage: "https://a.example/".into(),
            codec: "MP3".into(),
            bitrate: 64,
            hls: false,
        };
        s.apply_facts(id, &facts);
        let st = s.station(id).unwrap();
        assert_eq!(
            (st.title.as_str(), st.genres[0].as_str(), st.overview.as_str(), st.homepage.as_str(), st.bitrate),
            ("A", "Rock", "About", "https://a.example/", 64)
        );
        s.apply_facts(id, &Facts { genre: "Pop".into(), bitrate: 128, codec: "AAC".into(), ..Facts::default() });
        let st = s.station(id).unwrap();
        assert_eq!((st.genres[0].as_str(), st.bitrate, st.codec.as_str()), ("Rock", 64, "MP3"), "overwrote");
        // Adding it again renames it and keeps what is known.
        let again = s.add_station("L1", "B", "https://a.example/s", "", 9).unwrap();
        assert_eq!(again, id);
        let st = s.station(id).unwrap();
        assert_eq!((st.title.as_str(), st.overview.as_str(), st.genres[0].as_str()), ("B", "About", "Rock"));
        // A station added by address alone takes the name it gives.
        let bare = s.add_station("L1", "", "https://bare.example:8000/s", "", 9).unwrap();
        assert_eq!(s.station(bare).unwrap().title, "bare.example");
        s.apply_facts(bare, &Facts { name: "Named".into(), ..Facts::default() });
        assert_eq!(s.station(bare).unwrap().title, "Named");
        // Removing a station removes its details.
        assert!(s.remove_station(id));
        assert!(s.station(id).is_none());
    }

    #[test]
    fn a_typed_hls_address_is_known_at_once_and_what_the_stream_is_wins() {
        let mut s = State::default();
        let id = s.add_station("L", "H", "https://x.example/live/Index.M3U8?a=1", "", 1).unwrap();
        assert!(s.station(id).unwrap().hls);
        s.apply_facts(id, &Facts { hls: false, codec: "MP3".into(), ..Facts::default() });
        assert!(!s.station(id).unwrap().hls, "not corrected");
        let plain = s.add_station("L", "P", "https://x.example/stream.mp3", "", 1).unwrap();
        assert!(!s.station(plain).unwrap().hls);
    }

    #[test]
    fn a_station_needs_a_web_address_and_a_name_that_fits() {
        let mut s = State::default();
        for bad in ["", "ftp://a.example/", "file:///etc/passwd", "http://", "not a url"] {
            assert!(s.add_station("L", "n", bad, "", 1).is_err(), "{bad:?}");
        }
        assert_eq!(s.add_station("L", &"x".repeat(300), "https://a.example/", "", 1), Err(BadInput("that name is too long")));
        assert_eq!(
            s.add_station("L", "n", &format!("https://a.example/{}", "x".repeat(2000)), "", 1),
            Err(BadInput("a station needs a web address (http or https)"))
        );
        assert!(s.stations.is_empty());
    }

    fn dir_station(id: &str, url: &str, logo: &str, working: bool) -> DirStation {
        DirStation {
            id: id.into(),
            name: "Alpha".into(),
            url: url.into(),
            logo: logo.into(),
            tags: vec!["jazz".into()],
            country: "Netherlands".into(),
            bitrate: 128,
            working,
            ..DirStation::default()
        }
    }

    #[test]
    fn a_station_of_the_directory_follows_it_only_when_it_stopped_answering_here() {
        // Real times: a station heard from "at 1" would count as heard from lately.
        const T0: i64 = 1_800_000_000;
        let mut s = State::default();
        let st = dir_station("11111111-1111-1111-1111-111111111111", "https://cdn.example/a.mp3", "https://example.com/logo.png", true);
        let id = s.save_directory_station("L", &st, T0 + 100);
        let m = s.station(id).unwrap();
        assert_eq!(
            (m.title.as_str(), m.poster.as_str(), m.source.as_str(), m.status(T0 + 100).status, m.bitrate),
            ("Alpha", "https://example.com/logo.png", SOURCE, "ok", 128)
        );
        assert!(s.directory_due(T0 + 100).is_empty(), "refreshed early");
        assert_eq!(s.directory_due(T0 + 100 + DIR_REFRESH + 1).len(), 1);
        // A working station's address is never changed by itself.
        let moved = dir_station(&st.id, "https://cdn.example/moved.mp3", "https://example.com/new.png", false);
        s.apply_directory_refresh(id, &moved, T0 + 200);
        let m = s.station(id).unwrap();
        assert_eq!(
            (m.poster.as_str(), m.url.as_str(), m.status(T0 + 200).status),
            ("https://example.com/new.png", "https://cdn.example/a.mp3", "dead")
        );
        // It stops answering here and has moved: follows it.
        s.radio_result(id, Some(&StationError::Other("gone".into())), T0 + 300, 600);
        s.apply_directory_refresh(id, &moved, T0 + 300);
        assert_eq!(s.station(id).unwrap().url, "https://cdn.example/moved.mp3");
        // Gone from the directory: noticed, not silently kept.
        s.station_mut(id).unwrap().dir_gone = true;
        let m = s.station(id).unwrap().status(T0 + 300);
        assert!(m.status != "ok" && !m.reason.is_empty());
        // An address that is already another station isn't taken.
        let other = s.save_directory_station(
            "L",
            &dir_station("22222222-2222-2222-2222-222222222222", "https://cdn.example/b.mp3", "", true),
            T0 + 400,
        );
        s.radio_result(other, Some(&StationError::NotAudio), T0 + 400, 600);
        s.apply_directory_refresh(
            other,
            &dir_station("22222222-2222-2222-2222-222222222222", "https://cdn.example/moved.mp3", "", true),
            T0 + 400,
        );
        assert_eq!(s.station(other).unwrap().url, "https://cdn.example/b.mp3");
    }

    #[test]
    fn stations_not_tried_lately_are_due_and_the_rest_are_not() {
        let mut s = State::default();
        let (a, b, c) = (
            s.add_station("L", "a", "https://a.example/", "", 1).unwrap(),
            s.add_station("L", "b", "https://b.example/", "", 1).unwrap(),
            s.add_station("L", "c", "https://c.example/", "", 1).unwrap(),
        );
        let at = 10 * CHECK_EVERY;
        s.station_mut(b).unwrap().last_check = at - 10;
        s.station_mut(c).unwrap().last_check = at - CHECK_EVERY - 5;
        assert_eq!(s.stations_due(at), [a, c]);
    }

    #[test]
    fn the_list_and_the_episodes_survive_a_restart() {
        let d = tempfile::tempdir().unwrap();
        let store = Store::open(d.path()).unwrap();
        let id = store.with(|s| s.add_station("L", "A", "https://a.example/s", "Jazz", 1).unwrap());
        store.set_episodes(7, &[Episode { guid: "g".into(), hash: Episode::hash_of("g"), ..Episode::default() }]);
        let again = Store::open(d.path()).unwrap();
        assert_eq!(again.read(|s| s.station(id).map(|x| x.title.clone())), Some("A".into()));
        assert_eq!(again.episodes(7).len(), 1);
        again.drop_episodes(7);
        assert!(again.episodes(7).is_empty());
        assert_eq!(Episode::hash_of("g").len(), 16);
    }
}
