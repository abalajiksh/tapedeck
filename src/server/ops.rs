//! Settings → Operations: what the engine is doing, and the log, from inside
//! the running application.
//!
//! **This exists because of 2026-08-24.** One unreachable upstream stalled the
//! engine tick from five seconds to ninety minutes; Plex stopped being polled,
//! the deck went dark, and there was no way to learn any of that without SSH
//! and 3 MB of log. Three force restarts were the only tool available, and they
//! bought a minute each.
//!
//! Everything here is **admin-only and session-only**. It is instance-wide
//! rather than per-user, so it is not an ordinary account's business; and it
//! carries a log containing usernames, source labels and request paths, which
//! is not something a scrobble client's token should ever reach. A token gets
//! **401** — these endpoints do not accept one at all, so the scope never
//! enters into it, which is the line `/api/v1/sources` already sits on.

use axum::{
    body::Body,
    extract::{Query, State},
    http::{header, StatusCode},
    response::{IntoResponse, Json, Response},
    routing::{get, post},
    Router,
};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::SystemTime;
use utoipa::{IntoParams, ToSchema};

use super::auth::AuthUser;
use super::models::ErrorResponse;
use super::AppState;
use crate::db::SourceHealth;
use crate::openapi::{Forbidden, Unauthorized};
use crate::server::JsonObject;

/// Engine, sink and source health. Times are Unix seconds.
#[derive(Serialize, ToSchema)]
pub struct OpsHealth {
    pub version: &'static str,
    pub uptime_secs: u64,
    pub tick: TickView,
    pub sinks: Vec<SinkView>,
    /// Every user's sources — instance-wide, with no credentials or URLs.
    pub sources: Vec<SourceHealth>,
    /// File logging is on, so `/admin/logs` has something to show.
    pub logs_enabled: bool,
    pub artwork_lookups: ArtworkLookups,
    /// Lyrics, MusicBrainz enrichment and cover art: each worker's last pass,
    /// what is waiting, the last hour's answers, the last error, and whether
    /// its service asked us to slow down. Since the process started.
    pub heartbeats: Vec<crate::heartbeat::Heartbeat>,
}

/// Whether covers and portraits are looked up from Deezer, MusicBrainz's
/// Cover Art Archive and the users' media servers (#106).
#[derive(Serialize, ToSchema)]
pub struct ArtworkLookups {
    /// Lookups run: the admin's toggle is on and the environment allows it.
    pub enabled: bool,
    /// `TAPEDECK_ARTWORK_LOOKUPS=off` is set: off whatever the toggle says,
    /// until the operator removes it and restarts.
    pub off_by_environment: bool,
}

/// Switch artwork lookups on or off for the whole instance.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ArtworkLookupsChange {
    pub enabled: bool,
}

/// The engine's tick.
#[derive(Serialize, ToSchema)]
pub struct TickView {
    /// The configured interval — the denominator for everything else here.
    pub interval_secs: u64,
    pub ticks: u64,
    pub last_started: Option<i64>,
    pub last_duration_ms: u64,
    /// Worst tick since the process started.
    pub longest_ms: u64,
    /// Ticks that ran longer than the configured interval.
    pub overruns: u64,
    /// Listens the flush left for the next tick because it ran out of budget.
    /// Nonzero means forwarding is behind.
    pub deferred_listens: u64,
    /// The last tick took longer than its own interval: source polling and
    /// the deck are that late. The number that matters.
    pub behind: bool,
}

/// One forwarding service's circuit breaker.
#[derive(Serialize, ToSchema)]
pub struct SinkView {
    pub name: String,
    /// Consecutive failures since the last success.
    pub failures: u32,
    /// Since the process started.
    pub total_failures: u64,
    pub total_successes: u64,
    pub last_ok: Option<i64>,
    pub last_failure: Option<i64>,
    /// The most recent error, verbatim.
    pub last_error: Option<String>,
    /// Seconds left while the breaker is open and the service is being
    /// skipped outright.
    pub skipping_for: Option<u64>,
}

#[derive(Serialize, ToSchema)]
pub struct LogFiles {
    /// Newest first.
    pub files: Vec<LogFile>,
}

#[derive(Serialize, ToSchema)]
pub struct LogFile {
    /// The only kind of value `file` accepts elsewhere.
    pub name: String,
    pub bytes: u64,
}

/// The newest matching lines of one log file.
#[derive(Serialize, ToSchema)]
pub struct LogTail {
    pub file: String,
    /// Every file there is, newest first.
    pub files: Vec<String>,
    /// How many lines the filter found…
    pub matched: usize,
    /// …against how many are shown.
    pub shown: usize,
    pub truncated: bool,
    /// Oldest first.
    pub lines: Vec<String>,
    /// Every target in the file at this level, busiest first, with how many
    /// lines each wrote: the chips the log view filters by. Counted before
    /// `q` and `target`, so choosing one does not hide the others.
    pub targets: Vec<LogTarget>,
}

/// One logging target (`tapedeck::lyrics`) and its line count.
#[derive(Serialize, ToSchema)]
pub struct LogTarget {
    pub target: String,
    pub lines: usize,
}

#[derive(Serialize, ToSchema)]
pub struct Restarting {
    /// `restarting`.
    pub status: &'static str,
    pub note: &'static str,
}

fn err(code: u16, msg: impl Into<String>) -> Response {
    let status = StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (status, Json(ErrorResponse { code, error: msg.into() })).into_response()
}

/// Exit code used when the operator asks for a restart.
///
/// **Non-zero on purpose, and it is load-bearing.**
/// `deploy/tapedeck-user.service` is `Restart=on-failure`, so exiting `0` would
/// stop the service rather than restart it — the button would be a very
/// convincing off switch. 75 is `EX_TEMPFAIL`, which is honest about what this
/// is: a deliberate, temporary stop.
pub const RESTART_EXIT_CODE: i32 = 75;

static RESTART_REQUESTED: AtomicBool = AtomicBool::new(false);

/// Has an admin asked for a restart? Read by `main` once the drain finishes.
pub fn restart_requested() -> bool {
    RESTART_REQUESTED.load(Ordering::SeqCst)
}

/// Wakes when an admin asks for a restart, so `shutdown_signal` can select on
/// it alongside Ctrl-C and SIGTERM.
pub fn restart_notify() -> &'static tokio::sync::Notify {
    static N: std::sync::OnceLock<tokio::sync::Notify> = std::sync::OnceLock::new();
    N.get_or_init(tokio::sync::Notify::new)
}

fn secs(t: SystemTime) -> i64 {
    t.duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

#[derive(utoipa::OpenApi)]
#[openapi(paths(ops, log_tail, log_files, log_download, restart, set_artwork_lookups))]
pub struct Api;

pub fn create_ops_router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/admin/ops", get(ops))
        .route("/admin/logs", get(log_tail))
        .route("/admin/logs/files", get(log_files))
        .route("/admin/logs/download", get(log_download))
        .route("/admin/restart", post(restart))
        .route("/admin/ops/artwork-lookups", axum::routing::put(set_artwork_lookups))
}

async fn artwork_lookups_view(state: &AppState) -> ArtworkLookups {
    ArtworkLookups {
        enabled: crate::metadata::lookups_enabled(&state.db).await,
        off_by_environment: !crate::metadata::lookups_allowed_by_env(),
    }
}

// The toggle #106 asked for: a large library was looking pictures up from
// Deezer and MusicBrainz faster than its owner was comfortable with, and the
// only way to stop it was to stop the server.
/// Switch artwork lookups on or off.
///
/// Session-only, admin role, instance-wide. Off stops every request for a
/// picture: Deezer covers and portraits, Cover Art Archive lookups through
/// MusicBrainz, and the portrait pass's searches of media servers. Covers
/// that need no request still fill in (a library listen's own, a Cover Art
/// Archive id already held). Takes effect on the engine's next pass.
///
/// `TAPEDECK_ARTWORK_LOOKUPS=off` overrides the toggle: switching on while
/// it is set is a **409** and changes nothing.
#[utoipa::path(
    put,
    path = "/admin/ops/artwork-lookups",
    tag = "Admin",
    request_body = ArtworkLookupsChange,
    responses(
        (status = 200, description = "OK. The state now in force.", body = ArtworkLookups),
        (status = 400, response = crate::openapi::BadRequest),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
        (status = 409, description = "The environment keeps lookups off.", body = ErrorResponse),
    )
)]
async fn set_artwork_lookups(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    JsonObject(body): JsonObject<ArtworkLookupsChange>,
) -> Response {
    if !user.is_admin {
        return err(403, "Admin only");
    }
    if body.enabled && !crate::metadata::lookups_allowed_by_env() {
        return err(
            409,
            "TAPEDECK_ARTWORK_LOOKUPS=off is set on the server, which keeps artwork lookups \
             off whatever this says. Remove it and restart to use the toggle.",
        );
    }
    let value = if body.enabled { "" } else { "off" };
    if let Err(e) = state.db.set_app_setting(crate::metadata::LOOKUPS_SETTING, value).await {
        return err(500, format!("Could not save the setting: {e}"));
    }
    tracing::info!(
        "🖼️ Artwork lookups switched {} by {}",
        if body.enabled { "on" } else { "off" },
        user.username
    );
    (StatusCode::OK, Json(artwork_lookups_view(&state).await)).into_response()
}

// One request answering "is this instance healthy?".
//
// One request rather than four because this is polled while a screen is open,
// and four connections out of a pool of five is how a diagnostics page becomes
// the incident — the reasoning `patch/inbox-count` already carries.
/// Engine, sink and source health for this instance.
///
/// Session-only, admin role — instance-wide, and the source rows are not scoped
/// to the caller. One request rather than several because the Operations screen
/// polls it while open.
///
/// `tick.behind` is the number that matters: a tick taking longer than its own
/// `interval_secs` means source polling and the deck are that late.
/// `sinks[].skipping_for` is set while a service's breaker is open and it is
/// being skipped outright. Neither credentials nor source URLs are returned.
#[utoipa::path(
    operation_id = "ops_ops",
    get,
    path = "/admin/ops",
    tag = "Admin",
    responses(
        (status = 200, description = "OK.", body = OpsHealth),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
    )
)]
async fn ops(State(state): State<Arc<AppState>>, user: AuthUser) -> Response {
    if !user.is_admin {
        return err(403, "Admin only");
    }

    let tick = crate::engine::health::snapshot();
    // Late relative to its **own** interval, which is the only comparison that
    // means anything: 40 seconds is fine at a 30-second interval and is an
    // outage at five.
    let behind = tick.interval_secs > 0 && tick.last_duration_ms / 1000 > tick.interval_secs;

    let sinks: Vec<SinkView> = crate::sinks::health()
        .snapshot()
        .into_iter()
        .map(|s| {
            SinkView {
                name: s.name,
                failures: s.failures,
                total_failures: s.total_failures,
                total_successes: s.total_successes,
                last_ok: s.last_ok.map(secs),
                last_failure: s.last_failure.map(secs),
                last_error: s.last_error,
                // While this is set the breaker is open and the sink is being
                // skipped outright — the state that turns a day-long outage
                // into a handful of requests instead of one per listen.
                skipping_for: s.open_for,
            }
        })
        .collect();

    let sources = match state.db.source_health().await {
        Ok(s) => s,
        Err(e) => return err(500, format!("Could not read sources: {e}")),
    };

    // The queue counts are COUNT(*)s, so they are taken off the request path
    // and at most every five minutes: this page is polled every five seconds,
    // and it is the page somebody opens because the instance is struggling.
    if crate::heartbeat::queues_stale() {
        let db = state.db.clone();
        let lyrics = state.lyrics.clone();
        tokio::spawn(async move { crate::heartbeat::recount(&db, lyrics.as_deref()).await });
    }
    let artwork_lookups = artwork_lookups_view(&state).await;
    let mut heartbeats = crate::heartbeat::snapshot();
    for h in &mut heartbeats {
        h.off = match h.worker {
            "lyrics" if state.lyrics.is_none() => {
                Some("The lyrics cache could not be opened".to_string())
            }
            "lyrics" if crate::engine::lyrics_backfill_disabled() => {
                Some("Switched off by TAPEDECK_DISABLE_LYRICS_BACKFILL".to_string())
            }
            "musicbrainz" | "artwork" if crate::replica::is_replica() => {
                Some("A replica never asks; the instance it copies does".to_string())
            }
            "artwork" if !artwork_lookups.enabled => Some("Artwork lookups are off".to_string()),
            _ => None,
        };
    }

    (
        StatusCode::OK,
        Json(OpsHealth {
            version: env!("CARGO_PKG_VERSION"),
            uptime_secs: state.started_at.elapsed().as_secs(),
            tick: TickView {
                interval_secs: tick.interval_secs,
                ticks: tick.ticks,
                last_started: tick.last_started.map(secs),
                last_duration_ms: tick.last_duration_ms,
                longest_ms: tick.longest_ms,
                overruns: tick.overruns,
                deferred_listens: tick.deferred_listens,
                behind,
            },
            sinks,
            sources,
            artwork_lookups,
            logs_enabled: !state.log_dir.is_empty(),
            heartbeats,
        }),
    )
        .into_response()
}

/// The log files this instance is holding, newest first.
///
/// The names come from the directory rather than from the caller, which is what
/// makes [`log_download`] safe: a request names one of *these*, never a path.
fn log_file_names(dir: &str) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().map(|t| t.is_file()).unwrap_or(false))
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.starts_with("tapedeck.") && n.ends_with(".log"))
        .collect();
    names.sort();
    names.reverse();
    names
}

/// The log files this instance is holding, newest first.
///
/// Session-only, admin role. Seven daily files are kept. These names are the
/// only values `file` accepts elsewhere — a request names one of these, never a
/// path.
#[utoipa::path(
    get,
    path = "/admin/logs/files",
    tag = "Admin",
    responses(
        (status = 200, description = "OK.", body = LogFiles),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
        (status = 404, description = "File logging is off on this instance.", body = ErrorResponse),
    )
)]
async fn log_files(State(state): State<Arc<AppState>>, user: AuthUser) -> Response {
    if !user.is_admin {
        return err(403, "Admin only");
    }
    if state.log_dir.is_empty() {
        return err(404, "File logging is switched off on this instance");
    }
    let files: Vec<LogFile> = log_file_names(&state.log_dir)
        .into_iter()
        .map(|name| {
            let bytes = std::fs::metadata(std::path::Path::new(&state.log_dir).join(&name))
                .map(|m| m.len())
                .unwrap_or(0);
            LogFile { name, bytes }
        })
        .collect();
    (StatusCode::OK, Json(LogFiles { files })).into_response()
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct TailQuery {
    /// Newest N matching lines. Default 300, at most 2000.
    #[param(minimum = 1, maximum = 2000, default = 300)]
    lines: Option<usize>,
    /// `error` | `warn` | `info` | `debug`, meaning "this and worse".
    #[param(example = "warn")]
    level: Option<String>,
    /// Filter, applied after the level: a case-insensitive substring, or a
    /// regular expression with `regex=true`.
    q: Option<String>,
    /// Read `q` as a regular expression (Rust `regex` syntax, case-insensitive).
    /// A pattern that does not compile is a 400.
    regex: Option<bool>,
    /// Comma-separated targets, as `targets` lists them. A target matches
    /// itself and everything under it: `tapedeck::db` includes
    /// `tapedeck::db::sessions`.
    #[param(example = "tapedeck::lyrics,tapedeck::musicbrainz")]
    target: Option<String>,
    /// One of the names from `/admin/logs/files`; anything else is a 404.
    /// Defaults to the one being written.
    file: Option<String>,
}

const MAX_TAIL: usize = 2_000;

/// Severity ranking, so `level=warn` means warnings *and* errors rather than
/// warnings alone — which is what anybody typing it into a filter means.
fn rank(line: &str) -> u8 {
    if line.contains(" ERROR ") {
        3
    } else if line.contains(" WARN ") {
        2
    } else if line.contains(" INFO ") {
        1
    } else {
        0
    }
}

/// The target of a line the file layer wrote:
/// `<time>  INFO ThreadId(04) tapedeck::server::ingest: src/…: message`.
/// None for a continuation line or anything else not in that shape.
fn target_of(line: &str) -> Option<&str> {
    let mut words = line.split_whitespace();
    words.next()?; // time
    let level = words.next()?;
    if !matches!(level, "ERROR" | "WARN" | "INFO" | "DEBUG" | "TRACE") {
        return None;
    }
    let mut next = words.next()?;
    if next.starts_with("ThreadId(") {
        next = words.next()?;
    }
    let t = next.strip_suffix(':')?;
    (!t.is_empty() && t.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == ':'))
        .then_some(t)
}

fn floor_for(level: Option<&str>) -> u8 {
    match level.unwrap_or("").to_ascii_lowercase().as_str() {
        "error" => 3,
        "warn" => 2,
        "info" => 1,
        _ => 0,
    }
}

// The tail of a log file, filtered.
//
// Reads the whole file and keeps the last N matching lines. A day's log is a
// few megabytes, and the alternative — seeking backwards through a file whose
// lines are being appended as it is read — is a great deal of machinery for a
// page an admin opens occasionally. If these ever grow past that, stream it
// rather than raising [`MAX_TAIL`].
/// The tail of a log file, filtered.
///
/// Session-only, admin role. A log carries usernames, source labels and request
/// paths, so this is deliberately unreachable with an API token — the endpoint
/// does not accept one, so scopes never enter into it.
///
/// `level` means "this and worse", so `warn` includes errors. `matched` is what
/// the filter found against `shown`, so a capped tail cannot be mistaken for
/// the whole answer.
#[utoipa::path(
    get,
    path = "/admin/logs",
    tag = "Admin",
    params(TailQuery),
    responses(
        (status = 200, description = "OK.", body = LogTail),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
        (status = 404, description = "File logging is off, or no such file.", body = ErrorResponse),
    )
)]
async fn log_tail(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Query(q): Query<TailQuery>,
) -> Response {
    if !user.is_admin {
        return err(403, "Admin only");
    }
    if state.log_dir.is_empty() {
        return err(404, "File logging is switched off on this instance");
    }
    let available = log_file_names(&state.log_dir);
    // The requested name has to *be* one of the names we listed. Anything else
    // — including a perfectly innocent-looking relative path — is refused
    // rather than sanitised, because this handler reads whatever it is given
    // and an allow-list cannot be got wrong the way an escaping rule can.
    let name = match q.file {
        Some(f) => match available.iter().find(|n| **n == f) {
            Some(n) => n.clone(),
            None => return err(404, "No such log file"),
        },
        None => match available.first() {
            Some(n) => n.clone(),
            None => return err(404, "No log files yet"),
        },
    };

    let path = std::path::Path::new(&state.log_dir).join(&name);
    let body = match tokio::fs::read_to_string(&path).await {
        Ok(b) => b,
        Err(e) => return err(500, format!("Could not read the log: {e}")),
    };

    // `as i64` saturates nothing, but a usize past i64::MAX wraps negative,
    // which is out of range either way.
    let want = match super::bounded("lines", q.lines.map(|n| n as i64), 300, 1..=MAX_TAIL as i64) {
        Ok(n) => n as usize,
        Err(e) => return super::bad_input(e),
    };
    let floor = floor_for(q.level.as_deref());
    let text = q.q.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let pattern = match (text, q.regex.unwrap_or(false)) {
        (Some(p), true) => {
            match regex::RegexBuilder::new(p).case_insensitive(true).size_limit(1 << 20).build() {
                Ok(r) => Some(r),
                Err(e) => return err(400, format!("That pattern does not compile: {e}")),
            }
        }
        _ => None,
    };
    let needle = if pattern.is_none() { text.map(str::to_lowercase) } else { None };
    let wanted: Vec<&str> = q
        .target
        .as_deref()
        .unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .collect();

    let mut counts: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    let mut matched = 0usize;
    let mut kept: std::collections::VecDeque<&str> =
        std::collections::VecDeque::with_capacity(want);
    for line in body.lines() {
        if rank(line) < floor {
            continue;
        }
        let target = target_of(line);
        if let Some(t) = target {
            *counts.entry(t).or_default() += 1;
        }
        if !wanted.is_empty()
            && !target.is_some_and(|t| {
                wanted
                    .iter()
                    .any(|w| t == *w || t.strip_prefix(w).is_some_and(|r| r.starts_with("::")))
            })
        {
            continue;
        }
        if let Some(r) = &pattern {
            if !r.is_match(line) {
                continue;
            }
        }
        if let Some(n) = &needle {
            if !line.to_lowercase().contains(n) {
                continue;
            }
        }
        matched += 1;
        if kept.len() == want {
            kept.pop_front();
        }
        kept.push_back(line);
    }

    (
        StatusCode::OK,
        Json(LogTail {
            file: name,
            files: available,
            // What the filter *found*, against what is being shown. Without it
            // a capped tail looks like the whole answer — the same reason the
            // notes search reports an unfiltered total.
            matched,
            shown: kept.len(),
            truncated: matched > kept.len(),
            lines: kept.into_iter().map(str::to_string).collect(),
            targets: {
                let mut t: Vec<LogTarget> = counts
                    .into_iter()
                    .map(|(target, lines)| LogTarget { target: target.to_string(), lines })
                    .collect();
                t.sort_by(|a, b| b.lines.cmp(&a.lines).then_with(|| a.target.cmp(&b.target)));
                t
            },
        }),
    )
        .into_response()
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct DownloadQuery {
    /// One of the names from `/admin/logs/files`. Defaults to today's.
    file: Option<String>,
}

/// Download one log file whole.
///
/// Session-only, admin role. Served `private, no-store`.
#[utoipa::path(
    get,
    path = "/admin/logs/download",
    tag = "Admin",
    params(DownloadQuery),
    responses(
        (status = 200, description = "The file.", body = String, content_type = "text/plain"),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
        (status = 404, description = "File logging is off, or no such file.", body = ErrorResponse),
    )
)]
async fn log_download(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Query(q): Query<DownloadQuery>,
) -> Response {
    if !user.is_admin {
        return err(403, "Admin only");
    }
    if state.log_dir.is_empty() {
        return err(404, "File logging is switched off on this instance");
    }
    let available = log_file_names(&state.log_dir);
    let name = match q.file {
        Some(f) => match available.iter().find(|n| **n == f) {
            Some(n) => n.clone(),
            None => return err(404, "No such log file"),
        },
        None => match available.first() {
            Some(n) => n.clone(),
            None => return err(404, "No log files yet"),
        },
    };
    let path = std::path::Path::new(&state.log_dir).join(&name);
    let bytes = match tokio::fs::read(&path).await {
        Ok(b) => b,
        Err(e) => return err(500, format!("Could not read the log: {e}")),
    };
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "text/plain; charset=utf-8".to_string()),
            (header::CONTENT_DISPOSITION, format!("attachment; filename=\"{name}\"")),
            // A log is somebody's activity. Never a shared cache.
            (header::CACHE_CONTROL, "private, no-store".to_string()),
        ],
        Body::from(bytes),
    )
        .into_response()
}

// Ask the process to stop so its supervisor brings it back.
//
// **It does not shell out to `systemctl`.** The unit is `Restart=on-failure`,
// so draining and exiting [`RESTART_EXIT_CODE`] is enough — which needs no
// privileges, makes no assumption about the init system beyond the one already
// documented in `deploy/`, and reuses the graceful shutdown that already
// exists. A host with no supervisor gets a clean stop and says so below rather
// than a restart that silently does not happen.
//
// The drain is the whole point: in-flight requests finish and the engine
// completes its current tick, so this cannot cut a write in half. That is
// strictly better than the SIGKILL an operator reaches for otherwise.
/// Drain and stop, so a supervisor restarts the process.
///
/// Session-only, admin role. In-flight requests drain and the engine finishes
/// its current tick before the process exits, so this cannot cut a write in
/// half — it is gentler than the kill an operator reaches for otherwise.
///
/// The process exits **non-zero** (75, `EX_TEMPFAIL`) deliberately: the
/// supplied systemd unit is `Restart=on-failure`, so a clean exit would stop
/// the service instead of restarting it. On a host with nothing supervising the
/// process, this is a stop.
#[utoipa::path(
    post,
    path = "/admin/restart",
    tag = "Admin",
    responses(
        (status = 202, description = "Accepted; the drain has started.", body = Restarting),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
    )
)]
async fn restart(user: AuthUser) -> Response {
    if !user.is_admin {
        return err(403, "Admin only");
    }
    tracing::warn!("🔁 Restart requested by {} — draining", user.username);
    RESTART_REQUESTED.store(true, Ordering::SeqCst);
    restart_notify().notify_waiters();
    (
        StatusCode::ACCEPTED,
        Json(Restarting {
            status: "restarting",
            note: "In-flight requests drain and the engine finishes its current tick first. \
                   The process comes back only if something is supervising it — under the \
                   supplied systemd unit it does.",
        }),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A level filter means "this and worse". Somebody asking for warnings
    /// wants to see the errors too — showing warnings *alone* would hide the
    /// severe half of exactly the situation they opened the page for.
    #[test]
    fn a_level_filter_includes_everything_worse_than_it() {
        let e = "2026-08-24T00:01:32Z ERROR ThreadId(01) boom";
        let w = "2026-08-24T00:01:32Z  WARN ThreadId(01) hmm";
        let i = "2026-08-24T00:01:32Z  INFO ThreadId(01) fine";
        assert!(rank(e) >= floor_for(Some("warn")));
        assert!(rank(w) >= floor_for(Some("warn")));
        assert!(rank(i) < floor_for(Some("warn")));
        // And no filter keeps everything, including untagged continuation lines.
        assert!(rank("    at some::frame") >= floor_for(None));
    }

    /// The chips come from the file layer's own line shape, copied from a
    /// real log; anything else (a continuation, a panic's frames) has none.
    #[test]
    fn a_line_names_its_target_and_a_continuation_does_not() {
        let real = "2026-12-15T20:46:06.369278Z  INFO ThreadId(11) tapedeck::db::sessions: \
                    src/db/sessions.rs:1036: 🧵 Session settler running";
        assert_eq!(target_of(real), Some("tapedeck::db::sessions"));
        let err = "2026-12-15T20:46:06Z ERROR ThreadId(04) tower_http::trace::on_failure: x";
        assert_eq!(target_of(err), Some("tower_http::trace::on_failure"));
        assert_eq!(target_of("    at some::frame"), None);
        assert_eq!(target_of("2026-12-15T20:46:06Z  INFO ThreadId(01) no target here"), None);
    }

    /// The exit code has to be non-zero or the restart button is an off switch:
    /// the unit is `Restart=on-failure`, and a clean exit is not a failure.
    #[test]
    fn the_restart_exit_code_is_a_failure_so_systemd_brings_it_back() {
        assert_ne!(RESTART_EXIT_CODE, 0);
    }
}
