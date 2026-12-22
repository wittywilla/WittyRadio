// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The page commands (`wittyradio:<name>`): what the buttons and forms of the pages do, as the
//! person looking. Each answers 200 with a typed `witty::Answer`: `Answer::refresh()` when there is
//! nothing more to say, and `Answer::errors` (by control name) when what a form was given can't be kept, which
//! leaves the form open. Only administrators change anything.

use crate::{
    fail::Fail,
    library::{PODCASTS, RADIO},
    routes::{admin_gate, settings_of},
    sources::{PAGE_DIRECTORY, PAGE_FIND_SHOW},
};
use serde_json::Value;
use witty::{Answer, Cx, Problem, module::CommandRequest};
use witty_screens::Action;

/// The names a page's commands have, as the module registers them.
pub const NAMES: [&str; 17] = [
    "library.add",
    "library.remove",
    "library.readonly",
    "feed.subscribe",
    "feed.update",
    "feed.refresh",
    "feed.unsubscribe",
    "episode.download",
    "station.add",
    "station.import",
    "station.remove",
    "station.check",
    "library.check",
    "station.lookup",
    "directory.add",
    "directory.search",
    "podcast.search",
];

/// A refusal of what was typed is the field's error; any other is a failure.
fn field<T>(r: Result<T, Fail>, name: &str) -> Result<Answer, Problem> {
    match r {
        Ok(_) => Ok(Answer::refresh()),
        Err(f) if matches!(f.status, 400 | 422) => Ok(Answer::errors([(name, f.message)])),
        Err(f) => Err(f.problem()),
    }
}

/// Opens a results page for the words typed.
fn search_page(page: &str, words: &str) -> Answer {
    let escaped: String = url::form_urlencoded::byte_serialize(words.as_bytes()).collect();
    Answer::go(Action::navigate(format!("/page/{page}?name={escaped}")))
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

/// Runs one command, named without the module's prefix.
pub async fn run(cx: Cx, name: &'static str, q: CommandRequest) -> Result<Answer, Problem> {
    let (a, _who, h) = admin_gate(&cx).await.map_err(|f| f.problem())?;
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
        "library.remove" => field(a.remove_library(host, &item).await, "item"),
        "library.readonly" => {
            let on = q.params.get("readOnly").and_then(Value::as_bool).unwrap_or(true);
            field(a.set_read_only(&item, on), "readOnly")
        }
        "feed.subscribe" => {
            let lib = a.library_or_make(host, PODCASTS, &text(&q, "library")).await;
            match lib {
                Ok(l) => field(a.subscribe(host, &l, &text(&q, "url")).await, "url"),
                Err(f) => field::<()>(Err(f), "library"),
            }
        }
        "feed.update" => field(a.update_podcast(item_number(&q)?, number(&q, "autoDownload")), "autoDownload"),
        "feed.refresh" => field(a.refresh_podcast(host, item_number(&q)?).await, "item"),
        "feed.unsubscribe" => field(a.unsubscribe(host, item_number(&q)?).await, "item"),
        "episode.download" => {
            let (p, hash) = item.split_once(':').ok_or_else(|| Problem::mismatch("which episode?"))?;
            let p: i64 = p.parse().map_err(|_| Problem::mismatch("which episode?"))?;
            field(a.download(p, hash).await, "item")
        }
        "station.add" => match a.library_or_make(host, RADIO, &text(&q, "library")).await {
            Ok(l) => field(a.add_station(host, &l, &text(&q, "name"), &text(&q, "url"), &text(&q, "genre")).await, "url"),
            Err(f) => field::<()>(Err(f), "library"),
        },
        "station.import" => match a.library_or_make(host, RADIO, &text(&q, "library")).await {
            Ok(l) => field(a.import_playlist(host, &l, &text(&q, "playlist")).await, "playlist"),
            Err(f) => field::<()>(Err(f), "library"),
        },
        "station.remove" => field(a.remove_station(host, item_number(&q)?).await, "item"),
        "station.check" => field(a.check_station(host, item_number(&q)?).await, "item"),
        "library.check" => field(a.check_library(host, &item).map(drop), "item"),
        "station.lookup" => {
            let set = settings_of(&cx).await;
            field(a.look_up(host, &set, item_number(&q)?).await, "item")
        }
        "directory.add" => {
            let set = settings_of(&cx).await;
            match a.library_or_make(host, RADIO, &text(&q, "library")).await {
                Ok(l) => field(a.add_from_directory(host, &set, &l, &item).await, "item"),
                Err(f) => field::<()>(Err(f), "library"),
            }
        }
        "directory.search" => {
            let words = text(&q, "q");
            if words.is_empty() {
                return Ok(Answer::errors([("q", "Type what to look for.")]));
            }
            Ok(search_page(PAGE_DIRECTORY, &words))
        }
        "podcast.search" => {
            let words = text(&q, "q");
            if words.chars().count() < crate::podcast_search::MIN_WORDS {
                return Ok(Answer::errors([("q", "Type at least two letters.")]));
            }
            Ok(search_page(PAGE_FIND_SHOW, &words))
        }
        other => Err(Problem::not_answered(&format!("the command {other}"))),
    }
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
        let a = search_page(PAGE_DIRECTORY, "jazz & blues");
        assert_eq!(a.go, Some(Action::navigate(format!("/page/{PAGE_DIRECTORY}?name=jazz+%26+blues"))));
        assert!(a.refresh.is_none() && a.errors.is_empty());
    }
}
