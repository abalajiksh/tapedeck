//! Settings → Operations → Configuration (#142): the instance's settings,
//! where each value came from, and saving them to `tapedeck.kdl`.
//!
//! Admin role, session only, like the rest of `/admin/`: `AuthUser` refuses a
//! token whatever its scopes, so no token can write the file. Secrets go one
//! way: they can be set and cleared, and are only ever reported as set or not.

use std::collections::HashMap;
use std::sync::Arc;

use axum::{
    extract::State,
    http::{header, StatusCode},
    response::{IntoResponse, Json, Response},
    routing::{get, post},
    Router,
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::auth::AuthUser;
use super::models::ErrorResponse;
use super::AppState;
use crate::config::fields::{field, Applies, Field, Kind, FIELDS};
use crate::config::file::{self, Change, Migration, SaveError};
use crate::config::layers::{writable, Layers, Origin, Sources, Val};
use crate::config::{deprecations, Deprecation, LastFmApp, DEPRECATED_UNTIL};
use crate::instance_credentials;
use crate::openapi::{Forbidden, Unauthorized};
use crate::server::JsonObject;

/// What the configuration screen needs from start-up.
pub struct InstanceConfig {
    pub sources: Sources,
    pub at_start: std::collections::BTreeMap<&'static str, Option<Val>>,
}

/// The instance's settings.
#[derive(Serialize, ToSchema)]
pub struct ConfigView {
    pub file: ConfigFile,
    /// `tapedeck.toml` and `.env` while they supply settings.
    pub deprecations: Vec<Deprecation>,
    /// When the deprecated files stop being read, in words.
    pub deprecated_until: &'static str,
    pub fields: Vec<ConfigField>,
    /// A saved setting waits for a restart.
    pub restart_needed: bool,
}

/// `tapedeck.kdl` itself.
#[derive(Serialize, ToSchema)]
pub struct ConfigFile {
    pub path: String,
    pub exists: bool,
    /// Tapedeck may write it.
    pub writable: bool,
    /// Why it can't, in words: a read-only mount, missing permission.
    pub read_only_reason: Option<String>,
    /// The file on disk doesn't parse (a hand edit since the start), and
    /// nothing is saved until it does.
    pub parse_error: Option<String>,
}

/// One setting.
#[derive(Serialize, ToSchema)]
pub struct ConfigField {
    /// Its name in `tapedeck.kdl`, dotted: `lastfm.api-key`.
    pub key: &'static str,
    pub group: &'static str,
    pub label: &'static str,
    pub help: &'static str,
    /// `text`, `int`, `bool`, `list`, `path`, `url`, `secret`, `secret_url`.
    pub kind: &'static str,
    /// The value in force at the next start: a string, number, boolean or
    /// list. Never present for a secret.
    // Any JSON value: `Option<Object>` refused every string (Schemathesis,
    // v0.140.0).
    pub value: Option<serde_json::Value>,
    /// Set anywhere, rather than the default. What a secret shows.
    pub is_set: bool,
    /// `file`, `toml`, `dotenv`, `environment`, `database` or `default`.
    /// `database` is a value saved while there was no `tapedeck.kdl`; it is
    /// copied into the file at the first start that finds one.
    pub origin: &'static str,
    /// The variable, when the value comes from the environment or `.env`.
    pub variable: Option<&'static str>,
    /// The variables that would set it.
    pub env: &'static [&'static str],
    /// `now` or `restart`.
    pub applies: &'static str,
    /// It can be saved from here right now.
    pub editable: bool,
    /// Why it can't, when it can't.
    pub locked_reason: Option<String>,
    /// Saved, and waiting for a restart to be used.
    pub restart_pending: bool,
}

/// Changes to save, by key. A value sets it; `null` or `""` takes it out of
/// the file (back to the default). Keys left out are not touched.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ConfigChange {
    #[schema(value_type = Object)]
    pub values: HashMap<String, serde_json::Value>,
}

/// What a conversion did, and the settings after it.
#[derive(Serialize, ToSchema)]
pub struct ConfigMigrated {
    pub migration: Migration,
    pub config: ConfigView,
}

fn err(code: u16, msg: impl Into<String>) -> Response {
    let status = StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (status, Json(ErrorResponse { code, error: msg.into() })).into_response()
}

fn json_of(f: &Field, v: &Val) -> serde_json::Value {
    use serde_json::Value as J;
    match f.kind {
        Kind::Int => v.text().trim().parse::<i64>().map(J::from).unwrap_or(J::String(v.text())),
        Kind::Bool => J::Bool(file::parse_bool(f, &v.text())),
        Kind::List => J::Array(v.list().into_iter().map(J::String).collect()),
        _ => J::String(v.text()),
    }
}

fn locked_reason(f: &Field, origin: &Origin) -> Option<String> {
    match origin {
        Origin::Environment(var) => Some(format!(
            "Set by {var} in the environment, which wins over tapedeck.kdl. Change it where the \
             service is started."
        )),
        Origin::DotEnv(var) => Some(format!(
            "Set by {var} in .env, which wins over tapedeck.kdl. Convert .env above, or take the \
             line out."
        )),
        _ if f.key == "secret-key" || f.key == "secret-key-path" => Some(
            "Never changed from here: a different key makes every stored password and token \
             unreadable."
                .into(),
        ),
        _ if !f.editable => Some("Set in tapedeck.kdl by hand.".into()),
        _ => None,
    }
}

pub(crate) fn view(cfg: &InstanceConfig) -> ConfigView {
    let (layers, parse_error) = Layers::read_lenient(&cfg.sources);
    let write = writable(&cfg.sources.kdl_path);
    let can_save = write.is_ok() && parse_error.is_none();
    let fields: Vec<ConfigField> = FIELDS
        .iter()
        .filter(|f| !f.legacy)
        .map(|f| {
            let got = layers.get(f);
            let origin = got.as_ref().map(|(_, o)| o.clone()).unwrap_or(Origin::Default);
            let shown = got.as_ref().map(|(v, _)| v.clone());
            let value = match (&shown, f.kind.is_secret()) {
                (_, true) => None,
                (Some(v), false) => Some(json_of(f, v)),
                (None, false) => Some(json_of(f, &Val::One(f.default.into()))),
            };
            let locked = locked_reason(f, &origin);
            ConfigField {
                key: f.key,
                group: f.group,
                label: f.label,
                help: f.help,
                kind: f.kind.as_str(),
                value,
                is_set: shown.as_ref().is_some_and(|v| !v.text().is_empty()),
                origin: origin.as_str(),
                variable: origin.variable(),
                env: f.env,
                applies: if f.applies == Applies::Now { "now" } else { "restart" },
                editable: can_save && locked.is_none(),
                locked_reason: locked,
                restart_pending: f.applies == Applies::Restart
                    && cfg.at_start.get(f.key).cloned().flatten() != shown,
            }
        })
        .collect();
    ConfigView {
        file: ConfigFile {
            path: cfg.sources.kdl_path.display().to_string(),
            exists: layers.kdl_exists,
            writable: write.is_ok(),
            read_only_reason: write.err(),
            parse_error,
        },
        deprecations: deprecations(&cfg.sources, &layers),
        deprecated_until: DEPRECATED_UNTIL,
        restart_needed: fields.iter().any(|f| f.restart_pending),
        fields,
    }
}

/// The view, with what is still only in the database: an instance without a
/// `tapedeck.kdl` keeps its Discogs and TIDAL registrations there (#194).
async fn with_stored(state: &AppState, mut view: ConfigView) -> ConfigView {
    for f in view.fields.iter_mut().filter(|f| !f.is_set) {
        if !instance_credentials::ROWS.iter().any(|(k, _)| *k == f.key) {
            continue;
        }
        let sources = &state.instance_config.sources;
        match instance_credentials::get(&state.db, sources, f.key).await {
            Ok(Some(found)) => {
                f.is_set = true;
                f.origin = "database";
                if f.kind != "secret" {
                    f.value = Some(found.value.into());
                }
            }
            Ok(None) => {}
            Err(e) => tracing::warn!("⚙️ {} could not be read from the database: {e}", f.key),
        }
    }
    view
}

/// A value from the browser as a change, or why it can't be one.
fn to_change(f: &'static Field, v: &serde_json::Value) -> Result<Change, String> {
    use serde_json::Value as J;
    let text = |v: &J| -> Result<String, String> {
        match v {
            J::String(s) => Ok(s.trim().to_string()),
            J::Number(n) => Ok(n.to_string()),
            _ => Err(format!("{} takes text", f.key)),
        }
    };
    if v.is_null() || v.as_str().is_some_and(|s| s.trim().is_empty()) {
        return Ok(Change::Clear);
    }
    let val = match f.kind {
        Kind::Bool => match v {
            J::Bool(b) => Val::One(b.to_string()),
            _ => return Err(format!("{} takes true or false", f.key)),
        },
        Kind::Int => {
            let n: i64 = match v {
                J::Number(n) => {
                    n.as_i64().ok_or_else(|| format!("{} takes a whole number", f.key))?
                }
                J::String(s) => {
                    s.trim().parse().map_err(|_| format!("{} takes a whole number", f.key))?
                }
                _ => return Err(format!("{} takes a whole number", f.key)),
            };
            let range = match f.key {
                "server.port" => 1..=65535,
                "server.trusted-proxy-hops" => 1..=10,
                "server.malloc-arenas" => 0..=1024,
                "musicbrainz.rate-limit" => 1..=1000,
                _ => i64::MIN..=i64::MAX,
            };
            if !range.contains(&n) {
                return Err(format!(
                    "{} must be between {} and {}",
                    f.label,
                    range.start(),
                    range.end()
                ));
            }
            Val::One(n.to_string())
        }
        Kind::List => {
            let items: Vec<String> = match v {
                J::Array(a) => a.iter().map(text).collect::<Result<_, _>>()?,
                J::String(s) => s.split(',').map(|p| p.trim().to_string()).collect(),
                _ => return Err(format!("{} takes a list", f.key)),
            };
            let items: Vec<String> = items.into_iter().filter(|s| !s.is_empty()).collect();
            if f.key == "sources.networks" {
                for i in &items {
                    if i.parse::<ipnet::IpNet>().is_err() && i.parse::<std::net::IpAddr>().is_err()
                    {
                        return Err(format!(
                            "{i:?} isn't a network (192.168.178.0/24) or an address"
                        ));
                    }
                }
            }
            if items.is_empty() {
                return Ok(Change::Clear);
            }
            Val::Many(items)
        }
        Kind::Url => {
            let s = text(v)?;
            let (safe, plain) = match f.key {
                "ldap.url" => ("ldaps://", "ldap://"),
                _ => ("https://", "http://"),
            };
            if !(s.starts_with(safe) || s.starts_with(plain)) {
                return Err(format!("{} must start with {safe} or {plain}", f.label));
            }
            Val::One(s)
        }
        Kind::SecretUrl => {
            let s = text(v)?;
            if f.key == "network.proxy" {
                crate::outbound::parse_proxy(&s)?;
                return Ok(Change::Set(Val::One(s)));
            }
            if !(s.starts_with("postgres://") || s.starts_with("postgresql://")) {
                return Err(format!("{} must start with postgres://", f.label));
            }
            Val::One(s)
        }
        Kind::Text | Kind::Path | Kind::Secret => {
            let s = text(v)?;
            match f.key {
                "logging.level" => {
                    crate::logging::check_level(&s)?;
                }
                "oidc.id"
                    if !s
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                        || s == "test" =>
                {
                    return Err("The id takes lowercase letters, digits and hyphens".into());
                }
                "ldap.user-filter" if !s.contains("{username}") => {
                    return Err("The filter for a person needs {username} in it".into());
                }
                "scoring.scripts" if crate::luau::Policy::parse(&s).is_none() => {
                    return Err("Scoring scripts are off, chosen or everyone".into());
                }
                "everynoise.contact" if !super::everynoise::looks_like_an_address(&s) => {
                    return Err("That doesn't look like an email address".into());
                }
                "musicbrainz.contact" => {
                    if crate::musicbrainz::contact_is_placeholder(
                        &crate::musicbrainz::user_agent_for(Some(&s)),
                    ) {
                        return Err(
                            "Give an address MetaBrainz can really reach: a placeholder gets an \
                             instance blocked"
                                .into(),
                        );
                    }
                }
                _ => {}
            }
            Val::One(s)
        }
    };
    Ok(Change::Set(val))
}

// Edits only what it's sent, re-reading the file under a lock so a hand edit
// made since the start survives. Applies the settings that can change on a
// running process (`Applies::Now`) at once.
/// Save instance settings to `tapedeck.kdl`.
///
/// Session-only, admin role. `values` maps a setting's key to its new value,
/// or to `null` or `""` to take it out of the file. Comments and layout in
/// the file are kept. A setting set by an environment variable, or in `.env`,
/// can't be saved here (**409**, naming the variable): the variable would win
/// at the next start. Neither can the credential key, the database locations
/// or the artwork switch. A read-only file or mount is a **409** with the
/// reason, never a 500.
///
/// Settings that apply now are used at once; the rest are marked as waiting
/// for a restart. The Last.fm key and secret are set or cleared together.
#[utoipa::path(
    put,
    path = "/admin/config",
    tag = "Admin",
    request_body(content = ConfigChange, example = json!({ "values": {
        "lastfm.api-key": "0123456789abcdef0123456789abcdef",
        "lastfm.api-secret": "fedcba9876543210fedcba9876543210",
        "server.public-url": "https://tapedeck.example.com",
        "musicbrainz.user-agent": null
    }})),
    responses(
        (status = 200, description = "Saved. The settings now.", body = ConfigView),
        (status = 400, response = crate::openapi::BadRequest),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
        (status = 409, description = "Can't be saved: set by the environment, read-only, or \
            the file doesn't parse.", body = ErrorResponse),
    )
)]
async fn save(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    JsonObject(body): JsonObject<ConfigChange>,
) -> Response {
    if !user.is_admin {
        return err(403, "Admin only");
    }
    let cfg = &state.instance_config;
    if body.values.is_empty() {
        return err(400, "values is empty: nothing to save");
    }
    let (layers, parse_error) = Layers::read_lenient(&cfg.sources);
    if let Some(e) = parse_error {
        return err(409, format!("{e}. Fix the file first; nothing was saved."));
    }
    let mut changes: Vec<(&'static Field, Change)> = Vec::new();
    for (key, value) in &body.values {
        let Some(f) = field(key).filter(|f| !f.legacy) else {
            return err(400, format!("No setting called {key:?}"));
        };
        let origin = layers.get(f).map(|(_, o)| o).unwrap_or(Origin::Default);
        if let Some(why) = locked_reason(f, &origin) {
            return err(409, format!("{}: {why}", f.label));
        }
        match to_change(f, value) {
            Ok(c) => changes.push((f, c)),
            Err(e) => return err(400, e),
        }
    }

    // The table's order, not the request's, so a new block lands where a
    // person reading the file would look for it.
    changes.sort_by_key(|(f, _)| FIELDS.iter().position(|g| g.key == f.key));

    // Both halves of the Last.fm pair, or neither: half a pair would sign
    // every call wrongly, and silently falls back to the built-in one.
    let after = |key: &str| -> Option<String> {
        match changes.iter().find(|(f, _)| f.key == key) {
            Some((_, Change::Set(v))) => Some(v.text()),
            Some((_, Change::Clear)) => None,
            None => field(key).and_then(|f| layers.get(f)).map(|(v, _)| v.text()),
        }
        .filter(|s| !s.is_empty())
    };
    if after("lastfm.api-key").is_some() != after("lastfm.api-secret").is_some() {
        return err(400, "Set the Last.fm API key and shared secret together, or clear both");
    }

    let tidal_before = match super::tidal::registration(&state).await {
        Ok(v) => v,
        Err(e) => return super::read_failed("the TIDAL settings", &e).into_response(),
    };
    let path = cfg.sources.kdl_path.clone();
    let to_save = changes.clone();
    let saved = tokio::task::spawn_blocking(move || file::save(&path, &to_save)).await;
    match saved {
        Ok(Ok(())) => {}
        Ok(Err(SaveError::ReadOnly(why))) => return err(409, why),
        Ok(Err(SaveError::Invalid(why))) => return err(409, why),
        Ok(Err(SaveError::Io(why))) => return err(500, why),
        Err(e) => return err(500, format!("the save stopped: {e}")),
    }
    let keys: Vec<&str> = changes.iter().map(|(f, _)| f.key).collect();
    tracing::info!(
        "⚙️ {} saved {} to {}",
        user.username,
        keys.join(", "),
        cfg.sources.kdl_path.display()
    );

    if let Err(e) = instance_credentials::mark_carried(&state.db, &keys).await {
        tracing::warn!("⚙️ Saved settings were not marked in the database: {e}");
    }
    if keys.contains(&instance_credentials::TIDAL_CLIENT_ID) {
        if let Err(e) = super::tidal::drop_stale_connections(&state, tidal_before).await {
            tracing::warn!("Could not compare the TIDAL registration after saving it: {e}");
        }
    }

    // Use what applies now. Read back from the layers, so an environment
    // variable keeps winning even here.
    let (now, _) = Layers::read_lenient(&cfg.sources);
    let get = |key: &str| field(key).and_then(|f| now.get(f)).map(|(v, _)| v.text());
    if keys.iter().any(|k| k.starts_with("lastfm.")) {
        let app = LastFmApp::resolve(get("lastfm.api-key"), get("lastfm.api-secret"));
        crate::sinks::lastfm::set_app_credentials(app.api_key, app.api_secret);
        tracing::info!(
            "🎵 Last.fm: now using {}",
            if app.custom { "this instance's own application" } else { "the built-in application" }
        );
    }
    if keys.iter().any(|k| k.starts_with("network.")) {
        let bypass = field("network.proxy-bypass").and_then(|f| now.get(f));
        let bypass = bypass.map(|(v, _)| v.list()).unwrap_or_default();
        match crate::outbound::configure(get("network.proxy").as_deref(), &bypass) {
            Ok(()) => tracing::info!(
                "🧦 Outside services are asked {}",
                crate::outbound::described()
                    .map_or("directly".into(), |at| format!("through {at}"))
            ),
            Err(e) => tracing::error!("❌ network.proxy: {e}. No outside service is asked."),
        }
    }
    if keys.contains(&"lyrics.backfill-disabled") {
        let f = field("lyrics.backfill-disabled").expect("a setting");
        let off = get(f.key).is_some_and(|v| file::parse_bool(f, &v));
        crate::engine::set_lyrics_backfill_disabled(off);
    }
    if keys.contains(&"metrics.token") {
        super::set_metrics_token(get("metrics.token"));
    }
    if keys.contains(&"logging.level") {
        let level = get("logging.level").unwrap_or_else(|| "info".into());
        if let Err(e) = state.log_handle.set_level(&level) {
            tracing::warn!("⚠️ Saved log level {level:?} could not be applied: {e}");
        }
    }
    (StatusCode::OK, Json(with_stored(&state, view(cfg)).await)).into_response()
}

/// The instance's settings and where each came from.
///
/// Session-only, admin role. Secrets are reported as set or not, never by
/// value. Each setting says whether it can be saved from here, and if not,
/// why: an environment variable or `.env` line wins over the file, the file
/// is read-only, or it's one only set by hand.
#[utoipa::path(
    get,
    path = "/admin/config",
    tag = "Admin",
    responses(
        (status = 200, description = "OK.", body = ConfigView),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
    )
)]
async fn show(State(state): State<Arc<AppState>>, user: AuthUser) -> Response {
    if !user.is_admin {
        return err(403, "Admin only");
    }
    let cfg = state.instance_config.clone();
    match tokio::task::spawn_blocking(move || view(&cfg)).await {
        Ok(v) => (StatusCode::OK, Json(with_stored(&state, v).await)).into_response(),
        Err(e) => err(500, format!("could not read the settings: {e}")),
    }
}

/// The settings in force as KDL, secrets redacted, for a bug report.
///
/// Session-only, admin role. Plain text. Every secret that's set reads
/// `"<redacted>"` and one that isn't reads `""`; a password inside an address
/// is replaced and the rest kept. Each line says where its value came from.
#[utoipa::path(
    get,
    path = "/admin/config/redacted",
    tag = "Admin",
    responses(
        (status = 200, description = "OK.", content_type = "text/plain", body = String),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
    )
)]
async fn redacted(State(state): State<Arc<AppState>>, user: AuthUser) -> Response {
    if !user.is_admin {
        return err(403, "Admin only");
    }
    let (layers, _) = Layers::read_lenient(&state.instance_config.sources);
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        file::redacted_dump(&layers),
    )
        .into_response()
}

/// Convert `tapedeck.toml` and `.env` into `tapedeck.kdl`.
///
/// Session-only, admin role. Writes the settings those files supply (not
/// ones the process environment sets, which keep winning) into
/// `tapedeck.kdl`, then renames each file to `*.migrated`. `.env` stays put,
/// and says why, while it also sets a variable that can't go into the file,
/// such as `TAPEDECK_REPLICA`. The same as `tapedeck config migrate`.
#[utoipa::path(
    post,
    path = "/admin/config/migrate",
    tag = "Admin",
    responses(
        (status = 200, description = "Converted.", body = ConfigMigrated),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
        (status = 409, description = "Couldn't be written.", body = ErrorResponse),
    )
)]
async fn migrate(State(state): State<Arc<AppState>>, user: AuthUser) -> Response {
    if !user.is_admin {
        return err(403, "Admin only");
    }
    let cfg = state.instance_config.clone();
    let done =
        tokio::task::spawn_blocking(move || file::migrate(&cfg.sources).map(|m| (m, view(&cfg))))
            .await;
    match done {
        Ok(Ok((migration, config))) => {
            tracing::info!(
                "⚙️ {} converted the old settings files: wrote {}, renamed {}",
                user.username,
                migration.written.len(),
                if migration.renamed.is_empty() {
                    "nothing".into()
                } else {
                    migration.renamed.join(", ")
                }
            );
            // The converted value wins over the row from here on, cleared or not.
            let wrote: Vec<&str> = migration.written.iter().map(String::as_str).collect();
            if let Err(e) = instance_credentials::mark_carried(&state.db, &wrote).await {
                tracing::warn!("⚙️ Converted settings were not marked in the database: {e}");
            }
            let config = with_stored(&state, config).await;
            (StatusCode::OK, Json(ConfigMigrated { migration, config })).into_response()
        }
        Ok(Err(e)) => err(409, e),
        Err(e) => err(500, format!("the conversion stopped: {e}")),
    }
}

#[derive(utoipa::OpenApi)]
#[openapi(paths(show, save, redacted, migrate))]
pub struct Api;

pub fn create_instance_config_router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/admin/config", get(show).put(save))
        .route("/admin/config/redacted", get(redacted))
        .route("/admin/config/migrate", post(migrate))
}
