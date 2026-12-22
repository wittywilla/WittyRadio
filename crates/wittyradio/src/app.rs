// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! What the module does: follows shows and reads their feeds, keeps stations and asks after them,
//! and keeps the server's libraries as they are. Each library on the server is held by the module;
//! every change ends with the library's items put again.

use crate::{
    directory::{self, DirError, Directory},
    fail::{Fail, Res},
    feed,
    library::{self, PODCASTS, RADIO},
    net::Client,
    playlist,
    relay::Live,
    settings::Settings,
    store::{BadInput, DIR_BATCH, Episode, Lib, Podcast, Store, now},
    stream::{self, StationError, Times},
    text::{clean, safe_name},
};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use witty::HostClient;

/// A host sending an episode a byte at a time doesn't hold on for ever.
pub const MAX_DOWNLOAD_TIME: Duration = Duration::from_secs(6 * 3600);
/// The most of one episode that is kept.
pub const MAX_DOWNLOAD: u64 = 4 << 30;
/// What is left on the disk by anything a feed chooses the size of.
pub const KEEP_FREE: u64 = 512 << 20;
/// How much is written between looks at how much room is left.
const ROOM_CHECK_EVERY: u64 = 64 << 20;
/// This many failures with no success: it's this server that's offline.
pub const OFFLINE_AT: usize = 5;
/// The most episodes kept of one show.
pub const MAX_EPISODES: usize = 5000;

/// What tests change: how long things take, and how much is left on a disk.
#[derive(Debug, Clone, Copy)]
pub struct Tuning {
    /// Failures closer together than this many seconds count once.
    pub fail_gap: i64,
    /// The pause between stations of a round, and between batches asked of the directory.
    pub pause: Duration,
    /// How long a station may take.
    pub times: Times,
    /// What is left on the disk.
    pub keep_free: u64,
    /// Where the podcast directories are.
    pub search: crate::podcast_search::Where,
}

impl Default for Tuning {
    fn default() -> Self {
        Self {
            fail_gap: 600,
            pause: Duration::from_secs(3),
            times: Times::default(),
            keep_free: KEEP_FREE,
            search: crate::podcast_search::Where::default(),
        }
    }
}

/// The module's state and what it does with it.
pub struct App {
    /// What is kept.
    pub store: Store,
    /// How the internet is reached.
    pub client: Arc<Client>,
    /// The station directory.
    pub directory: Arc<Directory>,
    /// Timing.
    pub tuning: Tuning,
    /// What is going on right now.
    pub live: Live,
    pub(crate) checking: AtomicBool,
}

/// Lets a round of checks end however it ends.
struct Round<'a>(&'a AtomicBool);
impl Drop for Round<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

fn bad(e: impl std::fmt::Display) -> Fail {
    Fail::new(400, e.to_string())
}

impl From<BadInput> for Fail {
    fn from(e: BadInput) -> Self {
        bad(e)
    }
}

impl From<DirError> for Fail {
    fn from(e: DirError) -> Self {
        match e {
            DirError::Bad(m) => bad(m),
            DirError::Unavailable => Fail::new(502, e.to_string()),
        }
    }
}

/// A name that is free in a folder: this one, or with a number added.
pub fn free_name(path: &Path) -> PathBuf {
    let ext = path.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    let stem = path.with_extension("");
    let mut p = path.to_owned();
    let mut i = 2;
    while p.symlink_metadata().is_ok() {
        p = PathBuf::from(format!("{} ({i}){ext}", stem.display()));
        i += 1;
    }
    p
}

/// The file ending an episode is saved with: the address's own when it is sound, else by codec.
fn extension(url: &str, codec: &str) -> String {
    let path = url.split(['?', '#']).next().unwrap_or("").to_ascii_lowercase();
    if let Some((_, ext)) = path.rsplit_once('.')
        && ["mp3", "m4a", "aac", "ogg", "oga", "opus", "flac", "wav", "mp4"].contains(&ext)
    {
        return format!(".{ext}");
    }
    match codec {
        "aac" => ".m4a".into(),
        "opus" => ".opus".into(),
        _ => ".mp3".into(),
    }
}

impl App {
    /// The state, started.
    pub fn new(store: Store, client: Arc<Client>, directory: Directory, tuning: Tuning) -> Arc<Self> {
        Arc::new(Self { store, client, directory: Arc::new(directory), tuning, live: Live::default(), checking: AtomicBool::new(false) })
    }

    /// Whether anything is going on that nobody is waiting for.
    pub fn busy(&self) -> bool {
        self.checking.load(Ordering::SeqCst) || self.live.listening()
    }

    // -----------------------------------------------------------------------
    // Libraries
    // -----------------------------------------------------------------------

    /// Makes a library of shows or of stations.
    pub async fn add_library(&self, host: &HostClient, name: &str, kind: &str) -> Res<Lib> {
        if kind != PODCASTS && kind != RADIO {
            return Err(bad("choose podcasts or radio"));
        }
        let name = clean(name, 80);
        if name.is_empty() {
            return Err(bad("give the library a name"));
        }
        let id = library::create(host, &name, kind).await?;
        let lib = Lib { id, kind: kind.into(), name, read_only: false };
        self.store.with(|s| s.libraries.push(lib.clone()));
        Ok(lib)
    }

    /// Removes a library, with everything it holds.
    pub async fn remove_library(&self, host: &HostClient, id: &str) -> Res<()> {
        if self.store.read(|s| s.library(id).is_none()) {
            return Err(Fail::new(404, "not found"));
        }
        library::delete(host, id).await?;
        self.forget_library(id);
        Ok(())
    }

    /// The server took a library away: so goes what the module kept for it.
    pub fn forget_library(&self, id: &str) {
        let gone: Vec<(i64, String)> =
            self.store.read(|s| s.podcasts.iter().filter(|p| p.library == id).map(|p| (p.id, p.title.clone())).collect());
        for (p, title) in gone {
            self.store.drop_episodes(p);
            drop(std::fs::remove_dir_all(self.store.downloads(&title)));
        }
        self.store.with(|s| {
            s.libraries.retain(|l| l.id != id);
            s.podcasts.retain(|p| p.library != id);
            s.stations.retain(|x| x.library != id);
        });
    }

    /// Says whether a library keeps downloaded episodes.
    pub fn set_read_only(&self, id: &str, read_only: bool) -> Res<()> {
        self.store
            .with(|s| s.libraries.iter_mut().find(|l| l.id == id).map(|l| l.read_only = read_only))
            .ok_or_else(|| Fail::new(404, "not found"))
    }

    /// Puts a library's items on the server again.
    pub async fn sync(&self, host: &HostClient, library: &str) -> Res<()> {
        library::sync(host, &self.client, &self.store, library).await
    }

    /// The library a command names, or the first of that kind, made when there is none: a person
    /// who follows a show needn't first make a library.
    pub async fn library_or_make(&self, host: &HostClient, kind: &str, given: &str) -> Res<String> {
        let given = given.trim();
        if !given.is_empty() {
            return self.library_of_kind(given, kind).map(|l| l.id);
        }
        if let Some(l) = self.store.read(|s| s.libraries.iter().find(|l| l.kind == kind).cloned()) {
            return Ok(l.id);
        }
        Ok(self.add_library(host, if kind == PODCASTS { "Podcasts" } else { "Radio" }, kind).await?.id)
    }

    fn library_of_kind(&self, id: &str, kind: &str) -> Res<Lib> {
        self.store
            .read(|s| s.library(id).filter(|l| l.kind == kind).cloned())
            .ok_or_else(|| bad(if kind == PODCASTS { "choose a podcasts library" } else { "choose a radio library" }))
    }

    // -----------------------------------------------------------------------
    // Podcasts
    // -----------------------------------------------------------------------

    /// Follows a show and loads its episodes.
    pub async fn subscribe(&self, host: &HostClient, library: &str, url: &str) -> Res<i64> {
        self.library_of_kind(library, PODCASTS)?;
        let url = url.trim().to_owned();
        let feed = feed::fetch(&self.client, &url).await.map_err(bad)?;
        let made = self.store.with(|s| {
            if s.podcasts.iter().any(|p| p.library == library && p.url == url) {
                return None;
            }
            s.next += 1;
            let id = s.next;
            s.podcasts.push(Podcast {
                id,
                library: library.to_owned(),
                url: url.clone(),
                title: feed.title.clone(),
                added: now(),
                ..Podcast::default()
            });
            Some(id)
        });
        let id = made.ok_or_else(|| bad("you already follow this podcast"))?;
        self.apply_feed(id, &feed);
        self.sync(host, library).await?;
        Ok(id)
    }

    /// Takes what a feed says: the show's own details, and the episodes it hasn't had before.
    pub fn apply_feed(&self, id: i64, feed: &feed::Feed) -> usize {
        self.store.with(|s| {
            if let Some(p) = s.podcasts.iter_mut().find(|p| p.id == id) {
                p.title.clone_from(&feed.title);
                p.author.clone_from(&feed.author);
                p.image.clone_from(&feed.image);
                p.description.clone_from(&feed.description);
                p.last_checked = now();
            }
        });
        let mut eps = self.store.episodes(id);
        let mut known: HashSet<String> = eps.iter().flat_map(|e| [e.guid.clone(), e.enclosure.clone()]).collect();
        let mut fresh = Vec::new();
        for fe in &feed.episodes {
            if known.contains(&fe.guid) || known.contains(&fe.enclosure) {
                continue; // already known (it may be downloaded: keep its file)
            }
            known.insert(fe.guid.clone());
            fresh.push(Episode {
                hash: Episode::hash_of(&fe.guid),
                guid: fe.guid.clone(),
                enclosure: fe.enclosure.clone(),
                title: fe.title.clone(),
                published: fe.published.clone(),
                runtime: fe.runtime,
                summary: fe.summary.clone(),
                episode: fe.episode,
                season: fe.season,
                explicit: fe.explicit,
                image: fe.image.clone(),
                codec: fe.codec.clone(),
                ..Episode::default()
            });
        }
        let added = fresh.len();
        fresh.extend(eps);
        eps = fresh;
        // A show can't grow without end: the oldest that were never downloaded go first.
        while eps.len() > MAX_EPISODES {
            match eps.iter().rposition(|e| e.file.is_empty()) {
                Some(i) => drop(eps.remove(i)),
                None => break,
            }
        }
        self.store.set_episodes(id, &eps);
        added
    }

    /// Changes how many of a show's newest episodes are kept on disk, 0 to 50.
    pub fn update_podcast(&self, id: i64, auto_download: Option<i64>) -> Res<()> {
        self.store
            .with(|s| {
                let p = s.podcasts.iter_mut().find(|p| p.id == id)?;
                if let Some(n) = auto_download {
                    p.auto_download = n.clamp(0, 50);
                }
                Some(())
            })
            .ok_or_else(|| Fail::new(404, "no such podcast"))
    }

    /// Reads one feed again.
    pub async fn refresh_podcast(&self, host: &HostClient, id: i64) -> Res<()> {
        let (url, library) = self
            .store
            .read(|s| s.podcast(id).filter(|p| !p.unfollowed).map(|p| (p.url.clone(), p.library.clone())))
            .ok_or_else(|| Fail::new(404, "no such podcast"))?;
        let feed = feed::fetch(&self.client, &url).await.map_err(|e| Fail::new(502, e))?;
        self.apply_feed(id, &feed);
        self.auto_download(id).await;
        self.sync(host, &library).await
    }

    /// Reads every feed again (run periodically). One that fails doesn't keep the others waiting.
    pub async fn refresh_podcasts(&self, host: &HostClient) -> usize {
        let all: Vec<(i64, String)> =
            self.store.read(|s| s.podcasts.iter().filter(|p| !p.unfollowed).map(|p| (p.id, p.title.clone())).collect());
        let mut failed = 0;
        for (id, title) in all {
            if let Err(e) = self.refresh_podcast(host, id).await {
                failed += 1;
                eprintln!("wittyradio: podcast refresh failed for {title:?}: {}", e.message);
            }
        }
        failed
    }

    /// Stops following a show. What was downloaded stays, in the library.
    pub async fn unsubscribe(&self, host: &HostClient, id: i64) -> Res<()> {
        let library = self.store.read(|s| s.podcast(id).map(|p| p.library.clone())).ok_or_else(|| Fail::new(404, "no such podcast"))?;
        let kept: Vec<Episode> = self.store.episodes(id).into_iter().filter(|e| !e.file.is_empty()).collect();
        if kept.is_empty() {
            self.store.drop_episodes(id);
            self.store.with(|s| s.podcasts.retain(|p| p.id != id));
        } else {
            self.store.set_episodes(id, &kept);
            self.store.with(|s| {
                if let Some(p) = s.podcasts.iter_mut().find(|p| p.id == id) {
                    p.unfollowed = true;
                    p.auto_download = 0;
                }
            });
        }
        self.sync(host, &library).await
    }

    /// Keeps the newest episodes of a show on disk, as many as it asks for.
    pub async fn auto_download(&self, id: i64) {
        let Some(n) = self.store.read(|s| s.podcast(id).map(|p| p.auto_download)).filter(|n| *n > 0) else { return };
        let mut eps = self.store.episodes(id);
        eps.sort_by(|a, b| b.published.cmp(&a.published));
        for e in eps.into_iter().take(usize::try_from(n).unwrap_or(0)) {
            if let Err(f) = self.download(id, &e.hash).await {
                eprintln!("wittyradio: an episode wasn't downloaded: {}", f.message);
            }
        }
    }

    /// Saves an episode in the module's folder, where the relay plays it from. It never replaces a
    /// file that is there, and says no before anything is written when the library keeps none.
    pub async fn download(&self, podcast: i64, hash: &str) -> Res<()> {
        let (p, lib) = self
            .store
            .read(|s| s.podcast(podcast).and_then(|p| s.library(&p.library).map(|l| (p.clone(), l.clone()))))
            .ok_or_else(|| Fail::new(404, "no such podcast"))?;
        if lib.read_only {
            return Err(Fail::new(403, "this library is read-only, so it keeps no downloaded episodes"));
        }
        let eps = self.store.episodes(podcast);
        let e = eps.iter().find(|e| e.hash == hash).cloned().ok_or_else(|| Fail::new(404, "no such episode"))?;
        let dir = self.store.downloads(&p.title);
        if !e.file.is_empty() && self.store.dir().join(&e.file).is_file() {
            return Ok(());
        }
        let keep = self.tuning.keep_free;
        let room = |d: &Path| fs4::available_space(d).unwrap_or(u64::MAX);
        // The folder doesn't exist yet, so look where it would be made.
        let probe = if dir.exists() { dir.clone() } else { self.store.dir().to_owned() };
        if room(&probe) < keep {
            return Err(Fail::new(507, "the disk is nearly full"));
        }
        let saved = tokio::time::timeout(MAX_DOWNLOAD_TIME, self.fetch_to(&e, &dir, keep))
            .await
            .map_err(|_| Fail::new(502, "the download took too long"))??;
        let (file, size) = saved;
        let rel = file
            .strip_prefix(self.store.dir())
            .map_or_else(|_| file.to_string_lossy().into_owned(), |r| r.to_string_lossy().replace('\\', "/"));
        let mut eps = self.store.episodes(podcast);
        if let Some(x) = eps.iter_mut().find(|x| x.hash == hash) {
            x.file = rel;
            x.size = i64::try_from(size).unwrap_or(i64::MAX);
        }
        self.store.set_episodes(podcast, &eps);
        Ok(())
    }

    async fn fetch_to(&self, e: &Episode, dir: &Path, keep: u64) -> Res<(PathBuf, u64)> {
        use tokio::io::AsyncWriteExt;
        let mut res =
            self.client.get(&e.enclosure, &[("User-Agent", feed::USER_AGENT)]).await.map_err(|err| Fail::new(502, err.to_string()))?;
        if res.status != 200 {
            return Err(Fail::new(502, format!("download failed: {}", res.status)));
        }
        tokio::fs::create_dir_all(dir).await.map_err(|_| Fail::new(500, "the folder for episodes can't be made"))?;
        let mut rnd = [0u8; 6];
        let _ = getrandom::fill(&mut rnd);
        let tmp = dir.join(format!(".wr-{}.part", rnd.iter().map(|b| format!("{b:02x}")).collect::<String>()));
        let result = async {
            let mut f = tokio::fs::File::create(&tmp).await.map_err(|_| Fail::new(500, "the file for the episode can't be made"))?;
            let (mut total, mut since) = (0u64, 0u64);
            while let Some(c) = res.chunk().await.map_err(|err| Fail::new(502, err.to_string()))? {
                total += c.len() as u64;
                since += c.len() as u64;
                if total > MAX_DOWNLOAD {
                    return Err(Fail::new(502, "that episode is too big"));
                }
                if since >= ROOM_CHECK_EVERY {
                    since = 0;
                    if fs4::available_space(dir).is_ok_and(|n| n < keep) {
                        return Err(Fail::new(507, "the disk is nearly full"));
                    }
                }
                f.write_all(&c).await.map_err(|_| Fail::new(500, "the episode can't be written"))?;
            }
            f.flush().await.map_err(|_| Fail::new(500, "the episode can't be written"))?;
            Ok(total)
        }
        .await;
        let total = match result {
            Ok(t) => t,
            Err(f) => {
                drop(tokio::fs::remove_file(&tmp).await);
                return Err(f);
            }
        };
        // A feed chooses the name: it must not replace a file already there.
        let name = format!("{}{}", safe_name(format!("{} {}", e.published, e.title).trim()), extension(&e.enclosure, &e.codec));
        let to = free_name(&dir.join(name));
        if tokio::fs::rename(&tmp, &to).await.is_err() {
            drop(tokio::fs::remove_file(&tmp).await);
            return Err(Fail::new(500, "the episode can't be kept"));
        }
        Ok((to, total))
    }

    // -----------------------------------------------------------------------
    // Stations
    // -----------------------------------------------------------------------

    /// Adds a station by its address.
    pub async fn add_station(&self, host: &HostClient, library: &str, name: &str, url: &str, genre: &str) -> Res<i64> {
        self.library_of_kind(library, RADIO)?;
        let id = self.store.with(|s| s.add_station(library, name, url, genre, now()))?;
        self.sync(host, library).await?;
        Ok(id)
    }

    /// Adds the stations of an M3U or PLS playlist's text.
    pub async fn import_playlist(&self, host: &HostClient, library: &str, text: &str) -> Res<usize> {
        self.library_of_kind(library, RADIO)?;
        let added = self.store.with(|s| {
            playlist::parse(text).into_iter().filter(|st| s.add_station(library, &st.name, &st.url, &st.genre, now()).is_ok()).count()
        });
        self.sync(host, library).await?;
        Ok(added)
    }

    /// Removes a station.
    pub async fn remove_station(&self, host: &HostClient, id: i64) -> Res<()> {
        let library = self.store.read(|s| s.station(id).map(|x| x.library.clone())).ok_or_else(|| Fail::new(404, "not found"))?;
        self.store.with(|s| s.remove_station(id));
        self.sync(host, &library).await
    }

    fn url_of(&self, id: i64) -> Option<String> {
        self.store.read(|s| s.station(id).map(|x| x.url.clone()))
    }

    /// Records whether a station answered.
    pub fn result(&self, id: i64, failure: Option<&StationError>) {
        self.store.with(|s| s.radio_result(id, failure, now(), self.tuning.fail_gap));
    }

    /// Tries a station now and records the result.
    pub async fn check_station(&self, host: &HostClient, id: i64) -> Res<Option<StationError>> {
        let url = self.url_of(id).ok_or_else(|| Fail::new(404, "not found"))?;
        let outcome = stream::probe(&self.client, &url, &self.tuning.times).await;
        let failure = match outcome {
            Ok(f) => {
                self.result(id, None);
                self.store.with(|s| s.apply_facts(id, &f));
                None
            }
            Err(e) => {
                self.result(id, Some(&e));
                Some(e)
            }
        };
        if let Some(l) = self.store.read(|s| s.station(id).map(|x| x.library.clone())) {
            self.sync(host, &l).await?;
        }
        Ok(failure)
    }

    /// Tries the stations given, one at a time with a pause between them. If nothing answers, the
    /// trouble is probably this server's own connection, so none of them are marked. It answers
    /// false if a round is already running.
    pub async fn check_stations(&self, ids: &[i64], log: &(dyn Fn(&str) + Sync)) -> bool {
        if self.checking.swap(true, Ordering::SeqCst) {
            return false;
        }
        let _round = Round(&self.checking);
        let mut waiting: Vec<(i64, StationError)> = Vec::new();
        let mut any_ok = false;
        for (i, id) in ids.iter().enumerate() {
            if i > 0 {
                tokio::time::sleep(self.tuning.pause).await;
            }
            let Some(url) = self.url_of(*id) else { continue };
            match stream::probe(&self.client, &url, &self.tuning.times).await {
                Ok(f) => {
                    any_ok = true;
                    self.result(*id, None);
                    self.store.with(|s| s.apply_facts(*id, &f));
                    for (w, e) in waiting.drain(..) {
                        self.result(w, Some(&e));
                    }
                }
                Err(e) if any_ok => self.result(*id, Some(&e)),
                Err(e) => {
                    waiting.push((*id, e));
                    if waiting.len() >= OFFLINE_AT && ids.len() > OFFLINE_AT {
                        log("radio check stopped: nothing answers, so this server may be offline");
                        return true;
                    }
                }
            }
        }
        // Only a few stations, and none answered: there's nothing to compare with.
        for (w, e) in waiting {
            self.result(w, Some(&e));
        }
        true
    }

    /// Tries every station of a radio library, in the background: it takes seconds for each. The results show on the
    /// stations as they come, and on the server's items at the end.
    pub fn check_library(self: &Arc<Self>, host: &HostClient, library: &str) -> Res<tokio::task::JoinHandle<()>> {
        let ids: Vec<i64> = self
            .store
            .read(|s| {
                let known = s.libraries.iter().any(|l| l.id == library && l.kind == RADIO);
                known.then(|| s.stations.iter().filter(|x| x.library == library).map(|x| x.id).collect())
            })
            .ok_or_else(|| Fail::new(404, "choose a radio library"))?;
        if self.checking.load(Ordering::SeqCst) {
            return Err(Fail::new(409, "the stations are being checked already"));
        }
        let (app, host, library) = (self.clone(), host.clone(), library.to_owned());
        Ok(tokio::spawn(async move {
            if !app.check_stations(&ids, &|m| eprintln!("wittyradio: {m}")).await {
                return;
            }
            if let Err(e) = app.sync(&host, &library).await {
                eprintln!("wittyradio: the radio library can't be put on the server: {}", e.message);
            }
        }))
    }

    fn need_directory(settings: &Settings) -> Res<()> {
        if settings.directory { Ok(()) } else { Err(Fail::new(403, "the station directory is turned off in the module's settings")) }
    }

    /// Searches the directory, saying which stations a library already has.
    pub async fn directory_search(
        &self,
        settings: &Settings,
        q: directory::Query,
        library: &str,
    ) -> Res<Vec<(directory::DirStation, bool)>> {
        Self::need_directory(settings)?;
        let found = self.directory.search(q).await?;
        let have = self.store.read(|s| s.radio_addresses(library));
        Ok(found
            .into_iter()
            .map(|d| {
                let added = have.contains(&d.id) || have.contains(&d.url);
                (d, added)
            })
            .collect())
    }

    /// What the directory can be browsed by.
    pub async fn directory_browse(&self, settings: &Settings) -> Res<directory::Facets> {
        Self::need_directory(settings)?;
        Ok(self.directory.browse().await?)
    }

    /// Adds a station by its directory id. The details are read from the directory here, never
    /// taken from the person.
    pub async fn add_from_directory(&self, host: &HostClient, settings: &Settings, library: &str, id: &str) -> Res<i64> {
        Self::need_directory(settings)?;
        self.library_of_kind(library, RADIO)?;
        let found = self.directory.by_id(&[id.to_owned()]).await?;
        let st = found.into_iter().next().ok_or_else(|| bad("that station is no longer in the directory, or its address can't be used"))?;
        let nid = self.store.with(|s| s.save_directory_station(library, &st, now()));
        // Counted once, when a station is added; what anyone listens to afterwards isn't reported.
        drop(self.directory.click(&st.id));
        self.sync(host, library).await?;
        Ok(nid)
    }

    /// Finds a station added by address in the directory, and fills in what it knows. The address is
    /// sent only when it can't be someone's private one: a query string or sign-in in it may be a key.
    pub async fn look_up(&self, host: &HostClient, settings: &Settings, id: i64) -> Res<()> {
        Self::need_directory(settings)?;
        let (url, library) =
            self.store.read(|s| s.station(id).map(|x| (x.url.clone(), x.library.clone()))).ok_or_else(|| Fail::new(404, "not found"))?;
        let parsed = url::Url::parse(&url).map_err(|_| bad("this station's address can't be used"))?;
        if !parsed.username().is_empty() || parsed.password().is_some() || parsed.query().is_some() {
            return Err(bad("this station's address may hold a private key, so it isn't sent to the directory"));
        }
        let found = self.directory.by_url(&url).await?;
        let st = found.into_iter().next().ok_or_else(|| Fail::new(404, "the directory doesn't know this address"))?;
        self.store.with(|s| {
            if let Some(x) = s.station_mut(id) {
                if x.poster.is_empty() {
                    x.poster.clone_from(&st.logo);
                }
                if !st.tags.is_empty() {
                    x.genres.clone_from(&st.tags);
                }
            }
            s.save_directory_meta(id, &st, now());
        });
        self.sync(host, &library).await
    }

    /// Reads again the stations that came from the directory, in small batches with a pause between
    /// them, a little at a time on low-end machines.
    pub async fn refresh_from_directory(&self) -> Result<(), DirError> {
        let due = self.store.read(|s| s.directory_due(now()));
        let batches: Vec<&[(i64, String)]> = due.chunks(DIR_BATCH).collect();
        for (n, batch) in batches.iter().enumerate() {
            let ids: Vec<String> = batch.iter().map(|d| d.1.clone()).collect();
            let found = self.directory.by_id(&ids).await?; // try again next time
            let at = now();
            self.store.with(|s| {
                for (item, source_id) in *batch {
                    match found.iter().find(|f| f.id == source_id.to_ascii_lowercase()) {
                        Some(st) => s.apply_directory_refresh(*item, st, at),
                        None => {
                            if let Some(x) = s.station_mut(*item) {
                                (x.dir_gone, x.dir_checked) = (true, at);
                            }
                        }
                    }
                }
            });
            if n + 1 < batches.len() {
                tokio::time::sleep(self.tuning.pause).await;
            }
        }
        Ok(())
    }

    /// The quiet background work, run a few times a day: details from the directory (unless turned
    /// off), and checks on stations if the owner turned those on. Then the libraries are put again.
    pub async fn refresh_radio(&self, host: &HostClient, settings: &Settings) {
        if settings.directory
            && let Err(e) = self.refresh_from_directory().await
        {
            eprintln!("wittyradio: radio directory refresh failed: {e}");
        }
        if settings.checks {
            let due = self.store.read(|s| s.stations_due(now()));
            if !due.is_empty() {
                self.check_stations(&due, &|m| eprintln!("wittyradio: {m}")).await;
            }
        }
        let libs: Vec<String> = self.store.read(|s| s.libraries.iter().filter(|l| l.kind == RADIO).map(|l| l.id.clone()).collect());
        for l in libs {
            if let Err(e) = self.sync(host, &l).await {
                eprintln!("wittyradio: the radio library can't be put on the server: {}", e.message);
            }
        }
    }

    /// Looks for a show to follow, with the keys of the open index when an administrator gave them.
    pub async fn find_shows(&self, words: &str, keys: Option<(&str, &str)>) -> Res<Vec<(crate::podcast_search::Hit, bool)>> {
        let found = crate::podcast_search::search(&self.client, self.tuning.search, words, keys, now()).await?;
        let followed: Vec<String> =
            self.store.read(|s| s.podcasts.iter().filter(|p| !p.unfollowed).map(|p| p.url.trim().to_ascii_lowercase()).collect());
        Ok(found
            .into_iter()
            .map(|h| {
                let on = followed.contains(&h.feed.trim().to_ascii_lowercase());
                (h, on)
            })
            .collect())
    }
}
