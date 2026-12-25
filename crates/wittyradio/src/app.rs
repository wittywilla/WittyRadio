// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! What the module does: follows shows and reads their feeds, keeps stations and asks after them,
//! and keeps the server's libraries as they are. Each library on the server is held by the module;
//! every change ends with the library's items put again.

use crate::{
    directory::{self, DirError, Directory},
    fail::{Fail, Res},
    feed,
    library::{self, Kept, PODCASTS, RADIO},
    net::Client,
    opml, playlist,
    relay::Live,
    settings::Settings,
    store::{BadInput, DIR_BATCH, Episode, Lib, Podcast, Station, Store, now},
    stream::{self, StationError, Times},
    text::{clean, safe_name},
};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use witty::{HostClient, host::LibraryRename};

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
    /// The downloads people asked for: waiting or running, or why one failed.
    pub(crate) downloads: Mutex<HashMap<(i64, String), Download>>,
    /// One download at a time: two would fight for the disk and the line.
    turn: tokio::sync::Mutex<()>,
    /// One library is looked for or made at a time: two commands at once would make two.
    making: tokio::sync::Mutex<()>,
    import: Mutex<Import>,
    /// Feed addresses typed into the search box, by who typed them, for the form that takes them.
    typed: Mutex<HashMap<String, String>>,
}

/// A download somebody asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Download {
    /// It waits its turn or is being fetched.
    Running,
    /// Why it stopped, in plain words.
    Failed(String),
}

/// Shows that are being added from a file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Import {
    /// How many are still to be read.
    pub left: usize,
    /// The ones whose feeds couldn't be.
    pub failed: Vec<String>,
}

/// How many imported shows are put on the server together.
const SHOWS_AT_ONCE: usize = 10;
/// The most failed downloads that are remembered.
const MOST_FAILED: usize = 200;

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
        Arc::new(Self {
            store,
            client,
            directory: Arc::new(directory),
            tuning,
            live: Live::default(),
            checking: AtomicBool::new(false),
            downloads: Mutex::default(),
            turn: tokio::sync::Mutex::default(),
            making: tokio::sync::Mutex::default(),
            import: Mutex::default(),
            typed: Mutex::default(),
        })
    }

    /// Whether anything is going on that nobody is waiting for.
    pub fn busy(&self) -> bool {
        self.checking.load(Ordering::SeqCst)
            || self.live.listening()
            || self.importing().left > 0
            || self.fetching().values().any(|d| *d == Download::Running)
    }

    fn fetching(&self) -> std::sync::MutexGuard<'_, HashMap<(i64, String), Download>> {
        self.downloads.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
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
        // Its downloaded files are the module's to take away: the server only forgets the items.
        let shows: Vec<i64> = self.store.read(|s| s.podcasts.iter().filter(|p| p.library == id).map(|p| p.id).collect());
        for show in shows {
            for e in self.store.episodes(show).into_iter().filter(|e| !e.kept.is_empty()) {
                library::drop_file(host, id, &e.kept).await?;
                self.store.change_episode(show, &e.hash, |x| x.kept.clear());
            }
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

    /// The library a command names, or the first of that kind. When the module knows none, it is the one the
    /// server has, or a new one: a person who follows a show needn't first make a library.
    pub async fn library_or_make(&self, host: &HostClient, kind: &str, given: &str) -> Res<String> {
        let given = given.trim();
        if !given.is_empty() {
            return self.library_of_kind(given, kind).map(|l| l.id);
        }
        let first = || self.store.read(|s| s.libraries.iter().find(|l| l.kind == kind).map(|l| l.id.clone()));
        if let Some(id) = first() {
            return Ok(id);
        }
        let _one = self.making.lock().await;
        if let Some(id) = first() {
            return Ok(id);
        }
        let there: Vec<_> = host.list_libraries().await?.libraries.into_iter().filter(|l| l.kind == kind).collect();
        // One this module holds and has no note of any more: the server lets only its holder name it.
        for l in &there {
            if host.rename_library(&l.id, &LibraryRename { name: l.name.clone() }).await.is_ok() {
                let lib = Lib { id: l.id.clone(), kind: kind.into(), name: l.name.clone(), read_only: false };
                self.store.with(|s| s.libraries.push(lib));
                return Ok(l.id.clone());
            }
        }
        // An empty one an administrator made is filled, whatever it is called: the server gives it to
        // the module that asks for a library of its name.
        let usual = if kind == PODCASTS { "Podcasts" } else { "Radio" };
        let name = there.iter().find(|l| l.item_count == 0 && l.paths.is_empty()).map_or(usual, |l| &l.name);
        Ok(self.add_library(host, name, kind).await?.id)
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
        let id = self.follow(library, url).await?;
        self.sync(host, library).await?;
        Ok(id)
    }

    /// Reads a feed and keeps its show; the library's items are the caller's to put. A show that
    /// was followed before, and whose downloads stayed, is followed again.
    async fn follow(&self, library: &str, url: &str) -> Res<i64> {
        let url = url.trim().to_owned();
        let feed = feed::fetch(&self.client, &url).await.map_err(bad)?;
        let made = self.store.with(|s| {
            if let Some(p) = s.podcasts.iter_mut().find(|p| p.library == library && p.url == url) {
                return std::mem::take(&mut p.unfollowed).then_some(p.id);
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
            match eps.iter().rposition(|e| !e.downloaded()) {
                Some(i) => drop(eps.remove(i)),
                None => break,
            }
        }
        self.store.set_episodes(id, &eps);
        added
    }

    /// Changes how many of a show's newest episodes are downloaded, 0 to 50, and whether one that
    /// is no longer among them goes again.
    pub fn update_podcast(&self, id: i64, auto_download: Option<i64>, tidy: Option<bool>) -> Res<()> {
        self.store
            .with(|s| {
                let p = s.podcasts.iter_mut().find(|p| p.id == id)?;
                if let Some(n) = auto_download {
                    p.auto_download = n.clamp(0, 50);
                }
                if let Some(t) = tidy {
                    p.tidy = t;
                }
                Some(())
            })
            .ok_or_else(|| Fail::new(404, "no such podcast"))
    }

    /// Follows a show again whose downloads were kept when it was let go.
    pub async fn follow_again(&self, host: &HostClient, id: i64) -> Res<()> {
        let (url, library) = self
            .store
            .read(|s| s.podcast(id).map(|p| (p.url.clone(), p.library.clone())))
            .ok_or_else(|| Fail::new(404, "no such podcast"))?;
        self.follow(&library, &url).await?;
        self.sync(host, &library).await
    }

    /// Reads one feed again, without downloading anything: somebody waits for the answer.
    pub async fn read_podcast(&self, host: &HostClient, id: i64) -> Res<()> {
        let (url, library) = self.followed(id)?;
        let feed = feed::fetch(&self.client, &url).await.map_err(|e| Fail::new(502, e))?;
        self.apply_feed(id, &feed);
        self.sync(host, &library).await
    }

    fn followed(&self, id: i64) -> Res<(String, String)> {
        self.store
            .read(|s| s.podcast(id).filter(|p| !p.unfollowed).map(|p| (p.url.clone(), p.library.clone())))
            .ok_or_else(|| Fail::new(404, "no such podcast"))
    }

    /// Reads one feed again, and keeps its newest episodes on disk when it says so.
    pub async fn refresh_podcast(&self, host: &HostClient, id: i64) -> Res<()> {
        let (url, library) = self.followed(id)?;
        let feed = feed::fetch(&self.client, &url).await.map_err(|e| Fail::new(502, e))?;
        self.apply_feed(id, &feed);
        self.auto_download(host, id).await;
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
        let kept: Vec<Episode> = self.store.episodes(id).into_iter().filter(Episode::downloaded).collect();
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

    /// Keeps the newest episodes of a show on disk, as many as it asks for, and takes away the ones
    /// that were downloaded that way before, when it says so. One somebody asked for always stays.
    pub async fn auto_download(&self, host: &HostClient, id: i64) {
        let Some((n, tidy)) = self.store.read(|s| s.podcast(id).map(|p| (p.auto_download, p.tidy))).filter(|(n, _)| *n > 0) else {
            return;
        };
        let mut eps = self.store.episodes(id);
        eps.sort_by(|a, b| b.published.cmp(&a.published));
        let n = usize::try_from(n).unwrap_or(0);
        let mut all = true;
        for e in eps.iter().take(n).filter(|e| !e.downloaded()) {
            match self.download(host, id, &e.hash).await {
                Ok(()) => drop(self.store.change_episode(id, &e.hash, |e| e.auto = true)),
                Err(f) => {
                    all = false;
                    eprintln!("wittyradio: an episode wasn't downloaded: {}", f.message);
                }
            }
        }
        // Nothing goes while its replacement hasn't come.
        if tidy && all {
            for e in eps.iter().skip(n).filter(|e| e.auto && e.downloaded()) {
                if let Err(f) = self.remove_files(host, id, &e.hash).await {
                    eprintln!("wittyradio: an old episode couldn't be removed: {}", f.message);
                }
            }
        }
    }

    /// The show and its library, when an episode of it can be downloaded.
    fn keeps(&self, podcast: i64, hash: &str) -> Res<(Podcast, Lib, Episode)> {
        let (p, lib) = self
            .store
            .read(|s| s.podcast(podcast).and_then(|p| s.library(&p.library).map(|l| (p.clone(), l.clone()))))
            .ok_or_else(|| Fail::new(404, "no such podcast"))?;
        if lib.read_only {
            return Err(Fail::new(403, "this library is read-only, so it keeps no downloaded episodes"));
        }
        let e = self.store.episodes(podcast).into_iter().find(|e| e.hash == hash).ok_or_else(|| Fail::new(404, "no such episode"))?;
        Ok((p, lib, e))
    }

    /// Downloads an episode in the background: it can take minutes, and the person who asked
    /// needn't wait. The episode says how it goes.
    pub fn start_download(self: &Arc<Self>, host: &HostClient, podcast: i64, hash: &str) -> Res<Option<tokio::task::JoinHandle<()>>> {
        let (p, _, e) = self.keeps(podcast, hash)?;
        if e.downloaded() {
            return Ok(None);
        }
        let key = (podcast, hash.to_owned());
        {
            let mut all = self.fetching();
            if all.get(&key) == Some(&Download::Running) {
                return Ok(None);
            }
            if all.len() >= MOST_FAILED {
                all.retain(|_, d| *d == Download::Running);
            }
            all.insert(key.clone(), Download::Running);
        }
        let (app, host) = (self.clone(), host.clone());
        Ok(Some(tokio::spawn(async move {
            let r = app.download(&host, key.0, &key.1).await;
            if let Err(f) = &r {
                eprintln!("wittyradio: an episode wasn't downloaded: {}", f.message);
            }
            match r {
                Ok(()) => drop(app.fetching().remove(&key)),
                Err(f) => drop(app.fetching().insert(key, Download::Failed(f.message))),
            }
            if let Err(f) = app.sync(&host, &p.library).await {
                eprintln!("wittyradio: the library can't be put on the server: {}", f.message);
            }
        })))
    }

    /// How the download of an episode is going, when somebody asked for one.
    pub fn download_of(&self, podcast: i64, hash: &str) -> Option<Download> {
        self.fetching().get(&(podcast, hash.to_owned())).cloned()
    }

    /// Saves an episode in the folder of its library. An explicit one stays in the module's own
    /// folder, where only the module's relay plays it from: a file of the library's can't carry a
    /// rating, so a limited profile would see it. It never replaces a file that is there, and says
    /// no before anything is written when the library keeps none.
    pub async fn download(&self, host: &HostClient, podcast: i64, hash: &str) -> Res<()> {
        let _turn = self.turn.lock().await;
        let (p, lib, e) = self.keeps(podcast, hash)?;
        if !e.kept.is_empty() || (!e.file.is_empty() && self.store.dir().join(&e.file).is_file()) {
            return Ok(());
        }
        let keep = self.tuning.keep_free;
        if fs4::available_space(self.store.dir()).is_ok_and(|n| n < keep) {
            return Err(Fail::new(507, "the disk is nearly full"));
        }
        let (part, size) = tokio::time::timeout(MAX_DOWNLOAD_TIME, self.fetch_to(&e, &self.store.parts(), keep))
            .await
            .map_err(|_| Fail::new(502, "the download took too long"))??;
        let name = format!("{}{}", safe_name(format!("{} {}", e.published, e.title).trim()), extension(&e.enclosure, &e.codec));
        let put = self.put_away(host, &p, &lib, &e, &name, &part).await;
        // Whatever became of it, nothing half done is left behind.
        drop(tokio::fs::remove_file(&part).await);
        let (file, kept) = put?;
        let there = self.store.change_episode(podcast, hash, |x| {
            x.size = i64::try_from(size).unwrap_or(i64::MAX);
            x.auto = false;
            (x.file, x.kept) = (file.clone(), kept.clone());
        });
        if !there {
            // The show went while its episode came.
            if !kept.is_empty() {
                library::drop_file(host, &lib.id, &kept).await?;
            }
            if !file.is_empty() {
                drop(tokio::fs::remove_file(self.store.dir().join(&file)).await);
            }
        } else if !kept.is_empty() {
            // The episode's item takes the file.
            self.sync(host, &lib.id).await?;
        }
        Ok(())
    }

    /// Moves a fetched episode to where it is kept: the module's own file, the library's, and the
    /// library's item of it.
    async fn put_away(&self, host: &HostClient, p: &Podcast, lib: &Lib, e: &Episode, name: &str, part: &Path) -> Res<(String, String)> {
        if !e.explicit
            && let Kept::Library(path) = library::keep_file(host, &lib.id, &Store::show_folder(&p.title), name, part).await?
        {
            return Ok((String::new(), path));
        }
        let dir = self.store.downloads(&p.title);
        tokio::fs::create_dir_all(&dir).await.map_err(|_| Fail::new(500, "the folder for episodes can't be made"))?;
        // A feed chooses the name: it must not replace a file already there.
        let to = free_name(&dir.join(name));
        tokio::fs::rename(part, &to).await.map_err(|_| Fail::new(500, "the episode can't be kept"))?;
        let rel = to
            .strip_prefix(self.store.dir())
            .map_or_else(|_| to.to_string_lossy().into_owned(), |r| r.to_string_lossy().replace('\\', "/"));
        Ok((rel, String::new()))
    }

    /// Fetches an episode into a file of its own that nothing else reads yet: where, and how long.
    async fn fetch_to(&self, e: &Episode, dir: &Path, keep: u64) -> Res<(PathBuf, u64)> {
        use tokio::io::AsyncWriteExt;
        let mut res =
            self.client.get(&e.enclosure, &[("User-Agent", feed::USER_AGENT)]).await.map_err(|err| Fail::new(502, err.to_string()))?;
        if res.status != 200 {
            return Err(Fail::new(502, format!("download failed: {}", res.status)));
        }
        // A sign-in page or an apology isn't an episode, whatever the feed calls it.
        let ct = res.header("content-type").to_ascii_lowercase();
        if ct.starts_with("text/") || ct.contains("json") || ct.contains("xhtml") {
            return Err(Fail::new(502, "the show's server sent a page, not sound"));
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
        match result {
            Ok(total) => Ok((tmp, total)),
            Err(f) => {
                drop(tokio::fs::remove_file(&tmp).await);
                Err(f)
            }
        }
    }

    /// Takes an episode's file away, wherever it is. The episode stays, to stream.
    async fn remove_files(&self, host: &HostClient, podcast: i64, hash: &str) -> Res<()> {
        let library =
            self.store.read(|s| s.podcast(podcast).map(|p| p.library.clone())).ok_or_else(|| Fail::new(404, "no such podcast"))?;
        let e = self.store.episodes(podcast).into_iter().find(|e| e.hash == hash).ok_or_else(|| Fail::new(404, "no such episode"))?;
        if !e.kept.is_empty() {
            // The item lets go of the file first, so it keeps its id and its history when the file goes.
            self.store.change_episode(podcast, hash, |x| x.kept.clear());
            let gone = match self.sync(host, &library).await {
                Ok(()) => library::drop_file(host, &library, &e.kept).await,
                Err(f) => Err(f),
            };
            if let Err(f) = gone {
                self.store.change_episode(podcast, hash, |x| x.kept.clone_from(&e.kept));
                return Err(f);
            }
        }
        if !e.file.is_empty() {
            let path = self.store.dir().join(&e.file);
            match tokio::fs::remove_file(&path).await {
                Err(err) if err.kind() != std::io::ErrorKind::NotFound => return Err(Fail::new(500, "the file can't be removed")),
                _ => {}
            }
            // Its show's folder goes with its last file; one that still has files stays.
            if let Some(dir) = path.parent() {
                drop(tokio::fs::remove_dir(dir).await);
            }
        }
        self.store.change_episode(podcast, hash, |x| {
            (x.file, x.kept) = Default::default();
            (x.size, x.auto) = (0, false);
        });
        Ok(())
    }

    /// Removes a downloaded episode's file. One of a show that is no longer followed goes with it,
    /// for nothing else keeps it here.
    pub async fn remove_download(&self, host: &HostClient, podcast: i64, hash: &str) -> Res<()> {
        self.remove_files(host, podcast, hash).await?;
        self.fetching().remove(&(podcast, hash.to_owned()));
        let (library, unfollowed) = self
            .store
            .read(|s| s.podcast(podcast).map(|p| (p.library.clone(), p.unfollowed)))
            .ok_or_else(|| Fail::new(404, "no such podcast"))?;
        if unfollowed {
            let left: Vec<Episode> = self.store.episodes(podcast).into_iter().filter(Episode::downloaded).collect();
            if left.is_empty() {
                self.store.drop_episodes(podcast);
                self.store.with(|s| s.podcasts.retain(|p| p.id != podcast));
            } else {
                self.store.set_episodes(podcast, &left);
            }
        }
        self.sync(host, &library).await
    }

    /// Follows the shows of an OPML file, passing over those already followed: how many there are
    /// to add. Their feeds are read in the background, one after another, for there can be hundreds.
    pub fn import_shows(self: &Arc<Self>, host: &HostClient, library: &str, text: &str) -> Res<(usize, tokio::task::JoinHandle<()>)> {
        self.library_of_kind(library, PODCASTS)?;
        let found = opml::read(text).map_err(bad)?;
        if found.is_empty() {
            return Err(bad("No shows were found in that file."));
        }
        let have: HashSet<String> =
            self.store.read(|s| s.podcasts.iter().filter(|p| p.library == library && !p.unfollowed).map(|p| p.url.clone()).collect());
        let new: Vec<opml::Outline> = found.into_iter().filter(|o| !have.contains(&o.feed)).collect();
        let n = new.len();
        {
            let mut i = self.importing();
            if i.left > 0 {
                return Err(Fail::new(409, "shows are being added already"));
            }
            *i = Import { left: n, failed: Vec::new() };
        }
        let (app, host, library) = (self.clone(), host.clone(), library.to_owned());
        let task = tokio::spawn(async move {
            for (i, o) in new.into_iter().enumerate() {
                let r = app.follow(&library, &o.feed).await;
                {
                    let mut now = app.importing();
                    now.left = now.left.saturating_sub(1);
                    if r.is_err() {
                        now.failed.push(if o.title.is_empty() { "a show without a name".to_owned() } else { o.title });
                    }
                }
                // The library fills as the feeds come, without being put again for every one.
                if (i % SHOWS_AT_ONCE == SHOWS_AT_ONCE - 1 || i + 1 == n)
                    && let Err(f) = app.sync(&host, &library).await
                {
                    eprintln!("wittyradio: the library can't be put on the server: {}", f.message);
                }
            }
        });
        Ok((n, task))
    }

    fn importing(&self) -> std::sync::MutexGuard<'_, Import> {
        self.import.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// An administrator has seen what an import left out.
    pub fn import_seen(&self) {
        self.importing().failed.clear();
    }

    fn typed_by(&self) -> std::sync::MutexGuard<'_, HashMap<String, String>> {
        self.typed.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Keeps a feed address somebody typed into the search box, in memory alone.
    pub fn remember_typed(&self, person: &str, url: &str) {
        self.typed_by().insert(person.to_owned(), url.chars().take(2000).collect());
    }

    /// The address this person typed, for the form that takes it.
    pub fn typed(&self, person: &str) -> String {
        self.typed_by().get(person).cloned().unwrap_or_default()
    }

    /// The address has done its work.
    pub fn forget_typed(&self, person: &str) {
        self.typed_by().remove(person);
    }

    /// How the last import is going.
    pub fn import_state(&self) -> Import {
        self.importing().clone()
    }

    /// The shows followed, as an OPML file any podcast app reads. Their feeds' addresses are in it,
    /// so it is an administrator's alone.
    pub fn export_shows(&self) -> String {
        opml::write(&self.store.read(|s| {
            s.podcasts
                .iter()
                .filter(|p| !p.unfollowed)
                .map(|p| opml::Outline { title: p.title.clone(), feed: p.url.clone() })
                .collect::<Vec<_>>()
        }))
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

    /// Reads one station that came from the directory again, now.
    pub async fn update_from_directory(&self, host: &HostClient, settings: &Settings, id: i64) -> Res<()> {
        Self::need_directory(settings)?;
        let (source_id, library) = self
            .store
            .read(|s| s.station(id).map(|x| (x.source_id.clone(), x.library.clone())))
            .ok_or_else(|| Fail::new(404, "not found"))?;
        if source_id.is_empty() {
            return self.look_up(host, settings, id).await;
        }
        let found = self.directory.by_id(&[source_id]).await?;
        let Some(st) = found.into_iter().next() else {
            self.store.with(|s| {
                if let Some(x) = s.station_mut(id) {
                    (x.dir_gone, x.dir_checked) = (true, now());
                }
            });
            return Err(Fail::new(404, "the directory no longer lists this station"));
        };
        self.store.with(|s| s.apply_directory_refresh(id, &st, now()));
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

    /// The station a person asks about, if they may see it: an administrator sees them all.
    pub async fn station_for(&self, admin: bool, me: &HostClient, id: i64) -> Res<Station> {
        let gone = || Fail::new(404, "This station can't be found.");
        let st = self.store.read(|s| s.station(id).cloned()).ok_or_else(gone)?;
        if admin || library::sees_any(me, std::slice::from_ref(&st.item)).await { Ok(st) } else { Err(gone()) }
    }

    /// The episode a person asks about, if they may see it. What an administrator may do to a show
    /// is asked elsewhere: here only what the server lets anyone play counts, for them too.
    pub async fn episode_for(&self, me: &HostClient, podcast: i64, hash: &str) -> Res<(Podcast, Episode)> {
        let gone = || Fail::new(404, "This episode can't be found.");
        let p = self.store.read(|s| s.podcast(podcast).cloned()).ok_or_else(gone)?;
        let e = self.store.episodes(podcast).into_iter().find(|e| e.hash == hash).ok_or_else(gone)?;
        let there = !e.item.is_empty() && library::sees_any(me, std::slice::from_ref(&e.item)).await;
        if there { Ok((p, e)) } else { Err(gone()) }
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
