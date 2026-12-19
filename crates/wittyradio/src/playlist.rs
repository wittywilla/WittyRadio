// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! Stations from an M3U or PLS playlist. The text may be hostile: entries are bounded and cleaned,
//! and an HLS playlist isn't a list of stations (its addresses are pieces of one stream). There is
//! no crate for station playlists that keeps titles and limits, and the two formats are a few lines
//! each, so they are read here.

use crate::text::{clean, valid_stream_url};

/// One import's most.
pub const MAX_STATIONS: usize = 2000;

/// A station to add.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Station {
    /// What it is called.
    pub name: String,
    /// Its stream's address.
    pub url: String,
    /// Its genre.
    pub genre: String,
}

/// The text after `prefix` when a line starts with it, in any case.
fn after<'a>(line: &'a str, prefix: &str) -> Option<&'a str> {
    let head = line.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix).then(|| &line[prefix.len()..])
}

/// `file1=...` or `Title2=...`: what it is, its number and the rest.
fn pls_key(line: &str) -> Option<(bool, &str, &str)> {
    let (file, rest) = match (after(line, "file"), after(line, "title")) {
        (Some(r), _) => (true, r),
        (None, Some(r)) => (false, r),
        _ => return None,
    };
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return None;
    }
    let value = rest[digits..].strip_prefix('=')?;
    Some((file, &rest[..digits], value))
}

/// The group a `#EXTINF` line names.
fn group_title(line: &str) -> Option<&str> {
    let lower = line.to_ascii_lowercase();
    let at = lower.find("group-title=\"")? + 13;
    let end = line[at..].find('"')?;
    Some(&line[at..at + end])
}

/// Reads stations from an M3U or PLS playlist.
pub fn parse(text: &str) -> Vec<Station> {
    let mut out = Vec::new();
    if text.contains("#EXT-X-") {
        return out;
    }
    let mut pls: Vec<(String, Station)> = Vec::new();
    let (mut name, mut genre) = (String::new(), String::new());
    for raw in text.lines() {
        if out.len() >= MAX_STATIONS {
            break;
        }
        let line = raw.trim_start_matches('\u{feff}').trim();
        if line.is_empty() {
            continue;
        }
        if let Some((is_file, n, value)) = pls_key(line) {
            let i = match pls.iter().position(|(k, _)| k == n) {
                Some(i) => i,
                None if pls.len() >= MAX_STATIONS => continue,
                None => {
                    pls.push((n.to_owned(), Station::default()));
                    pls.len() - 1
                }
            };
            if is_file {
                value.trim().clone_into(&mut pls[i].1.url);
            } else {
                pls[i].1.name = clean(value, 200);
            }
            continue;
        }
        if let Some(rest) = after(line, "#EXTINF:")
            && let Some((_, title)) = rest.split_once(',')
        {
            name = clean(title, 200);
            if let Some(g) = group_title(line) {
                genre = clean(g, 80);
            }
            continue;
        }
        if line.starts_with('#') || line.starts_with('[') {
            continue;
        }
        if valid_stream_url(line) {
            out.push(Station { name: name.clone(), url: line.to_owned(), genre: genre.clone() });
        }
        name.clear();
        genre.clear();
    }
    for (_, st) in pls {
        if valid_stream_url(&st.url) && out.len() < MAX_STATIONS {
            out.push(st);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hostile_playlist_gives_clean_stations_and_no_more_than_the_limit() {
        let got = parse(
            "#EXTM3U\n#EXTINF:-1 group-title=\"<b>Rock</b>\",<script>x</script>Name\u{202e}\nhttps://a.example/s\njavascript:alert(1)\nfile:///etc/passwd\nhttp://\n",
        );
        assert_eq!(got.len(), 1);
        assert_eq!((got[0].name.as_str(), got[0].genre.as_str()), ("xName", "Rock"));
        // An HLS playlist's segments aren't stations.
        assert!(parse("#EXTM3U\n#EXT-X-TARGETDURATION:6\nhttps://a.example/seg1.ts\n").is_empty());
        let mut big = String::from("[playlist]\n");
        for i in 0..MAX_STATIONS * 2 {
            big.push_str(&format!("File{i}=https://a.example/{i}\n"));
        }
        assert_eq!(parse(&big).len(), MAX_STATIONS);
    }

    #[test]
    fn pls_and_m3u_give_names_and_addresses() {
        let pls =
            parse("[playlist]\nNumberOfEntries=2\nFile1=https://a.example/one\nTitle1=One\nFILE2=https://a.example/two\nTITLE2=Two\n");
        assert_eq!(
            pls.iter().map(|s| (s.name.as_str(), s.url.as_str())).collect::<Vec<_>>(),
            [("One", "https://a.example/one"), ("Two", "https://a.example/two")]
        );
        let m3u = parse("\u{feff}#EXTM3U\n#EXTINF:-1,A\nhttps://a.example/a\nhttps://a.example/b\n");
        assert_eq!((m3u[0].name.as_str(), m3u[1].name.as_str()), ("A", ""));
    }

    /// Whatever text arrives, reading it neither panics nor gives too many.
    #[test]
    fn hostile_text_is_survived() {
        let pieces = [
            "#EXTM3U",
            "#EXTINF:",
            ",",
            "File",
            "Title9=",
            "=",
            "group-title=\"",
            "\"",
            "http://a.example/",
            "[playlist]",
            "\u{feff}",
            "é",
            "\n",
        ];
        let mut seed = 7u32;
        for _ in 0..300 {
            let mut s = String::new();
            for _ in 0..30 {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
                s.push_str(pieces[(seed >> 16) as usize % pieces.len()]);
            }
            assert!(parse(&s).len() <= MAX_STATIONS);
        }
    }
}
