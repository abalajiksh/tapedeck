mod ab;
mod admin;
pub mod amai;
mod artist_aliases;
pub mod artist_map;
pub(crate) mod artwork;
pub mod auth;
pub mod chains;
mod concerts;
mod connections;
pub mod crate_shelf;
mod deck;
mod delete_last;
pub mod everynoise;
mod export;
mod exports;
mod feedback;
mod feeds;
pub mod forwarded;
pub mod import;
mod import_archive;
pub mod ingest;
pub mod insights;
pub mod instance_config;
mod lb_api;
pub mod library;
mod loves_pull;
mod matching;
pub mod mcp;
mod metrics;
pub(crate) use metrics::set_token as set_metrics_token;
pub mod models;
pub mod notes;
pub mod now_playing;
pub mod oauth;
pub mod ops;
mod pairing;
pub mod patch;
pub mod physical;
mod pictures;
mod playlist_lab;
pub mod playlists;
mod preferences;
mod preprocess;
pub mod public_np;
pub mod rack;
pub mod radar;
mod radio;
mod radio_world;
pub mod ratelimit;
mod ratings;
pub mod rediscovery;
mod rejections;
pub mod scoring;
mod statistics;
mod stats_detail;
pub mod vafthrudnir;
/// Every JSON request body is read through this, not axum's `Json` (#114).
pub(crate) use rejections::{speaks_oauth, JsonObject};
pub mod report_image;
pub mod report_mixdown;
pub mod reports;
pub mod scrobbles;
pub mod sessions;
mod sources;
mod sso;
pub(crate) mod state;
pub mod tidal;
mod users;

use std::sync::Arc;

use axum::{
    extract::DefaultBodyLimit,
    routing::{get, post},
    Router,
};

use crate::db::Database;
use crate::logging::LogLevelHandle;
use crate::musicbrainz::MusicBrainzClient;
use crate::web_assets;

/// A read the response depends on failed: log it at WARN with its cause
/// chain and answer 500.
///
/// `what` names the thing that could not be read ("that artist", "your
/// sessions"); the client gets "Could not read <what>", the log gets the
/// database's own words.
//
// Never answer an empty list or a 404 for a read that failed (v0.81.0): the
// person then believes the data is gone. For a read that is only one part of
// a composite page, use `crate::logging::OrWarn` and keep the rest.
pub(crate) fn read_failed(
    what: &str,
    e: &(dyn std::error::Error + 'static),
) -> (axum::http::StatusCode, axum::Json<models::ErrorResponse>) {
    tracing::warn!("could not read {what}: {}", crate::logging::error_chain(e));
    let status = axum::http::StatusCode::INTERNAL_SERVER_ERROR;
    (
        status,
        axum::Json(models::ErrorResponse {
            code: status.as_u16(),
            error: format!("Could not read {what}"),
        }),
    )
}

/// A 400 with the standard error body.
pub(crate) fn bad_input(msg: impl Into<String>) -> axum::response::Response {
    use axum::response::IntoResponse;
    let status = axum::http::StatusCode::BAD_REQUEST;
    (status, axum::Json(models::ErrorResponse { code: status.as_u16(), error: msg.into() }))
        .into_response()
}

/// A numeric query parameter inside the bounds its `#[param]` publishes, or
/// the 400's message naming them. `default` when it is absent.
///
/// These used to be clamped, so `limit=0` or `offset=-2797` quietly answered
/// something the spec says cannot be asked for (#91). A client that sends a
/// value out of range has a bug, and is told so.
pub(crate) fn bounded(
    name: &str,
    value: Option<i64>,
    default: i64,
    range: std::ops::RangeInclusive<i64>,
) -> Result<i64, String> {
    match value {
        None => Ok(default),
        Some(v) if range.contains(&v) => Ok(v),
        Some(_) if *range.end() == i64::MAX => {
            Err(format!("{name} must be at least {}", range.start()))
        }
        Some(_) => Err(format!("{name} must be between {} and {}", range.start(), range.end())),
    }
}

/// Shared application state available to all request handlers.
pub struct AppState {
    pub db: Arc<Database>,
    pub mb_client: Arc<MusicBrainzClient>,
    /// The LRCLIB cache, when it could be opened. `None` degrades to "no
    /// lyrics stored" rather than failing a request — the same normal state a
    /// missing Discogs token or Apple Music token is.
    pub lyrics: Option<Arc<crate::lyrics::LyricsClient>>,
    pub log_handle: LogLevelHandle,
    /// ListenBrainz endpoint (self-hosted instances override the default).
    pub listenbrainz_url: String,
    /// In-memory registry of running/finished import jobs.
    pub imports: import::ImportRegistry,
    /// In-memory registry of running/finished session rebuilds.
    ///
    /// Separate from `imports` rather than folded into it: an import job
    /// carries a source, a fetch count and an enrichment count, none of which
    /// mean anything here, and a shared struct would be mostly-null for both.
    pub rebuilds: sessions::RebuildRegistry,
    /// Held while the sanitiser applies. Two at once would each work from a
    /// preview the other is changing, and read the whole history for it.
    pub sanitising: tokio::sync::Mutex<()>,
    /// Live "now playing" per user. Shared with the poll engine, which writes
    /// it from Plex sessions; `ingest` writes it from `playing_now` submissions.
    pub now_playing: now_playing::NowPlayingRegistry,
    /// Brute-force throttle for the login endpoint, keyed by client IP.
    pub login_limiter: Arc<ratelimit::RateLimiter>,
    /// Sign-ins begun at a provider, by address. Every one counts.
    pub sso_limiter: Arc<ratelimit::RateLimiter>,
    /// Anonymous OAuth client registrations per address (`oauth::register`).
    pub oauth_register_limiter: Arc<ratelimit::RateLimiter>,
    /// Asks for a feed, by address. Every one counts, not only failures.
    pub feed_limiter: Arc<ratelimit::RateLimiter>,
    /// Max rows an in-memory analytics pass will load (scaled to host RAM).
    pub analytics_row_cap: i64,
    /// Which forwarded headers to believe: none unless `trust_proxy` is on,
    /// and then only what the declared number of proxies appended.
    pub proxy: forwarded::ProxyTrust,
    /// What this instance is reached at from outside, when the operator has
    /// said. Empty means `server::mcp::public_origin` derives it. Published as
    /// the OAuth issuer, so a wrong value breaks the whole flow.
    pub public_url: String,
    /// When this process started serving, for the uptime metric.
    pub started_at: std::time::Instant,
    /// Description providers, in preference order. Built once — each holds an
    /// HTTP client with its own connection pool, so rebuilding per request
    /// would throw those away.
    pub bio_providers: Vec<crate::metadata::bio::BioProviderBox>,
    /// The Every Noise genre map, in a database of its own — bulk reference
    /// data acquired from elsewhere, not anything the user did.
    pub everynoise: crate::everynoise::store::EveryNoiseStore,
    /// Progress for the one genre-map scrape that may be running.
    pub everynoise_jobs: crate::everynoise::scrape::ScrapeRegistry,
    /// Report-mixdown video exports: one render at a time, kept for an hour.
    pub video_jobs: crate::report_video::VideoJobs,
    /// Each member's latest scoring-script preview (#181).
    pub script_previews: crate::luau::preview::Previews,
    /// Where uploaded sleeve and booklet scans live on disk. Outside the
    /// database on purpose — see `DatabaseConfig::uploads_dir`.
    pub uploads_dir: std::path::PathBuf,
    /// Directory holding the rolling log files, or empty when file logging is
    /// off. Read by Settings → Operations; the alternative to knowing it here
    /// is telling an admin to go and find it over SSH, which is the situation
    /// that panel exists to end.
    pub log_dir: String,
    /// Where the settings files are, and each setting's value at start, for
    /// Settings → Operations → Configuration (#142).
    pub instance_config: Arc<instance_config::InstanceConfig>,
    /// The station list and every running radio tuner. Tuners live here and
    /// nowhere else, like now-playing: a restart ends them.
    pub radio: crate::radio::Radio,
    /// The artist walls being scrolled along.
    pub walls: rack::Walls,
    /// The history the Statistics tabs were last folded from.
    pub last_history: statistics::LastHistory,
}

/// Every module's slice of the OpenAPI document, in the order the reference
/// reads best — which is roughly the order a client meets them. `openapi.rs`
/// merges these under the root document; a module missing from here is
/// undocumented, and the drift test says which routes that leaves.
pub fn api_docs() -> Vec<utoipa::openapi::OpenApi> {
    use utoipa::OpenApi as _;
    vec![
        admin::Api::openapi(),
        metrics::Api::openapi(),
        users::Api::openapi(),
        sso::Api::openapi(),
        ingest::Api::openapi(),
        lb_api::Api::openapi(),
        pairing::Api::openapi(),
        scrobbles::Api::openapi(),
        sessions::Api::openapi(),
        now_playing::Api::openapi(),
        public_np::Api::openapi(),
        preferences::Api::openapi(),
        ratings::Api::openapi(),
        loves_pull::Api::openapi(),
        export::Api::openapi(),
        reports::Api::openapi(),
        report_image::Api::openapi(),
        report_mixdown::Api::openapi(),
        rediscovery::Api::openapi(),
        insights::Api::openapi(),
        playlist_lab::Api::openapi(),
        library::Api::openapi(),
        artwork::Api::openapi(),
        pictures::Api::openapi(),
        chains::Api::openapi(),
        notes::Api::openapi(),
        tidal::Api::openapi(),
        amai::Api::openapi(),
        vafthrudnir::Api::openapi(),
        crate_shelf::Api::openapi(),
        ops::Api::openapi(),
        instance_config::Api::openapi(),
        artist_aliases::Api::openapi(),
        deck::Api::openapi(),
        delete_last::Api::openapi(),
        feedback::Api::openapi(),
        preprocess::Api::openapi(),
        stats_detail::Api::openapi(),
        statistics::Api::openapi(),
        ab::Api::openapi(),
        matching::Api::openapi(),
        sources::Api::openapi(),
        connections::Api::openapi(),
        import::Api::openapi(),
        import_archive::Api::openapi(),
        exports::Api::openapi(),
        playlists::Api::openapi(),
        everynoise::Api::openapi(),
        artist_map::Api::openapi(),
        rack::Api::openapi(),
        radar::Api::openapi(),
        scoring::Api::openapi(),
        mcp::Api::openapi(),
        oauth::Api::openapi(),
        physical::Api::openapi(),
        concerts::Api::openapi(),
        feeds::Api::openapi(),
        radio::Api::openapi(),
        radio_world::Api::openapi(),
        patch::Api::openapi(),
    ]
}

/// Build the full Axum application.
pub fn build_app(state: Arc<AppState>) -> Router {
    let admin = admin::create_admin_router(state.db.clone(), state.instance_config.sources.clone());
    let auth_router = users::create_auth_router();
    let user_mgmt = users::create_user_management_router();
    let gear = chains::create_gear_router();
    let scrobbles_router = scrobbles::create_scrobbles_router();

    let api = Router::new()
        .route("/1/submit-listens", post(ingest::submit_listens))
        .route("/1/validate-token", get(ingest::validate_token))
        .merge(lb_api::create_lb_api_router())
        .merge(auth_router)
        .merge(sso::create_sso_router())
        .merge(user_mgmt)
        .merge(gear)
        .merge(scrobbles_router)
        .merge(preferences::create_preferences_router())
        .merge(now_playing::create_now_playing_router())
        .merge(public_np::create_public_router())
        .merge(artwork::create_artwork_router())
        .merge(pictures::create_pictures_router())
        .merge(sources::create_sources_router())
        .merge(export::create_export_router())
        .merge(import::create_import_router())
        .merge(import_archive::create_import_archive_router())
        .merge(exports::create_exports_router())
        .merge(connections::create_connections_router())
        .merge(notes::create_notes_router())
        .merge(library::create_library_router())
        .merge(loves_pull::create_loves_pull_router())
        .merge(ratings::create_ratings_router())
        .merge(metrics::create_metrics_router())
        .merge(ops::create_ops_router())
        .merge(instance_config::create_instance_config_router())
        .merge(artist_aliases::create_artist_aliases_router())
        .merge(deck::create_deck_router())
        .merge(delete_last::create_delete_last_router())
        .merge(feedback::create_feedback_router())
        .merge(preprocess::create_preprocess_router())
        .merge(stats_detail::create_stats_detail_router())
        .merge(statistics::create_statistics_router())
        .merge(ab::create_ab_router())
        .merge(matching::create_matching_router())
        .merge(sessions::create_sessions_router())
        .merge(physical::create_physical_router())
        .merge(concerts::create_concerts_router())
        .merge(feeds::create_feeds_router())
        .merge(radio::create_radio_router())
        .merge(radio_world::create_radio_world_router())
        .merge(rediscovery::create_rediscovery_router())
        .merge(insights::create_insights_router())
        .merge(playlists::create_playlists_router())
        .merge(playlist_lab::create_playlist_lab_router())
        .merge(everynoise::create_everynoise_router())
        .merge(artist_map::create_artist_map_router())
        .merge(rack::create_rack_router())
        .merge(radar::create_radar_router())
        .merge(scoring::create_scoring_router())
        .merge(pairing::create_pairing_router())
        .merge(patch::create_patch_router())
        .merge(reports::create_reports_router())
        .merge(report_image::create_report_image_router())
        .merge(report_mixdown::create_report_mixdown_router())
        .merge(crate_shelf::create_crate_router())
        .merge(mcp::create_mcp_router())
        .merge(oauth::create_oauth_router())
        .merge(tidal::create_tidal_router())
        .merge(amai::create_amai_router())
        .merge(vafthrudnir::create_vafthrudnir_router())
        // The spec describes *this* instance at *this* version — the one
        // thing a separately hosted docs site cannot do.
        .route("/api/openapi.yaml", axum::routing::get(crate::openapi::spec))
        .with_state(state);

    // The SPA is the fallback, not a `/*path` route: a route would only answer
    // the methods it registers (so an unmatched DELETE would 405 instead of
    // 404) and would let unknown API paths render the HTML shell.
    Router::new()
        .merge(admin)
        .merge(api)
        .fallback(web_assets::spa_fallback)
        // Allow large uploads (full history exports for import) — axum defaults
        // to 2MB, which rejects real Last.fm/ListenBrainz dumps.
        .layer(DefaultBodyLimit::max(64 * 1024 * 1024))
        // Outermost, so it also sees the body limit's 413 and the admin
        // router's rejections (#89).
        .layer(axum::middleware::from_fn(rejections::json_rejections))
}
