// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The page commands (`wittyradio:<name>`): what the buttons and forms of the pages do, as the
//! person looking. Each answers 200 with an SDUI Answer: `{"refresh": true}` when there is nothing
//! more to say, and `errors` (by control name) when what a form was given can't be kept, which
//! leaves the form open. Only administrators change anything.

use crate::{
    fail::Fail,
    library::{PODCASTS, RADIO},
    routes::{admin_gate, settings_of},
    sources::{PAGE_DIRECTORY, PAGE_FIND_SHOW},
};
use serde_json::{Value, json};
use witty::{
    Cx, Problem,
    module::{CommandAnswer, CommandRequest},
};

/// The names a page's commands have, as the module registers them.
pub const NAMES: [&str; 16] = [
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
    "station.lookup",
    "directory.add",
    "directory.search",
    "podcast.search",
];

/// The Answer for an object: what an app is told.
pub(crate) fn answer(v: Value) -> CommandAnswer {
    match v {
        Value::Object(m) => m.into_iter().collect(),
        _ => CommandAnswer::new(),
    }
}

/// Ask for the page again, and say nothing more.
pub(crate) fn refresh() -> CommandAnswer {
    answer(json!({"refresh": true}))
}

/// A form's wrong field: 200, and the form stays open.
pub(crate) fn errors(field: &str, message: &str) -> CommandAnswer {
    answer(json!({"errors": {field: message}}))
}

/// A refusal of what was typed is the field's error; any other is a failure.
fn field<T>(r: Result<T, Fail>, name: &str) -> Result<CommandAnswer, Problem> {
    match r {
        Ok(_) => Ok(refresh()),
        Err(f) if matches!(f.status, 400 | 422) => Ok(errors(name, &f.message)),
        Err(f) => Err(f.problem()),
    }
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
pub async fn run(cx: Cx, name: &'static str, q: CommandRequest) -> Result<CommandAnswer, Problem> {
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
                return Ok(errors("q", "Type what to look for."));
            }
            let escaped: String = url::form_urlencoded::byte_serialize(words.as_bytes()).collect();
            Ok(answer(json!({"go": format!("/page/{PAGE_DIRECTORY}?name={escaped}")})))
        }
        "podcast.search" => {
            let words = text(&q, "q");
            if words.chars().count() < crate::podcast_search::MIN_WORDS {
                return Ok(errors("q", "Type at least two letters."));
            }
            let escaped: String = url::form_urlencoded::byte_serialize(words.as_bytes()).collect();
            Ok(answer(json!({"go": format!("/page/{PAGE_FIND_SHOW}?name={escaped}")})))
        }
        other => Err(Problem::not_answered(&format!("the command {other}"))),
    }
}
