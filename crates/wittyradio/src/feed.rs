// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! A podcast feed: fetched through the safe client, read with the `rss` crate and its iTunes
//! extension, and cut down to what the library keeps. A feed is a stranger's text, so what it
//! names is cleaned and what it says about sizes is not believed.

use crate::{
    net::Client,
    text::{codec_for_mime, first_non_empty, parse_duration, parse_pub, plain, web_url},
};
use std::time::Duration;

/// The most episodes taken from one feed: a hostile one could otherwise fill the store.
pub const MAX_ITEMS: usize = 5000;
/// The most of a feed that is read.
pub const MAX_FEED: usize = 20 << 20;
/// How long a feed has to arrive.
pub const FETCH_TIME: Duration = Duration::from_secs(30);
/// What this server calls itself to feeds and episodes.
pub const USER_AGENT: &str = "WittyMediaServer/0.4 (podcasts)";

/// One episode as a feed lists it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FeedEpisode {
    /// Its title.
    pub title: String,
    /// What identifies it across reads: its guid, else its enclosure.
    pub guid: String,
    /// The audio's web address.
    pub enclosure: String,
    /// The audio's codec: mp3, aac or opus.
    pub codec: String,
    /// `YYYY-MM-DD`, or nothing.
    pub published: String,
    /// Seconds.
    pub runtime: f64,
    /// Its notes, as plain text.
    pub summary: String,
    /// Its number.
    pub episode: Option<i64>,
    /// Its season.
    pub season: Option<i64>,
    /// Marked explicit.
    pub explicit: bool,
    /// Its picture's web address.
    pub image: String,
}

/// A feed.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Feed {
    /// The show's title.
    pub title: String,
    /// Who makes it.
    pub author: String,
    /// What it is about, as plain text.
    pub description: String,
    /// Its picture's web address.
    pub image: String,
    /// Its episodes, newest first as the feed has them.
    pub episodes: Vec<FeedEpisode>,
}

/// Reads a feed.
pub fn parse(bytes: &[u8]) -> Result<Feed, String> {
    let ch = rss::Channel::read_from(bytes).map_err(|e| format!("not a podcast feed: {}", plain(&e.to_string())))?;
    if ch.title().is_empty() {
        return Err("not a podcast feed".into());
    }
    let itunes = ch.itunes_ext();
    // The itunes picture is usually the larger one.
    let image = {
        let a = web_url(itunes.and_then(|i| i.image()).unwrap_or(""));
        if a.is_empty() { web_url(ch.image().map_or("", |i| i.url())) } else { a }
    };
    let episodes = ch
        .items()
        .iter()
        .take(MAX_ITEMS)
        .filter_map(|it| {
            let enc = it.enclosure()?;
            let enclosure = web_url(enc.url());
            if enclosure.is_empty() {
                return None; // no episode, or not on the web
            }
            let x = it.itunes_ext();
            let explicit =
                x.and_then(|x| x.explicit()).is_some_and(|e| ["true", "yes", "explicit"].iter().any(|w| e.trim().eq_ignore_ascii_case(w)));
            let num = |v: Option<&str>| v.and_then(|v| v.trim().parse::<i64>().ok());
            Some(FeedEpisode {
                title: it.title().unwrap_or("").trim().to_owned(),
                guid: first_non_empty(&[it.guid().map_or("", |g| g.value()), enclosure.as_str()]).to_owned(),
                codec: codec_for_mime(enc.mime_type(), &enclosure).into(),
                published: parse_pub(it.pub_date().unwrap_or("")),
                runtime: parse_duration(x.and_then(|x| x.duration()).unwrap_or("")),
                summary: plain(first_non_empty(&[x.and_then(|x| x.summary()).unwrap_or(""), it.description().unwrap_or("")])),
                episode: num(x.and_then(|x| x.episode())),
                season: num(x.and_then(|x| x.season())),
                explicit,
                image: web_url(x.and_then(|x| x.image()).unwrap_or("")),
                enclosure,
            })
        })
        .collect();
    Ok(Feed {
        title: ch.title().to_owned(),
        author: itunes.and_then(|i| i.author()).unwrap_or("").to_owned(),
        description: plain(ch.description()),
        image,
        episodes,
    })
}

/// Downloads and reads a feed (at most 20 MB, in 30 seconds).
pub async fn fetch(client: &Client, url: &str) -> Result<Feed, String> {
    let u = url.trim();
    let web = url::Url::parse(u).is_ok_and(|p| matches!(p.scheme(), "http" | "https"));
    if !web {
        return Err("enter the feed's web address (http:// or https://)".into());
    }
    let bytes = tokio::time::timeout(FETCH_TIME, async {
        let mut res = client.get(u, &[("User-Agent", USER_AGENT)]).await.map_err(|e| e.to_string())?;
        if res.status != 200 {
            return Err(format!("the feed answered {}", res.status));
        }
        res.read_limited(MAX_FEED).await.map(|(b, _)| b).map_err(|e| e.to_string())
    })
    .await
    .map_err(|_| "the feed didn't answer in time".to_owned())??;
    parse(&bytes)
}

#[cfg(test)]
pub const TEST_FEED: &str = r#"<?xml version="1.0"?>
<rss version="2.0" xmlns:itunes="http://www.itunes.com/dtds/podcast-1.0.dtd">
<channel>
  <title>Test Cast</title><itunes:author>Host</itunes:author><description>&lt;p&gt;About &amp;amp; more&lt;/p&gt;</description>
  <itunes:image href="https://example.com/cover.jpg"/>
  <item>
    <title>Episode 2</title><guid>ep-2</guid><pubDate>Tue, 14 Oct 2025 10:00:00 +0000</pubDate>
    <itunes:duration>1:02:03</itunes:duration><itunes:episode>2</itunes:episode><itunes:explicit>yes</itunes:explicit>
    <enclosure url="https://example.com/2.mp3" type="audio/mpeg" length="1"/>
  </item>
</channel>
</rss>"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_feed_is_read_with_its_show_and_episodes() {
        let f = parse(TEST_FEED.as_bytes()).unwrap();
        assert_eq!((f.title.as_str(), f.author.as_str(), f.image.as_str()), ("Test Cast", "Host", "https://example.com/cover.jpg"));
        assert_eq!(f.description, "About & more");
        assert_eq!(f.episodes.len(), 1);
        let e = &f.episodes[0];
        assert_eq!((e.title.as_str(), e.guid.as_str(), e.published.as_str(), e.codec.as_str()), ("Episode 2", "ep-2", "2025-10-14", "mp3"));
        assert_eq!((e.runtime, e.episode, e.season, e.explicit), (3723.0, Some(2), None, true));
        assert_eq!(e.enclosure, "https://example.com/2.mp3");
    }

    #[test]
    fn what_is_not_a_feed_or_not_the_web_is_left_out() {
        assert!(parse(b"<html>nope</html>").is_err());
        assert!(parse(b"<rss version=\"2.0\"><channel><description>x</description></channel></rss>").is_err());
        let f = parse(
            br#"<rss version="2.0"><channel><title>T</title><image><url>https://a.example/i.png</url></image>
            <item><title>A</title><enclosure url="file:///etc/passwd" type="audio/mpeg"/></item>
            <item><title>B</title></item>
            <item><title>C</title><enclosure url="https://a.example/c.ogg" type="audio/ogg"/></item></channel></rss>"#,
        )
        .unwrap();
        assert_eq!(f.image, "https://a.example/i.png");
        assert_eq!(f.episodes.len(), 1);
        assert_eq!(
            (f.episodes[0].title.as_str(), f.episodes[0].codec.as_str(), f.episodes[0].guid.as_str()),
            ("C", "opus", "https://a.example/c.ogg")
        );
    }

    #[test]
    fn a_feed_reads_no_file_and_grows_no_text_through_its_entities() {
        let dir = std::env::temp_dir().join(format!("wittyradio-entity-{}", std::process::id()));
        std::fs::write(&dir, "TOP SECRET").unwrap();
        let at = dir.to_string_lossy().replace('\\', "/");
        let doc = format!(
            r#"<!DOCTYPE x [<!ENTITY e SYSTEM "file:///{at}">]><rss version="2.0"><channel><title>a&e;b</title>
            <item><title>c&e;d</title><enclosure url="https://a.example/c.mp3" type="audio/mpeg"/></item></channel></rss>"#
        );
        let read = parse(doc.as_bytes());
        std::fs::remove_file(&dir).unwrap();
        assert!(!format!("{read:?}").contains("SECRET"), "{read:?}");
        // Ten names, each ten of the one before: a billion letters, if they were written out.
        let mut names = String::from("<!ENTITY l0 \"lol\">");
        for n in 1..10 {
            names += &format!("<!ENTITY l{n} \"{}\">", format!("&l{};", n - 1).repeat(10));
        }
        let doc = format!(r#"<!DOCTYPE x [{names}]><rss version="2.0"><channel><title>T&l9;</title></channel></rss>"#);
        assert!(parse(doc.as_bytes()).map_or(0, |f| f.title.len()) < 100);
    }
}
