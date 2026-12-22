// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! Giving a station or an episode to the app's own player. A downloaded episode is an item with a
//! file, which the server plays as it plays any other. Everything else is a stream this module
//! relays: it gets a ticket for that one station or episode, for that one person, and
//! [`hand_over`] turns it into the action the app runs. That function is the only place that knows
//! what the app's player takes.

use crate::{
    fail::Res,
    library::{self, Hosts},
    settings::Who,
    store::{Episode, Podcast, Station},
};
use witty::host::TicketRequest;
use witty_screens::Action;

/// How long a stream's ticket lasts, in seconds: the longest the server gives.
const TICKET_TIME: i64 = 6 * 3600;

/// A stream of this module's, for one person.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stream {
    /// Its address on this server, with its ticket.
    pub url: String,
    /// What it is called.
    pub title: String,
    /// The show it is of; empty for a station.
    pub of: String,
}

/// The action that plays a stream in the app's own player.
pub fn hand_over(s: &Stream) -> Action {
    let title = if s.of.is_empty() { s.title.clone() } else { format!("{} ({})", s.title, s.of) };
    Action { kind: "play".into(), url: s.url.clone(), ..Action::default() }.with("title", title)
}

/// The address of a route of this module's with a ticket for it, and for nothing beside it.
async fn ticketed(who: &Who, h: &Hosts, prefix: String, route: &str) -> Res<String> {
    let t = h.me.create_ticket(&TicketRequest { path: prefix, ttl: TICKET_TIME, person: Some(who.id.clone()) }).await?;
    Ok(format!("{}{route}?{}", witty::routes_base(), t.query))
}

/// Plays a station. The caller has made sure the person may see it.
pub async fn station(who: &Who, h: &Hosts, s: &Station) -> Res<Action> {
    let of = format!("/stations/{}", s.id);
    let url = ticketed(who, h, of.clone(), &format!("{of}/stream")).await?;
    Ok(hand_over(&Stream { url, title: s.title.clone(), of: String::new() }))
}

/// Plays an episode, from where the person got to unless they ask for the start. The caller has
/// made sure they may see it.
pub async fn episode(who: &Who, h: &Hosts, p: &Podcast, e: &Episode, resume: bool) -> Res<Action> {
    if !e.kept_item.is_empty() && library::sees_any(&h.me, std::slice::from_ref(&e.kept_item)).await {
        return Ok(Action::play(&e.kept_item).with("resume", resume));
    }
    let of = format!("/episodes/{}/{}", p.id, e.hash);
    let url = ticketed(who, h, of.clone(), &format!("{of}/stream")).await?;
    Ok(hand_over(&Stream { url, title: e.title.clone(), of: p.title.clone() }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stream_is_handed_over_as_a_path_of_this_server_with_its_name() {
        let s = Stream { url: "/api/v2/modules/wittyradio/stations/3/stream?ticket=x".into(), title: "One".into(), of: String::new() };
        let a = hand_over(&s);
        assert_eq!((a.kind.as_str(), a.url.as_str(), a.item.as_str()), ("play", s.url.as_str(), ""));
        assert_eq!(a.params.get("title").and_then(|t| t.as_str()), Some("One"));
        let e = hand_over(&Stream { of: "A Show".into(), ..s });
        assert_eq!(e.params.get("title").and_then(|t| t.as_str()), Some("One (A Show)"));
    }
}
