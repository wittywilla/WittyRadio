// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! WittyRadio: podcasts and internet radio for the WittyMediaServer, as a Module API 7 module.

mod app;
mod directory;
mod fail;
mod feed;
mod hls;
mod icy;
mod library;
mod net;
mod playlist;
mod relay;
mod settings;
mod store;
mod stream;
#[cfg(test)]
mod testkit;
mod text;

fn main() {}
