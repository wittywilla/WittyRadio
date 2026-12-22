// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The page commands (`wittyradio:<name>`): what the buttons and forms of the pages do, as the
//! person looking. Each answers 200 with a typed `witty::Answer`: `Answer::refresh()` when there is
//! nothing more to say, and `Answer::errors` (by control name) when what a form was given can't be kept, which
//! leaves the form open. Playing, favourites and what was played are anybody's, for what the server
//! lets them see and for themselves alone; only administrators change anything else.

use crate::{
    app::App,
    fail::{Fail, Res},
    library::{self, Hosts, PODCASTS, RADIO},
    play,
    routes::{admin_gate, gate, settings_of},
    settings::Who,
    sources::{Narrow, PAGE_FIND_SHOW, episode_of, escape},
};
use serde_json::Value;
use std::sync::Arc;
use witty::{Answer, Cx, Problem, module::CommandRequest};
use witty_screens::Action;

/// The names a page's commands have, as the module registers them.
pub const NAMES: [&str; 26] = [
    "library.add",
    "library.remove",
    "library.readonly",
    "library.open",
    "library.check",
    "feed.subscribe",
    "feed.follow",
    "feed.import",
    "feed.dismiss",
    "feed.update",
    "feed.refresh",
    "feed.unsubscribe",
    "podcast.search",
    "episode.play",
    "episode.played",
    "episode.download",
    "episode.remove",
    "station.play",
    "station.favourite",
    "station.add",
    "station.import",
    "station.remove",
    "station.check",
    "station.lookup",
    "directory.add",
    "directory.search",
];

/// Those anybody may use; every other is an administrator's.
pub const FOR_ANYBODY: [&str; 5] = ["library.open", "episode.play", "episode.played", "station.play", "station.favourite"];

/// The biggest playlist or list of shows somebody can send.
const MAX_UPLOAD: usize = 4 << 20;

/// A refusal of what was typed is the field's error; any other is a failure.
fn field<T>(r: Result<T, Fail>, name: &str) -> Result<Answer, Problem> {
    match r {
        Ok(_) => Ok(Answer::refresh()),
        Err(f) if matches!(f.status, 400 | 422) => Ok(Answer::errors([(name, f.message)])),
        Err(f) => Err(f.problem()),
    }
}

/// What a refusal says to the person who pressed: a note for what can't be done, a failure for the rest.
fn note(f: &Fail) -> Result<Answer, Problem> {
    match f.status {
        400..=499 | 501 | 502 | 507 => Ok(Answer::message(sentence(&f.message), "danger").with_refresh()),
        _ => Err(f.problem()),
    }
}

/// Words as a sentence.
fn sentence(s: &str) -> String {
    let mut c = s.trim().chars();
    let mut out: String = c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default();
    if !out.is_empty() && !out.ends_with(['.', '!', '?']) {
        out.push('.');
    }
    out
}

/// Done, in these words, with the page as it is now.
fn done(words: impl Into<String>) -> Answer {
    Answer::message(words, "success").with_refresh()
}

fn yes(v: Option<&Value>) -> Option<bool> {
    match v? {
        Value::Bool(b) => Some(*b),
        Value::String(s) => match s.as_str() {
            "true" | "on" | "1" => Some(true),
            "false" | "off" | "0" | "" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

/// A switch's new value (`params.value`), or the one a button names.
fn switched(q: &CommandRequest, key: &str) -> Option<bool> {
    yes(q.params.get("value")).or_else(|| yes(q.params.get(key)))
}

/// The text a person typed, or the file they chose instead.
async fn text_or_file(cx: &Cx, q: &CommandRequest, key: &str) -> Res<String> {
    if q.params.get("upload").and_then(Value::as_str).is_none() {
        return Ok(text(q, key));
    }
    let mut file = cx.upload(q).await?;
    let mut all: Vec<u8> = Vec::new();
    while let Some(piece) = file.next().await {
        all.extend_from_slice(&piece?);
        if all.len() > MAX_UPLOAD {
            return Err(Fail::new(400, "that file is too big"));
        }
    }
    Ok(String::from_utf8_lossy(&all).into_owned())
}

fn text(q: &CommandRequest, key: &str) -> String {
    q.params.get(key).and_then(Value::as_str).unwrap_or("").trim().to_owned()
}

/// A number the item or a parameter holds.
fn number(q: &CommandRequest, key: &str) -> Option<i64> {
    match q.params.get(key) {
        Some(Value::Number(n)) => n.as_i64(),
        Some(Value::String(s)) => s.trim().parse().ok(),
        _ => None,
    }
}

fn item_number(q: &CommandRequest) -> Result<i64, Problem> {
    q.item.as_deref().and_then(|i| i.trim().parse().ok()).ok_or_else(|| Problem::mismatch("which one?"))
}

/// The show and the episode a command is about.
fn which(q: &CommandRequest) -> Result<(i64, &str), Problem> {
    q.item.as_deref().and_then(episode_of).ok_or_else(|| Problem::mismatch("which episode?"))
}

/// Runs one command, named without the module's prefix.
pub async fn run(cx: Cx, name: &'static str, q: CommandRequest) -> Result<Answer, Problem> {
    if FOR_ANYBODY.contains(&name) {
        let (a, who, h) = gate(&cx).await.map_err(|f| f.problem())?;
        return for_anybody(&a, &who, &h, name, &q).await;
    }
    let (a, who, h) = admin_gate(&cx).await.map_err(|f| f.problem())?;
    let item = q.item.clone().unwrap_or_default();
    let host = &h.module;
    match name {
        "library.add" => {
            let kind = match text(&q, "kind").as_str() {
                "radio" => RADIO,
                _ => PODCASTS,
            };
            field(a.add_library(host, &text(&q, "name"), kind).await, "name")
        }
        "library.remove" => match a.remove_library(host, &item).await {
            Ok(()) => Ok(done("The library is removed.")),
            Err(f) => note(&f),
        },
        "library.readonly" => field(a.set_read_only(&item, switched(&q, "readOnly").unwrap_or(true)), "readOnly"),
        "library.check" => match a.check_library(host, &item) {
            Ok(_) => Ok(done("Checking the stations. How they are shows as they answer.")),
            Err(f) => note(&f),
        },
        "feed.subscribe" => {
            let lib = match a.library_or_make(host, PODCASTS, &text(&q, "library")).await {
                Ok(l) => l,
                Err(f) => return field::<()>(Err(f), "library"),
            };
            // A result of a search is followed where it is, for more to be; a typed address opens its show.
            let stay = yes(q.params.get("stay")).unwrap_or(false);
            match a.subscribe(host, &lib, &text(&q, "url")).await {
                Ok(id) => {
                    a.forget_typed(&who.id);
                    let title = a.store.read(|s| s.podcast(id).map(|p| p.title.clone())).unwrap_or_default();
                    let said = done(format!("You follow {title} now."));
                    Ok(if stay { said } else { said.with_go(Action::navigate(format!("/podcast/{id}?name={}", escape(&title)))) })
                }
                Err(f) if stay => note(&f),
                Err(f) => field::<()>(Err(f), "url"),
            }
        }
        "feed.follow" => match a.follow_again(host, item_number(&q)?).await {
            Ok(()) => Ok(done("You follow this show again.")),
            Err(f) => note(&f),
        },
        "feed.import" => {
            let lib = match a.library_or_make(host, PODCASTS, &text(&q, "library")).await {
                Ok(l) => l,
                Err(f) => return field::<()>(Err(f), "library"),
            };
            let given = match text_or_file(&cx, &q, "opml").await {
                Ok(t) => t,
                Err(f) => return note(&f),
            };
            let from_file = q.params.contains_key("upload");
            match a.import_shows(host, &lib, &given) {
                Ok((0, _)) => Ok(done("You follow every show in that file already.")),
                Ok((n, _)) => {
                    let what = if n == 1 { "1 show".to_owned() } else { format!("{n} shows") };
                    Ok(done(format!("Adding {what}.")).with_go(Action::navigate(Narrow::default().route(&lib))))
                }
                Err(f) if from_file || f.status != 400 => note(&f),
                Err(f) => field::<()>(Err(f), "opml"),
            }
        }
        "feed.dismiss" => {
            a.import_seen();
            Ok(Answer::refresh())
        }
        "feed.update" => {
            let r = a.update_podcast(item_number(&q)?, number(&q, "autoDownload"), yes(q.params.get("tidy")));
            field(r, "autoDownload")
                .map(|x| if x.errors.is_empty() { done("Saved. It counts from the next time the feed is read.") } else { x })
        }
        "feed.refresh" => {
            let id = item_number(&q)?;
            let before = a.store.episodes(id).len();
            match a.read_podcast(host, id).await {
                Ok(()) => Ok(done(match a.store.episodes(id).len().saturating_sub(before) {
                    0 => "No new episodes.".to_owned(),
                    1 => "1 new episode.".to_owned(),
                    n => format!("{n} new episodes."),
                })),
                Err(f) => note(&f),
            }
        }
        "feed.unsubscribe" => {
            let id = item_number(&q)?;
            let library = a.store.read(|s| s.podcast(id).map(|p| p.library.clone())).unwrap_or_default();
            match a.unsubscribe(host, id).await {
                Ok(()) => {
                    let said = Answer::message("You no longer follow this show.", "success");
                    Ok(if a.store.read(|s| s.podcast(id).is_some()) {
                        said.with_refresh()
                    } else {
                        said.with_go(Action::navigate(Narrow::default().route(&library)))
                    })
                }
                Err(f) => note(&f),
            }
        }
        "podcast.search" => {
            let words = text(&q, "q");
            if words.starts_with("http://") || words.starts_with("https://") {
                // It is an address, so the other tab has it filled in. It may be a private feed's,
                // so it goes there through the module and never through the page's own address.
                a.remember_typed(&who.id, &words);
                return Ok(Answer::go(Action::navigate(format!("/page/{PAGE_FIND_SHOW}?tab=address"))));
            }
            if words.chars().count() < crate::podcast_search::MIN_WORDS {
                return Ok(Answer::errors([("q", "Type at least two letters.")]));
            }
            Ok(Answer::go(Action::navigate(format!("/page/{PAGE_FIND_SHOW}?name={}", escape(&words)))))
        }
        "episode.download" => {
            let (p, hash) = which(&q)?;
            match a.start_download(host, p, hash) {
                Ok(_) => Ok(done("The episode is being downloaded.")),
                Err(f) => note(&f),
            }
        }
        "episode.remove" => {
            let (p, hash) = which(&q)?;
            match a.remove_download(host, p, hash).await {
                Ok(()) => Ok(done("The download is removed.")),
                Err(f) => note(&f),
            }
        }
        "station.add" => match a.library_or_make(host, RADIO, &text(&q, "library")).await {
            Ok(l) => match a.add_station(host, &l, &text(&q, "name"), &text(&q, "url"), &text(&q, "genre")).await {
                Ok(id) => {
                    let title = a.store.read(|s| s.station(id).map(|x| x.title.clone())).unwrap_or_default();
                    Ok(done(format!("{title} is added.")).with_go(Action::navigate(format!("/radio/{id}?name={}", escape(&title)))))
                }
                Err(f) => field::<()>(Err(f), "url"),
            },
            Err(f) => field::<()>(Err(f), "library"),
        },
        "station.import" => {
            let given = match text_or_file(&cx, &q, "playlist").await {
                Ok(t) => t,
                Err(f) => return note(&f),
            };
            let from_file = q.params.contains_key("upload");
            if crate::playlist::parse(&given).is_empty() {
                let none = "No stations were found in that playlist.";
                return Ok(if from_file { Answer::message(none, "warning") } else { Answer::errors([("playlist", none)]) });
            }
            match a.library_or_make(host, RADIO, &text(&q, "library")).await {
                Ok(l) => match a.import_playlist(host, &l, &given).await {
                    Ok(n) => Ok(done(if n == 1 { "1 station added.".to_owned() } else { format!("{n} stations added.") })
                        .with_go(Action::navigate(Narrow::default().route(&l)))),
                    Err(f) => note(&f),
                },
                Err(f) => field::<()>(Err(f), "library"),
            }
        }
        "station.remove" => {
            let id = item_number(&q)?;
            let library = a.store.read(|s| s.station(id).map(|x| x.library.clone())).unwrap_or_default();
            match a.remove_station(host, id).await {
                Ok(()) => {
                    Ok(Answer::message("The station is removed.", "success").with_go(Action::navigate(Narrow::default().route(&library))))
                }
                Err(f) => note(&f),
            }
        }
        "station.check" => match a.check_station(host, item_number(&q)?).await {
            Ok(None) => Ok(done("The station answered.")),
            Ok(Some(e)) => Ok(Answer::message(sentence(&crate::store::fail_text(&e)), "warning").with_refresh()),
            Err(f) => note(&f),
        },
        "station.lookup" => {
            let set = settings_of(&cx).await;
            match a.update_from_directory(host, &set, item_number(&q)?).await {
                Ok(()) => Ok(done("Details filled in from the directory.")),
                Err(f) => note(&f),
            }
        }
        "directory.add" => {
            let set = settings_of(&cx).await;
            let added = match a.library_or_make(host, RADIO, &text(&q, "library")).await {
                Ok(l) => a.add_from_directory(host, &set, &l, &item).await,
                Err(f) => Err(f),
            };
            match added {
                Ok(_) => Ok(done("Added.")),
                Err(f) => note(&f),
            }
        }
        "directory.search" => {
            let (words, genre, country, language) = (text(&q, "q"), text(&q, "genre"), text(&q, "country"), text(&q, "language"));
            if [&words, &genre, &country, &language].iter().all(|x| x.is_empty()) {
                return Ok(Answer::errors([("q", "Type what to look for, or choose a genre, a country or a language.")]));
            }
            Ok(Answer::go(Action::navigate(directory_route(&words, &genre, &country, &language))))
        }
        other => Err(Problem::not_answered(&format!("the command {other}"))),
    }
}

/// The page of a search of the directory: its words, genre and place are the page's name, item and of.
fn directory_route(words: &str, genre: &str, country: &str, language: &str) -> String {
    let place = if country.is_empty() && language.is_empty() { String::new() } else { format!("{country}|{language}") };
    let q: Vec<String> = [("name", words), ("item", genre), ("of", place.as_str())]
        .iter()
        .filter(|(_, v)| !v.is_empty())
        .map(|(k, v)| format!("{k}={}", escape(v)))
        .collect();
    format!("/page/{}?{}", crate::sources::PAGE_ADD, q.join("&"))
}

/// What anybody does, with what the server lets them see: play, favourites, and what they have played.
async fn for_anybody(a: &Arc<App>, who: &Who, h: &Hosts, name: &str, q: &CommandRequest) -> Result<Answer, Problem> {
    let r = match name {
        "library.open" => Ok(Answer::go(Action::navigate(Narrow::default().route(q.item.as_deref().unwrap_or_default())))),
        "station.play" => {
            let list = q.params.get("list").and_then(Value::as_str).unwrap_or_default();
            play_station(a, h, item_number(q)?, list).await
        }
        "station.favourite" => favourite(a, h, item_number(q)?, switched(q, "on").unwrap_or(true)).await,
        "episode.play" => {
            let (p, hash) = which(q)?;
            play_episode(a, h, p, hash, yes(q.params.get("restart")).unwrap_or(false)).await
        }
        "episode.played" => {
            let (p, hash) = which(q)?;
            played(a, who, h, p, hash, switched(q, "done").unwrap_or(true)).await
        }
        other => return Err(Problem::not_answered(&format!("the command {other}"))),
    };
    r.or_else(|f| note(&f))
}

/// Plays a station the person may see.
pub async fn play_station(a: &App, h: &Hosts, id: i64, list: &str) -> Res<Answer> {
    // The stream itself asks as the person, administrators too, so this does as well.
    let s = a.station_for(false, &h.me, id).await?;
    Ok(Answer::go(play::station(&s, list)))
}

/// Plays an episode the person may see.
pub async fn play_episode(a: &App, h: &Hosts, podcast: i64, hash: &str, restart: bool) -> Res<Answer> {
    let (p, e) = a.episode_for(&h.me, podcast, hash).await?;
    Ok(Answer::go(play::episode(&p, &e, !restart)))
}

/// Makes a station the person may see their favourite, or not.
pub async fn favourite(a: &App, h: &Hosts, id: i64, on: bool) -> Res<Answer> {
    let s = a.station_for(false, &h.me, id).await?;
    library::set_favourite(&h.me, &s.item, on).await?;
    Ok(done(if on { "Added to your favourites." } else { "Removed from your favourites." }))
}

/// Marks an episode the person may see as played or not, for them alone.
pub async fn played(a: &App, who: &Who, h: &Hosts, podcast: i64, hash: &str, is: bool) -> Res<Answer> {
    let (_, e) = a.episode_for(&h.me, podcast, hash).await?;
    if !e.item.is_empty() {
        library::set_played(&h.module, &e.item, &who.id, is).await?;
    }
    Ok(Answer::refresh())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_done_command_asks_for_the_page_again_and_says_nothing_more() {
        let a = field(Ok(()), "name").unwrap();
        assert_eq!(serde_json::to_value(&a).unwrap(), json!({"refresh": true}));
    }

    #[test]
    fn a_refused_field_is_the_forms_error_and_any_other_refusal_a_failure() {
        for status in [400, 422] {
            let a = field::<()>(Err(Fail::new(status, "Too short.")), "name").unwrap();
            assert_eq!(serde_json::to_value(&a).unwrap(), json!({"errors": {"name": "Too short."}}));
            assert!(a.refresh.is_none() && !a.close);
        }
        let p = field::<()>(Err(Fail::new(502, "Down.")), "name").unwrap_err();
        assert_eq!(p.status, 502);
    }

    #[test]
    fn a_search_goes_to_its_page_with_the_words_escaped() {
        assert_eq!(directory_route("jazz & blues", "", "", ""), "/page/wittyradio-add?name=jazz%20%26%20blues");
        assert_eq!(directory_route("", "folk", "NL", "dutch"), "/page/wittyradio-add?item=folk&of=NL%7Cdutch");
    }

    #[test]
    fn a_refusal_is_a_sentence_and_a_fault_of_ours_is_a_failure() {
        let a = note(&Fail::new(403, "this library is read-only")).unwrap();
        assert_eq!((a.message.as_str(), a.tone.as_str()), ("This library is read-only.", "danger"));
        assert_eq!(note(&Fail::new(500, "no")).unwrap_err().status, 500);
    }

    #[test]
    fn what_anybody_may_do_changes_nothing_of_the_servers() {
        for name in FOR_ANYBODY {
            assert!(NAMES.contains(&name));
            assert!(!["add", "remove", "import", "download", "subscribe"].iter().any(|w| name.ends_with(w)), "{name}");
        }
    }
}
