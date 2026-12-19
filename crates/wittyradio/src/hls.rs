// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! A station's HLS playlist, rewritten so a player only ever talks to this server: every address in
//! it leads back through the relay, which checks each answer. Video is left out, and an encrypted
//! stream is refused and never unlocked. The playlist is a station's own text, so each line is read
//! on its own and nothing is trusted to be well formed.

use crate::text::{clean, valid_stream_url};
use url::Url;

/// The most a rewritten playlist can come to. Its input is limited, but a short line can become a
/// long link: 2 MB from a station could come to gigabytes here.
pub const MAX_REWRITTEN: usize = 8 << 20;

/// Why a playlist can't be relayed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HlsError {
    /// The address gave something other than sound.
    NotAudio,
    /// The stream's sound is encrypted, which is never undone here.
    Encrypted,
}

/// One attribute of an HLS tag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attr {
    /// In capitals.
    pub key: String,
    /// Without its quotes.
    pub value: String,
}

/// Reads `KEY=value,KEY="value, with commas"`. A value can hold words that look like another
/// attribute, such as `IV="METHOD=NONE"`, so looking for those words in the line isn't enough.
pub fn parse_attrs(mut s: &str) -> Vec<Attr> {
    let mut out = Vec::new();
    loop {
        s = s.trim_start_matches([' ', '\t', ',']);
        if s.is_empty() {
            break;
        }
        let i = s.find(['=', ',']).unwrap_or(s.len());
        let key = s[..i].trim().to_ascii_uppercase();
        if i == s.len() || s.as_bytes()[i] == b',' {
            out.push(Attr { key, value: String::new() });
            s = &s[i..];
            continue;
        }
        let j = i + 1;
        let (value, used) = if s.as_bytes().get(j) == Some(&b'"') {
            match s[j + 1..].find('"') {
                None => (s[j + 1..].to_owned(), s.len()),
                Some(end) => (s[j + 1..j + 1 + end].to_owned(), j + end + 2),
            }
        } else {
            let end = s[j..].find(',').map_or(s.len(), |k| j + k);
            (s[j..end].to_owned(), end)
        };
        out.push(Attr { key, value });
        s = &s[used..];
    }
    out
}

/// Why a key line means a stream can't be played, or nothing. Only `METHOD=NONE`, said plainly and
/// with nothing else claiming otherwise, means no key.
pub fn key_protection(line: &str) -> Option<&'static str> {
    let rest = line.split_once(':').map_or("", |(_, r)| r);
    let (mut none, mut encrypted, mut drm) = (false, false, false);
    for a in parse_attrs(rest) {
        match a.key.as_str() {
            "METHOD" => match a.value.to_ascii_uppercase().as_str() {
                "NONE" => none = true,
                "SAMPLE-AES" | "SAMPLE-AES-CTR" | "SAMPLE-AES-CENC" => (encrypted, drm) = (true, true),
                _ => encrypted = true,
            },
            "KEYFORMAT" => drm = true,
            _ => {}
        }
    }
    if none && !encrypted {
        None
    } else if drm {
        Some("its HLS playlist uses DRM")
    } else {
        Some("its HLS playlist is encrypted")
    }
}

/// The value of the first `KEY="..."` in a line, wherever it is.
fn quoted<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let pat = format!("{key}=\"");
    let at = line.find(&pat)? + pat.len();
    let end = line[at..].find('"')?;
    Some(&line[at..at + end])
}

/// A codec name in an HLS playlist that isn't sound.
fn video_codec(codecs: &str) -> bool {
    codecs.to_ascii_lowercase().split(',').any(|c| {
        let c = c.trim();
        ["avc", "hvc", "hev", "vp8", "vp9", "vp09", "av01", "mp4v", "dvh", "dva"].iter().any(|v| c.starts_with(v))
    })
}

/// A variant line that carries pictures.
fn video_variant(line: &str) -> bool {
    line.contains("RESOLUTION=") || quoted(line, "CODECS").is_some_and(video_codec)
}

/// Replaces every `URI="..."` of a line with what `f` makes of it. `None` when `f` refuses one.
fn replace_uris(line: &str, f: &mut dyn FnMut(&str) -> Option<String>) -> Option<String> {
    const KEY: &str = "URI=\"";
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(at) = rest.find(KEY) {
        let after = &rest[at + KEY.len()..];
        let Some(end) = after.find('"') else { break };
        out.push_str(&rest[..at]);
        out.push_str(KEY);
        out.push_str(&f(&after[..end])?);
        out.push('"');
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    Some(out)
}

/// A song's name in an `#EXTINF` line: `title="..."` where a station labels it, otherwise the free
/// text after the comma.
fn extinf_song(line: &str) -> String {
    let Some((_, rest)) = line.split_once(',') else { return String::new() };
    // title="..." after the start, a comma or a space, in any case.
    let lower = rest.to_ascii_lowercase();
    let mut from = 0;
    while let Some(i) = lower[from..].find("title=\"") {
        let at = from + i;
        let before_ok = at == 0 || lower.as_bytes()[at - 1] == b',' || lower.as_bytes()[at - 1].is_ascii_whitespace();
        if before_ok && let Some(end) = rest[at + 7..].find('"') {
            return clean(&rest[at + 7..at + 7 + end], 200);
        }
        from = at + 1;
    }
    let rest = rest.trim();
    if rest.contains("=\"") || rest.eq_ignore_ascii_case("no desc") {
        return String::new();
    }
    // A segment's number or file name says nothing about the song.
    if rest.chars().any(char::is_alphabetic) { clean(rest, 200) } else { String::new() }
}

/// Turns a station's HLS playlist into one that leads back through this server: every address goes
/// through `link`, so a player never contacts the station itself. Video variants are left out, and
/// an encrypted stream is refused. Also the song the playlist names, if any.
pub fn rewrite(body: &[u8], base: &Url, link: &dyn Fn(&str) -> String) -> Result<(Vec<u8>, String), HlsError> {
    let text = String::from_utf8_lossy(body).replace("\r\n", "\n");
    let lines: Vec<&str> = text.split('\n').collect();
    let resolve = |r: &str| -> Option<String> {
        let u = base.join(r.trim()).ok()?;
        valid_stream_url(u.as_str()).then(|| link(u.as_str()))
    };
    // A variant is its #EXT-X-STREAM-INF line and the address after it.
    let (mut variants, mut audio_only) = (0, 0);
    for line in &lines {
        if line.starts_with("#EXT-X-STREAM-INF") {
            variants += 1;
            if !video_variant(line) {
                audio_only += 1;
            }
        }
    }
    if variants > 0 && audio_only == 0 {
        return Err(HlsError::NotAudio);
    }
    let (mut out, mut title, mut skip_next) = (String::new(), String::new(), false);
    for line in lines {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with("#EXT-X-KEY") || line.starts_with("#EXT-X-SESSION-KEY") {
            if key_protection(line).is_some() {
                return Err(HlsError::Encrypted);
            }
            continue;
        }
        if line.starts_with("#EXT-X-I-FRAME-STREAM-INF") || (line.starts_with("#EXT-X-MEDIA") && line.contains("TYPE=VIDEO")) {
            continue;
        }
        if line.starts_with("#EXT-X-STREAM-INF") {
            if video_variant(line) {
                skip_next = true;
                continue;
            }
        } else if line.starts_with("#EXTINF:") {
            let t = extinf_song(line);
            if !t.is_empty() {
                title = t;
            }
        }
        if line.starts_with('#') {
            let Some(done) = replace_uris(line, &mut |r| resolve(r)) else { continue };
            out.push_str(&done);
            out.push('\n');
            continue;
        }
        if skip_next {
            skip_next = false;
            continue;
        }
        if let Some(l) = resolve(line) {
            out.push_str(&l);
            out.push('\n');
        }
        if out.len() > MAX_REWRITTEN {
            return Err(HlsError::NotAudio);
        }
    }
    if !out.starts_with("#EXTM3U") {
        return Err(HlsError::NotAudio);
    }
    Ok((out.into_bytes(), title))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn a_rewrite_stops_growing() {
        // A short line can become a long link, so 2 MB from a station could come to gigabytes.
        let b = base("https://stream.example/live/");
        let long = |_: &str| format!("/api/radio/1/hls?u={}", "a".repeat(2500));
        let body = format!("#EXTM3U\n{}", "a\n".repeat(1 << 20));
        assert_eq!(rewrite(body.as_bytes(), &b, &long).err(), Some(HlsError::NotAudio));
        // A long real one still comes through: a day of six-second segments.
        let real = format!("#EXTM3U\n{}", "#EXTINF:6,\nseg.aac\n".repeat(14400));
        let short = |_: &str| format!("/api/radio/1/hls?u={}", "a".repeat(200));
        let (out, _) = rewrite(real.as_bytes(), &b, &short).unwrap();
        // A standard parser reads what comes out.
        assert!(m3u8_rs::parse_playlist_res(&out).is_ok());
    }

    #[test]
    fn a_rewrite_drops_video_and_leads_every_address_through_the_server() {
        let b = base("https://radio.example/live/index.m3u8");
        let link = |a: &str| format!("L({a})");
        let master = "#EXTM3U\n#EXT-X-VERSION:4\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",URI=\"audio/index.m3u8\"\n#EXT-X-MEDIA:TYPE=VIDEO,GROUP-ID=\"v\",URI=\"v/index.m3u8\"\n\
#EXT-X-I-FRAME-STREAM-INF:BANDWIDTH=1,URI=\"iframe.m3u8\"\n#EXT-X-STREAM-INF:BANDWIDTH=64000,CODECS=\"mp4a.40.2\"\na64.m3u8\n\
#EXT-X-STREAM-INF:BANDWIDTH=2000000,CODECS=\"avc1.64001f,mp4a.40.2\",RESOLUTION=1280x720\nhttps://cdn.example/video.m3u8\n";
        let (out, _) = rewrite(master.as_bytes(), &b, &link).unwrap();
        let got = String::from_utf8(out).unwrap();
        for want in ["L(https://radio.example/live/audio/index.m3u8)", "L(https://radio.example/live/a64.m3u8)\n"] {
            assert!(got.contains(want), "missing {want} in\n{got}");
        }
        for bad in ["video.m3u8", "iframe", "v/index", "avc1"] {
            assert!(!got.contains(bad), "{bad} came through:\n{got}");
        }
        // Only video: not a radio station.
        let video = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1,RESOLUTION=640x360\nv.m3u8\n";
        assert_eq!(rewrite(video.as_bytes(), &b, &link).err(), Some(HlsError::NotAudio));
    }

    #[test]
    fn an_encrypted_stream_is_refused_and_never_unlocked() {
        let b = base("https://radio.example/live/index.m3u8");
        let link = |a: &str| format!("L({a})");
        for tag in [
            "#EXT-X-KEY:METHOD=AES-128,URI=\"k.key\"",
            "#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"skd://x\"",
            "#EXT-X-SESSION-KEY:METHOD=AES-128,URI=\"k\"",
            "#EXT-X-KEY:URI=\"k\"",
            // Words that look like no key, somewhere a search of the line would find them first.
            "#EXT-X-KEY:URI=\"x?METHOD=NONE\",METHOD=AES-128",
            "#EXT-X-KEY:IV=\"METHOD=NONE\",METHOD=SAMPLE-AES,URI=\"k\"",
            "#EXT-X-KEY:METHOD=NONE,METHOD=AES-128,URI=\"k\"",
        ] {
            let body = format!("#EXTM3U\n{tag}\n#EXTINF:6,\ns.aac\n");
            assert_eq!(rewrite(body.as_bytes(), &b, &link).err(), Some(HlsError::Encrypted), "{tag}");
        }
        let (out, _) = rewrite(b"#EXTM3U\n#EXT-X-KEY:METHOD=NONE\n#EXTINF:6,\ns.aac\n", &b, &link).unwrap();
        assert!(!String::from_utf8(out).unwrap().contains("KEY"));
        assert_eq!(key_protection("#EXT-X-KEY:METHOD=SAMPLE-AES"), Some("its HLS playlist uses DRM"));
        assert_eq!(key_protection("#EXT-X-KEY:METHOD=AES-128,KEYFORMAT=\"x\""), Some("its HLS playlist uses DRM"));
        assert_eq!(key_protection("#EXT-X-KEY:METHOD=NONE"), None);
    }

    #[test]
    fn titles_are_found_and_addresses_that_arent_the_web_are_dropped() {
        let b = base("https://radio.example/live/index.m3u8");
        let link = |a: &str| format!("L({a})");
        let media = "#EXTM3U\n#EXTINF:6,title=\"Song <b>One</b>\",artist=\"X\"\ns1.aac\n#EXTINF:6,Artist - Two\ns2.aac\nfile:///etc/passwd\njavascript:alert(1)\n\
#EXT-X-MAP:URI=\"file:///x\"\n#EXTINF:6,\ns3.aac\n#EXTINF:6,12345\ns4.aac\n";
        let (out, title) = rewrite(media.as_bytes(), &b, &link).unwrap();
        assert_eq!(title, "Artist - Two");
        let got = String::from_utf8(out).unwrap();
        assert!(!got.contains("file:") && !got.contains("javascript"), "unsafe addresses came through:\n{got}");
        assert_eq!(rewrite(b"<html>", &b, &link).err(), Some(HlsError::NotAudio));
        // The song a station labels itself is found too.
        let (_, t) = rewrite(b"#EXTM3U\n#EXTINF:6,title=\"Song <b>One</b>\",artist=\"X\"\ns1.aac\n", &b, &link).unwrap();
        assert_eq!(t, "Song One");
    }

    #[test]
    fn attributes_are_read_with_their_quotes() {
        let a = parse_attrs("METHOD=AES-128,URI=\"a,b=c\",IV=0x1");
        let kv: Vec<(&str, &str)> = a.iter().map(|x| (x.key.as_str(), x.value.as_str())).collect();
        assert_eq!(kv, [("METHOD", "AES-128"), ("URI", "a,b=c"), ("IV", "0x1")]);
        assert_eq!(parse_attrs("bare,x=\"open").len(), 2);
    }

    /// Whatever a station sends, rewriting it neither panics nor grows past the limit.
    #[test]
    fn hostile_playlists_are_survived() {
        let b = base("https://radio.example/live/");
        let pieces = [
            "#EXTM3U",
            "#EXT-X-MEDIA:URI=\"a\"",
            "#EXTINF:1,t",
            "s",
            "#EXT-X-KEY:",
            "URI=\"",
            "\"\"",
            "#",
            "=\",,",
            "\u{0}",
            "#EXT-X-STREAM-INF:CODECS=\"",
            "é",
        ];
        let mut seed = 99u32;
        for _ in 0..300 {
            let mut s = String::new();
            for _ in 0..12 {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
                s.push_str(pieces[(seed >> 16) as usize % pieces.len()]);
                s.push('\n');
            }
            let _ = rewrite(s.as_bytes(), &b, &|a| a.to_owned());
        }
    }
}
