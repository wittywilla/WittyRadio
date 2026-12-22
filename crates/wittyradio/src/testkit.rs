// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! Servers for tests to talk to, on this machine: a fake directory, and stations that behave.
//! Nothing here reaches the internet, and nothing is played.

use crate::{directory::Directory, net::Client};
use axum::{
    Router,
    body::Body,
    extract::State,
    http::{HeaderMap, StatusCode, Uri, header},
    response::Response,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

/// Directory ids for tests.
pub const DIR_A: &str = "11111111-1111-1111-1111-111111111111";
/// A second station.
pub const DIR_B: &str = "22222222-2222-2222-2222-222222222222";
/// A third, which the directory doesn't have.
pub const DIR_C: &str = "33333333-3333-3333-3333-333333333333";

/// Serves a router on this machine.
pub async fn serve(app: Router) -> SocketAddr {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = l.local_addr().unwrap();
    tokio::spawn(async move { drop(axum::serve(l, app).await) });
    at
}

/// A server that answers every request with this text and status, and counts them.
pub async fn serve_text(text: &'static str, status: u16) -> (SocketAddr, Arc<AtomicUsize>) {
    let counter = Arc::new(AtomicUsize::new(0));
    let c = counter.clone();
    let app = Router::new().fallback(move || {
        let c = c.clone();
        async move {
            c.fetch_add(1, Ordering::SeqCst);
            Response::builder().status(status).body(Body::from(text)).unwrap()
        }
    });
    (serve(app).await, counter)
}

/// A server whose answer is far longer than any directory's, and which counts its requests.
pub async fn serve_huge_directory() -> (SocketAddr, Arc<AtomicUsize>) {
    let counter = Arc::new(AtomicUsize::new(0));
    let c = counter.clone();
    let body: Arc<String> = Arc::new(format!("[{}]", "{\"name\":\"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\"},".repeat(130_000)));
    let app = Router::new().fallback(move || {
        let (c, body) = (c.clone(), body.clone());
        async move {
            c.fetch_add(1, Ordering::SeqCst);
            Response::builder().body(Body::from(body.as_str().to_owned())).unwrap()
        }
    });
    (serve(app).await, counter)
}

/// A server that accepts connections and never says a word.
pub async fn serve_silent() -> SocketAddr {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = l.local_addr().unwrap();
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((s, _)) = l.accept().await {
            held.push(s);
        }
    });
    at
}

/// A station of the fake directory, as the directory words it.
pub fn good_station(id: &str, name: &str) -> Value {
    json!({"stationuuid": id, "name": name, "url": format!("http://stream.example/{name}"), "url_resolved": format!("https://cdn.example/{name}.mp3"),
        "homepage": format!("https://example.com/{name}"), "favicon": "https://example.com/logo.png", "tags": "jazz,  smooth ,jazz,<b>funk</b>",
        "country": "Netherlands", "countrycode": "nl", "language": "dutch,english", "codec": "mp3", "bitrate": 128, "hls": 0, "lastcheckok": 1, "votes": 5})
}

/// A directory that answers as the real one does, with hostile entries among the good.
pub struct FakeDirectory {
    /// Where it is.
    pub addr: SocketAddr,
    /// How many searches it heard.
    pub searches: AtomicUsize,
    /// How many by-id reads.
    pub by_uuid: AtomicUsize,
    /// How many clicks.
    pub clicks: AtomicUsize,
    /// Something asked without a descriptive User-Agent.
    pub bad_agent: AtomicBool,
    /// Its stations, by id.
    pub stations: Mutex<BTreeMap<String, Value>>,
    last_query: Mutex<String>,
}

fn json_answer(v: &Value) -> Response {
    Response::builder().header(header::CONTENT_TYPE, "application/json").body(Body::from(v.to_string())).unwrap()
}

async fn answer(State(f): State<Arc<FakeDirectory>>, uri: Uri, headers: HeaderMap) -> Response {
    if !headers.get(header::USER_AGENT).and_then(|v| v.to_str().ok()).is_some_and(|u| u.contains("WittyMediaServer")) {
        f.bad_agent.store(true, Ordering::SeqCst);
    }
    let q: BTreeMap<String, String> = url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes()).into_owned().collect();
    let path = uri.path();
    match path {
        "/json/stations/search" => {
            f.searches.fetch_add(1, Ordering::SeqCst);
            *f.last_query.lock().unwrap() = uri.query().unwrap_or("").to_owned();
            assert_eq!(q.get("hidebroken").map(String::as_str), Some("true"), "search without hidebroken");
            if q.get("name").map(String::as_str) == Some("none") {
                return json_answer(&json!([]));
            }
            let a = f.stations.lock().unwrap().get(DIR_A).cloned().unwrap_or(Value::Null);
            json_answer(&json!([
                a,
                {"stationuuid": DIR_B, "name": "<script>alert(1)</script>Bad\u{202e}", "url": "http://cdn.example/b", "favicon": "javascript:alert(1)",
                    "homepage": "http://192.168.1.1/admin", "tags": "x", "codec": "UNKNOWN", "bitrate": -5, "countrycode": "<>"},
                {"stationuuid": "33333333-3333-3333-3333-333333333330", "name": "Private", "url": "http://192.168.1.10:8000/stream"},
                {"stationuuid": "33333333-3333-3333-3333-333333333331", "name": "Loopback", "url": "http://localhost/x"},
                {"stationuuid": "33333333-3333-3333-3333-333333333332", "name": "File", "url": "file:///etc/passwd"},
                {"stationuuid": "33333333-3333-3333-3333-333333333333", "name": "Password", "url": "http://me:secret@cdn.example/x"},
                {"stationuuid": "../../etc/passwd", "name": "Bad ID", "url": "http://cdn.example/y"},
            ]))
        }
        "/json/stations/byuuid" => {
            f.by_uuid.fetch_add(1, Ordering::SeqCst);
            let all = f.stations.lock().unwrap();
            let out: Vec<Value> =
                q.get("uuids").map(String::as_str).unwrap_or("").split(',').filter_map(|id| all.get(id).cloned()).collect();
            json_answer(&Value::Array(out))
        }
        "/json/stations/byurl" => {
            if q.get("url").map(String::as_str) == Some("http://by.example/stream") {
                return json_answer(&json!([good_station(DIR_C, "Charlie")]));
            }
            json_answer(&json!([]))
        }
        p if p.starts_with("/json/url/") => {
            f.clicks.fetch_add(1, Ordering::SeqCst);
            json_answer(&json!({"ok": true}))
        }
        "/json/countries" => json_answer(&json!([
            {"name": "Netherlands", "iso_3166_1": "NL", "stationcount": 10},
            {"name": "<b>Bad</b>", "iso_3166_1": "<>", "stationcount": 3},
            {"name": "Austria", "iso_3166_1": "AT", "stationcount": 4}])),
        "/json/tags" => json_answer(&json!([{"name": "jazz", "stationcount": 10}, {"name": "", "stationcount": 3}])),
        "/json/languages" => json_answer(&json!([{"name": "dutch", "iso_639": "nl", "stationcount": 10}])),
        _ => Response::builder().status(StatusCode::NOT_FOUND).body(Body::empty()).unwrap(),
    }
}

impl FakeDirectory {
    /// Starts it, with two stations.
    pub async fn start() -> Arc<Self> {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let me = Arc::new(Self {
            addr: l.local_addr().unwrap(),
            searches: AtomicUsize::new(0),
            by_uuid: AtomicUsize::new(0),
            clicks: AtomicUsize::new(0),
            bad_agent: AtomicBool::new(false),
            stations: Mutex::new(
                [(DIR_A.to_owned(), good_station(DIR_A, "Alpha")), (DIR_B.to_owned(), good_station(DIR_B, "Bravo"))].into(),
            ),
            last_query: Mutex::new(String::new()),
        });
        let app = Router::new().fallback(answer).with_state(me.clone());
        tokio::spawn(async move { drop(axum::serve(l, app).await) });
        me
    }

    /// The directory, as the module reaches it: one server, which is this.
    pub fn directory(&self) -> Directory {
        Directory::new(Client::allowing(&[self.addr]), vec![format!("http://{}", self.addr)])
    }

    /// The query of the last search.
    pub fn last_query(&self) -> String {
        self.last_query.lock().unwrap().clone()
    }
}
