// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! Text from outside: stations, feeds and directories are hostile until it is cleaned. Everything
//! shown or kept passes through here first.

use unicode_general_category::{GeneralCategory, get_general_category};

/// Strips markup the way a plain-text view does: tags go, entities become characters, and
/// paragraph breaks stay.
pub fn plain(s: &str) -> String {
    let s = s.replace("</p><p>", "\n\n");
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    let mut chars = s.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        match c {
            '<' if !in_tag => {
                // A tag needs its closing bracket: a lone "<" is just text.
                if s[i..].contains('>') {
                    in_tag = true;
                } else {
                    out.push(c);
                }
            }
            '>' if in_tag => in_tag = false,
            _ if in_tag => {}
            _ => out.push(c),
        }
    }
    html_escape::decode_html_entities(&out).trim().to_owned()
}

/// Makes text from a station or a directory fit to store and show: no markup, no control or
/// direction-changing characters, one line, limited length (in characters).
pub fn clean(s: &str, limit: usize) -> String {
    let s = plain(s);
    let mut out = String::new();
    let (mut space, mut n) = (true, 0);
    for c in s.chars() {
        if c.is_whitespace() {
            if !space {
                out.push(' ');
                n += 1;
            }
            space = true;
            continue;
        }
        if c.is_control() || get_general_category(c) == GeneralCategory::Format || c == '\u{fffd}' {
            continue;
        }
        if n >= limit {
            break;
        }
        out.push(c);
        n += 1;
        space = false;
    }
    out.trim().to_owned()
}

/// The first of these that says something.
pub fn first_non_empty<'a>(v: &[&'a str]) -> &'a str {
    v.iter().copied().find(|s| !s.trim().is_empty()).unwrap_or("")
}

/// Keeps a web address only: a feed must not point the server at a file on this machine.
pub fn web_url(s: &str) -> String {
    let s = s.trim();
    let l = s.to_ascii_lowercase();
    if l.starts_with("https://") || l.starts_with("http://") { s.to_owned() } else { String::new() }
}

/// What a station address needs: a web address with a host, in at most 2000 characters.
pub fn valid_stream_url(raw: &str) -> bool {
    url::Url::parse(raw.trim()).is_ok_and(|u| matches!(u.scheme(), "http" | "https") && u.host_str().is_some_and(|h| !h.is_empty())) && raw.len() <= 2000
}

/// "1:02:03", "62:03" and "3723" are all 3723 seconds; what isn't a time is 0.
pub fn parse_duration(v: &str) -> f64 {
    let mut total = 0.0_f64;
    for p in v.trim().split(':') {
        match p.trim().parse::<f64>() {
            Ok(n) if n >= 0.0 && n.is_finite() => total = total * 60.0 + n,
            _ => return 0.0,
        }
    }
    if total.is_finite() { total } else { 0.0 }
}

/// A feed's publication date as `YYYY-MM-DD`, or nothing.
pub fn parse_pub(v: &str) -> String {
    let v = v.trim();
    if let Ok(t) = chrono::DateTime::parse_from_rfc2822(v) {
        return t.naive_utc().format("%Y-%m-%d").to_string();
    }
    if let Ok(t) = chrono::DateTime::parse_from_rfc3339(v) {
        return t.naive_utc().format("%Y-%m-%d").to_string();
    }
    // Without the weekday, and with a zone name or a number.
    for layout in ["%d %b %Y %H:%M:%S %z", "%a, %d %b %Y %H:%M:%S %z"] {
        if let Ok(t) = chrono::DateTime::parse_from_str(v, layout) {
            return t.naive_utc().format("%Y-%m-%d").to_string();
        }
    }
    for layout in ["%a, %d %b %Y %H:%M:%S GMT", "%a, %d %b %Y %H:%M:%S UTC", "%d %b %Y %H:%M:%S GMT", "%a, %d %b %Y %H:%M:%S %Z"] {
        if let Ok(t) = chrono::NaiveDateTime::parse_from_str(v, layout) {
            return t.format("%Y-%m-%d").to_string();
        }
    }
    String::new()
}

/// The codec of an episode, so the player knows whether it can seek the file directly. Nearly every
/// podcast is MP3 or AAC.
pub fn codec_for_mime(mime: &str, url: &str) -> &'static str {
    let m = mime.to_ascii_lowercase();
    let path = url.split('?').next().unwrap_or("").to_ascii_lowercase();
    if m.contains("mpeg") || path.ends_with(".mp3") {
        "mp3"
    } else if m.contains("mp4") || m.contains("m4a") || m.contains("aac") {
        "aac"
    } else if m.contains("ogg") || m.contains("opus") {
        "opus"
    } else {
        "mp3"
    }
}

/// A name safe to give a file on any system: no reserved characters, no trailing dots, cut between
/// characters, and never one Windows keeps for a device.
pub fn safe_name(s: &str) -> String {
    let swapped: String = s.chars().map(|c| if "<>:\"/\\|?*".contains(c) || c.is_control() { ' ' } else { c }).collect();
    let mut s = squash_runs(&swapped).trim().trim_end_matches(['.', ' ']).to_owned();
    while s.len() > 120 {
        s.pop();
    }
    s = s.trim_end_matches(['.', ' ']).to_owned();
    if s.is_empty() {
        s = "Episode".into();
    }
    if reserved(&s) {
        s.insert(0, '_');
    }
    s
}

/// The runs of replaced characters become one space, as a regular expression over them would.
fn squash_runs(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut last_space = false;
    for c in s.chars() {
        if c == ' ' && last_space {
            continue;
        }
        last_space = c == ' ';
        out.push(c);
    }
    out
}

fn reserved(s: &str) -> bool {
    let stem = s.split('.').next().unwrap_or("").to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ["COM", "LPT"].iter().any(|p| stem.strip_prefix(p).is_some_and(|n| n.len() == 1 && n.as_bytes()[0].is_ascii_digit() && n != "0"))
}

/// Cuts a string to this many characters.
pub fn cut(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_dates_and_codecs() {
        assert_eq!(parse_duration("1:02:03"), 3723.0);
        assert_eq!(parse_duration("62:03"), 3723.0);
        assert_eq!(parse_duration("3723"), 3723.0);
        assert_eq!(parse_duration("abc"), 0.0);
        assert_eq!(parse_pub("Tue, 14 Oct 2025 10:00:00 +0000"), "2025-10-14");
        assert_eq!(parse_pub("Tue, 14 Oct 2025 10:00:00 GMT"), "2025-10-14");
        assert_eq!(parse_pub("14 Oct 2025 10:00:00 +0200"), "2025-10-14");
        assert_eq!(parse_pub("Tue, 4 Nov 2025 23:30:00 -0500"), "2025-11-05");
        assert_eq!(parse_pub("2025-10-14T10:00:00Z"), "2025-10-14");
        assert_eq!(parse_pub("last week"), "");
        assert_eq!(codec_for_mime("audio/mpeg", ""), "mp3");
        assert_eq!(codec_for_mime("audio/x-m4a", ""), "aac");
        assert_eq!(codec_for_mime("audio/ogg", ""), "opus");
        assert_eq!(codec_for_mime("", "https://a.example/x.mp3?y=1"), "mp3");
    }

    #[test]
    fn a_file_name_is_safe_whatever_the_title_says() {
        let got = safe_name("a/b:c*\"d?.");
        assert!(!got.contains(['/', ':', '*', '"', '?']) && !got.ends_with('.'), "{got:?}");
        assert_eq!(safe_name("CON"), "_CON");
        assert_eq!(safe_name("com1.txt"), "_com1.txt");
        assert_eq!(safe_name("Lpt9"), "_Lpt9");
        assert_eq!(safe_name("COM0"), "COM0");
    }

    #[test]
    fn clean_text_has_no_markup_or_control_characters() {
        for (input, want) in [
            ("  plain  ", "plain"),
            ("<script>alert(1)</script>Name", "alert(1)Name"),
            ("two\nlines\t here", "two lines here"),
            ("bell\u{7}\u{1b}[31m", "bell[31m"),
            ("right\u{202e}left\u{200b}", "rightleft"),
            ("bad\u{fffd}", "bad"),
            ("&lt;img src=x onerror=y&gt;", "<img src=x onerror=y>"),
            ("1 < 2", "1 < 2"),
        ] {
            assert_eq!(clean(input, 100), want, "{input:?}");
        }
        assert_eq!(clean(&"é".repeat(500), 10), "é".repeat(10));
        assert_eq!(plain("<p>One</p><p>Two</p>"), "One\n\nTwo");
    }
}
