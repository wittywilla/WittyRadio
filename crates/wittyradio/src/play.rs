// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! Giving a station or an episode to the app's own player. A downloaded episode in the library's
//! folder is an item with a file, which the server plays as it plays any other. Everything else is
//! something of this module's: the action names it by a key, the server asks [`open`] what it is, and
//! gives the app the stream's address with a ticket, renews it, holds the person to their limits and
//! sends it to another device. [`hand_over`] and [`open`] are the only places that know what the
//! app's player takes.

use crate::{
    app::App,
    fail::{Fail, Res},
    library::Hosts,
    settings::Who,
    sources::{self, List},
    store::{Episode, Podcast, Station},
};
use witty::module::{PlayOpen, Playing, PlayingKind, RatingValue};
use witty_screens::Action;

/// The module's id, as a play action names it.
const MODULE: &str = "wittyradio";
/// The most stations of a list that previous and next go through.
const MOST_QUEUE: usize = 100;
/// The most characters of a key.
const MOST_KEY: usize = 200;

/// The action that plays something of this module's in the app's own player.
fn hand_over(key: String) -> Action {
    Action::play_key(MODULE, key)
}

/// The key of a station played from a list, as [`List::encode`] says it. A list too long to say
/// is left out: the station then plays alone.
fn station_key(id: i64, list: &str) -> String {
    let key = if list.is_empty() { format!("station/{id}") } else { format!("station/{id}?{list}") };
    if key.chars().count() <= MOST_KEY { key } else { format!("station/{id}") }
}

/// Plays a station. The caller has made sure the person may see it.
pub fn station(s: &Station, list: &str) -> Action {
    hand_over(station_key(s.id, list))
}

/// Plays an episode, from where the person got to unless they ask for the start. The caller has
/// made sure they may see it.
pub fn episode(p: &Podcast, e: &Episode, resume: bool) -> Action {
    if !e.kept.is_empty() && !e.item.is_empty() {
        return Action::play(&e.item).with("resume", resume);
    }
    let start = if resume { "" } else { "?restart" };
    hand_over(format!("episode/{}/{}{start}", p.id, e.hash))
}

/// What a key names.
#[derive(Debug, PartialEq, Eq)]
enum Key<'a> {
    Station(i64, &'a str),
    Episode(i64, &'a str, bool),
}

fn read_key(key: &str) -> Option<Key<'_>> {
    let (path, query) = key.split_once('?').unwrap_or((key, ""));
    let mut parts = path.split('/');
    match (parts.next()?, parts.next()?, parts.next(), parts.next()) {
        ("station", id, None, None) => Some(Key::Station(id.parse().ok()?, query)),
        ("episode", p, Some(hash), None) if !hash.is_empty() && hash.bytes().all(|b| b.is_ascii_alphanumeric()) => {
            Some(Key::Episode(p.parse().ok()?, hash, query != "restart"))
        }
        _ => None,
    }
}

fn station_playing(s: &Station) -> Playing {
    Playing {
        kind: PlayingKind::Music,
        stream: format!("/stations/{}/stream", s.id),
        title: s.title.clone(),
        live: Some(true),
        item: Some(s.item.clone()).filter(|i| !i.is_empty()),
        now_playing: Some(format!("/stations/{}/stream/now", s.id)),
        cast: Some(true),
        ..Playing::default()
    }
}

fn episode_playing(p: &Podcast, e: &Episode, resume: bool) -> Playing {
    Playing {
        kind: PlayingKind::Music,
        stream: format!("/episodes/{}/{}/stream", p.id, e.hash),
        title: if e.title.is_empty() { "Episode".into() } else { e.title.clone() },
        subtitle: Some(p.title.clone()),
        item: Some(e.item.clone()).filter(|i| !i.is_empty()),
        keep: Some(true),
        duration: Some(e.runtime).filter(|d| *d > 0.0),
        at: (!resume).then_some(0.0),
        // The same age as its item, so a limit holds on the stream too.
        rating: e.explicit.then(|| RatingValue { system: "us-tv".into(), value: "TV-MA".into() }),
        cast: Some(true),
        ..Playing::default()
    }
}

/// What the app's player plays for a key, or for a station's item, with the list it was played from
/// as its queue. Only what the person sees is played or queued, an administrator too.
pub async fn open(app: &App, who: &Who, h: &Hosts, body: &PlayOpen) -> Res<Playing> {
    let gone = || Fail::new(404, "That can't be found.");
    let (id, list) = match (&body.key, &body.item) {
        (Some(key), None) => match read_key(key).ok_or_else(gone)? {
            Key::Episode(podcast, hash, resume) => {
                let (p, e) = app.episode_for(&h.me, podcast, hash).await?;
                return Ok(episode_playing(&p, &e, resume));
            }
            Key::Station(id, list) => (id, list),
        },
        (None, Some(item)) => {
            let found = app.store.read(|s| s.stations.iter().find(|x| x.item == *item).map(|x| x.id));
            (found.ok_or_else(gone)?, "")
        }
        _ => return Err(gone()),
    };
    let station = app.station_for(false, &h.me, id).await?;
    let mut playing = station_playing(&station);
    if list.is_empty() {
        return Ok(playing);
    }
    // Nothing the person can't see is queued, so an administrator is asked as anyone is.
    let person = Who { id: who.id.clone(), admin: false };
    let listed = app.listed(&person, h, &List::decode(list)).await;
    let at = sources::now_seconds();
    let all: Vec<Station> = listed.into_iter().map(|(s, _)| s).filter(|s| s.id == id || s.status(at).status != "dead").collect();
    let Some(here) = all.iter().position(|s| s.id == id) else { return Ok(playing) };
    let first = here.saturating_sub(MOST_QUEUE / 2);
    let queue: Vec<Playing> = all.iter().skip(first).take(MOST_QUEUE).map(station_playing).collect();
    if queue.len() > 1 {
        playing.start = i64::try_from(here - first).ok();
        playing.queue = queue;
    }
    Ok(playing)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_says_what_to_play_and_from_which_list() {
        assert_eq!(read_key("station/3"), Some(Key::Station(3, "")));
        assert_eq!(read_key(&station_key(3, "show=recent")), Some(Key::Station(3, "show=recent")));
        assert_eq!(station_key(3, &"x".repeat(300)), "station/3");
        assert_eq!(read_key("episode/2/ab12?restart"), Some(Key::Episode(2, "ab12", false)));
        assert_eq!(read_key("episode/2/ab12"), Some(Key::Episode(2, "ab12", true)));
        for bad in ["", "station", "station/x", "station/1/2", "episode/2", "episode/2/..", "file/1"] {
            assert_eq!(read_key(bad), None, "{bad}");
        }
    }

    #[test]
    fn an_explicit_episode_is_held_to_its_age() {
        let e = Episode { hash: "ab".into(), explicit: true, ..Episode::default() };
        let p = episode_playing(&Podcast::default(), &e, true);
        assert_eq!(p.rating.map(|r| r.value), Some("TV-MA".to_owned()));
        assert_eq!(p.at, None);
    }
}
