//! The whole server as a value: everything `main` used to do between reading
//! the configuration and binding a port.
//!
//! [`build`] opens the databases, runs the startup steps in their fixed
//! order and returns an [`App`] holding the router and the engine, with
//! nothing started. [`App::run`] binds the port, serves and drains. Splitting
//! them is what lets a test build the router against a temporary database
//! without starting the engine or binding a port.

use std::future::Future;
use std::sync::Arc;

use axum::Router;
use tracing::{error, info, warn};

use crate::config::Config;
use crate::db::Database;
use crate::engine::ScrobbleEngine;
use crate::logging::LogLevelHandle;
use crate::musicbrainz::{self, MusicBrainzClient};
use crate::{crypto, replica, server, sources};

/// The server, built and not yet running.
///
/// The fields stay crate-private: a public `Database` here would make its
/// whole API reachable from outside the crate, and rustc would stop
/// reporting any of it as dead code. Tests get the router and the few
/// checks below instead.
pub struct App {
    router: Router,
    db: Arc<Database>,
    /// For the radar, which asks it in the background.
    mb_client: Arc<MusicBrainzClient>,
    engine: ScrobbleEngine,
    /// `host:port` from the configuration, bound by [`App::run`].
    addr: String,
    /// For the session statistics worker's genre walk.
    everynoise: crate::everynoise::store::EveryNoiseStore,
}

/// The process-wide setup that may happen only once per process: the global
/// tracing subscriber and the networks members' sources may reach. The binary
/// calls this before [`build`]; a test doesn't, and passes
/// [`LogLevelHandle::detached`] to `build` instead.
pub fn init_process(config: &Config) -> Result<LogLevelHandle, Box<dyn std::error::Error>> {
    let log_handle = crate::logging::init_logging(
        Some(&config.logging.dir),
        config.logging.file_enabled,
        config.logging.console_enabled,
        &config.logging.level,
    )?;
    info!("🚀 Tapedeck v{} Started", env!("CARGO_PKG_VERSION"));
    if let Some(line) = replica::banner() {
        info!("{}", line);
    }
    // Before anything builds a source client — the engine's first tick does.
    sources::egress::set_networks(&config.source_networks);
    if let Err(e) = crate::outbound::configure(config.proxy.as_deref(), &config.proxy_bypass) {
        error!("❌ network.proxy: {e}. No outside service is asked until it's fixed.");
    } else if let Some(at) = crate::outbound::described() {
        info!("🧦 Outside services are asked through {at}");
    }
    crate::metadata::set_lookups_allowed_by_env(config.artwork_lookups);
    crate::sinks::lastfm::set_app_credentials(
        config.lastfm.api_key.clone(),
        config.lastfm.api_secret.clone(),
    );
    for notice in &config.notices {
        warn!("⚠️ Configuration: {notice}");
    }
    // One line per deprecated file in use (#142), naming what it supplied.
    for d in &config.deprecations {
        warn!(
            "⚠️ Settings were read from {} ({}), which is deprecated and stops being read in {}. \
             Convert it in Settings → Operations, or run `tapedeck config migrate`.",
            d.file,
            if d.settings.is_empty() {
                "nothing this version uses".into()
            } else {
                d.settings.join(", ")
            },
            crate::config::DEPRECATED_UNTIL,
        );
    }
    if config.lastfm.custom {
        info!("🎵 Last.fm: using this instance's own application key");
    } else if config.lastfm.half_given {
        warn!(
            "⚠️ Only one of the Last.fm API key and secret is set; using the built-in \
             Last.fm application instead. Set both to use your own."
        );
    }
    if !config.artwork_lookups {
        info!(
            "🖼️ Artwork lookups are off (TAPEDECK_ARTWORK_LOOKUPS): no picture is asked of anyone"
        );
    }
    if config.source_networks.is_empty() {
        info!(
            "🔒 Members' sources reach the public internet only (TAPEDECK_SOURCE_NETWORKS unset)"
        );
    } else {
        info!("🔒 Members' sources may also reach {}", config.source_networks.join(", "));
    }
    Ok(log_handle)
}

/// Open everything and run the startup steps, in this order: interrupted
/// imports are marked, the first-run admin is created, the old server-wide
/// Plex row is migrated, radio sessions left open are closed. All of it is
/// done before this returns, so before the server accepts a request.
///
/// Starts nothing: the engine is returned unstarted and no port is bound.
pub async fn build(
    config: &Config,
    log_handle: LogLevelHandle,
) -> Result<App, Box<dyn std::error::Error>> {
    // Before anything connects: the auxiliary pool below opens DATABASE_URL
    // first on a Postgres build, and a URL for the other backend must be
    // refused by name, not by whatever the driver makes of it.
    crate::db::check_database_url(&config.database.scrobble_db_url).inspect_err(|e| {
        error!("❌ {e}");
    })?;

    // ── MusicBrainz client ──
    let sqlite_path = config.database.sqlite_path.clone();
    info!("📦 Initializing SQLite database at {}", sqlite_path);
    let sqlite_pool = crate::db::open_aux_pool(
        &format!("sqlite:{}?mode=rwc", sqlite_path),
        &config.database.scrobble_db_url,
        5,
    )
    .await?;

    let mb_config = musicbrainz::MusicBrainzConfig {
        api_base_url: config.musicbrainz.api_base_url.clone(),
        user_agent: config.musicbrainz.user_agent.clone(),
        rate_limit_per_second: config.musicbrainz.rate_limit_per_second,
        postgres_url: config.musicbrainz.postgres_url.clone(),
        enable_postgres: config.musicbrainz.enable_postgres,
    };
    // Say it once, at startup, where somebody will see it — rather than
    // letting every lookup fail quietly for two days. This does **not** stop
    // the binary: the cache and the optional Postgres dump still answer, and
    // an instance that cannot enrich is far better than one that will not run.
    // What it stops is calling the API, which is the thing that gets the
    // address blocked.
    if musicbrainz::contact_is_placeholder(&config.musicbrainz.user_agent) {
        warn!(
            "🚫 MusicBrainz and Cover Art Archive lookups are DISABLED: the User-Agent \
             names no real contact ({}). MetaBrainz block clients that do not identify \
             themselves — that is how this instance was blocked on 2026-08-27. Set \
             MUSICBRAINZ_CONTACT to an email address or URL they can reach and restart.",
            config.musicbrainz.user_agent
        );
    }

    let mb_client = MusicBrainzClient::new(mb_config, sqlite_pool.clone()).await?;
    mb_client.initialize_schema().await?;
    info!("✅ MusicBrainz client initialized");

    let mb_client = Arc::new(mb_client);

    // ── Credential encryption ──
    // Deliberately a separate file from the database: `GET /api/v1/backup` hands
    // out a whole-DB snapshot, and a key stored inside it would ride along.
    let secrets = Arc::new(crypto::SecretBox::load(
        std::path::Path::new(&config.secret_key_path),
        config.secret_key.as_deref(),
    )?);

    // ── Scrobble database ──
    info!("📦 Initializing scrobble database at {}", config.database.scrobble_db_url);
    // Logged before it is propagated, because propagating it out of `main` only
    // reaches stderr — and under systemd the app's own log file is the thing
    // anyone actually reads. v0.61.0 crash-looped 297 times on a failed
    // migration and the log simply stopped mid-sequence with no error in it,
    // which is a far worse thing to be handed than the error itself.
    let db = Arc::new(
        Database::new(&config.database.scrobble_db_url, secrets.clone()).await.inspect_err(
            |e| {
                error!("❌ Could not open the scrobble database: {e}");
                error!("   Startup cannot continue. This is usually a migration that fails on an existing database.");
            },
        )?,
    );

    // Any import left 'running' by a previous process died with it — record that.
    match db.mark_running_imports_interrupted().await {
        Ok(n) if n > 0 => info!("⚠️ Marked {} interrupted import(s) from a previous run", n),
        _ => {}
    }

    // Before v0.140.0 a release the local MusicBrainz database identified was
    // tombstoned "no cover" without the Cover Art Archive being asked (#150).
    // Those marks can't be told from real ones, so an instance with the local
    // database on forgets every "none anywhere" once and asks again.
    if config.musicbrainz.enable_postgres {
        match db.forget_artwork_tombstones_once("v0.140.0-mirror-cover-art").await {
            Ok(Some(n)) if n > 0 => info!(
                "🖼️ Forgot {n} \"no cover\" marks made while the local MusicBrainz database \
                 skipped the Cover Art Archive; they will be looked up again"
            ),
            Ok(_) => {}
            Err(e) => warn!("could not clear the old \"no cover\" marks: {e}"),
        }
    }

    // ── First-run setup ──
    if !db.has_users().await? {
        info!("🔑 First run — creating admin user (password not set yet)");
        let _ = db.create_user("admin", Some("Admin"), "not-used-yet", "admin").await?;
        info!("════════════════════════════════════════════════════════");
        info!("📋 Visit the web UI to complete setup and set your password.");
        info!("════════════════════════════════════════════════════════");
    } else if db.needs_setup().await? {
        info!("📋 Admin password not set — visit the web UI to complete setup.");
    }

    // ── Sources ──
    // Every source belongs to a user (`user_sources`), and the engine builds
    // them itself on its first tick — one code path for startup and for later
    // edits from the UI. Startup only migrates the old server-wide Plex row.
    crate::db::migrations::migrate_global_plex(&db, &config.plex).await?;

    // ── Instance credentials (#194) ──
    // Rows until v0.141.0, copied into an existing `tapedeck.kdl` once.
    crate::instance_credentials::carry_over(&db, &config.sources).await;

    // ── Sessions ──
    // Every history not yet grouped by the current rules is marked for the
    // settler, which `run` starts beside the engine (#102). Only marks: the
    // regroup itself happens in the background, after the server answers.
    match db.adopt_session_grouping().await {
        Ok(0) => {}
        Ok(n) => info!("🧵 Regrouping the sessions of {n} user(s) in the background"),
        Err(e) => warn!("🧵 Could not mark histories for regrouping: {e}"),
    }

    // ── Sinks ──
    // There are no server-wide sinks: every listen forwards only to the
    // accounts its own user connected (Settings → Scrobble Connections), built
    // per user at forward time by `sinks::sinks_for_user`.

    // Shared between the HTTP layer (reads it for the deck, writes it from
    // `playing_now` ingests) and the poll engine (writes it from Plex sessions).
    let now_playing = server::now_playing::NowPlayingRegistry::default();

    // ── Genre map ──
    // Its own database: bulk reference data scraped from everynoise.com, not
    // anything the user did, and re-acquirable at any time. Opening it here
    // rather than lazily means a bad path fails at startup instead of the first
    // time someone opens Settings. Empty until an admin asks for a scrape.
    let everynoise = crate::everynoise::store::EveryNoiseStore::open(
        &config.database.everynoise_path,
        &config.database.scrobble_db_url,
    )
    .await?;

    // ── Lyrics ──
    // In the MusicBrainz cache database, not in `scrobbles.db`: third-party
    // copyrighted text, and `GET /api/v1/backup` is a `VACUUM INTO` of the
    // listening database — which should carry the user's history rather than a
    // cache of somebody else's words. That placement is how "never
    // redistributed" is enforced, instead of a rule each export has to remember.
    //
    // Failing to open it costs the lyric language tier and nothing else, so it
    // is a warning rather than a startup failure.
    let lyrics =
        match crate::lyrics::LyricsClient::new(sqlite_pool.clone(), &config.lrclib_url).await {
            Ok(l) => {
                info!("🎤 Lyrics cache ready (LRCLIB)");
                Some(Arc::new(l))
            }
            Err(e) => {
                warn!("🎤 Lyrics cache unavailable, language will fall back: {e}");
                None
            }
        };

    // Once, at the first start of v0.139.0: the new matcher retries what the
    // old one gave up on. After the lyrics client, which creates its table.
    db.requeue_match_misses_once(&sqlite_pool).await;

    // A tuner lives in memory, so any radio session still open ended when the
    // last process did.
    if let Err(e) = db.close_dangling_radio().await {
        warn!("📻 Could not close radio sessions left open: {e}");
    }
    let everynoise_for_stats = everynoise.clone();
    let app_state = server::state::build(
        config,
        server::state::Services {
            db: db.clone(),
            mb_client: mb_client.clone(),
            lyrics: lyrics.clone(),
            log_handle,
            now_playing: now_playing.clone(),
            everynoise,
        },
    );
    let router = server::build_app(app_state);

    let mut engine = ScrobbleEngine::new(
        db.clone(),
        mb_client.clone(),
        now_playing,
        config.listenbrainz_url.clone(),
    );
    if let Some(l) = lyrics {
        engine = engine.with_lyrics(l);
    }
    crate::engine::set_lyrics_backfill_disabled(config.lyrics_backfill_disabled);
    crate::server::set_metrics_token(config.metrics_token.clone());
    crate::sources::upnp::discovery::set_enabled(config.upnp_discovery);
    crate::luau::set_policy(crate::luau::Policy::parse(&config.scoring_scripts).unwrap_or_else(
        || {
            // Off rather than the default: whoever wrote it meant to say something.
            warn!("scoring.scripts must be off, chosen or everyone; taking it as off");
            crate::luau::Policy::Off
        },
    ));
    crate::setlistfm::configure(config.setlistfm_key.as_deref(), config.setlistfm_url.as_deref());
    crate::radio::browser::configure(config.radio_directory, config.radio_directory_url.as_deref());
    crate::radio::packs::install(config.radio_packs_dir.as_deref().map(std::path::Path::new));
    engine = engine.with_upnp_callback(config.upnp_callback_url.clone());

    Ok(App {
        router,
        db,
        mb_client,
        engine,
        everynoise: everynoise_for_stats,
        addr: format!("{}:{}", config.server.host, config.server.port),
    })
}

impl App {
    /// The HTTP application, ready to take requests without a socket
    /// (`tower::ServiceExt::oneshot`). Cheap: a `Router` is reference-counted.
    pub fn router(&self) -> Router {
        self.router.clone()
    }

    /// Whether the database has any user: on an empty database, `build` has
    /// just created the first-run admin.
    pub async fn has_users(&self) -> Result<bool, Box<dyn std::error::Error>> {
        Ok(self.db.has_users().await?)
    }

    /// Bind, serve, and run the engine until `shutdown` resolves.
    ///
    /// On shutdown the HTTP server drains first, then tells the engine, which
    /// finishes its current tick and returns. Between that and the server's
    /// request draining, no in-progress work is cut off: committed writes are
    /// durable (WAL) and pending scrobbles resume on restart. A port that will
    /// not bind stops the engine straight away.
    pub async fn run<F>(self, shutdown: F)
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let App { router, db, mb_client, mut engine, addr, everynoise } = self;
        let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);

        // ── Session settler (background) ── keeps every listen in its sitting.
        let settler = crate::db::spawn_settler(db.clone(), shutdown_rx.clone());
        // ── Session statistics (background) ── once a sitting has settled.
        // ── Re-scoring (background) ── histories behind the scoring rules (#162).
        let rescorer = crate::db::spawn_rescorer(db.clone(), shutdown_rx.clone());
        // ── Artist Map (background) ── similar artists from genres (#160).
        let artist_map =
            crate::artist_map::spawn_worker(db.clone(), everynoise.clone(), shutdown_rx.clone());
        // ── Radar (background) ── new records and concerts (#189).
        let radar = crate::radar::spawn_worker(db.clone(), mb_client.clone(), shutdown_rx.clone());
        // ── Custom scoring (background) ── members' own scripts (#181).
        let scripts = crate::luau::worker::spawn(db.clone(), shutdown_rx.clone());
        let stats = crate::db::spawn_stats_worker(db, Some(everynoise), shutdown_rx.clone());

        // ── HTTP server (background task; drains in-flight requests on shutdown) ──
        let server_task = tokio::spawn(async move {
            info!("🌐 Starting server on {}", addr);
            let listener = match tokio::net::TcpListener::bind(&addr).await {
                Ok(l) => l,
                Err(e) => {
                    error!("Failed to bind server: {}", e);
                    let _ = shutdown_tx.send(true);
                    return;
                }
            };
            if let Err(e) = axum::serve(
                listener,
                router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .with_graceful_shutdown(shutdown)
            .await
            {
                error!("Server error: {}", e);
            }
            // Server has drained all in-flight requests — now tell the engine to stop.
            let _ = shutdown_tx.send(true);
        });

        // ── Scrobble engine (foreground) ── runs until the server drains and
        // signals shutdown.
        engine.run(shutdown_rx).await;
        let _ = server_task.await;
        let _ = settler.await;
        let _ = scripts.await;
        let _ = stats.await;
        let _ = rescorer.await;
        let _ = artist_map.await;
        let _ = radar.await;
    }
}
