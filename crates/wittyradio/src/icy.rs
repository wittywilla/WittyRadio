// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! What is inside a station's sound: ICY titles between the audio, and ID3 tags in HLS segments.
//! Every size comes from the station, so all are checked against the bytes actually given.

use crate::text::clean;

/// The audio of a stream whose metadata comes every `meta_int` bytes, with the metadata taken out.
/// It is fed what arrives, in pieces of any size, so the relay never holds more than one block.
pub struct IcyFilter {
    meta_int: usize,
    left: usize,
    block: Vec<u8>,
    /// How many bytes of the current block are still to come; `None` between blocks.
    block_left: Option<usize>,
}

/// A stream that ended in the middle of a metadata block.
#[cfg(test)]
#[derive(Debug, PartialEq, Eq)]
pub struct CutOff;

impl IcyFilter {
    /// A filter for a stream with metadata every `meta_int` bytes of audio.
    pub fn new(meta_int: usize) -> Self {
        Self { meta_int, left: meta_int, block: Vec::new(), block_left: None }
    }

    /// Takes what arrived: the audio in it goes to `audio`, and every title to `on_title`.
    pub fn push(&mut self, mut input: &[u8], audio: &mut Vec<u8>, on_title: &mut dyn FnMut(String)) {
        while !input.is_empty() {
            if let Some(n) = self.block_left {
                if n == usize::MAX {
                    // The length byte comes first.
                    let size = usize::from(input[0]) * 16;
                    input = &input[1..];
                    if size == 0 {
                        self.block_left = None;
                        self.left = self.meta_int;
                    } else {
                        self.block.clear();
                        self.block_left = Some(size);
                    }
                    continue;
                }
                let take = n.min(input.len());
                self.block.extend_from_slice(&input[..take]);
                input = &input[take..];
                if take == n {
                    if let Some(title) = parse_stream_title(&self.block) {
                        on_title(title);
                    }
                    self.block.clear();
                    self.block_left = None;
                    self.left = self.meta_int;
                } else {
                    self.block_left = Some(n - take);
                }
                continue;
            }
            if self.left == 0 {
                self.block_left = Some(usize::MAX);
                continue;
            }
            let take = self.left.min(input.len());
            audio.extend_from_slice(&input[..take]);
            input = &input[take..];
            self.left -= take;
        }
        // The length byte comes after exactly `meta_int` bytes, even at the end of what arrived.
    }

    /// The stream ended: a block cut off in the middle is an error, an end between blocks is not.
    #[cfg(test)]
    pub fn finish(&self) -> Result<(), CutOff> {
        match self.block_left {
            Some(n) if n != usize::MAX => Err(CutOff),
            _ => Ok(()),
        }
    }
}

/// Finds `StreamTitle='...';` in an ICY metadata block. `None` when the block doesn't mention the
/// title (it may carry only other fields).
pub fn parse_stream_title(block: &[u8]) -> Option<String> {
    let end = block.iter().rposition(|b| *b != 0).map_or(0, |i| i + 1);
    let block = &block[..end];
    const KEY: &[u8] = b"StreamTitle='";
    let at = block.windows(KEY.len()).position(|w| w == KEY)?;
    let mut rest = &block[at + KEY.len()..];
    // The title may itself hold quotes; what ends it is a quote and a semicolon.
    match rest.windows(2).position(|w| w == b"';") {
        Some(j) => rest = &rest[..j],
        None => rest = rest.strip_suffix(b"'").unwrap_or(rest),
    }
    Some(clean(&decode_loose(rest), 200))
}

/// Reads text that may be UTF-8 or the older single-byte kind.
pub fn decode_loose(b: &[u8]) -> String {
    match std::str::from_utf8(b) {
        Ok(s) => s.to_owned(),
        Err(_) => b.iter().map(|c| char::from(*c)).collect(),
    }
}

/// What a station says it is playing.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct NowPlaying {
    /// The whole line, as the station sent it.
    pub title: String,
    /// When the line reads "Artist - Track".
    #[serde(skip_serializing_if = "String::is_empty")]
    pub artist: String,
    /// The track of "Artist - Track".
    #[serde(skip_serializing_if = "String::is_empty")]
    pub track: String,
    /// When this line first appeared, in seconds since 1970.
    #[serde(skip_serializing_if = "is_zero")]
    pub since: i64,
    /// Someone is listening through this server now.
    pub live: bool,
}

fn is_zero(n: &i64) -> bool {
    *n == 0
}

/// Fills in the artist and track from a line like "Artist - Track".
pub fn split_now_playing(title: &str) -> NowPlaying {
    let mut n = NowPlaying { title: title.to_owned(), ..NowPlaying::default() };
    if let Some((a, t)) = title.split_once(" - ")
        && !a.trim().is_empty()
        && !t.trim().is_empty()
    {
        n.artist = a.trim().to_owned();
        n.track = t.trim().to_owned();
    }
    n
}

fn sync_safe(b: &[u8]) -> usize {
    (usize::from(b[0] & 0x7f) << 21) | (usize::from(b[1] & 0x7f) << 14) | (usize::from(b[2] & 0x7f) << 7) | usize::from(b[3] & 0x7f)
}

/// Decodes a text frame: one byte says the encoding.
fn id3_text(b: &[u8]) -> String {
    if b.len() < 2 {
        return String::new();
    }
    let mut body = &b[1..];
    if b[0] == 1 || b[0] == 2 {
        // UTF-16, with a byte-order mark (1) or big-endian (2).
        let mut big = b[0] == 2;
        if body.len() >= 2 && body[0] == 0xff && body[1] == 0xfe {
            (big, body) = (false, &body[2..]);
        } else if body.len() >= 2 && body[0] == 0xfe && body[1] == 0xff {
            (big, body) = (true, &body[2..]);
        }
        let units: Vec<u16> = body
            .as_chunks::<2>()
            .0
            .iter()
            .map(|p| if big { u16::from_be_bytes([p[0], p[1]]) } else { u16::from_le_bytes([p[0], p[1]]) })
            .take_while(|c| *c != 0)
            .collect();
        return String::from_utf16_lossy(&units);
    }
    if let Some(i) = body.iter().position(|c| *c == 0) {
        body = &body[..i];
    }
    decode_loose(body)
}

/// Reads the song from an ID3v2 tag at the start of a packed audio HLS segment: "Artist - Track",
/// or whichever of them is there.
pub fn id3_title(b: &[u8]) -> String {
    if b.len() < 10 || &b[..3] != b"ID3" || (b[3] != 3 && b[3] != 4) {
        return String::new();
    }
    let end = (10 + sync_safe(&b[6..10])).min(b.len());
    let (mut title, mut artist) = (String::new(), String::new());
    let mut pos = 10;
    while pos + 10 <= end {
        let id = &b[pos..pos + 4];
        if id[0] == 0 {
            break;
        }
        let n = if b[3] == 4 {
            sync_safe(&b[pos + 4..pos + 8])
        } else {
            (usize::from(b[pos + 4]) << 24) | (usize::from(b[pos + 5]) << 16) | (usize::from(b[pos + 6]) << 8) | usize::from(b[pos + 7])
        };
        pos += 10;
        if n == 0 || n > end - pos {
            break;
        }
        match id {
            b"TIT2" => title = id3_text(&b[pos..pos + n]),
            b"TPE1" => artist = id3_text(&b[pos..pos + n]),
            _ => {}
        }
        pos += n;
    }
    match (artist.is_empty(), title.is_empty()) {
        (false, false) => clean(&format!("{artist} - {title}"), 200),
        (_, false) => clean(&title, 200),
        _ => clean(&artist, 200),
    }
}

/// Finds the song at the start of an HLS segment: an ID3 tag in packed audio, or in the first emsg
/// box of fragmented MP4. MPEG-TS segments carry theirs split across packets, and aren't read.
pub fn segment_title(head: &[u8]) -> String {
    if head.starts_with(b"ID3") {
        return id3_title(head);
    }
    if head.len() < 8 || &head[4..8] != b"emsg" {
        return String::new();
    }
    let mut size = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as usize;
    if size < 8 || size > head.len() {
        size = head.len();
    }
    let boxed = &head[..size];
    match boxed.windows(3).position(|w| w == b"ID3") {
        Some(i) => id3_title(&boxed[i..]),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(text: impl AsRef<[u8]>) -> Vec<u8> {
        let text = text.as_ref();
        let n = text.len().div_ceil(16);
        let mut out = vec![n as u8];
        out.extend_from_slice(text);
        out.resize(1 + n * 16, 0);
        out
    }

    /// Runs the filter over input in pieces of `size`.
    fn run(input: &[u8], meta_int: usize, size: usize) -> (Vec<u8>, Vec<String>, Result<(), CutOff>) {
        let mut f = IcyFilter::new(meta_int);
        let (mut audio, mut titles) = (Vec::new(), Vec::new());
        for piece in input.chunks(size) {
            f.push(piece, &mut audio, &mut |t| titles.push(t));
        }
        let done = f.finish();
        (audio, titles, done)
    }

    #[test]
    fn icy_metadata_is_taken_out_of_the_audio() {
        let mut input = b"0123456789".to_vec();
        input.extend(block("StreamTitle='Queen - Don''t Stop';StreamUrl='http://x';"));
        input.extend(b"abcdefghij");
        input.push(0); // no change
        input.extend(b"ABCDEFGHIJ");
        // The same text as a single-byte station sends it.
        input.extend(block(b"StreamTitle='<b>Caf\xe9</b>\x07 evil';"));
        input.extend(b"end");
        // Reads of awkward sizes must give the same audio and the same titles.
        for size in [1, 3, 7, 4096] {
            let (audio, titles, done) = run(&input, 10, size);
            assert_eq!(String::from_utf8(audio).unwrap(), "0123456789abcdefghijABCDEFGHIJend", "read by {size}");
            assert_eq!(titles, ["Queen - Don''t Stop", "Caf\u{e9} evil"], "read by {size}");
            assert_eq!(done, Ok(()));
        }
        // The largest block a station can send is handled.
        let mut big = b"0123456789".to_vec();
        big.push(255);
        big.extend(vec![b'x'; 255 * 16]);
        big.extend(b"tail");
        let (audio, _, done) = run(&big, 10, 4096);
        assert_eq!(audio, b"0123456789tail");
        assert_eq!(done, Ok(()));
        // A cut-off block is noticed.
        let mut cut = b"0123456789".to_vec();
        cut.extend([9, b'x']);
        assert_eq!(run(&cut, 10, 4096).2, Err(CutOff));
        // A block that says nothing of a title gives none.
        assert_eq!(parse_stream_title(b"StreamUrl='x';"), None);
        // A stream ending between blocks is whole.
        assert_eq!(run(b"0123456789", 10, 4).2, Ok(()));
    }

    #[test]
    fn now_playing_is_split_at_the_dash() {
        let n = split_now_playing("A-ha - Take On Me - Live");
        assert_eq!((n.artist.as_str(), n.track.as_str()), ("A-ha", "Take On Me - Live"));
        let n = split_now_playing("Station jingle");
        assert_eq!((n.artist.as_str(), n.title.as_str()), ("", "Station jingle"));
        assert_eq!(split_now_playing(" - x").artist, "");
    }

    fn id3_frame(id: &str, text: &[u8]) -> Vec<u8> {
        let mut b = id.as_bytes().to_vec();
        b.extend((text.len() as u32).to_be_bytes());
        b.extend([0, 0]);
        b.extend(text);
        b
    }

    fn id3_tag(frames: &[Vec<u8>]) -> Vec<u8> {
        let body: Vec<u8> = frames.concat();
        let n = body.len();
        let mut head =
            vec![b'I', b'D', b'3', 3, 0, 0, (n >> 21 & 0x7f) as u8, (n >> 14 & 0x7f) as u8, (n >> 7 & 0x7f) as u8, (n & 0x7f) as u8];
        head.extend(body);
        head
    }

    #[test]
    fn an_id3_tag_gives_the_song_and_lying_sizes_give_nothing() {
        let latin = id3_tag(&[id3_frame("TPE1", b"\x00Caf\xe9"), id3_frame("TIT2", b"\x03Song\x00")]);
        assert_eq!(id3_title(&latin), "Caf\u{e9} - Song");
        let utf16 = id3_tag(&[id3_frame("TIT2", &[1, 0xff, 0xfe, b'H', 0, b'i', 0, 0, 0])]);
        assert_eq!(id3_title(&utf16), "Hi");
        let bad: [&[u8]; 6] = [
            b"",
            b"ID3",
            b"not a tag at all",
            &[b'I', b'D', b'3', 3, 0, 0, 0x7f, 0x7f, 0x7f, 0x7f],
            &[b'I', b'D', b'3', 3, 0, 0, 0, 0, 0, 20, b'T', b'I', b'T', b'2', 0xff, 0xff, 0xff, 0xff, 0, 0],
            &[b'I', b'D', b'3', 2, 0, 0, 0, 0, 0, 0],
        ];
        for b in bad {
            assert_eq!(id3_title(b), "", "{b:?}");
        }
    }

    #[test]
    fn a_segment_gives_its_song_from_packed_audio_or_an_emsg_box() {
        let tag = id3_tag(&[id3_frame("TPE1", b"\x03Band"), id3_frame("TIT2", b"\x03Song")]);
        let mut emsg = vec![0, 0, 0, 0, b'e', b'm', b's', b'g', 1, 0, 0, 0, b'x', b'y', b'z'];
        emsg.extend(&tag);
        let n = emsg.len() as u32;
        emsg[..4].copy_from_slice(&n.to_be_bytes());
        assert_eq!(segment_title(&tag), "Band - Song");
        let mut fragmented = emsg.clone();
        fragmented.extend(b"moofmdat");
        assert_eq!(segment_title(&fragmented), "Band - Song");
        // A box that says it's bigger or smaller than it is gives no trouble.
        let bad: [&[u8]; 5] = [
            b"",
            b"emsg",
            &[0, 0, 0, 1, b'e', b'm', b's', b'g'],
            &[0xff, 0xff, 0xff, 0xff, b'e', b'm', b's', b'g', b'I', b'D', b'3'],
            b"moof............",
        ];
        for b in bad {
            assert_eq!(segment_title(b), "", "{b:?}");
        }
    }

    /// Whatever bytes a station sends, reading them doesn't panic.
    #[test]
    fn hostile_bytes_are_survived() {
        let mut seed = 12345u32;
        let mut next = || {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            (seed >> 16) as u8
        };
        for round in 0..300 {
            let mut b: Vec<u8> = (0..(round % 64) + 10).map(|_| next()).collect();
            if round % 3 == 0 {
                b[..3].copy_from_slice(b"ID3");
            }
            let _ = (id3_title(&b), segment_title(&b), parse_stream_title(&b));
        }
    }
}
