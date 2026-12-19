// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! Finding a show to follow. The podcast directory the server has always used needs no key; the
//! open podcast index is asked as well when an administrator has given it a key and a secret, and
//! what both say is merged, one entry for a feed. Both answers go through the safe client, are
//! limited in size and time, and are cleaned: a directory is somebody else's text.

use crate::{
    fail::Fail,
    net::Client,
    text::{clean, valid_stream_url, web_url},
};
use serde::Deserialize;
use sha1::{Digest, Sha1};
use std::{collections::BTreeMap, time::Duration};

/// The podcast directory's search address. A functional endpoint: it is what answers, not a name
/// that is shown anywhere.
pub const DEFAULT_DIRECTORY: &str = "https://itunes.apple.com/search";
/// The open podcast index's search address, also a functional endpoint.
pub const OPEN_INDEX: &str = "https://api.podcastindex.org/api/1.0/search/byterm";
/// How many a directory is asked for.
pub const LIMIT: usize = 15;
/// How long both are given.
const TIME: Duration = Duration::from_secs(15);
/// The most of an answer that is read.
const MAX_ANSWER: usize = 2 << 20;
/// The shortest words that are searched for.
pub const MIN_WORDS: usize = 2;
/// What a directory is asked as.
const AGENT: &str = "WittyMediaServer/0.10 (podcast search)";

/// Where the two directories are: tests point them at servers of their own.
#[derive(Debug, Clone, Copy)]
pub struct Where {
    /// The keyless directory.
    pub directory: &'static str,
    /// The index that needs a key.
    pub index: &'static str,
}

impl Default for Where {
    fn default() -> Self {
        Self { directory: DEFAULT_DIRECTORY, index: OPEN_INDEX }
    }
}

/// A show a directory knows.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Hit {
    /// Its title.
    pub title: String,
    /// Who makes it.
    pub author: String,
    /// Where its feed is.
    pub feed: String,
    /// Its picture's address.
    pub image: String,
    /// What it is about, in a word.
    pub genre: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct DirAnswer {
    results: Vec<DirEntry>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct DirEntry {
    collection_name: String,
    artist_name: String,
    feed_url: String,
    artwork_url600: String,
    primary_genre_name: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct IndexAnswer {
    feeds: Vec<IndexEntry>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct IndexEntry {
    title: String,
    author: String,
    url: String,
    image: String,
    artwork: String,
    categories: Option<BTreeMap<String, String>>,
}

fn hit(title: &str, author: &str, feed: &str, image: &str, genre: &str) -> Option<Hit> {
    let feed = feed.trim();
    if !valid_stream_url(feed) || web_url(feed) != feed {
        return None;
    }
    let title = clean(title, 200);
    Some(Hit {
        title: if title.is_empty() { "Untitled".into() } else { title },
        author: clean(author, 120),
        feed: feed.to_owned(),
        image: web_url(image),
        genre: clean(genre, 60),
    })
}

/// What stands for a feed whatever its spelling.
fn same_feed(feed: &str) -> String {
    feed.trim().to_ascii_lowercase().replacen("http://", "https://", 1).trim_end_matches('/').to_owned()
}

async fn ask(client: &Client, url: &str, headers: &[(&str, &str)]) -> Result<Vec<u8>, Fail> {
    let unanswered = || Fail::new(502, "the podcast directory did not answer");
    let mut res = client.get(url, headers).await.map_err(|_| unanswered())?;
    if res.status != 200 {
        return Err(unanswered());
    }
    let (body, more) = res.read_limited(MAX_ANSWER).await.map_err(|_| unanswered())?;
    if more {
        return Err(Fail::new(502, "unexpected answer from the podcast directory"));
    }
    Ok(body)
}

fn encode(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

async fn from_directory(client: &Client, base: &str, words: &str) -> Result<Vec<Hit>, Fail> {
    let body =
        ask(client, &format!("{base}?media=podcast&entity=podcast&limit={LIMIT}&term={}", encode(words)), &[("User-Agent", AGENT)]).await?;
    let a: DirAnswer = serde_json::from_slice(&body).map_err(|_| Fail::new(502, "unexpected answer from the podcast directory"))?;
    Ok(a.results
        .iter()
        .filter_map(|x| hit(&x.collection_name, &x.artist_name, &x.feed_url, &x.artwork_url600, &x.primary_genre_name))
        .take(LIMIT)
        .collect())
}

/// The headers the open index asks for: the key, the time, and a SHA-1 over key, secret and time.
pub fn index_headers(key: &str, secret: &str, at: i64) -> [(&'static str, String); 4] {
    let date = at.to_string();
    let sum = Sha1::digest(format!("{key}{secret}{date}"));
    let auth: String = sum.iter().map(|b| format!("{b:02x}")).collect();
    [("User-Agent", AGENT.to_owned()), ("X-Auth-Date", date), ("X-Auth-Key", key.to_owned()), ("Authorization", auth)]
}

async fn from_index(client: &Client, base: &str, words: &str, key: &str, secret: &str, at: i64) -> Result<Vec<Hit>, Fail> {
    let headers = index_headers(key, secret, at);
    let pairs: Vec<(&str, &str)> = headers.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let body = ask(client, &format!("{base}?q={}&max={LIMIT}", encode(words)), &pairs).await?;
    let a: IndexAnswer = serde_json::from_slice(&body).map_err(|_| Fail::new(502, "unexpected answer from the podcast directory"))?;
    Ok(a.feeds
        .iter()
        .filter_map(|x| {
            let genre = x.categories.as_ref().and_then(|c| c.values().next()).cloned().unwrap_or_default();
            hit(&x.title, &x.author, &x.url, if x.image.is_empty() { &x.artwork } else { &x.image }, &genre)
        })
        .take(LIMIT)
        .collect())
}

/// Searches the directory, and the open index too when there are keys for it. Entries with no
/// feed are left out, and one feed is one entry.
pub async fn search(client: &Client, at: Where, words: &str, keys: Option<(&str, &str)>, now: i64) -> Result<Vec<Hit>, Fail> {
    let words = words.trim();
    if words.chars().count() < MIN_WORDS {
        return Ok(Vec::new());
    }
    let words: String = words.chars().take(100).collect();
    let both = async {
        let first = from_directory(client, at.directory, &words);
        let second = async {
            match keys {
                Some((k, s)) if !k.is_empty() && !s.is_empty() => Some(from_index(client, at.index, &words, k, s, now).await),
                _ => None,
            }
        };
        tokio::join!(first, second)
    };
    let (first, second) = tokio::time::timeout(TIME, both).await.map_err(|_| Fail::new(502, "the podcast directory did not answer"))?;
    let mut out: Vec<Hit> = Vec::new();
    let mut failure = None;
    let mut answered = false;
    for r in [Some(first), second].into_iter().flatten() {
        match r {
            Ok(hits) => {
                answered = true;
                for h in hits {
                    if !out.iter().any(|o| same_feed(&o.feed) == same_feed(&h.feed)) {
                        out.push(h);
                    }
                }
            }
            Err(f) => failure = Some(f),
        }
    }
    match (answered, failure) {
        (false, Some(f)) => Err(f),
        _ => Ok(out),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::serve;
    use axum::{
        Router,
        body::Body,
        http::{HeaderMap, Uri, header},
        response::Response,
    };
    use serde_json::json;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    fn leak(addr: std::net::SocketAddr, path: &str) -> &'static str {
        Box::leak(format!("http://{addr}{path}").into_boxed_str())
    }

    fn json_reply(v: serde_json::Value) -> Response {
        Response::builder().header(header::CONTENT_TYPE, "application/json").body(Body::from(v.to_string())).unwrap()
    }

    /// A directory that answers as the real one does, with hostile entries among the good.
    async fn directory(asked: Arc<AtomicUsize>) -> std::net::SocketAddr {
        serve(Router::new().fallback(move |uri: Uri| {
            let asked = asked.clone();
            async move {
                asked.fetch_add(1, Ordering::SeqCst);
                let q = uri.query().unwrap_or("");
                assert!(q.contains("media=podcast") && q.contains("entity=podcast") && q.contains("limit=15") && q.contains("term=made+up"), "{q}");
                let mut results = vec![
                    json!({"collectionName": "<b>Made-Up</b> Hour", "artistName": "Nobody\u{202e}", "feedUrl": "https://feeds.example/hour", "artworkUrl600": "https://img.example/h.png", "primaryGenreName": "Comedy"}),
                    json!({"collectionName": "No Feed", "artistName": "X"}),
                    json!({"collectionName": "A File", "feedUrl": "file:///etc/passwd"}),
                    json!({"collectionName": "Script Art", "feedUrl": "https://feeds.example/s", "artworkUrl600": "javascript:alert(1)"}),
                ];
                for i in 0..40 {
                    results.push(json!({"collectionName": format!("More {i}"), "feedUrl": format!("https://feeds.example/more{i}")}));
                }
                json_reply(json!({"resultCount": results.len(), "results": results}))
            }
        }))
        .await
    }

    #[tokio::test]
    async fn the_podcast_directory_is_asked_cleaned_and_limited() {
        let asked = Arc::new(AtomicUsize::new(0));
        let at = directory(asked.clone()).await;
        let client = Client::allowing(&[at]);
        let w = Where { directory: leak(at, "/search"), index: "http://unused.example/" };
        let hits = search(&client, w, "made up", None, 1).await.unwrap();
        assert_eq!(hits.len(), LIMIT, "more than the limit");
        assert_eq!(
            (hits[0].title.as_str(), hits[0].author.as_str(), hits[0].genre.as_str()),
            ("Made-Up Hour", "Nobody", "Comedy"),
            "{:?}",
            hits[0]
        );
        assert!(hits.iter().all(|h| !h.feed.starts_with("file:") && h.title != "No Feed" && h.title != "A File"));
        assert_eq!(hits.iter().find(|h| h.title == "Script Art").unwrap().image, "", "a picture that isn't the web");
        // Too short to search: nothing is asked.
        let before = asked.load(Ordering::SeqCst);
        assert!(search(&client, w, " a ", None, 1).await.unwrap().is_empty());
        assert_eq!(asked.load(Ordering::SeqCst), before);
        // Not the internet: the real client refuses a directory on this machine.
        assert_eq!(search(&Client::new(), w, "made up", None, 1).await.unwrap_err().status, 502);
    }

    #[tokio::test]
    async fn an_answer_too_big_or_too_wrong_or_too_slow_is_refused() {
        let (huge, _) = crate::testkit::serve_huge_directory().await;
        let (junk, _) = crate::testkit::serve_text("not json at all", 200).await;
        let (down, _) = crate::testkit::serve_text("[]", 500).await;
        for at in [huge, junk, down] {
            let client = Client::allowing(&[at]);
            let w = Where { directory: leak(at, "/x"), index: "http://unused.example/" };
            assert_eq!(search(&client, w, "made up", None, 1).await.unwrap_err().status, 502, "{at}");
        }
    }

    #[tokio::test]
    async fn the_open_index_is_signed_and_merged_without_duplicates() {
        let asked = Arc::new(AtomicUsize::new(0));
        let dir = directory(asked.clone()).await;
        let index_asked = Arc::new(AtomicUsize::new(0));
        let ia = index_asked.clone();
        let index = serve(Router::new().fallback(move |headers: HeaderMap, uri: Uri| {
            let ia = ia.clone();
            async move {
                ia.fetch_add(1, Ordering::SeqCst);
                let h = |n: &str| headers.get(n).and_then(|v| v.to_str().ok()).unwrap_or("").to_owned();
                // SHA-1 of key + secret + date, in hex: the index's own rule.
                let want = index_headers("the-key", "the-secret", h("x-auth-date").parse().unwrap())[3].1.clone();
                let ok = h("x-auth-key") == "the-key" && h("authorization") == want && h("user-agent").contains("WittyMediaServer");
                assert!(uri.query().unwrap_or("").contains("q=made+up") && uri.query().unwrap_or("").contains("max=15"));
                if !ok {
                    return Response::builder().status(401).body(Body::empty()).unwrap();
                }
                json_reply(json!({"feeds": [
                    {"title": "Made-Up Hour", "author": "Nobody", "url": "https://FEEDS.example/hour/", "image": "https://img.example/h.png", "categories": {"1": "Comedy"}},
                    {"title": "Only Here", "author": "Someone", "url": "https://feeds.example/only", "artwork": "https://img.example/o.png", "categories": null},
                    {"title": "No Feed", "url": ""}
                ]}))
            }
        }))
        .await;
        let client = Client::allowing(&[dir, index]);
        let w = Where { directory: leak(dir, "/s"), index: leak(index, "/q") };
        // Without keys the index is never asked.
        let plain = search(&client, w, "made up", None, 1_800_000_000).await.unwrap();
        assert_eq!(index_asked.load(Ordering::SeqCst), 0);
        assert!(!plain.iter().any(|h| h.title == "Only Here"));
        for none in [Some(("", "x")), Some(("x", ""))] {
            search(&client, w, "made up", none, 1).await.unwrap();
        }
        assert_eq!(index_asked.load(Ordering::SeqCst), 0, "asked without both a key and a secret");
        // With them, both are asked, and one feed is one entry.
        let both = search(&client, w, "made up", Some(("the-key", "the-secret")), 1_800_000_000).await.unwrap();
        assert_eq!(index_asked.load(Ordering::SeqCst), 1);
        assert_eq!(both.iter().filter(|h| same_feed(&h.feed) == "https://feeds.example/hour").count(), 1, "{both:?}");
        assert!(both.iter().any(|h| h.title == "Only Here" && h.image == "https://img.example/o.png"));
        // A wrong secret is the index failing: the directory's answers still come.
        let wrong = search(&client, w, "made up", Some(("the-key", "wrong")), 1_800_000_000).await.unwrap();
        assert_eq!(wrong.len(), plain.len());
        // Both failing is a failure.
        let dead = Where { directory: leak(index, "/q2"), index: leak(index, "/q") };
        assert_eq!(search(&client, dead, "made up", Some(("the-key", "wrong")), 1_800_000_000).await.unwrap_err().status, 502);
    }

    #[test]
    fn the_index_signature_is_a_sha1_in_hex() {
        // sha1("abc") is well known; the date stands where it would in the real rule.
        let h = index_headers("a", "b", 0);
        assert_eq!(h[3].1.len(), 40);
        assert_eq!((h[1].1.as_str(), h[2].1.as_str()), ("0", "a"));
        let abc = index_headers("a", "b", 0)[3].1.clone();
        use sha1::{Digest, Sha1};
        let expect: String = Sha1::digest(b"ab0").iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(abc, expect);
        assert_eq!(expect.len(), 40);
    }
}
