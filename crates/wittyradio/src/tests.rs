// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The module against stations, feeds and a directory that are made up and served on this machine,
//! and a fake host that keeps libraries as the real one would: nothing leaves this machine, and
//! nothing is played.

use crate::{
    app::{App, Tuning},
    directory::Directory,
    fail::Fail,
    library::{self, Hosts, PODCASTS, RADIO},
    net::Client,
    relay,
    settings::{Settings, Who},
    sources,
    store::Store,
    stream::Times,
    testkit::{DIR_A, DIR_B, DIR_C, FakeDirectory, serve},
};
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{HeaderMap, StatusCode, Uri, header},
    response::Response,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use witty::{
    HostClient, Problem, host,
    host::HostApi,
    module::SourceRequest,
    rt::{self, Caller, Http},
    socket,
};

const SHOW: &str = include_str!("../../../tests/fixtures/show.xml");
const LIVE: &str = include_str!("../../../tests/fixtures/live.m3u8");

#[derive(Default)]
struct World {
    libraries: Vec<host::Library>,
    /// The libraries this module holds; the others are an administrator's.
    held: Vec<String>,
    items: Vec<host::Item>,
    pictures: BTreeMap<String, usize>,
    history: Vec<(String, String)>,
    /// What each person has heard of an item: how far, and whether to the end.
    heard: BTreeMap<(String, String), (f64, bool)>,
    /// Who likes what, by the token they ask with.
    likes: Vec<(String, String)>,
    /// The paths and people of the tickets given.
    tickets: Vec<(String, Option<String>)>,
    /// The libraries the "kid" may not open.
    closed: Vec<String>,
    /// Whether a module may write into a library's folder here.
    keeps_files: bool,
    /// The files written there, by library and path, and their sizes.
    files: BTreeMap<(String, String), usize>,
    next: u32,
}

struct Fake(Arc<Mutex<World>>);

impl Fake {
    fn world(&self) -> std::sync::MutexGuard<'_, World> {
        self.0.lock().unwrap()
    }
}

/// What the fake server lets a person see: a "kid" sees nothing that is rated for grown-ups or is in
/// a library they may not open.
fn allowed(w: &World, token: &str, i: &host::Item) -> bool {
    token != "kid" || !(i.fields.contains_key("wittyradio.contentRating") || w.closed.contains(&i.library))
}

impl HostApi for Fake {
    type Ctx = String;
    async fn create_library(&self, _: String, b: host::LibraryNew) -> Result<host::Library, Problem> {
        let mut w = self.world();
        // An empty one of this name that nobody holds is given, not doubled, as the server does.
        let free = |l: &&host::Library| l.name == b.name && l.kind == b.kind && !w.held.contains(&l.id);
        if let Some(l) = w.libraries.iter().find(free).filter(|l| l.item_count == 0).cloned() {
            w.held.push(l.id.clone());
            return Ok(l);
        }
        w.next += 1;
        let l = host::Library { id: format!("L{}", w.next), name: b.name, kind: b.kind, ..Default::default() };
        w.libraries.push(l.clone());
        w.held.push(l.id.clone());
        Ok(l)
    }
    async fn rename_library(&self, _: String, id: String, b: host::LibraryRename) -> Result<host::Library, Problem> {
        let mut w = self.world();
        if !w.held.contains(&id) {
            return Err(Problem::not_answered("a library of someone else's"));
        }
        let l = w.libraries.iter_mut().find(|l| l.id == id).ok_or_else(|| Problem::not_answered("none"))?;
        l.name = b.name;
        Ok(l.clone())
    }
    async fn delete_library(&self, _: String, id: String) -> Result<(), Problem> {
        let mut w = self.world();
        w.libraries.retain(|l| l.id != id);
        w.items.retain(|i| i.library != id);
        Ok(())
    }
    async fn list_libraries(&self, _: String) -> Result<host::Libraries, Problem> {
        Ok(host::Libraries { libraries: self.world().libraries.clone() })
    }
    async fn put_library_items(&self, _: String, id: String, entries: host::LibraryEntries) -> Result<host::LibraryItemIds, Problem> {
        let mut w = self.world();
        let old: Vec<host::Item> = w.items.iter().filter(|i| i.library == id).cloned().collect();
        // The items of written files aren't part of the set.
        w.items.retain(|i| i.library != id || !i.files.is_empty());
        let mut ids = Vec::new();
        for e in entries {
            // The same path is the same item.
            let was = old.iter().find(|i| i.fields.get("path").and_then(Value::as_str) == Some(&e.path));
            let item_id = was.map_or_else(
                || {
                    w.next += 1;
                    format!("I{}", w.next)
                },
                |i| i.id.clone(),
            );
            let mut fields = e.fields.clone();
            fields.insert("path".into(), e.path.clone().into());
            w.items.push(host::Item {
                id: item_id.clone(),
                library: id.clone(),
                kind: e.kind,
                title: e.title,
                fields,
                tags: e.tags,
                ..host::Item::default()
            });
            ids.push(host::LibraryItemId { path: e.path, id: item_id });
        }
        Ok(ids)
    }
    async fn put_item_picture(
        &self,
        _: String,
        _h: axum::http::HeaderMap,
        id: String,
        _kind: String,
        _data: Vec<u8>,
    ) -> Result<host::PictureMade, Problem> {
        let mut w = self.world();
        *w.pictures.entry(id.clone()).or_default() += 1;
        Ok(host::PictureMade { id: format!("{}", 5000 + w.pictures.len()) })
    }
    async fn delete_item_picture(&self, _: String, id: String, _kind: String) -> Result<(), Problem> {
        self.world().pictures.remove(&id);
        Ok(())
    }
    async fn put_history(&self, _: String, item: String, b: host::HistoryPut) -> Result<(), Problem> {
        let mut w = self.world();
        w.heard.insert((item.clone(), b.person.clone()), (b.position.unwrap_or(0.0), b.done.unwrap_or(false)));
        w.history.push((item, b.person));
        Ok(())
    }
    async fn put_item_reaction(&self, token: String, item: String, b: host::ItemReaction) -> Result<(), Problem> {
        let mut w = self.world();
        w.likes.retain(|l| *l != (token.clone(), item.clone()));
        if b.value == 1 {
            w.likes.push((token, item));
        }
        Ok(())
    }
    async fn create_ticket(&self, _: String, b: host::TicketRequest) -> Result<host::RouteTicket, Problem> {
        self.world().tickets.push((b.path, b.person));
        Ok(host::RouteTicket { ticket: "t1".into(), query: "ticket=t1".into() })
    }
    async fn put_library_file(
        &self,
        _: String,
        _h: axum::http::HeaderMap,
        id: String,
        path: String,
        _q: host::PutLibraryFileParams,
        data: Body,
    ) -> Result<(u16, host::LibraryFileWritten), Problem> {
        let bytes = to_bytes(data, 1 << 20).await.map_err(|_| Problem::mismatch("body"))?;
        let mut w = self.world();
        if !w.keeps_files {
            return Err(Problem::not_answered("putLibraryFile"));
        }
        if w.files.contains_key(&(id.clone(), path.clone())) {
            return Err(Problem::new(409, "WM4043", "There already", ""));
        }
        w.files.insert((id.clone(), path.clone()), bytes.len());
        w.next += 1;
        let name = path.rsplit('/').next().unwrap().to_owned();
        let file = host::ItemFile { index: 0, name: name.clone(), path: name.clone(), size: 20, ..host::ItemFile::default() };
        let item = host::Item {
            id: format!("I{}", w.next),
            library: id,
            kind: "audio".into(),
            title: name,
            files: vec![file],
            ..host::Item::default()
        };
        w.items.push(item.clone());
        Ok((201, host::LibraryFileWritten { item: Some(item), pending: None }))
    }
    async fn delete_library_file(&self, _: String, id: String, path: String) -> Result<(), Problem> {
        let mut w = self.world();
        w.files.remove(&(id.clone(), path.clone())).ok_or_else(|| Problem::new(404, "WM4001", "Not found", ""))?;
        let name = path.rsplit('/').next().unwrap().to_owned();
        w.items.retain(|i| i.library != id || i.files.first().is_none_or(|f| f.name != name));
        Ok(())
    }
    async fn list_items(&self, token: String, q: host::ListItemsParams) -> Result<host::ItemPage, Problem> {
        let w = self.world();
        let ids: Option<Vec<&str>> = q.ids.as_deref().map(|s| s.split(',').collect());
        let items = w
            .items
            .iter()
            .filter(|i| q.library.as_ref().is_none_or(|l| *l == i.library))
            .filter(|i| ids.as_ref().is_none_or(|ids| ids.contains(&i.id.as_str())))
            .filter(|i| allowed(&w, &token, i))
            .cloned()
            .map(|mut i| {
                // Only the person asked about: their own history, and only when it was asked for.
                if let Some(p) = q.watched_by.as_deref() {
                    let at = "2026-12-01T10:00:00Z".parse().unwrap();
                    if w.history.iter().any(|(item, who)| *item == i.id && who == p) {
                        let (far, done) = w.heard.get(&(i.id.clone(), p.to_owned())).copied().unwrap_or_default();
                        i.watched = vec![host::ItemWatched { person: p.to_owned(), done, position: Some(far), at: Some(at) }];
                    }
                }
                i.reaction = Some(i64::from(w.likes.contains(&(token.clone(), i.id.clone()))));
                i
            })
            .collect();
        Ok(host::ItemPage { items, next: None })
    }
    async fn get_item(&self, token: String, id: String, _: host::GetItemParams) -> Result<host::Item, Problem> {
        let w = self.world();
        w.items.iter().find(|i| i.id == id && allowed(&w, &token, i)).cloned().ok_or_else(|| Problem::not_answered("none"))
    }
}

struct Rig {
    app: Arc<App>,
    world: Arc<Mutex<World>>,
    admin: Hosts,
    kid: Hosts,
    dir: Arc<FakeDirectory>,
    _folder: tempfile::TempDir,
}

fn quick() -> Tuning {
    Tuning {
        fail_gap: -1,
        pause: Duration::from_millis(1),
        times: Times { open: Duration::from_secs(5), probe: Duration::from_secs(5) },
        keep_free: 0,
        search: crate::podcast_search::Where::default(),
    }
}

/// An app that may reach these servers of the test's own (and nothing else on this machine).
async fn setup(servers: &[SocketAddr], tuning: Tuning) -> Rig {
    setup_with(servers, tuning, None).await
}

/// The same, with a client of the test's own (such as the real one, which reaches no server of the test's).
async fn setup_with(servers: &[SocketAddr], tuning: Tuning, own: Option<Arc<Client>>) -> Rig {
    let folder = tempfile::tempdir().unwrap();
    let world = Arc::new(Mutex::new(World::default()));
    let at = socket::address(folder.path(), "host");
    let guard = |_: &'static _, p: &axum::http::request::Parts| {
        Ok(p.headers["authorization"].to_str().unwrap().trim_start_matches("Bearer ").to_owned())
    };
    tokio::spawn(axum::serve(socket::Listener::bind(&at).unwrap(), host::router(Arc::new(Fake(world.clone())), guard)).into_future());
    let mk = |t: &str| Hosts {
        module: HostClient(Caller::new(Http::new(&at), rt::bearer("module").unwrap())),
        me: HostClient(Caller::new(Http::new(&at), rt::bearer(t).unwrap())),
    };
    let dir = FakeDirectory::start().await;
    let mut allow = servers.to_vec();
    allow.push(dir.addr);
    let client = own.unwrap_or_else(|| Client::allowing(&allow));
    let directory = Directory::new(client.clone(), vec![format!("http://{}", dir.addr)]);
    let data = folder.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let app = App::new(Store::open(&data).unwrap(), client, directory, tuning);
    Rig { app, world, admin: mk("admin"), kid: mk("kid"), dir, _folder: folder }
}

fn admin() -> Who {
    Who { id: "1".into(), admin: true }
}
fn person() -> Who {
    Who { id: "2".into(), admin: false }
}

async fn body(r: Response) -> Vec<u8> {
    to_bytes(r.into_body(), 1 << 22).await.unwrap().to_vec()
}

fn code<T>(r: Result<T, Fail>) -> u16 {
    match r {
        Ok(_) => 200,
        Err(f) => f.status,
    }
}

fn audio(bytes: &'static [u8], ct: &'static str) -> Response {
    Response::builder().header(header::CONTENT_TYPE, ct).body(Body::from(bytes)).unwrap()
}

fn asked(params: &[(&str, Value)]) -> SourceRequest {
    SourceRequest { params: params.iter().map(|(k, v)| ((*k).to_owned(), v.clone())).collect(), ..SourceRequest::default() }
}

fn items_of(r: &Rig, library: &str) -> Vec<host::Item> {
    r.world.lock().unwrap().items.iter().filter(|i| i.library == library).cloned().collect()
}

/// A station server of made-up stations.
async fn stations() -> (SocketAddr, Arc<AtomicUsize>) {
    let private = Arc::new(AtomicUsize::new(0));
    let p = private.clone();
    let app = Router::new().fallback(move |uri: Uri, headers: HeaderMap| {
        let p = p.clone();
        async move {
            match uri.path() {
                "/audio" => audio(b"mp3 bytes", "audio/mpeg"),
                "/page" => audio(b"<script>alert(1)</script>", "text/html"),
                "/private" => {
                    p.fetch_add(1, Ordering::SeqCst);
                    audio(b"never", "audio/mpeg")
                }
                "/icy" => {
                    assert_eq!(headers.get("icy-metadata").and_then(|v| v.to_str().ok()), Some("1"), "metadata wasn't asked for");
                    let text = "StreamTitle='Some Band - A Made-Up Song';";
                    let n = text.len().div_ceil(16);
                    let mut block = vec![u8::try_from(n).unwrap()];
                    block.extend(text.as_bytes());
                    block.resize(1 + n * 16, 0);
                    let mut all = b"aaaa".to_vec();
                    all.extend(block);
                    all.extend(b"bbbb");
                    Response::builder()
                        .header(header::CONTENT_TYPE, "audio/mpeg")
                        .header("icy-metaint", "4")
                        .header("icy-name", "Fake <b>FM</b>")
                        .header("icy-genre", "Jazz")
                        .header("icy-br", "128,128")
                        .header("icy-url", "javascript:alert(1)")
                        .body(Body::from(all))
                        .unwrap()
                }
                "/live.m3u8" => audio(LIVE.as_bytes().to_vec().leak(), "application/vnd.apple.mpegurl"),
                "/nested.m3u8" => {
                    audio(b"#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=64000,CODECS=\"mp4a.40.2\"\nlive.m3u8\n", "application/x-mpegurl")
                }
                "/locked.m3u8" => {
                    audio(b"#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"key\"\n#EXTINF:6,\nseg1.aac\n", "application/vnd.apple.mpegurl")
                }
                "/seg1.aac" => audio(b"ID3\x03\x00\x00\x00\x00\x00\x15TIT2\x00\x00\x00\x0b\x00\x00\x00Track Name\x00AUDIO", "audio/aac"),
                "/sub/seg.ts" => audio(b"TS", "video/mp2t"),
                "/page.aac" => audio(b"<script>x</script>", "text/html"),
                _ => Response::builder().status(StatusCode::NOT_FOUND).body(Body::empty()).unwrap(),
            }
        }
    });
    (serve(app).await, private)
}

async fn radio(r: &Rig) -> String {
    r.app.add_library(&r.admin.module, "Radio", RADIO).await.unwrap().id
}

async fn station(r: &Rig, lib: &str, name: &str, url: &str) -> (i64, String) {
    let id = r.app.add_station(&r.admin.module, lib, name, url, "").await.unwrap();
    let item = r.app.store.read(|s| s.station(id).unwrap().item.clone());
    (id, item)
}

// ---------------------------------------------------------------------------
// LIB-084, LIB-086: stations and what is said about them
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_station_is_an_item_whose_address_stays_with_administrators() {
    let r = setup(&[], quick()).await;
    let lib = radio(&r).await;
    let (id, item) = station(&r, &lib, "Private", "https://x.example/s?key=SECRET").await;
    assert!(!item.is_empty());
    // No item, on the server where anyone could read it, says where the station is.
    for i in items_of(&r, &lib) {
        assert!(!serde_json::to_string(&i).unwrap().contains("SECRET"), "{i:?}");
        assert_eq!(i.kind, "radio");
        assert!(i.fields.get("path").and_then(Value::as_str).unwrap().starts_with("wittyradio://station/"));
    }
    let seen = |v: &[sources::StationView]| serde_json::to_string(v).unwrap();
    assert!(seen(&r.app.station_views(&admin(), &r.admin).await).contains("SECRET"));
    let theirs = seen(&r.app.station_views(&person(), &r.admin).await);
    assert!(theirs.contains("Private") && !theirs.contains("SECRET"), "{theirs}");
    // Rows of the screens hold none either, for anyone.
    let set = Settings::default();
    for who in [admin(), person()] {
        for name in [sources::STATIONS, sources::STATION, sources::ABOUT] {
            let rows = r.app.rows(&who, &set, &r.admin, name, &asked(&[("station", json!(id))])).await.unwrap();
            assert!(!serde_json::to_string(&rows).unwrap().contains("SECRET"), "{name}");
        }
    }
}

/// A server that runs `f` with its own address, so what it serves can point back at itself.
async fn serve_with(f: impl FnOnce(SocketAddr) -> Router) -> SocketAddr {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = l.local_addr().unwrap();
    let app = f(at);
    tokio::spawn(async move { drop(axum::serve(l, app).await) });
    at
}

const FILE: &[u8] = b"0123456789abcdefghij";

fn feed_of(base: &str, title: &str, items: &[(&str, bool)]) -> String {
    let mut out = format!(
        "<?xml version=\"1.0\"?><rss version=\"2.0\" xmlns:itunes=\"http://www.itunes.com/dtds/podcast-1.0.dtd\"><channel><title>{title}</title><description>Made up.</description>"
    );
    for (n, (guid, explicit)) in items.iter().enumerate() {
        out += &format!(
            "<item><title>{guid} episode</title><guid>{guid}</guid><pubDate>Mon, 0{} Mar 2026 08:00:00 +0000</pubDate><itunes:explicit>{explicit}</itunes:explicit><enclosure url=\"{base}/audio/{guid}.mp3\" type=\"audio/mpeg\" length=\"20\"/></item>",
            n + 1
        );
    }
    out + "</channel></rss>"
}

/// Shows and their audio, on this machine. `grown` makes the second feed read have one more episode.
async fn shows(grown: Arc<std::sync::atomic::AtomicBool>) -> SocketAddr {
    serve_with(|at| {
        let base = format!("http://{at}");
        Router::new().fallback(move |uri: Uri, headers: HeaderMap| {
            let (base, grown) = (base.clone(), grown.clone());
            async move {
                let xml = |t: String| audio(t.leak().as_bytes(), "application/rss+xml");
                match uri.path() {
                    "/feed.xml" => xml(SHOW.replace("{base}", &base)),
                    "/late.xml" => xml(feed_of(&base, "Late Show", &[("late-1", true)])),
                    "/story.xml" => xml(feed_of(&base, "Story Time", &[("story-1", false)])),
                    "/grow.xml" => {
                        let more: &[(&str, bool)] =
                            if grown.load(Ordering::SeqCst) { &[("g-1", false), ("g-2", false)] } else { &[("g-1", false)] };
                        xml(feed_of(&base, "Growing", more))
                    }
                    "/huge.xml" => Response::builder().body(Body::from(vec![b' '; 21 << 20])).unwrap(),
                    p if p.starts_with("/audio/") => {
                        let ct = if p.contains("two") { "text/html" } else { "audio/mpeg" };
                        match headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
                            Some("bytes=0-3") => Response::builder()
                                .status(206)
                                .header(header::CONTENT_TYPE, ct)
                                .header(header::CONTENT_RANGE, "bytes 0-3/20")
                                .header(header::ACCEPT_RANGES, "bytes")
                                .body(Body::from(&FILE[..4]))
                                .unwrap(),
                            _ => Response::builder().header(header::CONTENT_TYPE, ct).body(Body::from(FILE)).unwrap(),
                        }
                    }
                    "/cover.png" => audio(b"\x89PNG\r\n\x1a\nmade up", "image/png"),
                    _ => Response::builder().status(404).body(Body::empty()).unwrap(),
                }
            }
        })
    })
    .await
}

fn off() -> Arc<std::sync::atomic::AtomicBool> {
    Arc::new(std::sync::atomic::AtomicBool::new(false))
}

/// DOUBTFUL-PARITY 19: an administrator's empty library is filled, and no second one stands beside it.
#[tokio::test]
async fn a_library_that_is_there_is_used_and_none_is_made_beside_it() {
    let r = setup(&[], quick()).await;
    let h = &r.admin.module;
    let count = || r.world.lock().unwrap().libraries.len();
    let made = |id: &str, name: &str, items: i64| host::Library {
        id: id.into(),
        name: name.into(),
        kind: RADIO.into(),
        item_count: items,
        ..Default::default()
    };
    r.world.lock().unwrap().libraries.extend([made("full", "Someone's", 3), made("empty", "My stations", 0)]);
    assert_eq!(r.app.library_or_make(h, RADIO, "").await.unwrap(), "empty");
    assert_eq!(r.app.library_or_make(h, RADIO, "").await.unwrap(), "empty", "and it is remembered");
    assert_eq!(count(), 2);
    // The module's notes are gone, and the library it holds has stations: it is still the one.
    r.app.forget_library("empty");
    r.world.lock().unwrap().libraries[1].item_count = 5;
    assert_eq!(r.app.library_or_make(h, RADIO, "").await.unwrap(), "empty");
    assert_eq!(count(), 2);
    // Two at once make one.
    let (a, b) = tokio::join!(r.app.library_or_make(h, PODCASTS, ""), r.app.library_or_make(h, PODCASTS, ""));
    assert_eq!(a.unwrap(), b.unwrap());
    assert_eq!(count(), 3);
}

async fn podcasts(r: &Rig) -> String {
    r.app.add_library(&r.admin.module, "Shows", PODCASTS).await.unwrap().id
}

// ---------------------------------------------------------------------------
// LIB-082: podcasts
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_show_whose_episodes_a_person_cannot_see_stays_out_of_sight() {
    let feeds = shows(off()).await;
    let r = setup(&[feeds], quick()).await;
    let lib = podcasts(&r).await;
    r.app.subscribe(&r.admin.module, &lib, &format!("http://{feeds}/late.xml")).await.unwrap();
    r.app.subscribe(&r.admin.module, &lib, &format!("http://{feeds}/story.xml")).await.unwrap();
    let list = |v: Vec<sources::PodcastView>| serde_json::to_string(&v).unwrap();
    // The server hides the explicit episode from a kid, so the show goes too.
    let kid = list(r.app.podcast_views(&person(), &r.kid).await);
    assert!(!kid.contains("Late Show") && !kid.contains("late.xml"), "{kid}");
    assert!(kid.contains("Story Time"), "one it may see went too: {kid}");
    // An adult with no limits sees both, but never where a feed is.
    let adult = list(r.app.podcast_views(&person(), &r.admin).await);
    assert!(adult.contains("Late Show") && adult.contains("Story Time") && !adult.contains("late.xml"), "{adult}");
    // An administrator is told where.
    let boss = list(r.app.podcast_views(&admin(), &r.admin).await);
    assert!(boss.contains("Late Show") && boss.contains("late.xml"), "{boss}");
    // The episodes' own rows follow the same rights, and hold no address.
    let late = r.app.store.read(|s| s.podcasts.iter().find(|p| p.title == "Late Show").unwrap().id);
    let rows = |w: Who, h: Hosts| {
        let r = &r;
        async move {
            serde_json::to_string(
                &r.app.rows(&w, &Settings::default(), &h, sources::EPISODES, &asked(&[("podcast", json!(late))])).await.unwrap(),
            )
            .unwrap()
        }
    };
    assert!(!rows(person(), r.kid.clone()).await.contains("late-1"));
    let seen = rows(person(), r.admin.clone()).await;
    assert!(seen.contains("late-1 episode") && !seen.contains("/audio/"), "{seen}");
    for i in items_of(&r, &lib) {
        assert!(!serde_json::to_string(&i).unwrap().contains("/audio/"), "an episode item says where its audio is: {i:?}");
        assert_eq!(i.kind, "audio");
    }
}

#[tokio::test]
async fn following_a_show_keeps_its_episodes_and_reads_them_again_without_duplicates() {
    let grown = off();
    let feeds = shows(grown.clone()).await;
    let r = setup(&[feeds], quick()).await;
    let lib = podcasts(&r).await;
    let id = r.app.subscribe(&r.admin.module, &lib, &format!("http://{feeds}/grow.xml")).await.unwrap();
    assert_eq!(r.app.store.episodes(id).len(), 1);
    assert_eq!(items_of(&r, &lib).len(), 1);
    // Following it twice is refused, in words.
    let again = r.app.subscribe(&r.admin.module, &lib, &format!("http://{feeds}/grow.xml")).await.unwrap_err();
    assert!(again.status == 400 && again.message.contains("already follow"), "{again}");
    // Its feed grows; the next read (which the job runs every two hours) takes the new one and keeps the old.
    grown.store(true, Ordering::SeqCst);
    assert_eq!(r.app.refresh_podcasts(&r.admin.module).await, 0);
    let eps = r.app.store.episodes(id);
    assert_eq!(eps.len(), 2, "{eps:?}");
    assert_eq!(items_of(&r, &lib).len(), 2);
    assert_eq!(r.app.refresh_podcasts(&r.admin.module).await, 0);
    assert_eq!(r.app.store.episodes(id).len(), 2, "read twice, kept once");
    // How many are kept on disk stays between 0 and 50.
    r.app.update_podcast(id, Some(99), None).unwrap();
    assert_eq!(r.app.store.read(|s| s.podcast(id).unwrap().auto_download), 50);
    r.app.update_podcast(id, Some(-4), None).unwrap();
    assert_eq!(r.app.store.read(|s| s.podcast(id).unwrap().auto_download), 0);
    assert_eq!(code(r.app.update_podcast(777, Some(1), None)), 404);
    // Not a feed, or not the internet: nothing is followed.
    assert_eq!(code(r.app.subscribe(&r.admin.module, &lib, &format!("http://{feeds}/cover.png")).await), 400);
    assert_eq!(code(r.app.subscribe(&r.admin.module, &lib, "http://127.0.0.1:9/feed.xml").await), 400);
    assert_eq!(code(r.app.subscribe(&r.admin.module, "nope", &format!("http://{feeds}/feed.xml")).await), 400);
}

#[tokio::test]
async fn a_feed_over_the_size_limit_is_not_followed() {
    let feeds = shows(off()).await;
    let r = setup(&[feeds], quick()).await;
    let lib = podcasts(&r).await;
    assert_eq!(code(r.app.subscribe(&r.admin.module, &lib, &format!("http://{feeds}/huge.xml")).await), 400);
    assert!(r.app.store.read(|s| s.podcasts.is_empty()));
}

#[tokio::test]
async fn a_downloaded_episode_is_a_file_that_is_never_replaced_and_stays_when_the_show_goes() {
    let feeds = shows(off()).await;
    let r = setup(&[feeds], quick()).await;
    let lib = podcasts(&r).await;
    let id = r.app.subscribe(&r.admin.module, &lib, &format!("http://{feeds}/feed.xml")).await.unwrap();
    let one = crate::store::Episode::hash_of("made-up-1");
    r.app.download(&r.admin.module, id, &one).await.unwrap();
    let ep = r.app.store.episodes(id).into_iter().find(|e| e.hash == one).unwrap();
    let file = r.app.store.dir().join(&ep.file);
    assert_eq!(std::fs::read(&file).unwrap(), FILE);
    assert_eq!(ep.size, 20);
    // A second ask is a no-op, and a feed that names a file already there gets a new name.
    r.app.download(&r.admin.module, id, &one).await.unwrap();
    assert_eq!(std::fs::read_dir(file.parent().unwrap()).unwrap().count(), 1);
    let taken = crate::app::free_name(&file);
    assert!(taken.to_string_lossy().contains(" (2)"), "{taken:?}");
    std::fs::write(&taken, b"mine").unwrap();
    assert!(crate::app::free_name(&file).to_string_lossy().contains(" (3)"));
    // Unfollowing keeps what was downloaded, and drops the rest.
    r.app.unsubscribe(&r.admin.module, id).await.unwrap();
    let left = r.app.store.episodes(id);
    assert_eq!(left.len(), 1, "{left:?}");
    assert!(file.is_file());
    assert_eq!(items_of(&r, &lib).len(), 1);
    assert!(r.app.store.read(|s| s.podcast(id).unwrap().unfollowed));
    assert_eq!(code(r.app.refresh_podcast(&r.admin.module, id).await), 404, "an unfollowed show isn't read again");
    // One with nothing downloaded is gone at once.
    let other = r.app.subscribe(&r.admin.module, &lib, &format!("http://{feeds}/story.xml")).await.unwrap();
    r.app.unsubscribe(&r.admin.module, other).await.unwrap();
    assert!(r.app.store.read(|s| s.podcast(other).is_none()) && r.app.store.episodes(other).is_empty());
}

#[tokio::test]
async fn a_read_only_library_keeps_no_episodes_and_a_full_disk_stops_a_download() {
    let feeds = shows(off()).await;
    let r = setup(&[feeds], quick()).await;
    let lib = podcasts(&r).await;
    let id = r.app.subscribe(&r.admin.module, &lib, &format!("http://{feeds}/feed.xml")).await.unwrap();
    let one = crate::store::Episode::hash_of("made-up-1");
    r.app.set_read_only(&lib, true).unwrap();
    assert_eq!(code(r.app.download(&r.admin.module, id, &one).await), 403);
    assert!(!r.app.store.dir().join("downloads").exists(), "something was written for a library that keeps nothing");
    r.app.set_read_only(&lib, false).unwrap();
    assert_eq!(code(r.app.download(&r.admin.module, id, "unknown").await), 404);
    // Less room than it must keep: nothing is written.
    let tight = setup(&[feeds], Tuning { keep_free: u64::MAX, ..quick() }).await;
    let l2 = podcasts(&tight).await;
    let id2 = tight.app.subscribe(&tight.admin.module, &l2, &format!("http://{feeds}/feed.xml")).await.unwrap();
    assert_eq!(code(tight.app.download(&tight.admin.module, id2, &one).await), 507);
    assert!(std::fs::read_dir(tight.app.store.dir()).unwrap().all(|e| !e.unwrap().path().to_string_lossy().contains(".part")));
}

#[tokio::test]
async fn episodes_play_from_the_file_or_through_this_server_with_ranges() {
    let feeds = shows(off()).await;
    let r = setup(&[feeds], quick()).await;
    let lib = podcasts(&r).await;
    let id = r.app.subscribe(&r.admin.module, &lib, &format!("http://{feeds}/feed.xml")).await.unwrap();
    let (one, two) = (crate::store::Episode::hash_of("made-up-1"), crate::store::Episode::hash_of("made-up-2"));
    // Not downloaded: the show's own server, through this one, with Range passed on.
    let all = relay::episode_stream(&r.app, "2", &r.admin, id, &one, None).await.unwrap();
    assert_eq!(all.status(), 200);
    assert_eq!(all.headers()[header::CONTENT_TYPE], "audio/mpeg");
    assert!(all.headers()["content-security-policy"].to_str().unwrap().contains("sandbox"));
    assert_eq!(body(all).await, FILE);
    let part = relay::episode_stream(&r.app, "2", &r.admin, id, &one, Some("bytes=0-3")).await.unwrap();
    assert_eq!(
        (part.status().as_u16(), part.headers()[header::CONTENT_RANGE].to_str().unwrap().to_owned()),
        (206, "bytes 0-3/20".to_owned())
    );
    assert_eq!(body(part).await, b"0123");
    // What isn't sound is passed as nothing a browser would open.
    let page = relay::episode_stream(&r.app, "2", &r.admin, id, &two, None).await.unwrap();
    assert_eq!(page.headers()[header::CONTENT_TYPE], "application/octet-stream");
    // Downloaded: the file, with the ranges a file has.
    r.app.download(&r.admin.module, id, &one).await.unwrap();
    let file = relay::episode_stream(&r.app, "2", &r.admin, id, &one, Some("bytes=5-9")).await.unwrap();
    assert_eq!(
        (file.status().as_u16(), file.headers()[header::CONTENT_RANGE].to_str().unwrap().to_owned()),
        (206, "bytes 5-9/20".to_owned())
    );
    assert_eq!(body(file).await, b"56789");
    let past = relay::episode_stream(&r.app, "2", &r.admin, id, &one, Some("bytes=50-")).await.unwrap();
    assert_eq!(past.status(), 416);
    // Who may hear it is the server's say: a kid has no explicit episode, and nobody has an unknown one.
    assert_eq!(code(relay::episode_stream(&r.app, "2", &r.kid, id, &two, None).await), 404);
    assert_eq!(code(relay::episode_stream(&r.app, "2", &r.admin, id, "nothing", None).await), 404);
    assert_eq!(code(relay::episode_stream(&r.app, "2", &r.admin, 999, &one, None).await), 404);
}

#[tokio::test]
async fn a_library_removed_on_the_server_takes_its_shows_and_stations() {
    let feeds = shows(off()).await;
    let r = setup(&[feeds], quick()).await;
    let lib = podcasts(&r).await;
    let id = r.app.subscribe(&r.admin.module, &lib, &format!("http://{feeds}/feed.xml")).await.unwrap();
    let radio_lib = radio(&r).await;
    station(&r, &radio_lib, "Gone", "https://x.example/s").await;
    r.app.download(&r.admin.module, id, &crate::store::Episode::hash_of("made-up-1")).await.unwrap();
    r.app.forget_library(&lib);
    assert!(r.app.store.read(|s| s.podcasts.is_empty() && s.library(&lib).is_none()));
    assert!(r.app.store.episodes(id).is_empty());
    assert!(!r.app.store.dir().join("downloads").read_dir().is_ok_and(|mut d| d.next().is_some()), "downloads outlived their show");
    assert_eq!(r.app.store.read(|s| s.stations.len()), 1, "another library's stations stay");
    r.app.remove_library(&r.admin.module, &radio_lib).await.unwrap();
    assert!(r.app.store.read(|s| s.stations.is_empty() && s.libraries.is_empty()));
    assert_eq!(r.world.lock().unwrap().libraries.len(), 1, "only the library that went on its own is left on the server");
}

#[tokio::test]
async fn podcast_search_is_for_administrators_and_offers_follow() {
    let feeds = shows(off()).await;
    let asked = Arc::new(AtomicUsize::new(0));
    let a = asked.clone();
    let url = format!("http://{feeds}/story.xml");
    let u2 = url.clone();
    let directory = serve(Router::new().fallback(move || {
        let (a, url) = (a.clone(), u2.clone());
        async move {
            a.fetch_add(1, Ordering::SeqCst);
            audio(json!({"results": [{"collectionName": "Story Time", "artistName": "Someone", "feedUrl": url}, {"collectionName": "New One", "feedUrl": "https://new.example/feed"}]}).to_string().leak().as_bytes(), "application/json")
        }
    }))
    .await;
    let here: &'static str = Box::leak(format!("http://{directory}/search").into_boxed_str());
    let tuning = Tuning { search: crate::podcast_search::Where { directory: here, index: "http://unused.example/" }, ..quick() };
    let r = setup(&[feeds, directory], tuning).await;
    let lib = podcasts(&r).await;
    r.app.subscribe(&r.admin.module, &lib, &url).await.unwrap();
    let ask = asked_q("story");
    // Nobody but an administrator reaches it, and nothing is sent for them.
    assert!(r.app.podcast_search_rows(&person(), None, &ask).await.unwrap().is_empty());
    assert_eq!(asked.load(Ordering::SeqCst), 0);
    assert!(r.app.podcast_search_rows(&admin(), None, &asked_q("")).await.unwrap().is_empty());
    let rows = r.app.podcast_search_rows(&admin(), None, &ask).await.unwrap();
    assert_eq!(rows.len(), 2, "{rows:?}");
    let followed = rows.iter().find(|x| x["title"] == "Story Time").unwrap();
    assert_eq!((followed["trailing"].clone(), followed.get("action").is_some()), (json!("Following"), false));
    let new = rows.iter().find(|x| x["title"] == "New One").unwrap();
    assert_eq!(new["action"]["op"], "wittyradio:feed.subscribe");
    assert_eq!(new["action"]["params"]["url"], "https://new.example/feed");
}

#[tokio::test]
async fn a_search_that_finds_nothing_says_so_and_one_not_made_yet_says_nothing() {
    let directory = serve(Router::new().fallback(|| async { audio(br#"{"results": []}"#, "application/json") })).await;
    let here: &'static str = Box::leak(format!("http://{directory}/search").into_boxed_str());
    let tuning = Tuning { search: crate::podcast_search::Where { directory: here, index: "http://unused.example/" }, ..quick() };
    let r = setup(&[directory], tuning).await;
    assert!(r.app.podcast_search_rows(&admin(), None, &asked_q("")).await.unwrap().is_empty());
    let rows = r.app.podcast_search_rows(&admin(), None, &asked_q("nothing at all")).await.unwrap();
    assert_eq!((rows.len(), rows[0]["title"].clone(), rows[0].get("action")), (1, json!("No shows found"), None));
}

fn asked_q(q: &str) -> SourceRequest {
    asked(&[("q", json!(q))])
}

// ---------------------------------------------------------------------------
// LIB-083, LIB-087: the safe client, and reading a stream
// ---------------------------------------------------------------------------

#[tokio::test]
async fn the_real_client_refuses_this_machine_for_feeds_streams_checks_and_redirects() {
    let (st, private) = stations().await;
    let back = serve_with(|_| {
        Router::new().fallback(move || async move {
            Response::builder().status(302).header(header::LOCATION, format!("http://{st}/private")).body(Body::empty()).unwrap()
        })
    })
    .await;
    let real = Client::new();
    let times = Times::default();
    let local = format!("http://{st}/audio");
    assert!(crate::stream::open(&real, &local, &times).await.is_err(), "a station on this machine was reached");
    assert!(crate::stream::probe(&real, &local, &times).await.is_err());
    assert!(crate::feed::fetch(&real, &format!("http://{st}/audio")).await.is_err());
    assert!(real.get(&local, &[]).await.is_err());
    // A redirect that leads there is refused too, even from somewhere that is allowed.
    let allowing = Client::allowing(&[back]);
    assert!(allowing.get(&format!("http://{back}/"), &[]).await.is_err(), "a redirect onto a private address was followed");
    assert!(crate::stream::open(&allowing, &format!("http://{back}/"), &times).await.is_err());
    assert_eq!(private.load(Ordering::SeqCst), 0, "this machine was reached");
    // The refusal says nothing of the address.
    let e = real.get(&format!("http://{st}/audio?key=SECRET"), &[]).await.map(|_| ()).unwrap_err();
    assert!(!e.0.contains("SECRET") && !e.0.contains(&st.port().to_string()), "{}", e.0);
}

#[tokio::test]
async fn a_station_that_never_answers_is_given_up() {
    let silent = crate::testkit::serve_silent().await;
    let r =
        setup(&[silent], Tuning { times: Times { open: Duration::from_millis(300), probe: Duration::from_millis(300) }, ..quick() }).await;
    let lib = radio(&r).await;
    let (id, _) = station(&r, &lib, "Quiet", &format!("http://{silent}/s")).await;
    let failed = r.app.check_station(&r.admin.module, id).await.unwrap().expect("a station that says nothing is not on air");
    assert!(matches!(failed, crate::stream::StationError::Unreachable(_)), "{failed:?}");
    assert_eq!(code(relay::station_stream(&r.app, "2", &r.admin, id, None).await), 502);
    assert_eq!(r.app.store.read(|s| s.station(id).unwrap().fail_count), 2);
}

#[tokio::test]
async fn a_station_is_relayed_as_sound_and_never_as_a_page() {
    let (st, _) = stations().await;
    let r = setup(&[st], quick()).await;
    let lib = radio(&r).await;
    let (audio_id, _) = station(&r, &lib, "Audio", &format!("http://{st}/audio")).await;
    let (page_id, _) = station(&r, &lib, "Page", &format!("http://{st}/page")).await;
    let (gone_id, _) = station(&r, &lib, "Gone", &format!("http://{st}/gone")).await;
    let ok = relay::station_stream(&r.app, "2", &r.admin, audio_id, None).await.unwrap();
    assert_eq!(ok.status(), 200);
    assert_eq!(ok.headers()[header::CONTENT_TYPE], "audio/mpeg");
    assert!(ok.headers()["content-security-policy"].to_str().unwrap().contains("sandbox"));
    assert_eq!(ok.headers()["x-content-type-options"], "nosniff");
    assert_eq!(ok.headers()[header::CACHE_CONTROL], "no-store");
    assert_eq!(body(ok).await, b"mp3 bytes");
    let page = relay::station_stream(&r.app, "2", &r.admin, page_id, None).await.unwrap_err();
    assert!(page.status == 502 && !page.body().to_string().contains("<script>"), "a web page came through: {page}");
    assert_eq!(code(relay::station_stream(&r.app, "2", &r.admin, gone_id, None).await), 502);
    assert_eq!(code(relay::station_stream(&r.app, "2", &r.admin, 4040, None).await), 404);
    // Listening is noted: it was heard, the others weren't.
    let (heard, missed) = r.app.store.read(|s| (s.station(audio_id).unwrap().last_ok, s.station(page_id).unwrap().fail_count));
    assert!(heard > 0 && missed > 0);
    // Too many at once is told to wait.
    for _ in 0..relay::STREAMS_PER_USER {
        assert!(r.app.live.take_stream("9"));
    }
    let busy = relay::station_stream(&r.app, "9", &r.admin, audio_id, None).await.unwrap_err();
    assert_eq!((busy.status, busy.retry_after), (503, Some(30)));
}

#[tokio::test]
async fn what_a_person_last_played_is_theirs_alone() {
    let (st, _) = stations().await;
    let r = setup(&[st], quick()).await;
    let lib = radio(&r).await;
    let (id, _) = station(&r, &lib, "One", &format!("http://{st}/audio")).await;
    let (other, _) = station(&r, &lib, "Two", &format!("http://{st}/audio?two")).await;
    let last = |v: Vec<sources::StationView>, id: i64| {
        serde_json::to_value(&v).unwrap().as_array().unwrap().iter().find(|s| s["id"] == id).unwrap().get("lastPlayed").cloned()
    };
    assert_eq!(last(r.app.station_views(&person(), &r.admin).await, id), None, "nothing played yet");
    body(relay::station_stream(&r.app, "2", &r.admin, id, None).await.unwrap()).await;
    assert!(last(r.app.station_views(&person(), &r.admin).await, id).is_some_and(|t| t.as_i64().unwrap() > 0), "the play wasn't noted");
    assert_eq!(last(r.app.station_views(&person(), &r.admin).await, other), None, "a station not played");
    // Another account, and an administrator, see nothing of it.
    assert_eq!(last(r.app.station_views(&Who { id: "3".into(), admin: false }, &r.admin).await, id), None);
    assert_eq!(last(r.app.station_views(&admin(), &r.admin).await, id), None);
}

#[tokio::test]
async fn icy_titles_leave_the_audio_and_the_station_describes_itself() {
    let (st, _) = stations().await;
    let r = setup(&[st], quick()).await;
    let lib = radio(&r).await;
    let (id, _) = station(&r, &lib, "", &format!("http://{st}/icy")).await;
    let res = relay::station_stream(&r.app, "2", &r.admin, id, None).await.unwrap();
    assert_eq!(body(res).await, b"aaaabbbb", "metadata left in the audio");
    // What the station said about itself, cleaned, fills the gaps.
    let s = r.app.store.read(|s| s.station(id).unwrap().clone());
    assert_eq!((s.title.as_str(), s.codec.as_str(), s.bitrate, s.homepage.as_str()), ("Fake FM", "MP3", 128, ""), "{s:?}");
    assert_eq!((s.genres.first().map(String::as_str), s.status(crate::store::now()).status), (Some("Jazz"), "ok"));
    // While someone listens, the song is known; afterwards there's nothing to say.
    r.app.live.begin(id);
    r.app.live.set_title(id, "Some Band - A Made-Up Song");
    let now = relay::station_now(&r.app, &r.admin, id).await.unwrap();
    assert!(now.live && now.artist == "Some Band" && now.track == "A Made-Up Song");
    r.app.live.end(id);
    let after = relay::station_now(&r.app, &r.admin, id).await.unwrap();
    assert!(!after.live && after.title.is_empty());
    assert_eq!(code(relay::station_now(&r.app, &r.admin, 31).await), 404);
}

#[tokio::test]
async fn an_hls_station_leads_back_here_and_only_here() {
    let (st, private) = stations().await;
    let r = setup(&[st], quick()).await;
    let lib = radio(&r).await;
    let (id, _) = station(&r, &lib, "HLS", &format!("http://{st}/live.m3u8")).await;
    let list = relay::station_stream(&r.app, "2", &r.admin, id, Some("TICKET")).await.unwrap();
    assert_eq!(list.headers()[header::CONTENT_TYPE], "application/vnd.apple.mpegurl");
    let text = String::from_utf8(body(list).await).unwrap();
    assert!(!text.contains(&st.to_string()) && !text.contains("seg1.aac"), "station addresses reached the player:\n{text}");
    let links: Vec<&str> = text.lines().filter(|l| l.starts_with("stream/hls?")).collect();
    assert_eq!(links.len(), 2, "{text}");
    assert!(links.iter().all(|l| l.ends_with("&ticket=TICKET")), "a player that can't sign in must keep its ticket: {links:?}");
    let sealed = |l: &str| l.trim_start_matches("stream/hls?u=").trim_start_matches("hls?u=").split('&').next().unwrap().to_owned();
    let seg = relay::station_part(&r.app, "2", &r.admin, id, &sealed(links[0]), None, None).await.unwrap();
    assert!(
        seg.headers()["content-security-policy"].to_str().unwrap().contains("sandbox")
            && seg.headers()["x-content-type-options"] == "nosniff"
    );
    assert!(String::from_utf8_lossy(&body(seg).await).contains("AUDIO"));
    assert_eq!(relay::station_part(&r.app, "2", &r.admin, id, &sealed(links[1]), None, None).await.unwrap().status(), 200);
    let now = relay::station_now(&r.app, &r.admin, id).await.unwrap();
    assert!(now.live && now.title == "Track Name", "{now:?}");
    assert!(r.app.store.read(|s| s.station(id).unwrap().hls), "not noted as HLS");
    // A sealed address belongs to its station, and nothing unsealed is fetched.
    let (other, _) = station(&r, &lib, "Other", &format!("http://{st}/other")).await;
    assert_eq!(code(relay::station_part(&r.app, "2", &r.admin, other, &sealed(links[0]), None, None).await), 403);
    let forged = base64::Engine::encode(&base64::prelude::BASE64_URL_SAFE_NO_PAD, format!("http://{st}/private"));
    for u in [forged.as_str(), "", "!!!"] {
        assert_eq!(code(relay::station_part(&r.app, "2", &r.admin, id, u, None, None).await), 403, "{u}");
    }
    assert_eq!(private.load(Ordering::SeqCst), 0, "an unsigned address was fetched");
    // A sealed address that serves a page later is still refused.
    let page = r.app.live.seal(id, &format!("http://{st}/page.aac"));
    let refused = relay::station_part(&r.app, "2", &r.admin, id, &page, None, None).await.unwrap_err();
    assert!(refused.status == 502 && !refused.body().to_string().contains("<script>"));
    // Playlists within playlists lead back here too.
    let (nested, _) = station(&r, &lib, "Nested", &format!("http://{st}/nested.m3u8")).await;
    let n = String::from_utf8(body(relay::station_stream(&r.app, "2", &r.admin, nested, None).await.unwrap()).await).unwrap();
    assert!(!n.contains(&st.to_string()) && n.contains("hls?"), "{n}");
    // Encrypted: refused and marked, and the key is never asked for.
    let (locked, _) = station(&r, &lib, "Locked", &format!("http://{st}/locked.m3u8")).await;
    let e = relay::station_stream(&r.app, "2", &r.admin, locked, None).await.unwrap_err();
    assert!(e.status == 502 && e.message.contains("encrypted"), "{e}");
    assert_eq!(private.load(Ordering::SeqCst), 0, "a key was fetched");
    // With the real client, a sealed address can't reach this machine at all.
    let real = setup_with(&[], quick(), Some(Client::new())).await;
    let rl = radio(&real).await;
    let (rid, _) = station(&real, &rl, "Real", &format!("http://{st}/live.m3u8")).await;
    let inner = real.app.live.seal(rid, &format!("http://{st}/private"));
    assert_eq!(code(relay::station_part(&real.app, "2", &real.admin, rid, &inner, None, None).await), 502);
    assert_eq!(private.load(Ordering::SeqCst), 0, "reached this machine");
}

// ---------------------------------------------------------------------------
// LIB-084, LIB-085, LIB-086, LIB-088: the directory, checks and lookups
// ---------------------------------------------------------------------------

fn status_of(r: &Rig, id: i64) -> crate::store::Status {
    r.app.store.read(|s| s.station(id).unwrap().status(crate::store::now()))
}

#[tokio::test]
async fn the_directory_is_for_administrators_follows_its_setting_and_adds_only_what_it_says() {
    let r = setup(&[], quick()).await;
    let lib = radio(&r).await;
    let set = Settings::default();
    let none = || asked(&[("q", json!("alpha")), ("library", json!(lib))]);
    // Nobody but an administrator reaches it, and nothing is sent for them.
    for name in [sources::DIRECTORY, sources::SEARCH_FORM] {
        assert!(r.app.rows(&person(), &set, &r.admin, name, &none()).await.unwrap().is_empty(), "{name}");
    }
    assert_eq!(r.dir.searches.load(Ordering::SeqCst), 0);
    let rows = r.app.rows(&admin(), &set, &r.admin, sources::DIRECTORY, &none()).await.unwrap();
    assert!(serde_json::to_string(&rows).unwrap().contains("Alpha"));
    let found = r.app.directory_search(&set, crate::directory::Query { text: "alpha".into(), ..Default::default() }, &lib).await.unwrap();
    assert!(found.iter().any(|(d, added)| d.id == DIR_A && !added), "{found:?}");
    assert!(
        found.iter().all(|(d, _)| !d.name.contains("script")
            && !d.url.contains("192.168")
            && !d.url.contains("secret")
            && d.id != "../../etc/passwd")
    );
    let form = serde_json::to_string(&r.app.rows(&admin(), &set, &r.admin, sources::SEARCH_FORM, &asked(&[])).await.unwrap()).unwrap();
    assert!(form.contains("jazz") && form.contains("Netherlands") && form.contains("dutch") && !form.contains("<b>"), "{form}");
    // Details come from the directory, whatever the request says: the request only has its id.
    let id = r.app.add_from_directory(&r.admin.module, &set, &lib, DIR_A).await.unwrap();
    let s = r.app.store.read(|s| s.station(id).unwrap().clone());
    assert_eq!(
        (s.title.as_str(), s.url.as_str(), s.source.as_str(), s.source_id.as_str(), s.country.as_str(), s.bitrate),
        ("Alpha", "https://cdn.example/Alpha.mp3", "radio-browser", DIR_A, "Netherlands", 128),
        "{s:?}"
    );
    assert_eq!(s.poster, "https://example.com/logo.png");
    assert_eq!(status_of(&r, id).status, "ok");
    while r.dir.clicks.load(Ordering::SeqCst) == 0 {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(r.dir.clicks.load(Ordering::SeqCst), 1);
    assert!(!r.dir.bad_agent.load(Ordering::SeqCst), "no descriptive User-Agent");
    r.app.directory.forget();
    let again = r.app.directory_search(&set, crate::directory::Query { text: "alpha".into(), ..Default::default() }, &lib).await.unwrap();
    assert!(again.iter().any(|(d, added)| d.id == DIR_A && *added), "not marked as added");
    assert_eq!(items_of(&r, &lib).len(), 1);
    // A bad id, a station it doesn't have, a library of another kind.
    assert_eq!(code(r.app.add_from_directory(&r.admin.module, &set, &lib, "../etc").await), 400);
    assert_eq!(code(r.app.add_from_directory(&r.admin.module, &set, &lib, DIR_C).await), 400);
    let shows = podcasts(&r).await;
    assert_eq!(code(r.app.add_from_directory(&r.admin.module, &set, &shows, DIR_B).await), 400);
    // Turned off: nothing is sent, and the answer says why.
    let off = Settings { directory: false, ..Settings::default() };
    let (before, by) = (r.dir.searches.load(Ordering::SeqCst), r.dir.by_uuid.load(Ordering::SeqCst));
    let refused =
        r.app.directory_search(&off, crate::directory::Query { text: "other".into(), ..Default::default() }, &lib).await.unwrap_err();
    assert!(refused.status == 403 && refused.message.contains("turned off"), "{refused}");
    assert_eq!(code(r.app.add_from_directory(&r.admin.module, &off, &lib, DIR_B).await), 403);
    assert_eq!(code(r.app.directory_browse(&off).await), 403);
    assert_eq!(
        (r.dir.searches.load(Ordering::SeqCst), r.dir.by_uuid.load(Ordering::SeqCst)),
        (before, by),
        "the directory was contacted while turned off"
    );
}

#[tokio::test]
async fn a_stations_details_are_refreshed_only_when_the_directory_setting_is_on() {
    let r = setup(&[], quick()).await;
    let lib = radio(&r).await;
    let on = Settings { directory: true, checks: false };
    let id = r.app.add_from_directory(&r.admin.module, &on, &lib, DIR_A).await.unwrap();
    let due = || r.app.store.with(|s| s.station_mut(id).unwrap().dir_checked = 0);
    due();
    let n = r.dir.by_uuid.load(Ordering::SeqCst);
    r.app.refresh_radio(&r.admin.module, &Settings { directory: false, checks: false }).await;
    assert_eq!(r.dir.by_uuid.load(Ordering::SeqCst), n, "the directory was contacted with it turned off");
    r.app.refresh_radio(&r.admin.module, &on).await;
    assert_eq!(r.dir.by_uuid.load(Ordering::SeqCst), n + 1, "no refresh with it turned on");
    // Refreshed once it is due, not before: a second round makes no request.
    r.app.refresh_radio(&r.admin.module, &on).await;
    assert_eq!(r.dir.by_uuid.load(Ordering::SeqCst), n + 1);
    // A change in the directory is taken: a station it no longer lists is noticed, not silently kept.
    due();
    r.dir.stations.lock().unwrap().remove(DIR_A);
    r.app.refresh_radio(&r.admin.module, &on).await;
    let s = status_of(&r, id);
    assert!(s.status != "ok" && !s.reason.is_empty(), "{s:?}");
}

#[tokio::test]
async fn checks_try_a_station_and_a_lookup_keeps_private_addresses_private() {
    let (st, _) = stations().await;
    let r = setup(&[st], quick()).await;
    let lib = radio(&r).await;
    let (good, _) = station(&r, &lib, "G", &format!("http://{st}/audio")).await;
    let (gone, _) = station(&r, &lib, "D", &format!("http://{st}/gone")).await;
    assert!(r.app.check_station(&r.admin.module, good).await.unwrap().is_none());
    assert_eq!(status_of(&r, good).status, "ok");
    assert!(r.app.check_station(&r.admin.module, gone).await.unwrap().is_some());
    let trouble = status_of(&r, gone);
    assert!(trouble.status == "trouble" && trouble.reason.contains("404"), "{trouble:?}");
    assert_eq!(code(r.app.check_station(&r.admin.module, 4040).await), 404);
    // The item on the server says how it is.
    let items = items_of(&r, &lib);
    let said = |t: &str| items.iter().find(|i| i.title == t).unwrap().fields["wittyradio.status"].clone();
    assert_eq!((said("G"), said("D")), (json!("ok"), json!("trouble")));
    // Only an address that holds no key is sent to the directory, which then fills in what it knows.
    let set = Settings::default();
    for u in ["https://x.example/s?key=SECRET", "https://me:pw@x.example/s"] {
        let (id, _) = station(&r, &lib, "P", u).await;
        assert_eq!(code(r.app.look_up(&r.admin.module, &set, id).await), 400, "{u} was sent to the directory");
    }
    let (mine, _) = station(&r, &lib, "Mine", "http://by.example/stream").await;
    r.app.look_up(&r.admin.module, &set, mine).await.unwrap();
    let s = r.app.store.read(|s| s.station(mine).unwrap().clone());
    assert!(s.title == "Mine" && !s.poster.is_empty() && s.country == "Netherlands", "{s:?}");
    let (no, _) = station(&r, &lib, "U", "http://unknown.example/s").await;
    assert_eq!(code(r.app.look_up(&r.admin.module, &set, no).await), 404);
    assert_eq!(code(r.app.look_up(&r.admin.module, &Settings { directory: false, ..set }, mine).await), 403);
}

#[tokio::test]
async fn checks_do_not_blame_stations_when_this_server_is_offline() {
    let (st, _) = stations().await;
    let r = setup(&[st], quick()).await;
    let lib = radio(&r).await;
    let mut offline = Vec::new();
    for n in ["a", "b", "c", "d", "e", "f", "g"] {
        offline.push(station(&r, &lib, n, &format!("http://127.0.0.1:1/{n}")).await.0);
    }
    // Nothing at all answers: nobody is blamed.
    assert!(r.app.check_stations(&offline, &|_| {}).await);
    for id in &offline {
        assert_eq!(status_of(&r, *id).status, "unknown", "blamed for this server's trouble");
    }
    // One answers, one doesn't: it's the station.
    let (good, _) = station(&r, &lib, "good", &format!("http://{st}/audio")).await;
    let (dead, _) = station(&r, &lib, "Dead", &format!("http://{st}/gone")).await;
    assert!(r.app.check_stations(&[dead, good], &|_| {}).await);
    assert_eq!(status_of(&r, good).status, "ok");
    let d = status_of(&r, dead);
    assert!(d.status == "trouble" && d.reason.contains("404"), "{d:?}");
    // Stations not tried lately are due; the rest aren't.
    let due = r.app.store.read(|s| s.stations_due(crate::store::now()));
    assert!(!due.contains(&good) && !due.contains(&dead), "{due:?}");
    assert!(offline.iter().all(|i| due.contains(i)));
    // Only one round at a time.
    let (log, ids) = (|_: &str| {}, [good]);
    let (a, b) = tokio::join!(r.app.check_stations(&ids, &log), r.app.check_stations(&ids, &log));
    assert!(a ^ b || a, "at most one of two rounds ran at once: {a} {b}");
    // Checks only run in the background when they are turned on.
    let before = r.app.store.read(|s| s.station(good).unwrap().last_check);
    r.app.store.with(|s| s.station_mut(good).unwrap().last_check = 0);
    r.app.refresh_radio(&r.admin.module, &Settings { directory: false, checks: false }).await;
    assert_eq!(r.app.store.read(|s| s.station(good).unwrap().last_check), 0, "a check ran with checks turned off ({before})");
    // (Only this one is due now; the others were tried a moment ago.)
    r.app.store.with(|s| s.stations.iter_mut().filter(|x| x.id != good).for_each(|x| x.last_check = crate::store::now()));
    r.app.refresh_radio(&r.admin.module, &Settings { directory: false, checks: true }).await;
    assert!(r.app.store.read(|s| s.station(good).unwrap().last_check) > 0, "no check with checks turned on");
}

#[tokio::test]
async fn a_whole_library_is_checked_at_once_when_asked() {
    let (st, _) = stations().await;
    let r = setup(&[st], quick()).await;
    let lib = radio(&r).await;
    let (good, _) = station(&r, &lib, "Good", &format!("http://{st}/audio")).await;
    let (dead, _) = station(&r, &lib, "Dead", &format!("http://{st}/gone")).await;
    let other = r.app.add_library(&r.admin.module, "Elsewhere", crate::library::RADIO).await.unwrap();
    let (left, _) = station(&r, &other.id, "Left", &format!("http://{st}/audio")).await;
    r.app.check_library(&r.admin.module, &lib).unwrap().await.unwrap();
    assert_eq!((status_of(&r, good).status, status_of(&r, dead).status), ("ok", "trouble"));
    assert_eq!(r.app.store.read(|s| s.station(left).unwrap().last_check), 0, "another library's station was tried");
    // The server's items say so too.
    let said = |t: &str| items_of(&r, &lib).into_iter().find(|i| i.title == t).unwrap().fields["wittyradio.status"].clone();
    assert_eq!((said("Good"), said("Dead")), (json!("ok"), json!("trouble")));
    // Only a radio library, and only one round at a time.
    let shows = podcasts(&r).await;
    for l in [shows.as_str(), "nope"] {
        assert_eq!(code(r.app.check_library(&r.admin.module, l)), 404, "{l}");
    }
    r.app.checking.store(true, Ordering::SeqCst);
    assert_eq!(code(r.app.check_library(&r.admin.module, &lib)), 409);
}

#[tokio::test]
async fn stations_are_added_by_address_and_from_playlists_and_removed() {
    let r = setup(&[], quick()).await;
    let lib = radio(&r).await;
    let id = r.app.add_station(&r.admin.module, &lib, "One", "https://one.example/live", "Jazz").await.unwrap();
    assert_eq!(code(r.app.add_station(&r.admin.module, &lib, "Bad", "javascript:alert(1)", "").await), 400);
    assert_eq!(code(r.app.add_station(&r.admin.module, "nope", "Bad", "https://x.example/", "").await), 400);
    let added =
        r.app.import_playlist(&r.admin.module, &lib, "#EXTM3U\n#EXTINF:-1,Two\nhttps://two.example/s\nfile:///etc/passwd\n").await.unwrap();
    assert_eq!(added, 1);
    assert_eq!(items_of(&r, &lib).len(), 2);
    r.app.remove_station(&r.admin.module, id).await.unwrap();
    assert_eq!(items_of(&r, &lib).len(), 1);
    assert_eq!(code(r.app.remove_station(&r.admin.module, id).await), 404);
}

// ---------------------------------------------------------------------------
// Downloads in the library's folder, and what goes when
// ---------------------------------------------------------------------------

#[tokio::test]
async fn an_episode_goes_into_the_librarys_folder_and_an_explicit_one_never_does() {
    let feeds = shows(off()).await;
    let r = setup(&[feeds], quick()).await;
    r.world.lock().unwrap().keeps_files = true;
    let lib = podcasts(&r).await;
    let story = r.app.subscribe(&r.admin.module, &lib, &format!("http://{feeds}/story.xml")).await.unwrap();
    let late = r.app.subscribe(&r.admin.module, &lib, &format!("http://{feeds}/late.xml")).await.unwrap();
    let (s1, l1) = (crate::store::Episode::hash_of("story-1"), crate::store::Episode::hash_of("late-1"));
    r.app.download(&r.admin.module, story, &s1).await.unwrap();
    r.app.download(&r.admin.module, late, &l1).await.unwrap();
    // The one is the library's file and has an item there; nothing of it is left behind here.
    let e = r.app.store.episodes(story).remove(0);
    assert!(e.kept.starts_with("Story Time/") && e.kept.ends_with(".mp3") && !e.item.is_empty() && e.file.is_empty(), "{e:?}");
    // The other carries a rating the file's item couldn't, so a kid would have been shown it.
    let x = r.app.store.episodes(late).remove(0);
    assert!(x.kept.is_empty() && r.app.store.dir().join(&x.file).is_file(), "{x:?}");
    let files: Vec<String> = r.world.lock().unwrap().files.keys().map(|(_, p)| p.clone()).collect();
    assert_eq!(files, [e.kept.clone()]);
    let parts =
        std::fs::read_dir(r.app.store.parts()).unwrap().filter(|f| f.as_ref().unwrap().file_name().to_string_lossy().contains(".part"));
    assert_eq!(parts.count(), 0, "a half-fetched file was left");
    // The downloaded one is the server's to play; the other goes through a ticket, for that person and episode alone.
    let (p, _) = r.app.episode_for(&r.admin.me, story, &s1).await.unwrap();
    let a = crate::play::episode(&p, &e, true);
    assert_eq!((a.kind.as_str(), a.item.as_str(), a.url.as_str()), ("play", e.item.as_str(), ""));
    let (p, x) = r.app.episode_for(&r.admin.me, late, &l1).await.unwrap();
    let a = crate::play::episode(&p, &x, true);
    assert!(a.item.is_empty() && a.url.is_empty(), "{a:?}");
    assert_eq!(a.params.get("key").and_then(serde_json::Value::as_str), Some(format!("episode/{late}/{l1}").as_str()));
}

#[tokio::test]
async fn removing_a_download_takes_its_file_and_nothing_else() {
    let feeds = shows(off()).await;
    let r = setup(&[feeds], quick()).await;
    r.world.lock().unwrap().keeps_files = true;
    let lib = podcasts(&r).await;
    let story = r.app.subscribe(&r.admin.module, &lib, &format!("http://{feeds}/story.xml")).await.unwrap();
    let late = r.app.subscribe(&r.admin.module, &lib, &format!("http://{feeds}/late.xml")).await.unwrap();
    let (s1, l1) = (crate::store::Episode::hash_of("story-1"), crate::store::Episode::hash_of("late-1"));
    r.app.download(&r.admin.module, story, &s1).await.unwrap();
    r.app.download(&r.admin.module, late, &l1).await.unwrap();
    let own = r.app.store.dir().join(&r.app.store.episodes(late)[0].file);
    r.app.remove_download(&r.admin.module, story, &s1).await.unwrap();
    assert!(r.world.lock().unwrap().files.is_empty() && own.is_file(), "another show's file went too");
    let e = r.app.store.episodes(story).remove(0);
    assert!(!e.downloaded() && !e.item.is_empty(), "the episode still streams: {e:?}");
    // One of a show nobody follows any more goes with its file.
    r.app.unsubscribe(&r.admin.module, late).await.unwrap();
    r.app.remove_download(&r.admin.module, late, &l1).await.unwrap();
    assert!(!own.exists() && r.app.store.read(|s| s.podcast(late).is_none()));
    // Removing the library takes its files along.
    r.app.download(&r.admin.module, story, &s1).await.unwrap();
    assert_eq!(r.world.lock().unwrap().files.len(), 1);
    r.app.remove_library(&r.admin.module, &lib).await.unwrap();
    assert!(r.world.lock().unwrap().files.is_empty(), "files outlived their library");
}

#[tokio::test]
async fn only_what_was_downloaded_by_itself_goes_when_newer_ones_come() {
    let grown = off();
    let feeds = shows(grown.clone()).await;
    let r = setup(&[feeds], quick()).await;
    r.world.lock().unwrap().keeps_files = true;
    let lib = podcasts(&r).await;
    let id = r.app.subscribe(&r.admin.module, &lib, &format!("http://{feeds}/grow.xml")).await.unwrap();
    r.app.update_podcast(id, Some(1), Some(true)).unwrap();
    r.app.refresh_podcast(&r.admin.module, id).await.unwrap();
    let has = |r: &Rig, guid: &str| {
        let h = crate::store::Episode::hash_of(guid);
        r.app.store.episodes(id).into_iter().find(|e| e.hash == h).unwrap()
    };
    assert!(has(&r, "g-1").auto && has(&r, "g-1").downloaded());
    grown.store(true, Ordering::SeqCst);
    r.app.refresh_podcast(&r.admin.module, id).await.unwrap();
    assert!(has(&r, "g-2").downloaded() && !has(&r, "g-1").downloaded(), "the older one stayed");
    // One that somebody asked for stays, though it is older.
    r.app.download(&r.admin.module, id, &crate::store::Episode::hash_of("g-1")).await.unwrap();
    r.app.refresh_podcast(&r.admin.module, id).await.unwrap();
    assert!(has(&r, "g-1").downloaded() && has(&r, "g-2").downloaded());
}

// ---------------------------------------------------------------------------
// What anybody may do, and what a limited profile may not
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_limited_profile_can_neither_open_play_nor_mark_what_it_may_not_see() {
    let feeds = shows(off()).await;
    let r = setup(&[feeds], quick()).await;
    let lib = podcasts(&r).await;
    let late = r.app.subscribe(&r.admin.module, &lib, &format!("http://{feeds}/late.xml")).await.unwrap();
    let hash = crate::store::Episode::hash_of("late-1");
    let id = format!("{late}:{hash}");
    let set = Settings::default();
    assert_eq!(code(crate::commands::play_episode(&r.app, &r.kid, late, &hash, false).await), 404);
    assert_eq!(code(crate::commands::played(&r.app, &person(), &r.kid, late, &hash, true).await), 404);
    for (name, ask) in [
        (sources::ABOUT, asked(&[("episode", json!(id))])),
        (sources::EPISODE, asked(&[("episode", json!(id))])),
        (sources::ABOUT, asked(&[("podcast", json!(late))])),
        (sources::LATEST, asked(&[])),
        (sources::CONTINUE, asked(&[])),
        (sources::PODCASTS, asked(&[])),
    ] {
        let rows = serde_json::to_string(&r.app.rows(&person(), &set, &r.kid, name, &ask).await.unwrap()).unwrap();
        assert!(!rows.contains("late-1") && !rows.contains("Late Show"), "{name}: {rows}");
    }
    let w = r.world.lock().unwrap();
    assert!(w.tickets.is_empty() && w.history.is_empty(), "something was done for a person who may not");
}

#[tokio::test]
async fn favourites_and_what_was_played_are_each_persons_own() {
    let feeds = shows(off()).await;
    let r = setup(&[feeds], quick()).await;
    let (lib, shows_lib) = (radio(&r).await, podcasts(&r).await);
    let (id, _) = station(&r, &lib, "One", "https://one.example/live").await;
    station(&r, &lib, "Two", "https://two.example/live").await;
    crate::commands::favourite(&r.app, &r.kid, id, true).await.unwrap();
    let set = Settings::default();
    let ask = || asked(&[("show", json!("favourites")), ("library", json!(lib))]);
    let theirs = r.app.rows(&person(), &set, &r.kid, sources::STATIONS, &ask()).await.unwrap();
    assert!(theirs.len() == 1 && theirs[0]["title"] == "One", "{theirs:?}");
    assert!(r.app.rows(&admin(), &set, &r.admin, sources::STATIONS, &ask()).await.unwrap().is_empty(), "another's favourite was shown");
    crate::commands::favourite(&r.app, &r.kid, id, false).await.unwrap();
    assert!(r.app.rows(&person(), &set, &r.kid, sources::STATIONS, &ask()).await.unwrap().is_empty());
    // Played, for one person.
    let story = r.app.subscribe(&r.admin.module, &shows_lib, &format!("http://{feeds}/story.xml")).await.unwrap();
    let hash = crate::store::Episode::hash_of("story-1");
    crate::commands::played(&r.app, &person(), &r.kid, story, &hash, true).await.unwrap();
    let left = |w: Who, h: Hosts| {
        let (r, set) = (&r, &set);
        async move {
            r.app
                .rows(&w, set, &h, sources::EPISODES, &asked(&[("podcast", json!(story)), ("show", json!("unplayed"))]))
                .await
                .unwrap()
                .len()
        }
    };
    assert_eq!((left(person(), r.kid.clone()).await, left(admin(), r.admin.clone()).await), (0, 1));
}

#[tokio::test]
async fn what_an_administrator_does_is_never_offered_to_anyone_else() {
    let feeds = shows(off()).await;
    let r = setup(&[feeds], quick()).await;
    let (lib, shows_lib) = (radio(&r).await, podcasts(&r).await);
    let (id, _) = station(&r, &lib, "One", "https://one.example/live").await;
    let story = r.app.subscribe(&r.admin.module, &shows_lib, &format!("http://{feeds}/story.xml")).await.unwrap();
    let ep = format!("{story}:{}", crate::store::Episode::hash_of("story-1"));
    let set = Settings::default();
    let ask =
        asked(&[("station", json!(id)), ("episode", json!(ep)), ("podcast", json!(story)), ("library", json!(lib)), ("q", json!("one"))]);
    for name in sources::NAMES {
        let rows = r.app.rows(&person(), &set, &r.admin, name, &ask).await.unwrap();
        for op in serde_json::to_string(&rows).unwrap().split("\"op\":\"wittyradio:").skip(1).map(|x| x.split('"').next().unwrap()) {
            assert!(crate::commands::FOR_ANYBODY.contains(&op), "{name} offers {op}");
        }
    }
    assert_eq!(r.dir.searches.load(Ordering::SeqCst), 0);
    // The file of shows holds feeds' addresses; what a person's own pages hold never does.
    assert!(r.app.export_shows().contains("/story.xml"));
}

#[tokio::test]
async fn shows_come_from_a_file_once_each_and_the_ones_that_fail_are_named() {
    let feeds = shows(off()).await;
    let r = setup(&[feeds], quick()).await;
    let lib = podcasts(&r).await;
    r.app.subscribe(&r.admin.module, &lib, &format!("http://{feeds}/story.xml")).await.unwrap();
    let file = format!(
        "<opml><body><outline text='Had' xmlUrl='http://{feeds}/story.xml'/><outline text='New' xmlUrl='http://{feeds}/grow.xml'/>\
         <outline text='Gone' xmlUrl='http://{feeds}/none.xml'/></body></opml>"
    );
    let (n, task) = r.app.import_shows(&r.admin.module, &lib, &file).unwrap();
    assert_eq!(n, 2);
    task.await.unwrap();
    assert_eq!(r.app.store.read(|s| s.podcasts.len()), 2);
    let state = r.app.import_state();
    assert!(state.left == 0 && state.failed == ["Gone"], "{state:?}");
    assert_eq!(code(r.app.import_shows(&r.admin.module, &lib, "not a list")), 400);
}

#[test]
fn a_library_is_narrowed_and_choosing_again_clears_it() {
    let ask = asked(&[("search", json!("one")), ("genre", json!("Jazz")), ("tag", json!("country:Netherlands|language:dutch"))]);
    let n = sources::Narrow::of(&ask);
    assert_eq!((n.search.as_str(), n.genre.as_str(), n.country.as_str(), n.language.as_str()), ("one", "Jazz", "Netherlands", "dutch"));
    assert_eq!(n.route("7"), "/library/7?search=one&genre=Jazz&tag=country%3ANetherlands%7Clanguage%3Adutch");
    assert_eq!(sources::Narrow::default().route("7"), "/library/7");
    let s = crate::store::Station {
        title: "One FM".into(),
        genres: vec!["jazz".into()],
        country: "Netherlands".into(),
        language: "Dutch".into(),
        ..Default::default()
    };
    assert!(n.takes(&s));
    assert!(!sources::Narrow { country: "Austria".into(), ..n }.takes(&s));
}

// ---------------------------------------------------------------------------
// The screens, commands and routes the module declares
// ---------------------------------------------------------------------------

fn json_file(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

#[test]
fn the_screens_and_routes_declare_what_the_module_answers() {
    let screens = json_file(include_str!("../../../screens.json"));
    let names = |key: &str, field: &str| -> Vec<String> {
        screens[key].as_array().unwrap().iter().map(|v| v[field].as_str().unwrap().to_owned()).collect()
    };
    let mut sources_declared = names("sources", "type");
    let mut sources_served: Vec<String> = sources::NAMES.iter().map(|s| (*s).to_owned()).collect();
    sources_declared.sort();
    sources_served.sort();
    assert_eq!(sources_declared, sources_served);
    let mut commands_declared = names("commands", "op");
    let mut commands_served: Vec<String> = crate::commands::NAMES.iter().map(|n| format!("wittyradio:{n}")).collect();
    commands_declared.sort();
    commands_served.sort();
    assert_eq!(commands_declared, commands_served);
    // The routes that play something take a ticket, so a player that can't sign in can use them.
    let api = json_file(include_str!("../../../api.json"));
    for (path, auth) in [
        ("/stations/{id}/stream", "ticket"),
        ("/stations/{id}/stream/hls", "ticket"),
        ("/stations/{id}/stream/now", "ticket"),
        ("/episodes/{podcast}/{hash}/stream", "ticket"),
        ("/podcasts", "user"),
        ("/stations", "user"),
        ("/podcasts.opml", "admin"),
        ("/picture", "admin"),
    ] {
        assert_eq!(api["paths"][path]["get"]["x-witty-auth"], auth, "{path}");
    }
    // The settings are the two the module reads, with their defaults.
    let set = json_file(include_str!("../../../settings.json"));
    assert_eq!(
        (set["properties"]["radioDirectory"]["default"].clone(), set["properties"]["radioChecks"]["default"].clone()),
        (json!(true), json!(false))
    );
}

#[test]
fn the_row_pages_follow_the_cursor() {
    let rows: Vec<_> = (0..5).map(|i| [("id".to_owned(), json!(i))].into_iter().collect()).collect();
    let first = sources::page(&SourceRequest { limit: Some(2), ..SourceRequest::default() }, rows.clone());
    assert_eq!((first.items.len(), first.next.as_deref(), first.total), (2, Some("2"), Some(5)));
    let last = sources::page(&SourceRequest { limit: Some(2), cursor: Some("4".into()), ..SourceRequest::default() }, rows);
    assert_eq!((last.items.len(), last.next), (1, None));
}

#[allow(dead_code)]
fn unused(_: &library::Hosts) {}

#[tokio::test]
async fn a_key_plays_only_what_the_person_sees_and_queues_nothing_else() {
    let r = setup(&[], quick()).await;
    let lib = radio(&r).await;
    let (a, _) = station(&r, &lib, "Alpha", "https://x.example/a").await;
    station(&r, &lib, "Beta", "https://x.example/b").await;
    let other = r.app.add_library(&r.admin.module, "Grown ups", RADIO).await.unwrap().id;
    let (c, item) = station(&r, &other, "Gamma", "https://x.example/c").await;
    r.world.lock().unwrap().closed.push(other.clone());
    let ask = |key: String| witty::module::PlayOpen { key: Some(key), session: "s".into(), ..Default::default() };
    let all = sources::List::library(&lib).encode();
    let p = crate::play::open(&r.app, &person(), &r.admin, &ask(format!("station/{a}?{all}"))).await.unwrap();
    assert_eq!((p.stream, p.queue.len(), p.start), (format!("/stations/{a}/stream"), 2, Some(0)));
    // The limited profile plays what it sees, and nothing else: by key, by item or out of a list.
    let closed = sources::List::library(&other).encode();
    let p = crate::play::open(&r.app, &person(), &r.kid, &ask(format!("station/{a}?{closed}"))).await.unwrap();
    assert!(p.queue.is_empty(), "{:?}", p.queue);
    assert_eq!(code(crate::play::open(&r.app, &person(), &r.kid, &ask(format!("station/{c}"))).await), 404);
    let by_item = witty::module::PlayOpen { item: Some(item), session: "s".into(), ..Default::default() };
    assert_eq!(code(crate::play::open(&r.app, &person(), &r.kid, &by_item).await), 404);
}
