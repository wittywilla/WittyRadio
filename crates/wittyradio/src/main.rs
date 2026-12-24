// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! WittyRadio: podcasts and internet radio for the WittyMediaServer, as a Module API 7 module.

mod app;
mod commands;
mod directory;
mod fail;
mod feed;
mod hls;
mod icy;
mod library;
mod net;
mod opml;
mod play;
mod playlist;
mod podcast_search;
mod relay;
mod routes;
mod settings;
mod sources;
mod store;
mod stream;
#[cfg(test)]
mod testkit;
#[cfg(test)]
mod tests;
mod text;

// One thread is enough for work that is mostly waiting, and it keeps the module small.
#[tokio::main(flavor = "current_thread")]
async fn main() -> std::process::ExitCode {
    let src = |name: &'static str| move |cx, req| routes::source(cx, name, req);
    let cmd = |name: &'static str| move |cx, req| commands::run(cx, name, req);
    let job = |id: &'static str| move |cx, _run| routes::job(cx, id);
    let m = witty::Module::new()
        .routes(routes::router())
        .busy(routes::busy)
        .job("podcasts-refresh", job("podcasts-refresh"))
        .job("radio-refresh", job("radio-refresh"))
        .event(witty::events::LIBRARY_REMOVED, routes::library_removed)
        .play(routes::play)
        .uninstall(routes::uninstall);
    let m = sources::NAMES.into_iter().fold(m, |m, name| m.source(name.strip_prefix("wittyradio.").unwrap_or(name), src(name)));
    commands::NAMES.into_iter().fold(m, |m, name| m.command(name, cmd(name))).run().await
}
