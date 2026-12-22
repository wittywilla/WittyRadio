// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The module's own routes (api.json), which the apps call as the person looking, and what the
//! module does when the server tells it something. Each gets who is asking from the host's call, and
//! the administrator's settings from the host.

use crate::{
    app::{App, Tuning},
    directory::{DEFAULT_SERVERS, Directory},
    fail::{Fail, Res},
    library::Hosts,
    net::Client,
    relay,
    settings::{Settings, Who},
    sources,
    store::Store,
};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, OnceLock};
use witty::{
    Cx,
    module::{Event, PlayOpen, Playing, SourceAnswer, SourceRequest, Uninstall},
    web::{HeaderMap, IntoResponse, Path, Query, Response, Router, StatusCode, get, header},
};

static APP: OnceLock<Arc<App>> = OnceLock::new();

/// The module's state, made the first time something needs it.
pub fn app() -> Res<Arc<App>> {
    if let Some(a) = APP.get() {
        return Ok(a.clone());
    }
    let busy = || Fail::new(503, "WittyRadio can't reach its data right now");
    let dir = witty::data().ok_or_else(|| {
        eprintln!("wittyradio: no data folder (WITTY_DATA): it needs the data capability");
        busy()
    })?;
    let store = Store::open(&dir).map_err(|e| {
        eprintln!("wittyradio: its list can't be opened: {e}");
        busy()
    })?;
    let client = Client::new();
    let directory = Directory::new(client.clone(), DEFAULT_SERVERS.iter().map(|s| (*s).to_owned()).collect());
    let made = App::new(store, client, directory, Tuning::default());
    Ok(APP.get_or_init(|| made).clone())
}

/// Whether anything is going on that nobody is waiting for.
pub fn busy() -> bool {
    APP.get().is_some_and(|a| a.busy())
}

/// The settings an administrator left.
pub async fn settings_of(cx: &Cx) -> Settings {
    match cx.host().get_settings().await {
        Ok(s) => Settings::from_values(&s.values),
        Err(e) => {
            eprintln!("wittyradio: settings: {e}");
            Settings::default()
        }
    }
}

/// The key and secret an administrator gave the open podcast index, when both are there.
async fn podcast_keys(cx: &Cx, admin: bool) -> Option<(String, String)> {
    if !admin {
        return None;
    }
    let host = cx.host_as_module();
    let key = host.get_secret("podcastIndexKey").await.ok()?.value;
    let secret = host.get_secret("podcastIndexSecret").await.ok()?.value;
    (!key.is_empty() && !secret.is_empty()).then_some((key, secret))
}

/// The host, as the module and as the person.
pub fn hosts_of(cx: &Cx) -> Hosts {
    Hosts { module: cx.host_as_module().clone(), me: cx.host().clone() }
}

/// Who is asking, and the module's state.
pub(crate) async fn gate(cx: &Cx) -> Res<(Arc<App>, Who, Hosts)> {
    let who = cx.person().map(Who::of).ok_or_else(|| Fail::new(401, "Sign in first."))?;
    if who.id.is_empty() {
        return Err(Fail::new(401, "Sign in first."));
    }
    Ok((app()?, who, hosts_of(cx)))
}

/// The same, for what only an administrator does.
pub(crate) async fn admin_gate(cx: &Cx) -> Res<(Arc<App>, Who, Hosts)> {
    let g = gate(cx).await?;
    if !g.1.admin {
        return Err(Fail::new(403, "Only an administrator can do that."));
    }
    Ok(g)
}

fn reply<T: Serialize>(status: u16, v: &T) -> Response {
    let body = serde_json::to_vec(v).unwrap_or_else(|_| br#"{"error":"the answer could not be written"}"#.to_vec());
    let mut r = (StatusCode::from_u16(status).unwrap_or(StatusCode::OK), body).into_response();
    r.headers_mut().insert(header::CONTENT_TYPE, "application/json; charset=utf-8".parse().expect("a header value"));
    r.headers_mut().insert(header::CACHE_CONTROL, "no-store".parse().expect("a header value"));
    r
}

fn range_of(h: &HeaderMap) -> Option<String> {
    h.get(header::RANGE).and_then(|v| v.to_str().ok()).map(str::to_owned)
}

async fn podcasts(cx: Cx) -> Result<Response, Fail> {
    let (a, who, h) = gate(&cx).await?;
    let rows = a.podcast_views(&who, &h).await;
    Ok(reply(200, &rows))
}

async fn stations(cx: Cx) -> Result<Response, Fail> {
    let (a, who, h) = gate(&cx).await?;
    Ok(reply(200, &a.station_views(&who, &h).await))
}

async fn now(cx: Cx, Path(id): Path<i64>) -> Result<Response, Fail> {
    let (a, _who, h) = gate(&cx).await?;
    Ok(reply(200, &relay::station_now(&a, &h, id).await?))
}

#[derive(Deserialize, Default)]
struct Ticket {
    #[serde(default)]
    ticket: String,
    #[serde(default)]
    u: String,
}

async fn station_stream(cx: Cx, Path(id): Path<i64>, Query(q): Query<Ticket>) -> Result<Response, Fail> {
    let (a, who, h) = gate(&cx).await?;
    relay::station_stream(&a, &who.id, &h, id, (!q.ticket.is_empty()).then_some(q.ticket.as_str())).await
}

async fn station_hls(cx: Cx, Path(id): Path<i64>, Query(q): Query<Ticket>, headers: HeaderMap) -> Result<Response, Fail> {
    let (a, who, h) = gate(&cx).await?;
    relay::station_part(&a, &who.id, &h, id, &q.u, range_of(&headers).as_deref(), (!q.ticket.is_empty()).then_some(q.ticket.as_str())).await
}

/// What plays now, for the app's player: the song is the line under the station's name. Empty
/// when there is nothing new to say, and then what was shown stays.
async fn stream_now(cx: Cx, Path(id): Path<i64>) -> Result<Response, Fail> {
    let (a, _who, h) = gate(&cx).await?;
    let n = relay::station_now(&a, &h, id).await?;
    if !n.live || n.title.is_empty() {
        return Ok(reply(200, &witty::module::NowPlaying::default()));
    }
    Ok(reply(200, &witty::module::NowPlaying { subtitle: Some(n.title), ..witty::module::NowPlaying::default() }))
}

/// What the app's own player plays for an item or a key of this module's.
pub async fn play(cx: Cx, body: PlayOpen) -> Result<Playing, witty::Problem> {
    let (a, who, h) = gate(&cx).await.map_err(|f| f.problem())?;
    crate::play::open(&a, &who, &h, &body).await.map_err(|f| f.problem())
}

async fn episode_stream(cx: Cx, Path((podcast, hash)): Path<(i64, String)>, headers: HeaderMap) -> Result<Response, Fail> {
    let (a, who, h) = gate(&cx).await?;
    relay::episode_stream(&a, &who.id, &h, podcast, &hash, range_of(&headers).as_deref()).await
}

async fn shows_file(cx: Cx) -> Result<Response, Fail> {
    let (a, _who, _h) = admin_gate(&cx).await?;
    let mut r = (StatusCode::OK, a.export_shows()).into_response();
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, "text/x-opml; charset=utf-8".parse().expect("a header value"));
    h.insert(header::CONTENT_DISPOSITION, "attachment; filename=\"podcasts.opml\"".parse().expect("a header value"));
    // It holds the feeds' addresses, and a private feed's is a password.
    h.insert(header::CACHE_CONTROL, "no-store".parse().expect("a header value"));
    Ok(r)
}

#[derive(Deserialize)]
struct Sealed {
    u: String,
}

async fn picture(cx: Cx, Query(q): Query<Sealed>) -> Result<Response, Fail> {
    let (a, _who, _h) = admin_gate(&cx).await?;
    relay::found_picture(&a, &q.u).await
}

/// The routes of `api.json`.
pub fn router() -> Router {
    Router::new()
        .route("/podcasts", get(podcasts))
        .route("/podcasts.opml", get(shows_file))
        .route("/picture", get(picture))
        .route("/stations", get(stations))
        .route("/stations/{id}/now", get(now))
        .route("/stations/{id}/stream", get(station_stream))
        .route("/stations/{id}/stream/hls", get(station_hls))
        .route("/stations/{id}/stream/now", get(stream_now))
        .route("/episodes/{podcast}/{hash}/stream", get(episode_stream))
}

/// Gives an SDUI source its rows.
pub async fn source(cx: Cx, name: &'static str, req: SourceRequest) -> Result<SourceAnswer, witty::Problem> {
    let Some(who) = cx.person().map(Who::of) else { return Ok(SourceAnswer::default()) };
    let a = app().map_err(|f| f.problem())?;
    let h = hosts_of(&cx);
    let keys = if name == sources::PODCAST_SEARCH { podcast_keys(&cx, who.admin).await } else { None };
    a.answer(&who, &settings_of(&cx).await, &h, keys, name, &req).await.map_err(|f| f.problem())
}

/// `library.removed`: what the module kept for that library goes with it.
pub async fn library_removed(_cx: Cx, e: Event) -> Result<(), witty::Problem> {
    let a = app().map_err(|f| f.problem())?;
    if let Some(id) = e.data.get("library").and_then(|v| v.as_str()) {
        a.forget_library(id);
    }
    Ok(())
}

/// The scheduled jobs: feeds a minute after the start and every two hours, the radio's directory details and
/// checks ten minutes after it and every six.
pub async fn job(cx: Cx, id: &'static str) -> Result<(), witty::Problem> {
    let a = app().map_err(|f| f.problem())?;
    let h = hosts_of(&cx);
    match id {
        "podcasts-refresh" => drop(a.refresh_podcasts(&h.module).await),
        "radio-refresh" => a.refresh_radio(&h.module, &settings_of(&cx).await).await,
        _ => {}
    }
    Ok(())
}

/// The module is going: when the person asked for the data to go too, so do the libraries it held.
pub async fn uninstall(cx: Cx, u: Uninstall) -> Result<(), witty::Problem> {
    let Some(a) = APP.get().cloned().or_else(|| app().ok()) else { return Ok(()) };
    if u.remove_data {
        let libs: Vec<String> = a.store.read(|s| s.libraries.iter().map(|l| l.id.clone()).collect());
        for l in libs {
            drop(crate::library::delete(cx.host_as_module(), &l).await);
        }
    }
    Ok(())
}
