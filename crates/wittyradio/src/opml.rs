// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! Lists of shows as OPML, the format podcast apps give their subscriptions to each other in. A
//! file from elsewhere may be hostile: it is read as a stream with `quick-xml` (which fetches
//! nothing and expands no entities of its own), so neither its depth nor its size costs memory, and
//! what it names is limited and cleaned.

use crate::text::{clean, valid_stream_url, web_url};
use quick_xml::{
    Reader, Writer,
    events::{BytesDecl, BytesEnd, BytesStart, BytesText, Event},
};
use std::collections::HashSet;

/// The most of a file that is read.
pub const MAX_FILE: usize = 4 << 20;
/// The most shows taken from one file.
pub const MOST_SHOWS: usize = 500;

/// A show of a list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Outline {
    /// What the list calls it.
    pub title: String,
    /// Where its feed is.
    pub feed: String,
}

/// The shows of an OPML file, each feed once, in the order they come.
pub fn read(text: &str) -> Result<Vec<Outline>, &'static str> {
    const WRONG: &str = "That isn't an OPML file.";
    if text.len() > MAX_FILE {
        return Err("That file is too big.");
    }
    let mut r = Reader::from_str(text.trim_start_matches('\u{feff}'));
    let (mut out, mut seen, mut opml) = (Vec::new(), HashSet::new(), false);
    loop {
        match r.read_event() {
            Ok(Event::Start(e) | Event::Empty(e)) => {
                if e.local_name().as_ref().eq_ignore_ascii_case(b"opml") {
                    opml = true;
                } else if !opml {
                    return Err(WRONG);
                } else if e.local_name().as_ref().eq_ignore_ascii_case(b"outline")
                    && let Some(o) = outline(&e)
                    && seen.insert(o.feed.clone())
                {
                    out.push(o);
                    if out.len() >= MOST_SHOWS {
                        break;
                    }
                }
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            // What was read before it broke off is still a list of shows.
            Err(_) if !out.is_empty() => break,
            Err(_) => return Err(WRONG),
        }
    }
    if opml { Ok(out) } else { Err(WRONG) }
}

/// A show's line, when it has a feed on the web.
fn outline(e: &BytesStart<'_>) -> Option<Outline> {
    let (mut feed, mut title, mut text) = (String::new(), String::new(), String::new());
    for a in e.html_attributes().with_checks(false).flatten() {
        let raw = String::from_utf8_lossy(&a.value);
        let value = html_escape::decode_html_entities(&raw);
        match a.key.local_name().as_ref().to_ascii_lowercase().as_slice() {
            b"xmlurl" => feed = web_url(&value),
            b"title" => title = clean(&value, 200),
            b"text" => text = clean(&value, 200),
            _ => {}
        }
    }
    let title = if title.is_empty() { text } else { title };
    valid_stream_url(&feed).then_some(Outline { title, feed })
}

/// An OPML file of these shows.
pub fn write(shows: &[Outline]) -> String {
    let mut w = Writer::new_with_indent(Vec::new(), b' ', 2);
    let mut all = vec![
        Event::Decl(BytesDecl::new("1.0", Some("UTF-8"), None)),
        Event::Start(BytesStart::new("opml").with_attributes([("version", "2.0")])),
        Event::Start(BytesStart::new("head")),
        Event::Start(BytesStart::new("title")),
        Event::Text(BytesText::new("Podcasts")),
        Event::End(BytesEnd::new("title")),
        Event::End(BytesEnd::new("head")),
        Event::Start(BytesStart::new("body")),
    ];
    all.extend(shows.iter().map(|s| {
        let named = [("type", "rss"), ("text", s.title.as_str()), ("title", s.title.as_str()), ("xmlUrl", s.feed.as_str())];
        Event::Empty(BytesStart::new("outline").with_attributes(named))
    }));
    all.extend([Event::End(BytesEnd::new("body")), Event::End(BytesEnd::new("opml"))]);
    for e in all {
        // It is written into memory, which doesn't fail.
        let _ = w.write_event(e);
    }
    String::from_utf8(w.into_inner()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_written_is_read_back() {
        let shows = [
            Outline { title: "Tea & <Talk> \"live\"".into(), feed: "https://feeds.example/a.xml?x=1&y=2".into() },
            Outline { title: "Second".into(), feed: "http://feeds.example/b".into() },
        ];
        let text = write(&shows);
        assert!(text.starts_with("<?xml") && text.contains("&amp;"), "{text}");
        let back = read(&text).unwrap();
        assert_eq!(back.iter().map(|o| o.feed.as_str()).collect::<Vec<_>>(), shows.iter().map(|o| o.feed.as_str()).collect::<Vec<_>>());
        assert_eq!(back[1].title, "Second");
        assert!(!back[0].title.contains('<'));
    }

    #[test]
    fn a_hostile_list_gives_only_web_feeds_and_no_more_than_the_limit() {
        let mut deep = String::from("<opml><body>");
        deep.push_str(&"<outline text='x'>".repeat(100_000));
        deep.push_str("<outline xmlUrl='https://feeds.example/deep'/>");
        assert_eq!(read(&deep).unwrap().len(), 1);
        let bad = "<opml><body><outline xmlUrl='file:///etc/passwd'/><outline xmlUrl='javascript:alert(1)'/><outline text='folder'/>\
                   <outline text='A' xmlUrl='https://a.example/f'/><outline text='A again' xmlUrl='https://a.example/f'/></body></opml>";
        assert_eq!(read(bad).unwrap(), [Outline { title: "A".into(), feed: "https://a.example/f".into() }]);
        let many: String = (0..2000).map(|i| format!("<outline xmlUrl='https://a.example/{i}'/>")).collect();
        assert_eq!(read(&format!("<opml><body>{many}</body></opml>")).unwrap().len(), MOST_SHOWS);
        for not in ["", "hello", "<html><outline xmlUrl='https://a.example/f'/></html>"] {
            assert!(read(not).is_err(), "{not}");
        }
    }
}
