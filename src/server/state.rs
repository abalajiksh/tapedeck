//! Building [`AppState`] from a [`Config`] and the services `app::build` has
//! already opened.
//!
//! Its own module so the HTTP layer's state can be put together without the
//! rest of startup: a test hands it a temporary database and a detached log
//! handle and gets exactly the state the binary serves from.

use std::sync::Arc;

use super::AppState;
use crate::config::Config;
use crate::db::Database;
use crate::everynoise::store::EveryNoiseStore;
use crate::logging::LogLevelHandle;
use crate::lyrics::LyricsClient;
use crate::musicbrainz::MusicBrainzClient;

/// What `AppState` shares with the rest of the process: the databases and
/// clients startup opened, and the registries the poll engine also writes.
pub(crate) struct Services {
    pub db: Arc<Database>,
    pub mb_client: Arc<MusicBrainzClient>,
    pub lyrics: Option<Arc<LyricsClient>>,
    pub log_handle: LogLevelHandle,
    pub now_playing: super::now_playing::NowPlayingRegistry,
    pub everynoise: EveryNoiseStore,
}

pub(crate) fn build(config: &Config, services: Services) -> Arc<AppState> {
    let Services { db, mb_client, lyrics, log_handle, now_playing, everynoise } = services;
    Arc::new(AppState {
        db,
        mb_client,
        lyrics,
        log_handle,
        listenbrainz_url: config.listenbrainz_url.clone(),
        imports: Default::default(),
        rebuilds: Default::default(),
        sanitising: Default::default(),
        now_playing,
        login_limiter: Arc::new(super::ratelimit::RateLimiter::new(
            8,
            std::time::Duration::from_secs(300),
        )),
        sso_limiter: Arc::new(super::ratelimit::RateLimiter::new(
            60,
            std::time::Duration::from_secs(600),
        )),
        oauth_register_limiter: Arc::new(super::ratelimit::RateLimiter::new(
            super::oauth::REGISTRATIONS_PER_HOUR,
            std::time::Duration::from_secs(3600),
        )),
        feed_limiter: Arc::new(super::ratelimit::RateLimiter::new(
            super::feeds::ASKS,
            std::time::Duration::from_secs(600),
        )),
        analytics_row_cap: analytics_row_cap(),
        proxy: super::forwarded::ProxyTrust::new(
            config.server.trust_proxy,
            config.server.trusted_proxy_hops,
        ),
        public_url: config.server.public_url.clone(),
        started_at: std::time::Instant::now(),
        // Built once: each provider holds an HTTP client with its own
        // connection pool. Apple Music is unconfigured unless a developer token
        // is supplied, and simply steps aside when it is.
        bio_providers: crate::metadata::bio::default_chain(
            config.bio.audiodb_key.clone(),
            config.bio.apple_music_token.clone(),
            config.bio.apple_music_storefront.clone(),
        ),
        everynoise,
        everynoise_jobs: Default::default(),
        video_jobs: Default::default(),
        script_previews: Default::default(),
        log_dir: if config.logging.file_enabled {
            config.logging.dir.clone()
        } else {
            // Empty rather than the configured path, so Operations says "file
            // logging is off" instead of "no files yet" — two different things
            // an admin would act on differently.
            String::new()
        },
        uploads_dir: std::path::PathBuf::from(&config.database.uploads_dir),
        radio: Default::default(),
        walls: Default::default(),
        last_history: Default::default(),
        instance_config: Arc::new(super::instance_config::InstanceConfig {
            sources: config.sources.clone(),
            at_start: config.at_start.clone(),
        }),
    })
}

/// Cap on rows an in-memory analytics/personality pass will load, scaled to the
/// machine's RAM so a large history can't OOM a request on a small box (e.g. a
/// Pi Zero). Rows are ~200 bytes; we budget ~1/16 of total RAM per pass.
fn analytics_row_cap() -> i64 {
    let total_mb = std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("MemTotal:"))
                .and_then(|l| l.split_whitespace().nth(1))
                .and_then(|kb| kb.parse::<i64>().ok())
        })
        .map(|kb| kb / 1024)
        .unwrap_or(2048); // assume 2 GB if unreadable
    (total_mb / 16 * 5_000).clamp(100_000, 5_000_000)
}
