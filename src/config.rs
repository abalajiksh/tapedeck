use serde::Deserialize;
use std::env;
use std::path::Path;
use tracing::info;

/// Top-level configuration loaded from tapedeck.toml + env overrides.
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
    fn resolve(key: Option<String>, secret: Option<String>) -> Self {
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

// ════════════════════════════════════════════════════════════
//  TOML deserialization structs (with defaults)
// ════════════════════════════════════════════════════════════

#[derive(Deserialize, Default)]
#[serde(default)]
struct TomlConfig {
    server: TomlServer,
    database: TomlDatabase,
    logging: TomlLogging,
    musicbrainz: TomlMusicBrainz,
    sources: TomlSources,
    listenbrainz: TomlListenBrainz,
    lastfm: TomlLastFm,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct TomlLastFm {
    api_key: Option<String>,
    api_secret: Option<String>,
}

#[derive(Deserialize)]
#[serde(default)]
struct TomlListenBrainz {
    url: String,
}
impl Default for TomlListenBrainz {
    fn default() -> Self {
        Self { url: crate::sinks::LISTENBRAINZ_DEFAULT_URL.into() }
    }
}

#[derive(Deserialize)]
#[serde(default)]
struct TomlServer {
    port: u16,
    host: String,
    trust_proxy: bool,
    trusted_proxy_hops: usize,
    public_url: String,
    secret_key_path: String,
}
impl Default for TomlServer {
    fn default() -> Self {
        Self {
            port: 8080,
            host: "0.0.0.0".into(),
            trust_proxy: false,
            trusted_proxy_hops: 1,
            public_url: String::new(),
            secret_key_path: "./tapedeck.key".into(),
        }
    }
}

#[derive(Deserialize)]
#[serde(default)]
struct TomlDatabase {
    sqlite_path: String,
    scrobble_db_url: String,
    everynoise_path: String,
    uploads_dir: String,
}
impl Default for TomlDatabase {
    fn default() -> Self {
        Self {
            sqlite_path: "./tapedeck.db".into(),
            scrobble_db_url: "sqlite:scrobbles.db?mode=rwc".into(),
            everynoise_path: "sqlite:everynoise.db?mode=rwc".into(),
            uploads_dir: "./uploads".into(),
        }
    }
}

#[derive(Deserialize)]
#[serde(default)]
struct TomlLogging {
    level: String,
    file_enabled: bool,
    console_enabled: bool,
    dir: String,
}
impl Default for TomlLogging {
    fn default() -> Self {
        Self {
            level: "info".into(),
            file_enabled: true,
            console_enabled: true,
            dir: "./logs".into(),
        }
    }
}

#[derive(Deserialize)]
#[serde(default)]
struct TomlMusicBrainz {
    /// Where the web service lives. Configurable so an instance can be pointed
    /// at its own MusicBrainz mirror — and so the breaker can be exercised
    /// against an address that is deliberately not answering.
    api_url: String,
    /// A full override. `None` means "build one from `contact`", which is what
    /// keeps the version from going stale in a config file nobody rereads.
    user_agent: Option<String>,
    contact: String,
    rate_limit_per_second: u32,
    postgres_url: Option<String>,
    postgres_enabled: bool,
}
impl Default for TomlMusicBrainz {
    fn default() -> Self {
        Self {
            api_url: "https://musicbrainz.org/ws/2".into(),
            // `None` means: build it from `CARGO_PKG_*` and `contact`, rather
            // than writing it out. It had been written out four times across
            // the tree — `Tapedeck/1.0`, `/0.5.0`, `/0.10.0`, `/0.96.0` — on an
            // application at 0.101.0, and it is the string MetaBrainz judge us
            // by.
            user_agent: None,
            contact: String::new(),
            rate_limit_per_second: 1,
            postgres_url: None,
            postgres_enabled: false,
        }
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct TomlSources {
    plex: TomlPlex,
    networks: Vec<String>,
}

#[derive(Deserialize)]
#[serde(default)]
struct TomlPlex {
    enabled: bool,
    url: String,
    token: String,
    users_allow: Vec<String>,
    users_block: Vec<String>,
    devices_allow: Vec<String>,
    devices_block: Vec<String>,
    libraries_allow: Vec<String>,
    libraries_block: Vec<String>,
}
impl Default for TomlPlex {
    fn default() -> Self {
        Self {
            enabled: false,
            url: "http://localhost:32400".into(),
            token: String::new(),
            users_allow: Vec::new(),
            users_block: Vec::new(),
            devices_allow: Vec::new(),
            devices_block: Vec::new(),
            libraries_allow: Vec::new(),
            libraries_block: Vec::new(),
        }
    }
}

// ════════════════════════════════════════════════════════════
//  Loading logic
// ════════════════════════════════════════════════════════════

impl Config {
    /// Load configuration with priority: env vars > .env file > tapedeck.toml > defaults.
    pub fn load() -> Self {
        dotenv::dotenv().ok();

        let toml_path = env::var("TAPEDECK_CONFIG").unwrap_or_else(|_| "tapedeck.toml".into());

        let toml_cfg: TomlConfig = if Path::new(&toml_path).exists() {
            info!("📄 Loading config from {}", toml_path);
            match std::fs::read_to_string(&toml_path) {
                Ok(contents) => match toml::from_str(&contents) {
                    Ok(cfg) => cfg,
                    Err(e) => {
                        eprintln!("⚠ Failed to parse {}: {}. Using defaults.", toml_path, e);
                        TomlConfig::default()
                    }
                },
                Err(e) => {
                    eprintln!("⚠ Failed to read {}: {}. Using defaults.", toml_path, e);
                    TomlConfig::default()
                }
            }
        } else {
            TomlConfig::default()
        };

        Self::resolve(toml_cfg, &|key| env::var(key).ok())
    }

    /// A configuration that keeps everything under `dir` and reads neither
    /// `tapedeck.toml` nor the environment: the defaults, with every file the
    /// server writes (both SQLite databases, the genre map, uploads, the
    /// secret key, logs) placed in that directory. For tests, which build
    /// the app many times in one process and must not touch the working
    /// directory or pick up the developer's `.env`.
    ///
    /// The scrobble database is SQLite; a Postgres build's caller sets
    /// `database.scrobble_db_url` itself.
    pub fn in_dir(dir: &Path) -> Self {
        let mut c = Self::resolve(TomlConfig::default(), &|_| None);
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

    /// The one place a setting's precedence is decided: `env` (the process
    /// environment, which `.env` has already been loaded into) over the TOML
    /// file over the defaults.
    fn resolve(t: TomlConfig, env: &dyn Fn(&str) -> Option<String>) -> Self {
        let env_or = |key: &str, default: String| env_or(env, key, default);
        let env_or_bool = |key: &str, default: bool| env_or_bool(env, key, default);
        let env_or_list = |key: &str, default: Vec<String>| env_or_list(env, key, default);

        Config {
            server: ServerConfig {
                port: env_or_parse(env, "PORT", env_or_parse(env, "ADMIN_PORT", t.server.port)),
                host: env_or("HOST", t.server.host),
                trust_proxy: env_or_bool("TRUST_PROXY", t.server.trust_proxy),
                trusted_proxy_hops: env_or_parse(
                    env,
                    "TAPEDECK_TRUSTED_PROXY_HOPS",
                    t.server.trusted_proxy_hops,
                )
                .max(1),
                public_url: env_or("PUBLIC_URL", t.server.public_url)
                    .trim()
                    .trim_end_matches('/')
                    .to_string(),
            },
            database: DatabaseConfig {
                sqlite_path: env_or("SQLITE_DB_PATH", t.database.sqlite_path),
                scrobble_db_url: env_or("DATABASE_URL", t.database.scrobble_db_url),
                everynoise_path: env_or("EVERYNOISE_DB_PATH", t.database.everynoise_path),
                uploads_dir: env_or("TAPEDECK_UPLOADS_DIR", t.database.uploads_dir),
            },
            logging: LoggingConfig {
                level: env_or("RUST_LOG", t.logging.level),
                file_enabled: env_or_bool("ENABLE_FILE_LOGGING", t.logging.file_enabled),
                console_enabled: env_or_bool("ENABLE_CONSOLE_LOGGING", t.logging.console_enabled),
                dir: env_or("LOG_DIR", t.logging.dir),
            },
            listenbrainz_url: env_or("LISTENBRAINZ_URL", t.listenbrainz.url),
            secret_key_path: env_or("TAPEDECK_SECRET_KEY_PATH", t.server.secret_key_path),
            source_networks: env_or_list("TAPEDECK_SOURCE_NETWORKS", t.sources.networks),
            artwork_lookups: !env("TAPEDECK_ARTWORK_LOOKUPS").is_some_and(|v| {
                matches!(v.trim().to_ascii_lowercase().as_str(), "off" | "false" | "0" | "no")
            }),
            musicbrainz: MusicBrainzConfig {
                api_base_url: env_or("MUSICBRAINZ_API_URL", t.musicbrainz.api_url),
                // Two knobs, and `contact` is the one to reach for. MusicBrainz
                // asks for a product, a version and somebody to contact; only
                // the last of those is the operator's to know, so making them
                // retype the other two is how a template ships unfilled and an
                // instance gets blocked. A full `MUSICBRAINZ_USER_AGENT` still
                // wins outright, for anyone who wants to name themselves.
                user_agent: {
                    let contact = env_or("MUSICBRAINZ_CONTACT", t.musicbrainz.contact);
                    let built = t
                        .musicbrainz
                        .user_agent
                        .unwrap_or_else(|| crate::musicbrainz::user_agent_for(Some(&contact)));
                    env_or("MUSICBRAINZ_USER_AGENT", built)
                },
                rate_limit_per_second: env_or_parse(
                    env,
                    "MUSICBRAINZ_RATE_LIMIT",
                    t.musicbrainz.rate_limit_per_second,
                ),
                postgres_url: env("MUSICBRAINZ_POSTGRES_URL").or(t.musicbrainz.postgres_url),
                enable_postgres: env_or_bool(
                    "MUSICBRAINZ_POSTGRES_ENABLED",
                    t.musicbrainz.postgres_enabled,
                ),
            },
            plex: PlexConfig {
                enabled: env_or_bool("PLEX_ENABLED", t.sources.plex.enabled),
                url: env_or("PLEX_URL", t.sources.plex.url),
                token: env_or("PLEX_TOKEN", t.sources.plex.token),
                users_allow: env_or_list("PLEX_USERS_ALLOW", t.sources.plex.users_allow),
                users_block: env_or_list("PLEX_USERS_BLOCK", t.sources.plex.users_block),
                devices_allow: env_or_list("PLEX_DEVICES_ALLOW", t.sources.plex.devices_allow),
                devices_block: env_or_list("PLEX_DEVICES_BLOCK", t.sources.plex.devices_block),
                libraries_allow: env_or_list(
                    "PLEX_LIBRARIES_ALLOW",
                    t.sources.plex.libraries_allow,
                ),
                libraries_block: env_or_list(
                    "PLEX_LIBRARIES_BLOCK",
                    t.sources.plex.libraries_block,
                ),
            },
            lastfm: LastFmApp::resolve(
                env("LASTFM_API_KEY").or(t.lastfm.api_key),
                env("LASTFM_API_SECRET").or(t.lastfm.api_secret),
            ),
            bio: BioConfig {
                audiodb_key: env("TAPEDECK_AUDIODB_KEY"),
                apple_music_token: env("TAPEDECK_APPLE_MUSIC_TOKEN"),
                apple_music_storefront: env("TAPEDECK_APPLE_MUSIC_STOREFRONT"),
            },
        }
    }
}

// ════════════════════════════════════════════════════════════
//  Env override helpers
// ════════════════════════════════════════════════════════════

type Env<'a> = &'a dyn Fn(&str) -> Option<String>;

fn env_or(env: Env, key: &str, default: String) -> String {
    env(key).unwrap_or(default)
}

fn env_or_parse<T: std::str::FromStr + Copy>(env: Env, key: &str, default: T) -> T {
    env(key).and_then(|v| v.parse().ok()).unwrap_or(default)
}

fn env_or_bool(env: Env, key: &str, default: bool) -> bool {
    match env(key) {
        Some(val) => {
            let v = val.to_lowercase();
            v == "true" || v == "1" || v == "yes"
        }
        None => default,
    }
}

fn env_or_list(env: Env, key: &str, default: Vec<String>) -> Vec<String> {
    match env(key) {
        Some(val) if !val.is_empty() => {
            val.split(',').map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty()).collect()
        }
        _ => default.into_iter().map(|s| s.to_lowercase()).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only an explicit off switches artwork lookups off; `on`, a typo or
    /// nothing leaves them to the admin's toggle (#106).
    #[test]
    fn artwork_lookups_are_off_only_when_said_so() {
        let with = |v: Option<&'static str>| {
            Config::resolve(TomlConfig::default(), &move |k| {
                (k == "TAPEDECK_ARTWORK_LOOKUPS").then_some(v).flatten().map(str::to_string)
            })
            .artwork_lookups
        };
        assert!(with(None));
        for off in ["off", "OFF", " false ", "0", "no"] {
            assert!(!with(Some(off)), "{off}");
        }
        for on in ["on", "true", "1", "yes", "anything"] {
            assert!(with(Some(on)), "{on}");
        }
    }
}
