//! Instance configuration (#142): `tapedeck.kdl`, with the environment
//! over it, and the deprecated `tapedeck.toml` and `.env` still read.
//!
//! Precedence: environment > `.env` > `tapedeck.kdl` > `tapedeck.toml` >
//! default. Every setting is described once, in [`fields::FIELDS`].

pub mod cli;
pub mod fields;
pub mod file;
pub mod layers;

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use fields::{field, Kind, FIELDS};
use layers::{Layers, Origin, Sources, Val};

/// The release that stops reading `tapedeck.toml` and `.env`, as said to
/// people: no version number yet (decided 2026-12-17).
pub const DEPRECATED_UNTIL: &str = "the release that turns on federation";

/// A deprecated file that supplied settings at start.
#[derive(Debug, Clone, serde::Serialize, utoipa::ToSchema)]
pub struct Deprecation {
    pub file: String,
    /// `toml` or `dotenv`.
    pub kind: &'static str,
    /// The settings it supplied: field keys for `tapedeck.toml`, variable
    /// names for `.env`.
    pub settings: Vec<String>,
}

/// Top-level configuration, resolved from the layers.
#[derive(Debug, Clone)]
pub struct Config {
    pub server: ServerConfig,
    pub database: DatabaseConfig,
    pub logging: LoggingConfig,
    pub musicbrainz: MusicBrainzConfig,
    pub listenbrainz_url: String,
    /// Where the credential-encryption key lives (never inside the database).
    pub secret_key_path: String,
    pub plex: PlexConfig,
    /// Private networks a **member's** source may point at, as CIDRs —
    /// `192.168.178.0/24`. Empty means none: a member's sources reach only
    /// the public internet, and an admin's reach anywhere. See
    /// `sources::egress`.
    //
    // Infrastructure, so it lives here rather than in the UI: it says which
    // parts of the network this host sits on may be probed from an account,
    // and only the person running the host knows that.
    pub source_networks: Vec<String>,
    /// See `outbound`.
    pub proxy: Option<String>,
    pub proxy_bypass: Vec<String>,
    pub lrclib_url: String,
    pub lyrics_backfill_disabled: bool,
    pub metrics_token: Option<String>,
    pub upnp_discovery: bool,
    pub upnp_callback_url: Option<String>,
    pub radio_directory: bool,
    pub radio_directory_url: Option<String>,
    pub setlistfm_key: Option<String>,
    /// `luau::Policy`, as written.
    pub scoring_scripts: String,
    pub setlistfm_url: Option<String>,
    pub radio_packs_dir: Option<String>,
    /// Keys for the optional artist-description providers. Environment only,
    /// as they always were: `TAPEDECK_AUDIODB_KEY`,
    /// `TAPEDECK_APPLE_MUSIC_TOKEN`, `TAPEDECK_APPLE_MUSIC_STOREFRONT`.
    // Read here rather than by the app builder so that building the app
    // depends on a `Config` alone, and a test can build one without touching
    // the process environment.
    pub bio: BioConfig,
    /// `TAPEDECK_ARTWORK_LOOKUPS=off` (or `false`, `0`, `no`): never ask
    /// Deezer, MusicBrainz's Cover Art Archive or a media server for pictures.
    /// Anything else, or unset, leaves the decision to the admin's toggle in
    /// Settings → Operations. See `metadata::lookups_enabled`.
    //
    // Its own parse, not `env_or_bool`: that reads every value but true/1/yes
    // as false, which on a switch that defaults on would make `=on` turn it off.
    pub artwork_lookups: bool,
    /// The Last.fm application key and secret: `LASTFM_API_KEY` /
    /// `LASTFM_API_SECRET`, or `[lastfm]` in tapedeck.toml. Both or neither;
    /// unset means the built-in ones (#85).
    //
    // Infrastructure, not a person's credential: one application key per
    // instance, which every user's own session key is issued against.
    pub lastfm: LastFmApp,
    /// The credential key itself, from `TAPEDECK_SECRET_KEY` or `secret-key`
    /// in `tapedeck.kdl`; `None` reads or creates `secret_key_path`.
    pub secret_key: Option<String>,
    /// Where the files are, and the environment as the process found it.
    pub sources: Sources,
    /// Each setting's value at start, for "takes effect after a restart".
    pub at_start: BTreeMap<&'static str, Option<Val>>,
    /// Warnings to log once logging is up: unknown settings, a broken TOML.
    pub notices: Vec<String>,
    pub deprecations: Vec<Deprecation>,
}

#[derive(Debug, Clone)]
pub struct LastFmApp {
    pub api_key: String,
    pub api_secret: String,
    /// True when the operator set their own.
    pub custom: bool,
    /// Only one half of a pair was given, so the built-in pair is used.
    /// Said when logging starts: the config is read before it does.
    pub half_given: bool,
}

impl LastFmApp {
    /// The operator's pair when both halves are given, else the built-in one.
    /// Half a pair is refused rather than mixed with the built-in other half,
    /// which would sign every call wrongly.
    pub fn resolve(key: Option<String>, secret: Option<String>) -> Self {
        let given = |v: Option<String>| v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        match (given(key), given(secret)) {
            (Some(api_key), Some(api_secret)) => {
                Self { api_key, api_secret, custom: true, half_given: false }
            }
            (k, s) => Self {
                api_key: crate::sinks::lastfm::BUILTIN_API_KEY.into(),
                api_secret: crate::sinks::lastfm::BUILTIN_SECRET.into(),
                custom: false,
                half_given: k.is_some() || s.is_some(),
            },
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct BioConfig {
    pub audiodb_key: Option<String>,
    pub apple_music_token: Option<String>,
    pub apple_music_storefront: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub port: u16,
    pub host: String,
    pub trust_proxy: bool,
    /// How many reverse proxies sit in front of Tapedeck, when `trust_proxy`
    /// is on. The client is the address this many entries from the right of
    /// `X-Forwarded-For`; see `server::forwarded`.
    pub trusted_proxy_hops: usize,
    /// malloc arenas, 0 for glibc's own choice. `main` applies it.
    pub malloc_arenas: u16,
    /// The address this instance is reached at from outside, when it differs
    /// from what the origin can see — `https://tapedeck.example.com`.
    ///
    /// Everything else in this file is something the server can determine or
    /// default sensibly. This it genuinely cannot: behind a tunnel or a reverse
    /// proxy the origin is handed plain HTTP on some internal name, and the
    /// only party who knows the public address is the operator.
    ///
    /// It matters far more than it looks. The OAuth metadata documents publish
    /// this as the issuer and as every endpoint URL, and an authorization
    /// server that advertises `http://` is one a conformant client will refuse
    /// outright — which presents as a connector that mysteriously has no tools.
    /// Empty means "work it out", which `server::mcp::public_origin` then does.
    pub public_url: String,
}

#[derive(Debug, Clone)]
pub struct DatabaseConfig {
    pub sqlite_path: String,
    pub scrobble_db_url: String,
    /// The Every Noise genre map. Its own file because it is bulk reference
    /// data acquired from a third party and rebuildable at any time — putting
    /// it in the scrobble database would bloat every backup with data that is
    /// not the user's.
    pub everynoise_path: String,
    /// Where uploaded sleeve and booklet scans are written.
    ///
    /// Files, not blobs, because a booklet is twenty pages and a shelf of a
    /// hundred records would put gigabytes of image data through every
    /// `VACUUM INTO` backup. The consequence is the honest one and is stated in
    /// the UI: `GET /api/v1/backup` does **not** carry them, and the shelf
    /// export is what does.
    pub uploads_dir: String,
}

#[derive(Debug, Clone)]
pub struct LoggingConfig {
    pub level: String,
    pub file_enabled: bool,
    pub console_enabled: bool,
    pub dir: String,
}

#[derive(Debug, Clone)]
pub struct MusicBrainzConfig {
    pub api_base_url: String,
    pub user_agent: String,
    pub rate_limit_per_second: u32,
    pub postgres_url: Option<String>,
    pub enable_postgres: bool,
}

#[derive(Debug, Clone)]
pub struct PlexConfig {
    pub enabled: bool,
    pub url: String,
    pub token: String,
    pub users_allow: Vec<String>,
    pub users_block: Vec<String>,
    pub devices_allow: Vec<String>,
    pub devices_block: Vec<String>,
    pub libraries_allow: Vec<String>,
    pub libraries_block: Vec<String>,
}

impl Config {
    /// Load the configuration: read the environment as the process got it,
    /// then load `.env` into it (still, while it's deprecated: other modules
    /// read a few variables directly), then resolve every setting.
    ///
    /// A `tapedeck.kdl` that doesn't parse is an error: starting on defaults
    /// could mean an empty database in another place.
    pub fn load() -> Result<Self, String> {
        let original: HashMap<String, String> = std::env::vars().collect();
        let sources = Sources::discover(original);
        let _ = dotenv::dotenv();
        let layers = Layers::read(&sources)?;
        Ok(Self::from_layers(sources, &layers))
    }

    /// A configuration that keeps everything under `dir` and reads no file
    /// and no environment: the defaults, with every file the server writes
    /// (both SQLite databases, the genre map, uploads, the secret key, logs)
    /// placed in that directory. For tests, which build the app many times in
    /// one process and must not touch the working directory or pick up the
    /// developer's `.env`.
    ///
    /// The scrobble database is SQLite; a Postgres build's caller sets
    /// `database.scrobble_db_url` itself.
    pub fn in_dir(dir: &Path) -> Self {
        let mut c = Self::from_layers(
            Sources {
                kdl_path: dir.join("tapedeck.kdl"),
                toml_path: dir.join("tapedeck.toml"),
                ..Default::default()
            },
            &Layers::default(),
        );
        let at = |name: &str| dir.join(name).to_string_lossy().into_owned();
        c.database.sqlite_path = at("tapedeck.db");
        c.database.scrobble_db_url = format!("sqlite:{}?mode=rwc", at("scrobbles.db"));
        c.database.everynoise_path = format!("sqlite:{}?mode=rwc", at("everynoise.db"));
        c.database.uploads_dir = at("uploads");
        c.secret_key_path = at("tapedeck.key");
        c.logging.dir = at("logs");
        c.logging.file_enabled = false;
        c.server.host = "127.0.0.1".into();
        c.server.port = 0;
        c
    }

    /// The one place a setting's value is decided.
    pub fn from_layers(sources: Sources, layers: &Layers) -> Self {
        let r = Resolver(layers);
        let at_start = FIELDS.iter().map(|f| (f.key, layers.get(f).map(|(v, _)| v))).collect();
        Config {
            server: ServerConfig {
                port: r.parse("server.port"),
                host: r.text("server.host"),
                trust_proxy: r.bool("server.trust-proxy"),
                trusted_proxy_hops: r.parse::<usize>("server.trusted-proxy-hops").max(1),
                malloc_arenas: r.parse("server.malloc-arenas"),
                public_url: r.text("server.public-url").trim().trim_end_matches('/').to_string(),
            },
            database: DatabaseConfig {
                sqlite_path: r.text("database.sqlite-path"),
                scrobble_db_url: r.text("database.url"),
                everynoise_path: r.text("database.everynoise-path"),
                uploads_dir: r.text("database.uploads-dir"),
            },
            logging: LoggingConfig {
                level: r.text("logging.level"),
                file_enabled: r.bool("logging.file"),
                console_enabled: r.bool("logging.console"),
                dir: r.text("logging.dir"),
            },
            listenbrainz_url: r.text("listenbrainz.url"),
            secret_key_path: r.text("secret-key-path"),
            secret_key: r.opt("secret-key"),
            source_networks: r.list("sources.networks"),
            proxy: r.opt("network.proxy"),
            proxy_bypass: r.list("network.proxy-bypass"),
            lrclib_url: r.text("lyrics.lrclib-url"),
            lyrics_backfill_disabled: r.bool("lyrics.backfill-disabled"),
            metrics_token: r.opt("metrics.token"),
            upnp_discovery: r.bool("upnp.discovery"),
            upnp_callback_url: r.opt("upnp.callback-url"),
            radio_directory: r.bool("radio.directory"),
            radio_directory_url: r.opt("radio.directory-url"),
            setlistfm_key: r.opt("setlistfm.api-key"),
            scoring_scripts: r.text("scoring.scripts"),
            setlistfm_url: r.opt("setlistfm.api-url"),
            radio_packs_dir: r.opt("radio.packs-dir"),
            artwork_lookups: r.bool("artwork.lookups"),
            musicbrainz: MusicBrainzConfig {
                api_base_url: r.text("musicbrainz.api-url"),
                // Two knobs, and `contact` is the one to reach for. MusicBrainz
                // asks for a product, a version and somebody to contact; only
                // the last of those is the operator's to know, so making them
                // retype the other two is how a template ships unfilled and an
                // instance gets blocked. A full user agent still wins
                // outright, for anyone who wants to name themselves.
                user_agent: r.opt("musicbrainz.user-agent").unwrap_or_else(|| {
                    crate::musicbrainz::user_agent_for(Some(&r.text("musicbrainz.contact")))
                }),
                rate_limit_per_second: r.parse("musicbrainz.rate-limit"),
                postgres_url: r.opt("musicbrainz.postgres-url"),
                enable_postgres: r.bool("musicbrainz.postgres"),
            },
            plex: PlexConfig {
                enabled: r.bool("plex.enabled"),
                url: r.opt("plex.url").unwrap_or_else(|| "http://localhost:32400".into()),
                token: r.text("plex.token"),
                users_allow: r.list("plex.users-allow"),
                users_block: r.list("plex.users-block"),
                devices_allow: r.list("plex.devices-allow"),
                devices_block: r.list("plex.devices-block"),
                libraries_allow: r.list("plex.libraries-allow"),
                libraries_block: r.list("plex.libraries-block"),
            },
            lastfm: LastFmApp::resolve(r.opt("lastfm.api-key"), r.opt("lastfm.api-secret")),
            bio: BioConfig {
                audiodb_key: r.opt("bio.audiodb-key"),
                apple_music_token: r.opt("bio.apple-music-token"),
                apple_music_storefront: r.opt("bio.apple-music-storefront"),
            },
            at_start,
            notices: layers.notices.clone(),
            deprecations: deprecations(&sources, layers),
            sources,
        }
    }
}

/// The deprecated files that supplied anything.
pub fn deprecations(sources: &Sources, layers: &Layers) -> Vec<Deprecation> {
    let mut out = Vec::new();
    let from_toml: Vec<String> = FIELDS
        .iter()
        .filter(|f| matches!(layers.get(f), Some((_, Origin::Toml))))
        .map(|f| f.key.to_string())
        .collect();
    if layers.toml_exists {
        out.push(Deprecation {
            file: sources.toml_path.display().to_string(),
            kind: "toml",
            settings: from_toml,
        });
    }
    let from_dotenv: Vec<String> =
        layers.dotenv_in_force().into_iter().map(str::to_string).collect();
    if let (Some(path), false) = (&sources.dotenv_path, from_dotenv.is_empty()) {
        out.push(Deprecation {
            file: path.display().to_string(),
            kind: "dotenv",
            settings: from_dotenv,
        });
    }
    out
}

/// Reads typed values off the layers, falling back to each field's default.
struct Resolver<'a>(&'a Layers);

impl Resolver<'_> {
    fn field(&self, key: &str) -> &'static fields::Field {
        field(key).unwrap_or_else(|| panic!("no setting {key} in config::fields"))
    }
    fn raw(&self, key: &str) -> Option<Val> {
        self.0.get(self.field(key)).map(|(v, _)| v)
    }
    fn text(&self, key: &str) -> String {
        self.raw(key).map(|v| v.text()).unwrap_or_else(|| self.field(key).default.to_string())
    }
    fn opt(&self, key: &str) -> Option<String> {
        self.raw(key).map(|v| v.text().trim().to_string()).filter(|s| !s.is_empty())
    }
    fn parse<T: std::str::FromStr>(&self, key: &str) -> T {
        let default =
            || self.field(key).default.parse().ok().unwrap_or_else(|| panic!("default of {key}"));
        self.raw(key).and_then(|v| v.text().trim().parse().ok()).unwrap_or_else(default)
    }
    fn bool(&self, key: &str) -> bool {
        let f = self.field(key);
        file::parse_bool(f, &self.raw(key).map(|v| v.text()).unwrap_or_else(|| f.default.into()))
    }
    /// Lowercased, as the allow and block lists always were.
    fn list(&self, key: &str) -> Vec<String> {
        debug_assert_eq!(self.field(key).kind, Kind::List);
        self.raw(key)
            .map(|v| v.list())
            .unwrap_or_default()
            .into_iter()
            .map(|s| s.to_lowercase())
            .collect()
    }
}

#[cfg(test)]
mod tests;
