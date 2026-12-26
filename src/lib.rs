//! Tapedeck as a library: the binary in `main.rs` is a thin wrapper around
//! [`init_process`], [`build`] and [`App::run`].
//!
//! The modules are private on purpose. A binary crate gets rustc's dead-code
//! warnings for free, and a library counts everything `pub` as used, so
//! making every module `pub` would silence the lint across the whole tree.
//! What the binary and the integration tests need is re-exported below;
//! widen it when a test needs more, item by item.

mod amai;
mod analytics;
mod app;
mod archive;
mod artist_map;
mod auth;
mod classify;
pub mod config;
mod crypto;
mod db;
mod dossier;
mod dvinyl;
mod engine;
mod enrich;
mod everynoise;
mod exports;
mod feeds;
mod formats;
mod graphs;
mod heartbeat;
mod instance_credentials;
mod json_num;
mod json_shape;
mod language;
mod logging;
mod luau;
mod lyrics;
mod matcher;
mod mcp;
mod metadata;
mod models;
mod musicbrainz;
mod notes;
mod openapi;
mod outbound;
mod patch;
mod playlist_lab;
mod playlists;
mod preprocess;
mod rack;
mod radar;
mod radio;
mod radiodns;
mod ratings;
mod replica;
mod report_image;
mod report_video;
mod rhythm;
mod rockbox;
mod romanize;
mod scoring;
mod server;
mod session_stats;
mod setlistfm;
mod sinks;
mod sittings;
mod sources;
mod spotify;
mod statistics;
mod tickets;
mod tidal;
mod vafthrudnir;
mod web_assets;

// What the cargo-fuzz targets in fuzz/ call. cargo-fuzz builds with
// `--cfg fuzzing`, so this exists in no other build.
#[cfg(fuzzing)]
#[doc(hidden)]
pub mod fuzzing;

pub use app::{build, init_process, App};
pub use config::Config;
pub use logging::LogLevelHandle;
pub use server::ops::{restart_notify, restart_requested, RESTART_EXIT_CODE};

/// This build's OpenAPI description, as `tapedeck openapi` prints it.
pub fn openapi_yaml() -> &'static str {
    openapi::yaml()
}
