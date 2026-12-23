//! Listen import: ListenBrainz / Last.fm public history + file upload.
//!
//! Jobs run as detached tokio tasks. Live progress is tracked in an in-memory
//! registry (for the polling `/jobs/:id` endpoint), while each job is also
//! persisted to `import_jobs` at start and updated on completion — so history
//! survives restarts and an interrupted job is recorded (marked `interrupted`
//! on the next startup) rather than lost.

use crate::logging::OrWarn;
use crate::server::JsonObject;
use axum::{
    extract::{Multipart, Path, State},
    http::StatusCode,
    response::{IntoResponse, Json},
    routing::{get, post},
    Router,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::sleep;
use tracing::warn;

use super::auth::{AuthUser, ReadAuth};
use super::models::ErrorResponse;
use super::AppState;
use crate::db::{Database, ImportOutcome};
use crate::models::{ImportProvenance, Play};
use crate::openapi::{BadRequest, Forbidden, NotFound, Unauthorized};
use utoipa::ToSchema;

/// The id to poll `/api/v1/import/jobs/{job_id}` with.
#[derive(Serialize, ToSchema)]
pub struct ImportStarted {
    pub job_id: String,
}

#[derive(Serialize, ToSchema)]
pub struct ImportJobs {
    /// Still running.
    pub jobs: Vec<ImportJob>,
}

#[derive(Serialize, ToSchema)]
pub struct ImportHistory {
    /// The last fifty, newest first.
    pub imports: Vec<PastImport>,
}

#[derive(Serialize, ToSchema)]
pub struct PastImport {
    /// `listenbrainz`, `lastfm` or `file`.
    pub source: String,
    /// Started, Unix seconds.
    pub date: i64,
    /// New rows actually inserted.
    pub count: i64,
    /// `done`, `error`, or `interrupted` — a job the server restarted under.
    pub status: String,
}

/// An export or log file, sniffed by content rather than by name.
#[derive(ToSchema)]
#[allow(dead_code)] // describes a multipart body; never constructed
pub struct ImportUpload {
    #[schema(value_type = String, format = Binary)]
    pub file: Vec<u8>,
    /// IANA region. Required for a Rockbox log whose header says
    /// `#TZ/UNKNOWN`; anything that is not a zone is a 400.
    #[schema(example = "Europe/Berlin")]
    pub timezone: Option<String>,
    /// For an Apple Music or Google Takeout export: the groups to import, by
    /// the ids `/import/file/preview` gave, comma separated. Left out, the
    /// ones it marks `included`.
    #[schema(
        example = "plays,videos",
        pattern = r"^\s*(plays|videos|daily|music)?\s*(,\s*(plays|videos|daily|music)?\s*)*$"
    )]
    pub include: Option<String>,
}

pub type ImportRegistry = Arc<Mutex<HashMap<String, ImportJob>>>;

/// One import's progress.
#[derive(Clone, Serialize, ToSchema)]
pub struct ImportJob {
    pub job_id: String,
    #[serde(skip)]
    pub user_id: i64, // owner (not serialized to clients)
    #[serde(skip)]
    pub db_id: i64, // row in import_jobs (persisted for durable history)
    /// `listenbrainz`, `lastfm` or `file`.
    pub source: String,
    /// `running`, `done` or `error`.
    pub state: String,
    /// Listens read from the source, before dedup.
    pub fetched: usize,
    /// New rows actually inserted.
    pub imported: usize,
    /// Listens already held that the incoming copy taught something to — an
    /// MBID, a duration, a cover-art id, a track number. Fields that are
    /// **blank** are filled from a duplicate; fields already populated are
    /// never touched. Counted apart from `imported` because a re-import of a
    /// history you already hold correctly inserts nothing, and `imported: 0`
    /// alone reads as though the job did nothing at all.
    pub enriched: usize,
    /// A known upper bound, when the source reports one.
    pub total: Option<usize>,
    /// Human-readable progress; the error detail when `state` is `error`.
    pub status: String,
    /// Started, Unix seconds.
    pub date: i64,
    #[serde(skip)]
    pub finished_at: Option<i64>, // set by `persist_job`; when pruning may drop it
}

/// How long a finished job stays in the live registry: enough for a page
/// polling it to read how it ended. Its record is in `import_jobs` for good.
const FINISHED_KEEP_SECS: i64 = 3600;

/// Drop finished jobs nobody will poll again (#78). The registry is only the
/// live progress; without this every import ever run stayed in memory.
fn prune(jobs: &mut HashMap<String, ImportJob>, now: i64) {
    jobs.retain(|_, j| j.finished_at.is_none_or(|at| now - at < FINISHED_KEEP_SECS));
}

fn job_id() -> String {
    use rand::Rng;
    hex::encode(rand::rng().random::<[u8; 8]>())
}

pub(super) fn update<F: FnOnce(&mut ImportJob)>(reg: &ImportRegistry, id: &str, f: F) {
    if let Ok(mut m) = reg.lock() {
        if let Some(j) = m.get_mut(id) {
            f(j);
        }
    }
}

/// Register a fresh running job (persisted to the DB at start) and return its id.
pub(super) async fn start(
    reg: &ImportRegistry,
    db: &Database,
    source: &str,
    user_id: i64,
) -> String {
    let id = job_id();
    let db_id = db
        .create_import_job(user_id, source)
        .await
        .or_warn("start: create_import_job")
        .unwrap_or(0);
    let job = ImportJob {
        job_id: id.clone(),
        user_id,
        db_id,
        source: source.into(),
        state: "running".into(),
        fetched: 0,
        imported: 0,
        enriched: 0,
        total: None,
        status: "started".into(),
        date: chrono_now(),
        finished_at: None,
    };
    if let Ok(mut m) = reg.lock() {
        prune(&mut m, chrono_now());
        m.insert(id.clone(), job);
    }
    id
}

/// After a job finishes, update its persisted row so history survives restarts
/// (the live registry stays in-memory for progress).
pub(super) async fn persist_job(reg: &ImportRegistry, id: &str, db: &Database) {
    let job = reg.lock().ok().and_then(|mut m| {
        let j = m.get_mut(id)?;
        j.finished_at = Some(chrono_now());
        Some(j.clone())
    });
    if let Some(j) = job {
        let _ = db
            .finish_import_job(j.db_id, &j.state, j.fetched as i64, j.imported as i64, &j.status)
            .await;
    }
}

/// What a finished job says it did.
///
/// Enrichment is reported *beside* the insert count rather than folded into it:
/// re-importing a history you already hold correctly inserts nothing, and
/// "Imported 0 new listens" read as though the whole job had been pointless
/// when it had in fact filled in MBIDs, durations and cover ids on hundreds of
/// rows. Silent when nothing was enriched, so an ordinary first import reads
/// exactly as it did before.
pub(super) fn imported_line(imported: usize, enriched: usize, whence: &str) -> String {
    let mut out = format!("Imported {imported} new listen{}", if imported == 1 { "" } else { "s" });
    if !whence.is_empty() {
        out.push_str(whence);
    }
    if enriched > 0 {
        out.push_str(&format!(
            "; filled in metadata on {enriched} listen{} already held",
            if enriched == 1 { "" } else { "s" }
        ));
    }
    out
}

fn chrono_now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64
}

/// Stable per-listen key so re-imports dedupe on the exact-match path too
/// (`db.import_listen` also does a ±10min fuzzy check as a backstop).
fn source_id(ts: i64, artist: &str, title: &str) -> String {
    let digest = md5::compute(format!("{artist}\u{1}{title}"));
    format!("{ts}-{:x}", digest)
}

fn play(
    ts: i64,
    title: String,
    artist: String,
    album: Option<String>,
    mbid: Option<String>,
) -> Play {
    Play {
        source_id: source_id(ts, &artist, &title),
        source_name: "import".into(),
        title,
        artist,
        album,
        timestamp: ts.max(0) as u64,
        duration: None,
        track_number: None,
        mbid_recording: mbid,
        mbid_release: None,
        mbid_artist: None,
        artists: None,
        mbid_release_group: None,
        mbid_release_track: None,
        mbid_work: None,
        mbid_album_artist: None,
        album_artist: None,
        caa_id: None,
        caa_release_mbid: None,
        isrc: None,
        heard: Default::default(),
    }
}

// ── Request bodies ──

#[derive(Deserialize, ToSchema)]
pub struct ServiceImport {
    /// The account to import from.
    pub username: String,
    /// ListenBrainz only: a user token, which lets a private history be read.
    #[serde(default)]
    pub token: Option<String>,
}

// ════════════════════════════════════════════════════════════
//  Endpoints
// ════════════════════════════════════════════════════════════

/// Import from a ListenBrainz account.
///
/// Session-only. Paced deliberately: a 30s timeout, exponential backoff on
/// network errors and 5xx, `429` honoured via `X-RateLimit-Reset-In`, and
/// 400ms between pages. **Do not remove the inter-page sleep to speed this
/// up** — hammering is what broke it at ~80k listens.
#[utoipa::path(
    post,
    path = "/api/v1/import/listenbrainz",
    tag = "Import & export",
    request_body = ServiceImport,
    responses(
        (status = 202, description = "Job started; poll it.", body = ImportStarted),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
    )
)]
async fn import_listenbrainz(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    JsonObject(body): JsonObject<ServiceImport>,
) -> impl IntoResponse {
    let id = start(&state.imports, &state.db, "listenbrainz", user.user_id).await;
    let (reg, db, uid) = (state.imports.clone(), state.db.clone(), user.user_id);
    let ret = id.clone();
    tokio::spawn(async move {
        if let Err(e) =
            run_listenbrainz(&reg, &id, &db, uid, &body.username, body.token.as_deref()).await
        {
            update(&reg, &id, |j| {
                j.state = "error".into();
                j.status = e;
            });
        }
        persist_job(&reg, &id, &db).await;
        db.refresh_plan_stats().await;
    });
    (StatusCode::ACCEPTED, Json(ImportStarted { job_id: ret })).into_response()
}

/// Import from a Last.fm account.
///
/// Session-only.
#[utoipa::path(
    post,
    path = "/api/v1/import/lastfm",
    tag = "Import & export",
    request_body = ServiceImport,
    responses(
        (status = 202, description = "Job started; poll it.", body = ImportStarted),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
    )
)]
async fn import_lastfm(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    JsonObject(body): JsonObject<ServiceImport>,
) -> impl IntoResponse {
    if crate::sinks::lastfm::api_key().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(ErrorResponse {
                code: 400,
                error: "Last.fm import requires LASTFM_API_KEY to be configured".into(),
            }),
        )
            .into_response();
    }
    let id = start(&state.imports, &state.db, "lastfm", user.user_id).await;
    let (reg, db, uid, key) = (
        state.imports.clone(),
        state.db.clone(),
        user.user_id,
        crate::sinks::lastfm::api_key().to_string(),
    );
    let ret = id.clone();
    tokio::spawn(async move {
        if let Err(e) = run_lastfm(&reg, &id, &db, uid, &body.username, &key).await {
            update(&reg, &id, |j| {
                j.state = "error".into();
                j.status = e;
            });
        }
        persist_job(&reg, &id, &db).await;
        db.refresh_plan_stats().await;
    });
    (StatusCode::ACCEPTED, Json(ImportStarted { job_id: ret })).into_response()
}

/// What was sent: the files, and how to read them.
pub(super) struct Upload {
    pub files: Vec<(String, Vec<u8>)>,
    pub timezone: Option<String>,
    pub include: Option<Vec<String>>,
}

pub(super) async fn read_upload(multipart: &mut Multipart) -> Result<Upload, String> {
    let mut up = Upload { files: Vec::new(), timezone: None, include: None };
    while let Ok(Some(field)) = multipart.next_field().await {
        match field.name().unwrap_or("") {
            // Rockbox logs whose header says `#TZ/UNKNOWN` carry local-clock
            // timestamps, so the client sends the device's timezone too.
            "timezone" => {
                // Checked here rather than when the log is read: a zone that
                // is not one used to start the import and be ignored, so a
                // `#TZ/UNKNOWN` log landed at the wrong hours (#91).
                let text = field.text().await.unwrap_or_default();
                let text = text.trim();
                if text.is_empty() {
                    continue;
                }
                if text.parse::<chrono_tz::Tz>().is_err() {
                    return Err("timezone must be an IANA zone, such as Europe/Berlin".into());
                }
                up.timezone = Some(text.to_string());
            }
            "include" => {
                let text = field.text().await.unwrap_or_default();
                let ids: Vec<String> = text
                    .split(',')
                    .map(|g| g.trim().to_string())
                    .filter(|g| !g.is_empty())
                    .collect();
                if let Some(odd) =
                    ids.iter().find(|g| !crate::exports::GROUPS.contains(&g.as_str()))
                {
                    return Err(format!("There is no group \"{odd}\" to include"));
                }
                up.include = Some(ids);
            }
            // A file under another name is still a file (`curl -F log=@…`); a
            // text field nobody knows is not one.
            part if part == "file" || field.file_name().is_some() => {
                let name = field.file_name().unwrap_or("").to_string();
                let bytes = field.bytes().await.map_err(|e| format!("Unreadable upload: {e}"))?;
                up.files.push((name, Vec::from(bytes)));
            }
            _ => {}
        }
    }
    if up.files.is_empty() {
        return Err("No file field in multipart body".into());
    }
    Ok(up)
}

/// Whichever kind of history the upload is.
async fn run_upload(
    reg: &ImportRegistry,
    id: &str,
    db: &Database,
    mb: &crate::musicbrainz::MusicBrainzClient,
    uid: i64,
    upload: Upload,
) -> Result<(), String> {
    let (upload, found) = super::exports::recognise(upload).await?;
    if let Some(found) = found {
        return super::exports::run(reg, id, db, mb, uid, found, upload.include.as_deref()).await;
    }
    let Upload { files, timezone, .. } = upload;
    let Ok([(name, bytes)]) = <[_; 1]>::try_from(files) else {
        return Err("Several files at once only work for an Apple Music or Google Takeout \
                    export. Import these one at a time."
            .into());
    };
    run_file(reg, id, db, uid, bytes, &name, timezone.as_deref()).await
}

/// Import a file.
///
/// Session-only. Sniffs the **content**, not the filename — people rename
/// downloads. Accepts a ListenBrainz export zip (JSONL, and its
/// `feedback.jsonl` becomes loves), a Spotify Extended Streaming History
/// zip, a CSV, a Rockbox `.scrobbler.log`, Apple's "Apple Media Services
/// information" copy, or a Google Takeout holding the YouTube history. The
/// last two may be sent as several files in one request, and
/// `/import/file/preview` says what they hold first. An Apple export does not
/// say who made a song: those MusicBrainz can't settle wait under
/// `/import/unnamed`.
///
/// A ListenBrainz export carries a full `mbid_mapping`, so those listens
/// skip MusicBrainz enrichment *and* the artwork chain — for a 20k history
/// that is the difference between free and a week of rate-limited lookups.
/// A Spotify export carries no MusicBrainz identifiers at all, so the
/// opposite is true and every distinct track needs a lookup afterwards.
///
/// **A Spotify export's `ts` is when the track stopped**, not when it
/// started, so it is corrected on the way in; each play is filed as a
/// listen or a skip on the same half-the-track threshold the live sources
/// use, rather than on Spotify's own `skipped` field, which records
/// something else. Podcast episodes and audiobook chapters are dropped.
/// Those listens keep `spotify_track_id` and land with `source_name`
/// `spotify`.
///
/// **Rockbox `#TZ/UNKNOWN` is refused, not guessed.** DAPs often have no
/// time sync, so their timestamps are local wall-clock seconds; assuming
/// the server's zone would shift a whole device's history by the offset,
/// unrecoverably. Supply `timezone` in that case.
///
/// Imports land as `imported` and are **never forwarded**.
#[utoipa::path(
    post,
    path = "/api/v1/import/file",
    tag = "Import & export",
    request_body(content = ImportUpload, content_type = "multipart/form-data"),
    responses(
        (status = 202, description = "Job started; poll it.", body = ImportStarted),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
    )
)]
async fn import_file(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    mut multipart: Multipart,
) -> impl IntoResponse {
    let upload = match read_upload(&mut multipart).await {
        Ok(u) => u,
        Err(e) => return super::bad_input(e),
    };

    let id = start(&state.imports, &state.db, "file", user.user_id).await;
    let (reg, db, uid) = (state.imports.clone(), state.db.clone(), user.user_id);
    let mb = state.mb_client.clone();
    let ret = id.clone();
    tokio::spawn(async move {
        if let Err(e) = run_upload(&reg, &id, &db, &mb, uid, upload).await {
            update(&reg, &id, |j| {
                j.state = "error".into();
                j.status = e;
            });
        }
        persist_job(&reg, &id, &db).await;
        db.refresh_plan_stats().await;
    });
    (StatusCode::ACCEPTED, Json(ImportStarted { job_id: ret })).into_response()
}

/// One job's progress.
///
/// Takes a session, or a token with `read`: what a client polls after
/// `/import/archive`.
#[utoipa::path(
    get,
    path = "/api/v1/import/jobs/{job_id}",
    tag = "Import & export",
    params(("job_id" = String, Path)),
    responses(
        (status = 200, description = "OK.", body = ImportJob),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
        (status = 404, response = NotFound),
    ),
    security(("apiToken" = ["read"]), ("sessionCookie" = [])),
)]
async fn job_status(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
    Path(job): Path<String>,
) -> impl IntoResponse {
    let found = state
        .imports
        .lock()
        .ok()
        .and_then(|m| m.get(&job).cloned())
        .filter(|j| j.user_id == user.user_id);
    match found {
        Some(j) => (StatusCode::OK, Json(j)).into_response(),
        None => {
            (StatusCode::NOT_FOUND, Json(ErrorResponse { code: 404, error: "Unknown job".into() }))
                .into_response()
        }
    }
}

// GET /api/v1/import/jobs — the caller's jobs that are still running.
//
// The import page only learned a job id from the response to the POST that
// started it, so navigating away and back lost the progress bar while the job
// carried on in the background. This lets the page find its own work again.
/// Jobs running right now.
///
/// Session-only. Live progress is an **in-memory** registry, so in-flight
/// jobs are lost on restart (the import aborts with them). Finished jobs
/// are persisted — see `/api/v1/import/history`.
#[utoipa::path(
    get,
    path = "/api/v1/import/jobs",
    tag = "Import & export",
    responses(
        (status = 200, description = "OK.", body = ImportJobs),
        (status = 401, response = Unauthorized),
    )
)]
async fn active_jobs(State(state): State<Arc<AppState>>, user: AuthUser) -> impl IntoResponse {
    let jobs: Vec<ImportJob> = state
        .imports
        .lock()
        .ok()
        .map(|m| {
            m.values()
                .filter(|j| j.user_id == user.user_id && j.state == "running")
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    (StatusCode::OK, Json(ImportJobs { jobs })).into_response()
}

/// Finished import jobs.
///
/// Session-only. Persisted, so this survives restarts.
#[utoipa::path(
    get,
    path = "/api/v1/import/history",
    tag = "Import & export",
    responses(
        (status = 200, description = "OK.", body = ImportHistory),
        (status = 401, response = Unauthorized),
    )
)]
async fn import_history(State(state): State<Arc<AppState>>, user: AuthUser) -> impl IntoResponse {
    match state.db.list_imports(user.user_id).await {
        Ok(rows) => {
            let imports = rows
                .into_iter()
                .map(|r| PastImport {
                    source: r.source,
                    date: r.created_at,
                    count: r.imported,
                    status: r.state,
                })
                .collect();
            (StatusCode::OK, Json(ImportHistory { imports })).into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { code: 500, error: e.to_string() }),
        )
            .into_response(),
    }
}

// ════════════════════════════════════════════════════════════
//  Workers
// ════════════════════════════════════════════════════════════

/// One page of listens, retried through the failures a long walk actually hits.
///
/// A 260k-listen history is ~2,600 requests, and around the 800th ListenBrainz
/// starts closing connections on us — the import died at roughly 80k listens,
/// twice, on two accounts. There was nothing wrong with the paging: the first
/// read timeout propagated straight out and killed the job.
///
/// So: an explicit timeout (the default client has none, so a hung socket hangs
/// forever), exponential backoff on network errors and 5xx, and 429 handled via
/// `X-RateLimit-Reset-In` rather than a guess.
async fn lb_get_page(
    client: &reqwest::Client,
    url: &str,
    token: Option<&str>,
    reg: &ImportRegistry,
    id: &str,
) -> Result<serde_json::Value, String> {
    const MAX_ATTEMPTS: u32 = 6;
    let mut attempt = 0u32;

    loop {
        attempt += 1;
        let mut req = client.get(url).header("User-Agent", "tapedeck-import");
        if let Some(t) = token.filter(|t| !t.is_empty()) {
            req = req.header("Authorization", format!("Token {t}"));
        }

        let resp = match req.send().await {
            Ok(r) => r,
            Err(e) => {
                if attempt >= MAX_ATTEMPTS {
                    return Err(format!("giving up after {attempt} attempts: {e}"));
                }
                let wait = (1u64 << attempt).min(60);
                warn!("Import: {} — retrying in {}s (attempt {})", e, wait, attempt);
                update(reg, id, |j| {
                    j.status = format!("Network hiccup, retrying in {wait}s…");
                });
                sleep(Duration::from_secs(wait)).await;
                continue;
            }
        };

        // Rate limited: the service tells us exactly how long to wait.
        if resp.status().as_u16() == 429 {
            let wait = resp
                .headers()
                .get("X-RateLimit-Reset-In")
                .and_then(|h| h.to_str().ok())
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(5)
                + 1;
            update(reg, id, |j| j.status = format!("Rate limited, waiting {wait}s…"));
            sleep(Duration::from_secs(wait)).await;
            continue;
        }

        if resp.status().is_server_error() {
            if attempt >= MAX_ATTEMPTS {
                return Err(format!("ListenBrainz returned {}", resp.status()));
            }
            let wait = (1u64 << attempt).min(60);
            update(reg, id, |j| j.status = format!("ListenBrainz busy, retrying in {wait}s…"));
            sleep(Duration::from_secs(wait)).await;
            continue;
        }

        if !resp.status().is_success() {
            return Err(format!("ListenBrainz returned {}", resp.status()));
        }

        // Stay ahead of the limit rather than waiting to be told off — the
        // headers are on every response, so this costs nothing.
        let remaining = resp
            .headers()
            .get("X-RateLimit-Remaining")
            .and_then(|h| h.to_str().ok())
            .and_then(|s| s.parse::<i64>().ok());
        let reset_in = resp
            .headers()
            .get("X-RateLimit-Reset-In")
            .and_then(|h| h.to_str().ok())
            .and_then(|s| s.parse::<u64>().ok());

        let body = resp.json::<serde_json::Value>().await.map_err(|e| e.to_string())?;

        if remaining.is_some_and(|r| r < 3) {
            sleep(Duration::from_secs(reset_in.unwrap_or(1) + 1)).await;
        }
        return Ok(body);
    }
}

/// Page https://api.listenbrainz.org public listens newest→oldest via max_ts.
async fn run_listenbrainz(
    reg: &ImportRegistry,
    id: &str,
    db: &Database,
    uid: i64,
    username: &str,
    token: Option<&str>,
) -> Result<(), String> {
    // The default client has *no* timeout: a stalled read would hang the job
    // forever with no way to tell it from slow progress.
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .connect_timeout(Duration::from_secs(10))
        .build()
        .map_err(|e| e.to_string())?;
    let mut max_ts = chrono_now();
    let mut pages = 0u32;
    let mut claimed = HashSet::new();
    loop {
        let url = format!(
            "https://api.listenbrainz.org/1/user/{}/listens?count=100&max_ts={}",
            urlencoding::encode(username),
            max_ts,
        );
        let v = lb_get_page(&client, &url, token, reg, id).await?;
        let listens = v["payload"]["listens"].as_array().cloned().unwrap_or_default();
        if listens.is_empty() {
            break;
        }
        pages += 1;

        let mut min_ts = max_ts;
        for l in &listens {
            let ts = l["listened_at"].as_i64().unwrap_or(0);
            if ts > 0 && ts < min_ts {
                min_ts = ts;
            }
            // The same reading as the archive: the API serves the same listen
            // objects, Spotify relays and all, and this path used to keep only
            // the names and a recording id.
            let Some(listen) = listen_to_play(l) else { continue };
            let outcome = import_one(db, uid, &listen, &mut claimed).await?;
            update(reg, id, |j| count(j, outcome, listen.skipped));
        }
        if listens.len() < 100 || min_ts >= max_ts {
            break;
        }
        max_ts = min_ts - 1;

        update(reg, id, |j| {
            j.status = format!("Fetched {} listens ({} pages)…", j.fetched, pages);
        });
        // Deliberate pacing. Without it a 260k history is 2,600 back-to-back
        // requests, which is what got the connection closed on us in the first
        // place; the wall-clock cost is ~17 minutes of waiting across an import
        // that already takes far longer than that.
        sleep(Duration::from_millis(400)).await;
    }
    update(reg, id, |j| {
        j.state = "done".into();
        j.status = imported_line(j.imported, j.enriched, "");
    });
    Ok(())
}

/// Page Last.fm user.getRecentTracks (public scrobbles).
async fn run_lastfm(
    reg: &ImportRegistry,
    id: &str,
    db: &Database,
    uid: i64,
    username: &str,
    api_key: &str,
) -> Result<(), String> {
    // The same timeouts as run_listenbrainz, for the same reason: the default
    // client has none, and a stalled page would hang the job forever.
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .connect_timeout(Duration::from_secs(10))
        .build()
        .map_err(|e| e.to_string())?;
    let mut page = 1u32;
    loop {
        let url = format!(
            "https://ws.audioscrobbler.com/2.0/?method=user.getrecenttracks&user={}&api_key={}&format=json&limit=200&page={}",
            urlencoding::encode(username), api_key, page,
        );
        let resp = client
            .get(&url)
            .header("User-Agent", "tapedeck-import")
            .send()
            .await
            .map_err(|e| e.to_string())?;
        let status = resp.status();
        let v: serde_json::Value = match resp.json().await {
            Ok(v) => v,
            Err(_) if !status.is_success() => return Err(format!("Last.fm returned {status}")),
            Err(e) => return Err(e.to_string()),
        };
        // The refusal before the status: a 403 with error 33 is "this key
        // needs Pro", which the import screen can say (#85).
        if let Some(msg) = crate::sinks::lastfm::refusal(&v) {
            return Err(msg);
        }
        if !status.is_success() {
            return Err(format!("Last.fm returned {status}"));
        }

        let rt = &v["recenttracks"];
        let total_pages: u32 =
            rt["@attr"]["totalPages"].as_str().and_then(|s| s.parse().ok()).unwrap_or(1);
        if let Some(t) = rt["@attr"]["total"].as_str().and_then(|s| s.parse::<usize>().ok()) {
            update(reg, id, |j| j.total = Some(t));
        }
        let tracks = rt["track"].as_array().cloned().unwrap_or_default();
        for t in &tracks {
            // Skip the "now playing" row (no date, @attr.nowplaying=true).
            let Some(ts) = t["date"]["uts"].as_str().and_then(|s| s.parse::<i64>().ok()) else {
                continue;
            };
            let title = t["name"].as_str().unwrap_or("").to_string();
            let artist = t["artist"]["#text"]
                .as_str()
                .or(t["artist"]["name"].as_str())
                .unwrap_or("")
                .to_string();
            if title.is_empty() || artist.is_empty() {
                continue;
            }
            let album = t["album"]["#text"].as_str().filter(|s| !s.is_empty()).map(str::to_string);
            let id_of = |v: &serde_json::Value| {
                v.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
            };
            let mbid = id_of(&t["mbid"]);
            let mut p = play(ts, title, artist, album, mbid);
            // Last.fm hands back the artist's and the album's MusicBrainz ids
            // beside the track's; they were read and dropped. The album id is a
            // release id.
            p.mbid_artist = id_of(&t["artist"]["mbid"]).map(|m| vec![m]);
            p.mbid_release = id_of(&t["album"]["mbid"]);
            let outcome = db.import_listen(uid, &p).await.map_err(|e| e.to_string())?;
            update(reg, id, |j| {
                j.fetched += 1;
                if outcome == ImportOutcome::Enriched {
                    j.enriched += 1;
                }
                if outcome == ImportOutcome::Inserted {
                    j.imported += 1;
                }
            });
        }
        if page >= total_pages {
            break;
        }
        page += 1;
    }
    update(reg, id, |j| {
        j.state = "done".into();
        j.status = imported_line(j.imported, j.enriched, "");
    });
    Ok(())
}

/// Parse an uploaded backup: a ListenBrainz or Spotify export (`.zip` or a
/// single `.json`/`.jsonl`), our own CSV, or a Rockbox `.scrobbler.log`.
async fn run_file(
    reg: &ImportRegistry,
    id: &str,
    db: &Database,
    uid: i64,
    upload: impl AsRef<[u8]>,
    name: &str,
    device_tz: Option<&str>,
) -> Result<(), String> {
    let bytes = upload.as_ref();
    // Sniff the archive by its magic bytes rather than the filename: people
    // rename downloads, and a mislabelled `.json` that is really a zip should
    // still import rather than fail on the first byte.
    //
    // Two archive formats arrive here now, and they are told apart by what is
    // *inside* rather than by a second magic number — both are plain zips. A
    // Spotify export is unmistakable from its entry names alone, so that check
    // is cheap and needs no decompression.
    if bytes.starts_with(b"PK\x03\x04") {
        let names = zip_entry_names(bytes)?;
        if crate::spotify::looks_like_export(&names) {
            return run_spotify_archive(reg, id, db, uid, bytes).await;
        }
        return run_listenbrainz_archive(reg, id, db, uid, bytes).await;
    }

    let text = String::from_utf8_lossy(bytes);

    if crate::rockbox::looks_like_scrobbler_log(&text) {
        return run_scrobbler_log(reg, id, db, uid, &text, device_tz).await;
    }

    let is_csv =
        name.to_lowercase().ends_with(".csv") || (!text.trim_start().starts_with(['{', '[']));
    let listens: Vec<ImportedListen> = if is_csv {
        parse_csv(&text).into_iter().map(ImportedListen::from).collect()
    } else {
        parse_listens(&text)?
    };
    // Read: the file itself has no more to say, and can be large.
    drop(text);
    drop(upload);
    update(reg, id, |j| j.total = Some(listens.len()));
    let mut claimed = HashSet::new();
    let (mut skips, mut held) = (0usize, 0usize);
    // Each is let go once it is stored.
    for listen in listens {
        let outcome = import_one(db, uid, &listen, &mut claimed).await?;
        match outcome {
            ImportOutcome::Inserted if listen.skipped => skips += 1,
            ImportOutcome::Duplicate => held += 1,
            _ => {}
        }
        update(reg, id, |j| count(j, outcome, listen.skipped));
    }
    update(reg, id, |j| {
        j.state = "done".into();
        let mut parts = vec![imported_line(j.imported, j.enriched, "")];
        if skips > 0 {
            parts.push(format!("{skips} skips recorded"));
        }
        parts.extend(held_part(held));
        j.status = parts.join(" · ");
    });
    Ok(())
}

/// The entry names of a zip, without decompressing anything.
///
/// Used only to decide which archive parser to route to — the central directory
/// carries the names, so this reads no member bodies.
fn zip_entry_names(bytes: &[u8]) -> Result<Vec<String>, String> {
    let reader = std::io::Cursor::new(bytes);
    let zip = zip::ZipArchive::new(reader).map_err(|e| format!("Unreadable zip: {e}"))?;
    // Since zip 9 a name is a `Result`: one whose local header disagrees with
    // the central directory is an error rather than trusted (CVE-2026-115905,
    // td-security#7). Such an entry is not a file this import knows.
    Ok(zip.file_names().filter_map(|n| n.ok().map(|n| n.into_owned())).collect())
}

/// A Spotify "Extended Streaming History" archive.
///
/// Everything that makes this format treacherous — `ts` being an *end* time,
/// the track-length table hiding in the `trackdone` rows, Spotify's `skipped`
/// meaning something other than ours — lives in `crate::spotify`, which is pure
/// and tested. This half does the walking and the inserting.
///
/// The opposite of the ListenBrainz archive in one respect worth knowing: those
/// listens arrive with MBIDs and cover art and cost nothing afterwards, while
/// these carry no MusicBrainz identifiers at all, so every distinct track here
/// is a rate-limited lookup for the enrichment backfill to work through later.
async fn run_spotify_archive(
    reg: &ImportRegistry,
    id: &str,
    db: &Database,
    uid: i64,
    bytes: &[u8],
) -> Result<(), String> {
    use std::io::Read;

    let reader = std::io::Cursor::new(bytes);
    let mut zip = zip::ZipArchive::new(reader).map_err(|e| format!("Unreadable zip: {e}"))?;

    // Read every history file before parsing any of it: the duration table is
    // built across the whole export, so a track played to the end once in 2023
    // gives its length to a truncated play of it in 2025.
    let mut files: Vec<String> = Vec::new();
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).map_err(|e| format!("Unreadable zip entry: {e}"))?;
        if !entry.is_file() {
            continue;
        }
        // An entry whose name zip 9 refuses to reconcile is skipped, like
        // any other file this import does not know.
        let Ok(path) = entry.name().map(|n| n.into_owned()) else { continue };
        // macOS zips carry a __MACOSX shadow tree of AppleDouble files.
        if path.starts_with("__MACOSX/") || path.contains("/.") || path.starts_with('.') {
            continue;
        }
        if !crate::spotify::is_history_file(&path) {
            continue;
        }
        let mut text = String::new();
        entry.read_to_string(&mut text).map_err(|e| format!("Could not read {path}: {e}"))?;
        files.push(text);
    }

    update(reg, id, |j| j.status = "Reading the export…".into());
    let parsed = crate::spotify::parse(&files);

    import_spotify(reg, id, db, uid, &parsed).await
}

/// The inserting half, shared with `import_archive`: whoever read the export,
/// the plays land under the same keys and judged by the same rule.
pub(super) async fn import_spotify(
    reg: &ImportRegistry,
    id: &str,
    db: &Database,
    uid: i64,
    parsed: &crate::spotify::Parsed,
) -> Result<(), String> {
    if parsed.entries.is_empty() {
        return Err("No music listens found in that archive — is it a Spotify \
                    Extended Streaming History export?"
            .into());
    }

    update(reg, id, |j| j.total = Some(parsed.entries.len()));

    let (mut skips, mut held) = (0usize, 0usize);
    let mut claimed = HashSet::new();
    for e in &parsed.entries {
        let (p, provenance) = spotify_listen(e);
        let outcome = db
            .import_listen_in_run(uid, &p, e.skipped, provenance, &mut claimed)
            .await
            .map_err(|e| e.to_string())?;
        let inserted = outcome == ImportOutcome::Inserted;
        if inserted && e.skipped {
            skips += 1;
        }
        if outcome == ImportOutcome::Duplicate {
            held += 1;
        }
        update(reg, id, |j| {
            j.fetched += 1;
            if outcome == ImportOutcome::Enriched {
                j.enriched += 1;
            }
            // Skips are stored but are not listens, so they don't inflate the
            // count — same rule as the Rockbox path.
            if inserted && !e.skipped {
                j.imported += 1;
            }
        });
    }

    let (non_music, duplicates, malformed) =
        (parsed.non_music, parsed.duplicates, parsed.malformed);
    update(reg, id, |j| {
        j.state = "done".into();
        let mut parts = vec![imported_line(j.imported, j.enriched, " from Spotify")];
        if skips > 0 {
            parts.push(format!("{skips} skips recorded"));
        }
        parts.extend(held_part(held));
        if non_music > 0 {
            parts.push(format!("{non_music} podcast/audiobook plays ignored"));
        }
        if duplicates > 0 {
            parts.push(format!("{duplicates} duplicate rows collapsed"));
        }
        if malformed > 0 {
            parts.push(format!("{malformed} unreadable rows ignored"));
        }
        j.status = parts.join(" · ");
    });
    Ok(())
}

/// A ListenBrainz "export your data" archive.
///
/// Shape (as of 2026): `user.json`, `feedback.jsonl`, and `listens/<year>/<month>.jsonl`
/// with one listen per line. Every `.jsonl` under `listens/` is read; anything
/// else in the archive is ignored, so a future export can add files without
/// breaking this.
///
/// The listens carry a full `mbid_mapping`, so this is the one import path where
/// recording/release/artist MBIDs and cover art come for free — those listens
/// never need a MusicBrainz lookup afterwards.
async fn run_listenbrainz_archive(
    reg: &ImportRegistry,
    id: &str,
    db: &Database,
    uid: i64,
    bytes: &[u8],
) -> Result<(), String> {
    use std::io::Read;

    let reader = std::io::Cursor::new(bytes);
    let mut zip = zip::ZipArchive::new(reader).map_err(|e| format!("Unreadable zip: {e}"))?;

    // Read everything first so `total` is known before the slow part starts —
    // an import with no upper bound shows a progress bar that never fills.
    let mut listens: Vec<ImportedListen> = Vec::new();
    let mut feedback = String::new();
    let mut listen_files = 0usize;
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).map_err(|e| format!("Unreadable zip entry: {e}"))?;
        if !entry.is_file() {
            continue;
        }
        // An entry whose name zip 9 refuses to reconcile is skipped, like
        // any other file this import does not know.
        let Ok(path) = entry.name().map(|n| n.into_owned()) else { continue };
        // macOS zips carry a __MACOSX shadow tree of AppleDouble files.
        if path.starts_with("__MACOSX/") || path.contains("/.") || path.starts_with('.') {
            continue;
        }
        let mut text = String::new();
        if path.ends_with("feedback.jsonl") {
            let _ = entry.read_to_string(&mut feedback);
            continue;
        }
        if !path.ends_with(".jsonl") && !path.ends_with(".json") {
            continue;
        }
        if path.ends_with("user.json") {
            continue;
        }
        entry.read_to_string(&mut text).map_err(|e| format!("Could not read {path}: {e}"))?;
        listen_files += 1;
        listens.extend(parse_listens(&text)?);
    }

    if listens.is_empty() {
        return Err("No listens found in that archive — is it a ListenBrainz export?".into());
    }

    // Oldest first, so an interrupted import leaves a contiguous history rather
    // than a hole in the middle.
    listens.sort_by_key(|l| l.play.timestamp);
    update(reg, id, |j| j.total = Some(listens.len()));

    let (mut skips, mut held) = (0usize, 0usize);
    let mut claimed = HashSet::new();
    for listen in listens {
        let outcome = import_one(db, uid, &listen, &mut claimed).await?;
        match outcome {
            ImportOutcome::Inserted if listen.skipped => skips += 1,
            ImportOutcome::Duplicate => held += 1,
            _ => {}
        }
        update(reg, id, |j| count(j, outcome, listen.skipped));
    }

    let loved = import_feedback(db, uid, &feedback).await;

    update(reg, id, |j| {
        j.state = "done".into();
        let mut parts = vec![imported_line(
            j.imported,
            j.enriched,
            &format!(" from {listen_files} file{}", if listen_files == 1 { "" } else { "s" }),
        )];
        if skips > 0 {
            parts.push(format!("{skips} skips recorded"));
        }
        parts.extend(held_part(held));
        if loved > 0 {
            parts.push(format!("{loved} loved tracks"));
        }
        j.status = parts.join(" · ");
    });
    Ok(())
}

/// Turn `feedback.jsonl` into loves.
///
/// The rows carry only a `recording_mbid` and a score, so the track has to be
/// matched against a listen we now hold to learn its title and artist. That's
/// why this runs *after* the listens are in. A love whose recording never
/// appears in the history is skipped rather than guessed at, and `score: -1`
/// (a "hate" on ListenBrainz) has no equivalent here, so it's ignored.
///
/// Never fails the import: the listens are the point, and losing a love is not
/// worth failing a 50,000-row import over.
pub(super) async fn import_feedback(db: &Database, uid: i64, jsonl: &str) -> usize {
    let mut loved = 0usize;
    for line in jsonl.lines().filter(|l| !l.trim().is_empty()) {
        let Ok(mut v) = serde_json::from_str::<serde_json::Value>(line) else { continue };
        crate::json_num::normalise_whole_numbers(&mut v);
        if v["score"].as_i64() != Some(1) {
            continue;
        }
        let Some(mbid) = v["recording_mbid"].as_str() else { continue };
        let Ok(Some((title, artist))) = db.track_by_recording_mbid(uid, mbid).await else {
            continue;
        };
        let Ok(entity) = db.upsert_entity("recording", &title, &artist, Some(mbid)).await else {
            continue;
        };
        if db.set_love(uid, entity, true).await.is_ok() {
            loved += 1;
        }
    }
    loved
}

/// Rockbox `.scrobbler.log`.
///
/// Refuses rather than guesses when the log declares `#TZ/UNKNOWN` and no
/// timezone was supplied: assuming the server's zone would silently shift a whole
/// device's history, and the original offset can't be recovered afterwards.
async fn run_scrobbler_log(
    reg: &ImportRegistry,
    id: &str,
    db: &Database,
    uid: i64,
    text: &str,
    device_tz: Option<&str>,
) -> Result<(), String> {
    use crate::rockbox::{parse, peek_timezone, LogTimezone};

    let tz = match (peek_timezone(text), device_tz) {
        (LogTimezone::Utc, _) => chrono_tz::UTC,
        (LogTimezone::Unknown, Some(name)) => name.parse::<chrono_tz::Tz>()
            .map_err(|_| format!("Unknown timezone: {name}"))?,
        (LogTimezone::Unknown, None) => return Err(
            "This log's header says #TZ/UNKNOWN, so its timestamps are in the player's              local time. Pick the timezone the device was set to and import again."
                .to_string()),
    };

    import_log(reg, id, db, uid, &parse(text, tz)).await
}

/// The inserting half, shared with `import_archive`.
pub(super) async fn import_log(
    reg: &ImportRegistry,
    id: &str,
    db: &Database,
    uid: i64,
    parsed: &crate::rockbox::ParsedLog,
) -> Result<(), String> {
    update(reg, id, |j| j.total = Some(parsed.entries.len()));

    let mut skips = 0usize;
    for e in &parsed.entries {
        let p = Play {
            source_id: source_id(e.timestamp, &e.artist, &e.title),
            source_name: "rockbox".into(),
            title: e.title.clone(),
            artist: e.artist.clone(),
            album: e.album.clone(),
            timestamp: e.timestamp.max(0) as u64,
            duration: e.duration,
            track_number: e.track_number,
            // Column 8 when the player wrote one — these skip MusicBrainz entirely.
            mbid_recording: e.mbid.clone(),
            mbid_release: None,
            mbid_artist: None,
            artists: None,
            mbid_release_group: None,
            mbid_release_track: None,
            mbid_work: None,
            mbid_album_artist: None,
            album_artist: None,
            caa_id: None,
            caa_release_mbid: None,
            isrc: None,
            heard: Default::default(),
        };
        let outcome =
            db.import_listen_flagged(uid, &p, e.skipped).await.map_err(|e| e.to_string())?;
        let inserted = outcome == ImportOutcome::Inserted;
        if inserted && e.skipped {
            skips += 1;
        }
        update(reg, id, |j| {
            j.fetched += 1;
            if outcome == ImportOutcome::Enriched {
                j.enriched += 1;
            }
            // Skips are stored but are not listens, so they don't inflate the count.
            if inserted && !e.skipped {
                j.imported += 1;
            }
        });
    }

    let client = parsed.client.clone().unwrap_or_else(|| "Rockbox".into());
    let malformed = parsed.malformed;
    update(reg, id, |j| {
        j.state = "done".into();
        let mut parts = vec![imported_line(j.imported, j.enriched, &format!(" from {client}"))];
        if skips > 0 {
            parts.push(format!("{skips} skips recorded"));
        }
        if malformed > 0 {
            parts.push(format!("{malformed} unreadable rows ignored"));
        }
        j.status = parts.join(" · ");
    });
    Ok(())
}

/// ListenBrainz listens as JSON or JSONL.
///
/// Accepts a top-level array, `{ "listens": [...] }`, or — which is what the
/// export archive actually contains — one JSON object per line. JSONL is
/// detected by the whole-document parse failing, so a file that is valid JSON is
/// never re-read line by line.
fn parse_listens(text: &str) -> Result<Vec<ImportedListen>, String> {
    if let Ok(doc) = serde_json::from_str::<Document>(text) {
        let mut v = match doc {
            Document::Listens(l) => return Ok(l),
            Document::Other(v) => v,
        };
        // Whole numbers a JavaScript exporter wrote as floats (#119).
        crate::json_num::normalise_whole_numbers(&mut v);
        // A month with exactly one listen in it is a single JSON object, which
        // parses whole and would otherwise be rejected for not being an array.
        if let Some(p) = listen_to_play(&v) {
            return Ok(vec![p]);
        }
        return Err("Expected a JSON array of listens or a { listens: [...] } object".into());
    }

    let mut out = Vec::new();
    let mut lines = 0usize;
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        lines += 1;
        if let Ok(mut v) = serde_json::from_str::<serde_json::Value>(line) {
            crate::json_num::normalise_whole_numbers(&mut v);
            if let Some(p) = listen_to_play(&v) {
                out.push(p);
            }
        }
    }
    if lines == 0 {
        return Err("Empty file".into());
    }
    if out.is_empty() {
        return Err("Not valid JSON, and no listens found reading it line by line".into());
    }
    Ok(out)
}

/// A history as one JSON document, read a listen at a time: the tree of a whole
/// file takes some ten times the file, and an import of 35,000 listens used to
/// hold two of them (#195).
enum Document {
    /// A top-level array, or the array under `listens` or, failing that,
    /// `scrobbles`.
    Listens(Vec<ImportedListen>),
    Other(serde_json::Value),
}

impl<'de> Deserialize<'de> for Document {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        serde::de::DeserializeSeed::deserialize(DocumentPart { top: true }, d)
    }
}

/// `top` is the document itself; otherwise a value under one of its keys.
struct DocumentPart {
    top: bool,
}

impl<'de> serde::de::DeserializeSeed<'de> for DocumentPart {
    type Value = Document;
    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> Result<Document, D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de> serde::de::Visitor<'de> for DocumentPart {
    type Value = Document;

    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("JSON")
    }

    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Document, A::Error> {
        let mut out = Vec::new();
        while let Some(mut v) = seq.next_element::<serde_json::Value>()? {
            crate::json_num::normalise_whole_numbers(&mut v);
            out.extend(listen_to_play(&v));
        }
        Ok(Document::Listens(out))
    }

    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Document, A::Error> {
        let mut rest = serde_json::Map::new();
        let (mut listens, mut scrobbles) = (None, None);
        while let Some(key) = map.next_key::<String>()? {
            let list = match key.as_str() {
                "listens" if self.top => &mut listens,
                "scrobbles" if self.top => &mut scrobbles,
                _ => {
                    rest.insert(key, map.next_value()?);
                    continue;
                }
            };
            match map.next_value_seed(DocumentPart { top: false })? {
                Document::Listens(l) => *list = Some(l),
                Document::Other(v) => {
                    rest.insert(key, v);
                }
            }
        }
        Ok(match listens.or(scrobbles) {
            Some(l) => Document::Listens(l),
            None => Document::Other(rest.into()),
        })
    }

    fn visit_unit<E>(self) -> Result<Document, E> {
        Ok(Document::Other(serde_json::Value::Null))
    }
    fn visit_bool<E>(self, v: bool) -> Result<Document, E> {
        Ok(Document::Other(v.into()))
    }
    fn visit_i64<E>(self, v: i64) -> Result<Document, E> {
        Ok(Document::Other(v.into()))
    }
    fn visit_u64<E>(self, v: u64) -> Result<Document, E> {
        Ok(Document::Other(v.into()))
    }
    fn visit_f64<E>(self, v: f64) -> Result<Document, E> {
        Ok(Document::Other(v.into()))
    }
    fn visit_str<E>(self, v: &str) -> Result<Document, E> {
        Ok(Document::Other(v.into()))
    }
}

/// One listen read out of a ListenBrainz-shaped document, with what the insert
/// needs beyond the `Play` itself.
pub(super) struct ImportedListen {
    pub(super) play: Play,
    /// What the listen said (`additional_info.skipped`), what a play-time with
    /// no track length implies (`imported_skip`), or — for a Spotify play
    /// relayed through ListenBrainz — Spotify's rule, recomputed; see
    /// `listen_to_play`.
    pub(super) skipped: bool,
    provenance: ImportProvenance,
}

impl From<Play> for ImportedListen {
    fn from(play: Play) -> Self {
        Self { play, skipped: false, provenance: ImportProvenance::default() }
    }
}

/// One listen of a run. `claimed` lives as long as the run does — see
/// `Database::import_listen_in_run`.
pub(super) async fn import_one(
    db: &Database,
    uid: i64,
    l: &ImportedListen,
    claimed: &mut HashSet<i64>,
) -> Result<ImportOutcome, String> {
    db.import_listen_in_run(uid, &l.play, l.skipped, l.provenance.clone(), claimed)
        .await
        .map_err(|e| e.to_string())
}

/// "N already held", for the plays that matched a listen held before and gave
/// it nothing new — so `fetched` reconciles against the summary line instead
/// of leaving a remainder that reads like data loss.
pub(super) fn held_part(held: usize) -> Option<String> {
    (held > 0).then(|| format!("{held} already held"))
}

/// Progress for one listen. Skips are stored but are not listens, so they
/// don't inflate the count — the rule the Spotify and Rockbox paths follow.
pub(super) fn count(j: &mut ImportJob, outcome: ImportOutcome, skipped: bool) {
    j.fetched += 1;
    if outcome == ImportOutcome::Enriched {
        j.enriched += 1;
    }
    if outcome == ImportOutcome::Inserted && !skipped {
        j.imported += 1;
    }
}

/// One listen object → an `ImportedListen`, keeping everything the export knows.
///
/// The archive's `mbid_mapping` is the whole reason this import is cheap:
/// recording/release/artist MBIDs and the cover-art ids come with it, so these
/// listens skip MusicBrainz enrichment *and* the artwork chain entirely. Losing
/// them would mean re-looking-up a decade of history one rate-limited request at
/// a time.
pub(super) fn listen_to_play(l: &serde_json::Value) -> Option<ImportedListen> {
    let ts = l["listened_at"].as_i64().or_else(|| l["timestamp"].as_i64())?;
    if !crate::db::is_listen_time(ts) {
        return None;
    }
    let tm = if l["track_metadata"].is_object() { &l["track_metadata"] } else { l };
    let title = tm["track_name"].as_str().or(tm["title"].as_str())?.to_string();
    let artist = tm["artist_name"].as_str().or(tm["artist"].as_str())?.to_string();
    if title.trim().is_empty() || artist.trim().is_empty() {
        return None;
    }
    let album = tm["release_name"].as_str().or(tm["album"].as_str()).map(str::to_string);

    let mapping = &tm["mbid_mapping"];
    // Tapedeck's own export keeps the bag as the JSON text it arrived as.
    let parsed_info;
    let info = match tm["additional_info"].as_str() {
        Some(text) => {
            parsed_info = serde_json::from_str(text).unwrap_or(serde_json::Value::Null);
            &parsed_info
        }
        None => &tm["additional_info"],
    };
    let str_of = |v: &serde_json::Value| {
        v.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
    };

    // The key is made from the names as written, before the credit below
    // rewrites the artist, so an archive re-imported over a history imported
    // before that existed still finds every row by `source_id`.
    let mut p = play(
        ts,
        title,
        artist,
        album,
        str_of(&mapping["recording_mbid"])
            .or_else(|| str_of(&tm["mbid_recording"]))
            .or_else(|| str_of(&info["recording_mbid"])),
    );
    // Every identifier the archive carries is kept, from the mapping first and
    // the client's own `additional_info` after it: a field nothing reads yet
    // is still the one lookup that never has to be made.
    // A list of ids: an array, or — in Tapedeck's own export, which writes the
    // column as stored — that array as JSON text.
    let ids = |v: &serde_json::Value| {
        let parsed;
        let v = match v.as_str() {
            Some(text) => {
                parsed = serde_json::from_str(text).unwrap_or(serde_json::Value::Null);
                &parsed
            }
            None => v,
        };
        v.as_array()
            .map(|a| a.iter().filter_map(|m| m.as_str().map(str::to_string)).collect::<Vec<_>>())
            .filter(|v: &Vec<String>| !v.is_empty())
    };
    // After the ListenBrainz places, each field's name in Tapedeck's own
    // export (`tm` is the listen itself there): restoring a backup must not
    // lose what the backup holds (#132).
    p.mbid_release = str_of(&mapping["release_mbid"])
        .or_else(|| str_of(&info["release_mbid"]))
        .or_else(|| str_of(&tm["mbid_release"]));
    p.mbid_release_group = str_of(&mapping["release_group_mbid"])
        .or_else(|| str_of(&info["release_group_mbid"]))
        .or_else(|| str_of(&tm["mbid_release_group"]));
    // ListenBrainz calls the release-track id `track_mbid`.
    p.mbid_release_track = str_of(&info["track_mbid"])
        .or_else(|| str_of(&info["release_track_mbid"]))
        .or_else(|| str_of(&tm["mbid_release_track"]));
    p.mbid_work = ids(&info["work_mbids"])
        .and_then(|w| w.into_iter().next())
        .or_else(|| str_of(&info["work_mbid"]))
        .or_else(|| str_of(&tm["mbid_work"]));
    p.mbid_artist = ids(&mapping["artist_mbids"])
        .or_else(|| ids(&info["artist_mbids"]))
        .or_else(|| ids(&tm["mbid_artist"]));
    p.mbid_album_artist = ids(&info["album_artist_mbids"])
        .or_else(|| ids(&info["release_artist_mbids"]))
        .or_else(|| ids(&tm["mbid_album_artist"]));
    p.isrc = str_of(&info["isrc"]).or_else(|| str_of(&tm["isrc"])).map(|s| s.to_uppercase());
    p.album_artist = str_of(&info["release_artist_name"])
        .or_else(|| str_of(&tm["release_artist_name"]))
        .or_else(|| str_of(&tm["album_artist"]))
        .or_else(|| str_of(&tm["album_filed_under"]));
    p.caa_id = mapping["caa_id"].as_i64().or_else(|| tm["caa_id"].as_i64());
    p.caa_release_mbid =
        str_of(&mapping["caa_release_mbid"]).or_else(|| str_of(&tm["caa_release_mbid"]));
    // Tapedeck's export has the length in seconds at the top, as stored.
    p.duration = lenient_number(&info["duration_ms"])
        .map(|ms| (ms / 1000).max(0) as u64)
        .or_else(|| lenient_number(&info["duration"]).map(|s| s.max(0) as u64))
        .or_else(|| lenient_number(&tm["duration"]).map(|s| s.max(0) as u64));
    p.track_number = lenient_number(&info["tracknumber"])
        .or_else(|| lenient_number(&info["track_number"]))
        .or_else(|| lenient_number(&tm["track_number"]))
        .and_then(|n| i32::try_from(n).ok())
        .filter(|n| *n > 0);

    if let Some(credit) = structured_credit(&p.artist, mapping) {
        p.artist = credit[0].0.clone();
        if credit.iter().all(|(_, mbid)| mbid.is_some()) {
            p.mbid_artist = Some(credit.iter().filter_map(|(_, m)| m.clone()).collect());
        }
        p.artists = Some(credit.into_iter().map(|(name, _)| name).collect());
    } else if let Some(credit) = str_of(&tm["artist_credit"]) {
        // Tapedeck's export: everyone credited, primary first, as stored.
        let names: Vec<String> = credit
            .split("; ")
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .map(str::to_string)
            .collect();
        if names.len() > 1 {
            p.artists = Some(names);
        }
    }

    // Kept, rather than every row saying "import": which app sent a listen is
    // the only thing that tells a relayed Spotify play from a Pano Scrobbler
    // one after the fact, and its absence is what made the duplicates this
    // import used to create impossible to separate from real listens.
    let client = str_of(&info["submission_client"]).or_else(|| str_of(&tm["submission_client"]));
    // How much was heard, which is not the track's length: a Deezer export
    // records the one and not the other, and putting a 40-second partial play
    // into `duration` would make every hours readout and `listened_fraction`
    // treat it as a 40-second track. The live API's field, read leniently like
    // every other number in `additional_info` — a bad value costs the field.
    // `ms_played` is the same fact under Spotify's name; a relayed Spotify
    // play reads it again below.
    let listened_ms = lenient_number(&info["listened_ms"])
        .or_else(|| lenient_number(&info["ms_played"]))
        .or_else(|| lenient_number(&tm["listened_ms"]))
        .filter(|ms| *ms >= 0);
    // Tapedeck's export says outright whether a listen is a skip (#133).
    let skipped = match tm["skipped"].as_bool() {
        Some(said) => said,
        None => imported_skip(info, listened_ms, p.duration),
    };
    let mut listen = ImportedListen {
        skipped,
        play: p,
        provenance: ImportProvenance {
            submission_client: client,
            listened_ms,
            // The bag itself and what it says about where the music played,
            // read by the same function the live API uses.
            client: crate::models::ClientReport::from_additional_info(info),
            quality: exported_quality(tm),
            declared: exported_declared(tm),
            ..Default::default()
        },
    };

    // **A Spotify play relayed through ListenBrainz is a Spotify play.**
    //
    // ListenBrainz's own importer stamps `listened_at` with the export's `ts`,
    // which is the *end* of the play, where our Spotify import stores the
    // start. Imported both ways, the two copies sat one whole play apart
    // (median 220s, against a 60s duplicate window), and a history imported
    // from both doubled: 23,637 of 27,193 relayed listens went in a second
    // time. So the listen is put back on its start, under the key the Spotify
    // import gives the same play — the copies then meet on `source_id` and no
    // window is involved at all — and judged by Spotify's skip rule rather
    // than ListenBrainz's, so it gets the same disposition through either door.
    if let Some((track_id, ms_played)) = relayed_spotify_play(info) {
        let start = crate::spotify::start_of_play(ts, ms_played);
        let p = &mut listen.play;
        listen.provenance.previous_source_id = Some(std::mem::take(&mut p.source_id));
        p.source_id = crate::spotify::play_source_id(&track_id, start);
        p.source_name = crate::spotify::SOURCE_NAME.into();
        p.timestamp = start.max(0) as u64;
        // Spotify's own length for the track, which the export never has.
        let length = info["duration_ms"].as_u64().filter(|ms| *ms > 0);
        listen.skipped = !crate::spotify::counts_as_listen(ms_played, length);
        listen.provenance.spotify_length =
            length.map(|ms| crate::models::SpotifyLength { ms, reported: true });
        listen.provenance.submission_client = Some("Spotify".into());
        listen.provenance.spotify_track_id = Some(track_id);
        listen.provenance.ended_at = Some(ts);
        listen.provenance.listened_ms = i64::try_from(ms_played).ok();
    }
    Some(listen)
}

/// One play of a Spotify export, as the import stores it.
fn spotify_listen(e: &crate::spotify::Entry) -> (crate::models::Play, ImportProvenance) {
    let mut p = play(e.timestamp, e.title.clone(), e.artist.clone(), e.album.clone(), None);
    p.source_id = crate::spotify::play_source_id(&e.track_id, e.timestamp);
    p.source_name = crate::spotify::SOURCE_NAME.into();
    p.duration = e.duration;

    let provenance = ImportProvenance {
        // "Spotify (android)" rather than a bare OS name: the row's client
        // really was Spotify, and the platform is what distinguishes one of
        // these listens from another.
        submission_client: Some(match &e.platform {
            Some(plat) => format!("Spotify ({plat})"),
            None => "Spotify".into(),
        }),
        spotify_track_id: Some(e.track_id.clone()),
        ended_at: Some(e.ended_at),
        listened_ms: i64::try_from(e.ms_played).ok(),
        client: crate::spotify::client_report(&e.track_id),
        // The export's guess, never Spotify's own figure.
        spotify_length: e
            .duration_ms
            .map(|ms| crate::models::SpotifyLength { ms, reported: false }),
        ..Default::default()
    };
    (p, provenance)
}

/// The audio format a listen in Tapedeck's own export carries, field for
/// field as stored; `None` when it names none (every other format).
fn exported_quality(l: &serde_json::Value) -> Option<crate::models::AudioQuality> {
    let s = |k: &str| l[k].as_str().map(str::trim).filter(|v| !v.is_empty()).map(str::to_string);
    let n = |k: &str| l[k].as_i64();
    let small = |k: &str| n(k).and_then(|v| i16::try_from(v).ok());
    let int = |k: &str| n(k).and_then(|v| i32::try_from(v).ok());
    let b = |k: &str| l[k].as_bool();
    let q = crate::models::AudioQuality {
        format_type: s("format_type"),
        codec: s("codec"),
        bitrate: int("bitrate"),
        sample_rate: int("sample_rate"),
        bit_depth: small("bit_depth"),
        channels: small("channels"),
        container: s("container"),
        is_lossless: b("is_lossless"),
        dsd_rate: n("dsd_rate"),
        dsd_multiplier: small("dsd_multiplier"),
        delivery_codec: s("delivery_codec"),
        delivery_bitrate: int("delivery_bitrate"),
        delivery_sample_rate: int("delivery_sample_rate"),
        delivery_bit_depth: int("delivery_bit_depth"),
        source_quality: s("source_quality"),
        dsd_to_pcm_converted: b("dsd_to_pcm_converted"),
        is_transcoded: b("is_transcoded"),
        transcode_reason: s("transcode_reason"),
        quality_score: l["quality_score"].as_f64(),
    };
    let any = q.format_type.is_some()
        || q.codec.is_some()
        || q.bitrate.is_some()
        || q.sample_rate.is_some()
        || q.bit_depth.is_some()
        || q.channels.is_some()
        || q.container.is_some()
        || q.is_lossless.is_some()
        || q.quality_score.is_some();
    any.then_some(q)
}

/// The format a listen in Tapedeck's own export was declared to be (#155). A
/// malformed one costs the field, never the listen. The rule or profile that
/// said so belongs to the instance it came from, so only its kind is kept.
fn exported_declared(l: &serde_json::Value) -> Option<(crate::formats::Format, String)> {
    let f: crate::formats::Format = serde_json::from_value(l["declared_format"].clone()).ok()?;
    let by = l["declared_by"].as_str().and_then(|b| b.split(':').next()).unwrap_or("import");
    let by = if matches!(by, "rule" | "profile") { by } else { "import" };
    Some((f.check().ok()?, by.to_string()))
}

/// Is an imported listen a skip?
///
/// The listen says so itself first: `additional_info.skipped` is the field the
/// live API honours, so a file of the same listens reads the same. Failing
/// that, a listen that says how much was heard **and nothing about how long
/// the track is** — a Deezer export's shape — is judged by the thirty-second
/// floor the Spotify import falls back on without a length.
///
/// With a length, nothing is derived. A live client submits at its own
/// threshold, so `listened_ms` sits right on half the track, and re-judging it
/// by ours would turn listens it already counted into skips on the strength of
/// a rounding difference.
fn imported_skip(
    info: &serde_json::Value,
    listened_ms: Option<i64>,
    duration: Option<u64>,
) -> bool {
    use crate::server::models::SkipClaim;
    match SkipClaim::from_json(&info["skipped"]) {
        Some(SkipClaim::Skipped) => return true,
        Some(SkipClaim::Played) => return false,
        // An import is never forwarded, so an unreadable flag has nothing to
        // hold back: judge it by what was heard, as if it were absent.
        Some(SkipClaim::Unreadable) | None => {}
    }
    match (listened_ms, duration) {
        (Some(ms), None) => !crate::spotify::counts_as_listen(ms.max(0) as u64, None),
        _ => false,
    }
}

/// A number a client may have sent as a number or as text — the rule
/// `lenient_track_number` applies to live submissions, so an archive of those
/// same listens reads the same. fooyin sends `"tracknumber": "1"`; read as a
/// number only, every one of its listens lost its track number on import, and
/// with it every album playthrough. `"3/12"` is a real tag spelling and gives
/// 3; a vinyl `"A1"` gives nothing.
fn lenient_number(v: &serde_json::Value) -> Option<i64> {
    v.as_i64().or_else(|| {
        let s = v.as_str()?.trim();
        s.split('/').next().unwrap_or(s).trim().parse().ok()
    })
}

/// A Spotify play that reached ListenBrainz through its Spotify importer:
/// the track id and how long it played.
///
/// Recognised by `ms_played`, which only that importer writes, together with a
/// Spotify track link. A listen ListenBrainz read live from Spotify has the
/// link and no `ms_played`, and is left exactly as it was sent.
fn relayed_spotify_play(info: &serde_json::Value) -> Option<(String, u64)> {
    let ms_played = info["ms_played"].as_u64()?;
    let link = info["origin_url"].as_str().or(info["spotify_id"].as_str())?;
    let id = link.strip_prefix("https://open.spotify.com/track/")?.split(['?', '/', '#']).next()?;
    (!id.is_empty()).then(|| (id.to_string(), ms_played))
}

/// MusicBrainz's structured credit, when the listen's artist string is exactly
/// that credit written out — "Lady Gaga, Bruno Mars" against `[Lady Gaga,
/// Bruno Mars]`.
///
/// **The mapping is checked against the string, never trusted over it.**
/// ListenBrainz maps by name and sometimes picks the wrong recording: one row
/// in the test archive says "Boyz II Men, Mariah Carey" and maps to a credit
/// of Boyz II Men and an orchestra. So every credited name must appear in the
/// string, and what is left between them may only be joining words and
/// punctuation. Of 4,405 multi-artist mappings in a real archive, 2,922 pass
/// and the rest keep the string as it came. A single-name credit is never
/// split, which is what keeps "Simon & Garfunkel" one artist.
fn structured_credit(
    artist: &str,
    mapping: &serde_json::Value,
) -> Option<Vec<(String, Option<String>)>> {
    let credits = mapping["artists"].as_array().filter(|a| a.len() > 1)?;
    let out: Vec<(String, Option<String>)> = credits
        .iter()
        .map(|c| {
            let name = c["artist_credit_name"].as_str()?.trim().to_string();
            Some((name, c["artist_mbid"].as_str().map(str::to_string)))
        })
        .collect::<Option<_>>()?;
    let names: Vec<&str> = out.iter().map(|(n, _)| n.as_str()).collect();
    crate::db::credit_covers(artist, &names).then_some(out)
}

/// CSV: header row `title,artist,album,format,chain,mbid,time`.
fn parse_csv(text: &str) -> Vec<Play> {
    let mut out = Vec::new();
    for (i, line) in text.lines().enumerate() {
        if i == 0 || line.trim().is_empty() {
            continue;
        } // skip header
        let f = split_csv(line);
        if f.len() < 7 {
            continue;
        }
        let (title, artist, album, mbid, time) = (&f[0], &f[1], &f[2], &f[5], &f[6]);
        let Ok(ts) = time.trim().parse::<i64>() else {
            continue;
        };
        if title.is_empty() || artist.is_empty() {
            continue;
        }
        out.push(play(
            ts,
            title.clone(),
            artist.clone(),
            (!album.is_empty()).then(|| album.clone()),
            (!mbid.is_empty()).then(|| mbid.clone()),
        ));
    }
    out
}

/// Minimal RFC-4180 splitter: handles quoted fields and `""` escapes.
fn split_csv(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut cur = String::new();
    let mut in_q = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if in_q && chars.peek() == Some(&'"') => {
                cur.push('"');
                chars.next();
            }
            '"' => in_q = !in_q,
            ',' if !in_q => {
                fields.push(std::mem::take(&mut cur));
            }
            _ => cur.push(c),
        }
    }
    fields.push(cur);
    fields
}

// ════════════════════════════════════════════════════════════
//  Spotify plays imported twice
// ════════════════════════════════════════════════════════════

/// Spotify plays held twice — preview.
///
/// A history imported from a Spotify export **and** from a ListenBrainz
/// archive whose listens ListenBrainz had itself imported from Spotify holds
/// most of those plays twice: the archive stamped each at its end, the export
/// at its start, one whole play apart. Importing no longer does this; this
/// finds what earlier imports left. Nothing is changed.
#[utoipa::path(
    get,
    path = "/api/v1/import/spotify-duplicates",
    tag = "Maintenance",
    responses(
        (status = 200, description = "What would be removed.", body = crate::db::RelayedPreview),
        (status = 401, response = Unauthorized),
    )
)]
async fn spotify_duplicates_preview(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
) -> impl IntoResponse {
    match state.db.preview_relayed_copies(user.user_id).await {
        Ok(p) => (StatusCode::OK, Json(p)).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { code: 500, error: e.to_string() }),
        )
            .into_response(),
    }
}

/// What to remove: the preview's count, said back.
#[derive(Deserialize, ToSchema)]
pub struct RemoveSpotifyDuplicates {
    /// `copies` from the preview. **Required** — this deletes listens, so
    /// an empty body is refused rather than read as "all of them".
    #[schema(required, value_type = usize, maximum = 9007199254740991.0)]
    pub copies: Option<usize>,
}

/// Spotify plays held twice — remove.
///
/// Deletes the copies the preview listed, after filling in anything each
/// knew that the play it duplicates did not (never overwriting). A liner note
/// on a copy moves to the kept play; a pair where both carry one is left.
///
/// **`copies` must equal what a preview would say now.** If the history
/// changed since the preview, nothing is removed and the answer is `409` with
/// the current count — what would go is no longer what was shown.
#[utoipa::path(
    post,
    path = "/api/v1/import/spotify-duplicates",
    tag = "Maintenance",
    request_body = RemoveSpotifyDuplicates,
    responses(
        (status = 200, description = "Removed.", body = crate::db::RelayedApplied),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 409, description = "The count no longer matches; preview again.", body = ErrorResponse),
    )
)]
async fn spotify_duplicates_remove(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    JsonObject(body): JsonObject<RemoveSpotifyDuplicates>,
) -> impl IntoResponse {
    let Some(expected) = body.copies else {
        return (
            StatusCode::BAD_REQUEST,
            Json(ErrorResponse {
                code: 400,
                error: "`copies` is required: send the count the preview showed".into(),
            }),
        )
            .into_response();
    };
    match state.db.apply_relayed_copies(user.user_id, expected).await {
        Ok(Ok(applied)) => (StatusCode::OK, Json(applied)).into_response(),
        Ok(Err(now)) => (
            StatusCode::CONFLICT,
            Json(ErrorResponse {
                code: 409,
                error: format!(
                    "There are {now} duplicates now, not {expected}; nothing was removed. \
                     Preview again."
                ),
            }),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { code: 500, error: e.to_string() }),
        )
            .into_response(),
    }
}

// ════════════════════════════════════════════════════════════
//  Plex plays held twice
// ════════════════════════════════════════════════════════════

/// Plex plays held twice — preview.
///
/// Before v0.136.0, a Plex play banked live was often banked again from
/// Plex's play history, which stamps a play partway through it rather than
/// at its start: the two copies landed too far apart to be recognised as one
/// listen, and both were forwarded. Plex no longer does this; this finds what
/// it left — each history copy inside a live play of the same track. Nothing
/// is changed.
///
/// `sample` lists every copy. The ones marked `forwarded` were also sent on
/// to your scrobbling services, and removing them here does not reach those.
#[utoipa::path(
    get,
    path = "/api/v1/import/plex-duplicates",
    tag = "Maintenance",
    responses(
        (status = 200, description = "What would be removed.", body = crate::db::PlexDoublesPreview),
        (status = 401, response = Unauthorized),
    )
)]
async fn plex_duplicates_preview(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
) -> impl IntoResponse {
    match state.db.preview_plex_doubles(user.user_id).await {
        Ok(p) => (StatusCode::OK, Json(p)).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { code: 500, error: e.to_string() }),
        )
            .into_response(),
    }
}

/// What to remove: the preview's count, said back.
#[derive(Deserialize, ToSchema)]
pub struct RemovePlexDuplicates {
    /// `copies` from the preview. **Required** — this deletes listens, so
    /// an empty body is refused rather than read as "all of them".
    #[schema(required, value_type = usize, maximum = 9007199254740991.0)]
    pub copies: Option<usize>,
}

/// Plex plays held twice — remove.
///
/// Deletes the history copies the preview listed and keeps the live listens,
/// which carry the audio quality and the track artist. Anything a copy knew
/// that its live listen did not is filled in first, never overwriting. A
/// liner note on a copy moves to the kept listen; a pair where both carry one
/// is left.
///
/// **`copies` must equal what a preview would say now.** If the history
/// changed since the preview, nothing is removed and the answer is `409` with
/// the current count.
#[utoipa::path(
    post,
    path = "/api/v1/import/plex-duplicates",
    tag = "Maintenance",
    request_body = RemovePlexDuplicates,
    responses(
        (status = 200, description = "Removed.", body = crate::db::PlexDoublesApplied),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 409, description = "The count no longer matches; preview again.", body = ErrorResponse),
    )
)]
async fn plex_duplicates_remove(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    JsonObject(body): JsonObject<RemovePlexDuplicates>,
) -> impl IntoResponse {
    let Some(expected) = body.copies else {
        return (
            StatusCode::BAD_REQUEST,
            Json(ErrorResponse {
                code: 400,
                error: "`copies` is required: send the count the preview showed".into(),
            }),
        )
            .into_response();
    };
    match state.db.apply_plex_doubles(user.user_id, expected).await {
        Ok(Ok(applied)) => (StatusCode::OK, Json(applied)).into_response(),
        Ok(Err(now)) => (
            StatusCode::CONFLICT,
            Json(ErrorResponse {
                code: 409,
                error: format!(
                    "There are {now} duplicates now, not {expected}; nothing was removed. \
                     Preview again."
                ),
            }),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { code: 500, error: e.to_string() }),
        )
            .into_response(),
    }
}

#[derive(utoipa::OpenApi)]
#[openapi(paths(
    import_listenbrainz,
    import_lastfm,
    import_file,
    active_jobs,
    job_status,
    import_history,
    spotify_duplicates_preview,
    spotify_duplicates_remove,
    plex_duplicates_preview,
    plex_duplicates_remove
))]
pub struct Api;

pub fn create_import_router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/v1/import/listenbrainz", post(import_listenbrainz))
        .route("/api/v1/import/lastfm", post(import_lastfm))
        .route("/api/v1/import/file", post(import_file))
        .route("/api/v1/import/jobs", get(active_jobs))
        .route("/api/v1/import/jobs/:job_id", get(job_status))
        .route("/api/v1/import/history", get(import_history))
        .route(
            "/api/v1/import/spotify-duplicates",
            get(spotify_duplicates_preview).post(spotify_duplicates_remove),
        )
        .route(
            "/api/v1/import/plex-duplicates",
            get(plex_duplicates_preview).post(plex_duplicates_remove),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn only_a_file_is_taken_as_one() {
        use axum::extract::FromRequest;
        let read = |part: &str| {
            let body =
                format!("--b\r\nContent-Disposition: form-data; {part}\r\n\r\n[]\r\n--b--\r\n");
            async move {
                let req = axum::http::Request::post("/")
                    .header("content-type", "multipart/form-data; boundary=b")
                    .body(axum::body::Body::from(body))
                    .unwrap();
                let mut parts = Multipart::from_request(req, &()).await.unwrap();
                read_upload(&mut parts).await.map(|u| u.files.len())
            }
        };
        assert_eq!(read("name=\"file\"").await, Ok(1));
        assert_eq!(read("name=\"file\"; filename=\"a.json\"").await, Ok(1));
        assert_eq!(read("name=\"log\"; filename=\".scrobbler.log\"").await, Ok(1));
        assert!(read("name=\"note\"").await.unwrap_err().contains("No file"));
        assert!(read("name=\"\"").await.is_err());
    }

    /// Running jobs stay however old; a finished one stays an hour after it
    /// finished (not after it started), so a page polling a long import can
    /// still read how it ended; then it goes (#78).
    #[test]
    fn finished_import_jobs_are_pruned_an_hour_after_they_finish() {
        let job = |id: &str, state: &str, date: i64, finished_at: Option<i64>| ImportJob {
            job_id: id.into(),
            user_id: 1,
            db_id: 0,
            source: "file".into(),
            state: state.into(),
            fetched: 0,
            imported: 0,
            enriched: 0,
            total: None,
            status: String::new(),
            date,
            finished_at,
        };
        let now = 1_800_000_000;
        let mut m: HashMap<String, ImportJob> = [
            job("running-for-days", "running", now - 3 * 86_400, None),
            job("long-job-just-ended", "done", now - 4 * 3600, Some(now - 60)),
            job("ended-yesterday", "done", now - 86_400, Some(now - 86_000)),
            job("failed-two-hours-ago", "error", now - 7300, Some(now - 7200)),
        ]
        .into_iter()
        .map(|j| (j.job_id.clone(), j))
        .collect();
        prune(&mut m, now);
        let mut kept: Vec<&str> = m.keys().map(String::as_str).collect();
        kept.sort();
        assert_eq!(kept, ["long-job-just-ended", "running-for-days"]);
    }

    #[test]
    fn csv_roundtrip_and_quotes() {
        // Field as our exporter escapes `Song "Live"` → `"Song ""Live"""`.
        let f = split_csv(r#""Song ""Live""",Artist,A,pcm,3,mbid-x,1700000000"#);
        assert_eq!(f[0], r#"Song "Live""#);
        assert_eq!(f[1], "Artist");
        assert_eq!(f[6], "1700000000");
    }

    #[test]
    fn parse_csv_skips_header_and_bad_rows() {
        let csv = "title,artist,album,format,chain,mbid,time\n\
                   Track,Me,Album,pcm,,,1700000000\n\
                   Bad,Row,,,,,notanumber\n";
        let plays = parse_csv(csv);
        assert_eq!(plays.len(), 1);
        assert_eq!(plays[0].title, "Track");
        assert_eq!(plays[0].timestamp, 1700000000);
    }

    #[test]
    fn parse_json_listenbrainz_shape() {
        let js = r#"{"listens":[{"listened_at":1700000000,"track_metadata":{"track_name":"T","artist_name":"A","release_name":"R"}}]}"#;
        let plays = parse_listens(js).unwrap();
        assert_eq!(plays.len(), 1);
        assert_eq!(plays[0].play.artist, "A");
        assert_eq!(plays[0].play.album.as_deref(), Some("R"));
    }

    /// One JSON object per line — the shape inside a ListenBrainz export.
    #[test]
    fn parse_jsonl_one_listen_per_line() {
        let jsonl = "{\"listened_at\":1700000000,\"track_metadata\":{\"track_name\":\"A\",\"artist_name\":\"X\"}}\n\
                     \n\
                     {\"listened_at\":1700000100,\"track_metadata\":{\"track_name\":\"B\",\"artist_name\":\"X\"}}\n";
        let plays = parse_listens(jsonl).unwrap();
        assert_eq!(plays.len(), 2);
        assert_eq!(plays[1].play.title, "B");
    }

    /// A single unreadable line must not lose the rest of the month.
    #[test]
    fn jsonl_tolerates_one_bad_line() {
        let jsonl = "{\"listened_at\":1,\"track_metadata\":{\"track_name\":\"A\",\"artist_name\":\"X\"}}\n\
                     {not json at all\n\
                     {\"listened_at\":2,\"track_metadata\":{\"track_name\":\"B\",\"artist_name\":\"X\"}}\n";
        assert_eq!(parse_listens(jsonl).unwrap().len(), 2);
        // But a file with nothing readable in it is an error, not silence.
        assert!(parse_listens("not json\nstill not json\n").is_err());
    }

    /// Every shape one JSON document comes in, read without holding the whole
    /// tree (#195).
    #[test]
    fn one_document_is_read_whatever_holds_the_list() {
        let one = |ts: i64, t: &str| {
            format!(
                r#"{{"listened_at":{ts}.0,"track_metadata":{{"artist_name":"A","track_name":"{t}"}}}}"#
            )
        };
        let (a, b) = (one(1_700_000_000, "X"), one(1_700_000_300, "Y"));
        let titles = |text: &str| {
            let l = parse_listens(text).unwrap();
            l.iter().map(|l| (l.play.timestamp, l.play.title.clone())).collect::<Vec<_>>()
        };
        let both = vec![(1_700_000_000, "X".to_string()), (1_700_000_300, "Y".to_string())];
        assert_eq!(titles(&format!("[{a},{b}]")), both);
        assert_eq!(titles(&format!(r#"{{"count":2,"listens":[{a},{b}],"user":null}}"#)), both);
        assert_eq!(titles(&format!(r#"{{"scrobbles":[{a},{b}],"total":2.0}}"#)), both);
        assert_eq!(titles(&format!(r#"{{"scrobbles":[{a}],"listens":[{a},{b}]}}"#)), both);
        assert_eq!(titles(&format!(r#"{{"listens":null,"scrobbles":[{a},{b}]}}"#)), both);
        assert_eq!(titles(&a), both[..1], "a month with one listen in it");
        // Entries that are not listens cost themselves only.
        assert_eq!(titles(&format!(r#"[3,"x",null,true,[1],{a},{{}},{b}]"#)), both);
        assert_eq!(titles("[]"), []);
        for not in ["{}", "3", "\"x\"", "null", "true", "-1.5", r#"{"listens":{}}"#] {
            assert!(parse_listens(not).is_err(), "{not}");
        }
        // Cut off part way: still read line by line, as before.
        assert_eq!(titles(&format!("[\n{a}\n{b}\n")), both);
    }

    /// The export's `mbid_mapping` is the reason this import is cheap — every
    /// field dropped here is a rate-limited MusicBrainz lookup later.
    #[test]
    fn export_mbid_mapping_is_kept() {
        let line = r#"{"listened_at":1759320594,"track_metadata":{
            "track_name":"Up!","artist_name":"Shania Twain","release_name":"Up!",
            "mbid_mapping":{"caa_id":3827741944,
              "artist_mbids":["faabb55d-3c9e-4c23-8779-732ac2ee2c0d"],
              "release_mbid":"480bdf50-a119-49cb-b3d1-54e1e811b4fd",
              "recording_mbid":"1cecdf15-8596-4985-a865-6cbd624b483f",
              "caa_release_mbid":"480bdf50-a119-49cb-b3d1-54e1e811b4fd"},
            "additional_info":{"duration_ms":213376,"tracknumber":3}}}"#;
        let p = &parse_listens(line).unwrap()[0].play;
        assert_eq!(p.mbid_recording.as_deref(), Some("1cecdf15-8596-4985-a865-6cbd624b483f"));
        assert_eq!(p.mbid_release.as_deref(), Some("480bdf50-a119-49cb-b3d1-54e1e811b4fd"));
        assert_eq!(p.mbid_artist.as_deref().map(|v| v.len()), Some(1));
        assert_eq!(p.caa_id, Some(3827741944));
        assert_eq!(p.duration, Some(213));
        assert_eq!(p.track_number, Some(3));
    }

    /// One play, out of two real exports of the same history (2024-04-15).
    /// The Spotify row keeps only the fields the parser reads.
    const SPOTIFY_ROW: &str = r#"[{"ts": "2024-04-15T02:30:40Z", "platform": "android", "ms_played": 191430,
        "master_metadata_track_name": "La grenade", "master_metadata_album_artist_name": "Clara Luciani",
        "master_metadata_album_album_name": "Sainte-Victoire",
        "spotify_track_uri": "spotify:track:7ixCRBD0FZMRBeOBhTu2KD", "spotify_episode_uri": null,
        "audiobook_uri": null, "reason_start": "trackdone", "reason_end": "logout", "skipped": false}]"#;

    /// The same play as ListenBrainz's Spotify importer relayed it: stamped at
    /// `ts`, the end, with `ms_played` and the track link alongside. Byte for
    /// byte out of a 2026 ListenBrainz archive.
    const RELAYED_LINE: &str = r#"{"inserted_at": 1786205000.986855, "listened_at": 1713148240, "track_metadata": {"track_name": "La grenade", "artist_name": "Clara Luciani", "mbid_mapping": {"caa_id": 25015720640, "artists": [{"artist_mbid": "a6386935-e6ee-4aaa-aaa8-70f56b79bc29", "join_phrase": "", "artist_credit_name": "Clara Luciani"}], "artist_mbids": ["a6386935-e6ee-4aaa-aaa8-70f56b79bc29"], "release_mbid": "e653264c-420a-4116-8552-1f1f1f70c3d1", "recording_mbid": "68dfb551-6462-4f77-a2cb-71271f4733d2", "recording_name": "La Grenade", "caa_release_mbid": "4aeeff6b-104c-41c7-9f96-854ea0718be0"}, "release_name": "25 Ans Ultratop", "recording_msid": "4bff26a9-a789-4f3b-80a2-f8b9d6dec712", "additional_info": {"ms_played": 191430, "origin_url": "https://open.spotify.com/track/7ixCRBD0FZMRBeOBhTu2KD", "duration_ms": 194480, "tracknumber": 31, "music_service": "spotify.com", "spotify_album_id": "https://open.spotify.com/album/033OTl57rnhrr0522v0UXe", "submission_client": "ListenBrainz Archive Importer", "spotify_artist_ids": ["https://open.spotify.com/artist/2oVrruuEI0Dr2I4NvLtQS0"], "release_artist_name": "Various Artists", "spotify_album_artist_ids": ["https://open.spotify.com/artist/0LyfQWJT6nXafLPZqxe9Of"]}}}"#;

    /// A relayed play lands where the Spotify import puts the same play: on
    /// its start, under the export's own key. The two copies then meet on
    /// `source_id`; before, they sat 191 seconds apart and both were kept.
    #[test]
    fn a_relayed_spotify_play_lands_on_the_exports_own_key() {
        let l = &parse_listens(RELAYED_LINE).unwrap()[0];
        let e = &crate::spotify::parse(&[SPOTIFY_ROW]).entries[0];
        assert_eq!(l.play.timestamp as i64, e.timestamp);
        assert_eq!(l.play.timestamp, 1713148049);
        assert_eq!(l.play.source_id, crate::spotify::play_source_id(&e.track_id, e.timestamp));
        assert_eq!(l.play.source_name, "spotify");
        assert!(!l.skipped);
        assert_eq!(l.provenance.spotify_track_id.as_deref(), Some("7ixCRBD0FZMRBeOBhTu2KD"));
        assert_eq!(l.provenance.submission_client.as_deref(), Some("Spotify"));
        // The key the old importer filed it under, so a re-import finds it.
        assert_eq!(
            l.provenance.previous_source_id.as_deref(),
            Some(source_id(1713148240, "Clara Luciani", "La grenade").as_str())
        );
        // The mapping still comes with it.
        assert_eq!(l.play.mbid_recording.as_deref(), Some("68dfb551-6462-4f77-a2cb-71271f4733d2"));
    }

    /// ListenBrainz kept anything over about thirty seconds as a listen.
    /// Spotify's rule here wants half the track or four minutes, and the same
    /// play must get the same answer through either import.
    #[test]
    fn a_relayed_partial_play_is_a_skip_by_spotifys_rule() {
        let line = RELAYED_LINE.replace(r#""ms_played": 191430"#, r#""ms_played": 41000"#);
        let l = &parse_listens(&line).unwrap()[0];
        assert!(l.skipped);
        assert_eq!(l.play.timestamp, 1713148240 - 41);
    }

    /// An archive reads `skipped` the way a live submission does, so a file of
    /// listens a spec-generated client sent (every value a string) keeps its
    /// skips. An unreadable flag is as good as absent: nothing in an import is
    /// forwarded, so there is nothing to hold back, and what was heard decides.
    #[test]
    fn an_archive_reads_skipped_like_a_live_submission() {
        let info = |v: serde_json::Value| serde_json::json!({ "skipped": v });
        assert!(imported_skip(&info("true".into()), None, Some(200)));
        assert!(imported_skip(&info(1.into()), None, Some(200)));
        assert!(!imported_skip(&info("False".into()), Some(5_000), None));
        // Unreadable: thirty seconds heard and no length is a listen, five is a skip.
        assert!(!imported_skip(&info("maybe".into()), Some(60_000), None));
        assert!(imported_skip(&info(serde_json::json!([1])), Some(5_000), None));
        assert!(!imported_skip(&info("maybe".into()), None, Some(200)));
    }

    /// A listen ListenBrainz read live from Spotify carries the link but no
    /// `ms_played`; nothing says when it started, so it is left as sent.
    #[test]
    fn a_live_spotify_listen_is_not_taken_for_a_relay() {
        let line = RELAYED_LINE.replace(r#""ms_played": 191430, "#, "");
        let l = &parse_listens(&line).unwrap()[0];
        assert_eq!(l.play.timestamp, 1713148240);
        assert_eq!(l.play.source_name, "import");
        assert!(l.provenance.spotify_track_id.is_none());
        assert_eq!(
            l.provenance.submission_client.as_deref(),
            Some("ListenBrainz Archive Importer")
        );
    }

    /// "Lady Gaga, Bruno Mars" with MusicBrainz's credit of exactly those two
    /// is two artists, the first primary. The key is still made from the
    /// string as written, so a re-import finds the row an older one wrote.
    #[test]
    fn a_credit_that_matches_the_string_is_split() {
        let line = r#"{"listened_at": 1744017897, "track_metadata": {"track_name": "Die With A Smile", "artist_name": "Lady Gaga, Bruno Mars", "mbid_mapping": {"artists": [{"artist_mbid": "650e7db6-b795-4eb5-a702-5ea2fc46c848", "join_phrase": " & ", "artist_credit_name": "Lady Gaga"}, {"artist_mbid": "afb680f2-b6eb-4cd7-a70b-a63b25c763d5", "join_phrase": "", "artist_credit_name": "Bruno Mars"}], "artist_mbids": ["650e7db6-b795-4eb5-a702-5ea2fc46c848", "afb680f2-b6eb-4cd7-a70b-a63b25c763d5"], "recording_mbid": "098ed81a-fa33-4212-ac6d-2cc19dde5fef"}, "additional_info": {"duration_ms": 251667}}}"#;
        let p = &parse_listens(line).unwrap()[0].play;
        assert_eq!(p.artist, "Lady Gaga");
        assert_eq!(
            p.artists.as_deref(),
            Some(&["Lady Gaga".to_string(), "Bruno Mars".to_string()][..])
        );
        assert_eq!(p.source_id, source_id(1744017897, "Lady Gaga, Bruno Mars", "Die With A Smile"));
    }

    /// A real mis-mapping: ListenBrainz matched "One Sweet Day" to a version
    /// credited to Boyz II Men and an orchestra. Splitting on that would erase
    /// Mariah Carey from her own duet, so the string is kept.
    #[test]
    fn a_credit_that_disagrees_with_the_string_is_ignored() {
        let line = r#"{"listened_at": 1700000000, "track_metadata": {"track_name": "One Sweet Day", "artist_name": "Boyz II Men, Mariah Carey", "mbid_mapping": {"artists": [{"artist_mbid": "b42eca0f-9381-43db-badb-1cba080a7dc2", "join_phrase": " with ", "artist_credit_name": "Boyz II Men"}, {"artist_mbid": "009349f0-b15d-4968-8c8f-37226d1c2cef", "join_phrase": "", "artist_credit_name": "New York Symphonic Arts Ensemble"}]}}}"#;
        let p = &parse_listens(line).unwrap()[0].play;
        assert_eq!(p.artist, "Boyz II Men, Mariah Carey");
        assert!(p.artists.is_none());
    }

    // These run the real import against a scratch SQLite file, so like
    // `db::tests` they are compiled out of the Postgres build, where
    // `Database` is a Postgres pool and a `sqlite:` URL is refused.
    #[cfg(not(feature = "postgres"))]
    async fn scratch_db() -> Database {
        scratch_db_at().await.0
    }

    /// A scratch database and its URL, for a test that reads columns
    /// `ScrobbleRecord` does not carry.
    #[cfg(not(feature = "postgres"))]
    async fn scratch_db_at() -> (Database, String) {
        let path =
            std::env::temp_dir().join(format!("td-import-{}-{}.db", std::process::id(), job_id()));
        let url = format!("sqlite:{}?mode=rwc", path.display());
        let db = Database::new(&url, Arc::new(crate::crypto::SecretBox::test_key())).await.unwrap();
        (db, url)
    }

    /// Every listen, skips included, oldest first: time, title, source,
    /// skipped, Spotify id, time heard.
    #[cfg(not(feature = "postgres"))]
    async fn held_rows(url: &str) -> Vec<HeldRow> {
        let pool = sqlx::SqlitePool::connect(url).await.unwrap();
        let rows = sqlx::query_as::<_, HeldRow>(&crate::sql!(
            "SELECT timestamp, title, source_name, skipped, spotify_track_id, listened_ms, duration
               FROM scrobbles ORDER BY timestamp, id",
        ))
        .fetch_all(&pool)
        .await
        .unwrap();
        pool.close().await;
        rows
    }

    #[cfg(not(feature = "postgres"))]
    #[derive(Debug, PartialEq, sqlx::FromRow)]
    struct HeldRow {
        timestamp: i64,
        title: String,
        source_name: String,
        skipped: bool,
        spotify_track_id: Option<String>,
        listened_ms: Option<i64>,
        duration: Option<i64>,
    }

    #[cfg(not(feature = "postgres"))]
    fn zipped(name: &str, body: &str) -> Vec<u8> {
        use std::io::Write;
        let mut buf = std::io::Cursor::new(Vec::<u8>::new());
        {
            let mut zip = zip::ZipWriter::new(&mut buf);
            zip.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(body.as_bytes()).unwrap();
            zip.finish().unwrap();
        }
        buf.into_inner()
    }

    #[cfg(not(feature = "postgres"))]
    async fn listens(db: &Database, uid: i64) -> Vec<(i64, String, Option<String>)> {
        let mut rows = db.get_all_scrobbles(uid).await.unwrap();
        rows.sort_by_key(|r| r.id);
        rows.into_iter().map(|r| (r.timestamp, r.source_name, r.mbid_recording)).collect()
    }

    /// The path a person takes: both real archives through the real runners,
    /// in both orders. Either way the play is held once, at its start.
    #[cfg(not(feature = "postgres"))]
    #[tokio::test]
    async fn the_same_play_from_both_archives_is_one_listen_in_either_order() {
        let spotify = zipped(
            "Spotify Extended Streaming History/Streaming_History_Audio_2024.json",
            SPOTIFY_ROW,
        );
        let lb = zipped("listens/2024/4.jsonl", RELAYED_LINE);
        for order in [[&spotify, &lb], [&lb, &spotify]] {
            let db = scratch_db().await;
            let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
            let reg: ImportRegistry = Default::default();
            for bytes in order {
                let id = start(&reg, &db, "file", uid).await;
                run_file(&reg, &id, &db, uid, bytes, "export.zip", None).await.unwrap();
            }
            let held = listens(&db, uid).await;
            assert_eq!(held.len(), 1, "{held:?}");
            assert_eq!((held[0].0, held[0].1.as_str()), (1713148049, "spotify"));
            // Whichever came second filled in the mapping the export lacks.
            assert_eq!(held[0].2.as_deref(), Some("68dfb551-6462-4f77-a2cb-71271f4733d2"));
        }
    }

    /// A history the old importer doubled: the Spotify play, and the relayed
    /// copy filed at its end under `import`. Re-importing the archive must not
    /// add a third; the repair then removes the copy and keeps what it knew.
    #[cfg(not(feature = "postgres"))]
    #[tokio::test]
    async fn a_history_imported_before_the_fix_is_repaired_not_tripled() {
        let db = scratch_db().await;
        let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
        let reg: ImportRegistry = Default::default();
        let id = start(&reg, &db, "file", uid).await;
        let spotify = zipped(
            "Spotify Extended Streaming History/Streaming_History_Audio_2024.json",
            SPOTIFY_ROW,
        );
        run_file(&reg, &id, &db, uid, &spotify, "export.zip", None).await.unwrap();

        // What the importer wrote before: end time, `import`, no client.
        let mut old = play(
            1713148240,
            "La grenade".into(),
            "Clara Luciani".into(),
            Some("25 Ans Ultratop".into()),
            Some("68dfb551-6462-4f77-a2cb-71271f4733d2".into()),
        );
        old.duration = Some(194);
        db.import_listen(uid, &old).await.unwrap();
        assert_eq!(listens(&db, uid).await.len(), 2);

        let lb = zipped("listens/2024/4.jsonl", RELAYED_LINE);
        run_file(&reg, &id, &db, uid, &lb, "export.zip", None).await.unwrap();
        assert_eq!(listens(&db, uid).await.len(), 2, "a re-import added the play again");

        let preview = db.preview_relayed_copies(uid).await.unwrap();
        assert_eq!(preview.copies, 1);
        assert!(
            db.apply_relayed_copies(uid, 2).await.unwrap().is_err(),
            "a stale count must refuse"
        );
        let applied = db.apply_relayed_copies(uid, 1).await.unwrap().unwrap();
        assert_eq!(applied.removed, 1);

        assert_eq!(
            listens(&db, uid).await,
            vec![(
                1713148049,
                "spotify".into(),
                Some("68dfb551-6462-4f77-a2cb-71271f4733d2".into())
            )]
        );
        assert_eq!(db.preview_relayed_copies(uid).await.unwrap().copies, 0);
        // The copy said the compilation; the play was on the studio album. Its
        // recording came across, its release did not.
        let kept = &db.get_all_scrobbles(uid).await.unwrap()[0];
        assert_eq!(kept.album.as_deref(), Some("Sainte-Victoire"));
        assert!(kept.mbid_release.is_none());
    }

    /// The archive alone, imported before and again after the fix: the old row
    /// is at the play's end, a whole play from where the listen now lands,
    /// and only the key it was filed under can find it.
    #[cfg(not(feature = "postgres"))]
    #[tokio::test]
    async fn re_importing_an_archive_finds_what_the_old_importer_wrote() {
        let db = scratch_db().await;
        let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
        let old = play(1713148240, "La grenade".into(), "Clara Luciani".into(), None, None);
        db.import_listen(uid, &old).await.unwrap();

        let reg: ImportRegistry = Default::default();
        let id = start(&reg, &db, "file", uid).await;
        let lb = zipped("listens/2024/4.jsonl", RELAYED_LINE);
        run_file(&reg, &id, &db, uid, &lb, "export.zip", None).await.unwrap();
        let held = listens(&db, uid).await;
        assert_eq!(held.len(), 1, "{held:?}");
        assert_eq!(held[0].0, 1713148240);
    }

    /// fooyin's track numbers are strings, and a tag may carry the total.
    #[test]
    fn a_track_number_sent_as_text_is_kept() {
        let line = |n: &str| {
            format!(
                r#"{{"listened_at": 1774511157, "track_metadata": {{"track_name": "Somnambule", "artist_name": "Cœur de pirate", "additional_info": {{"duration_ms": "182000", "tracknumber": {n}, "media_player": "fooyin"}}}}}}"#
            )
        };
        let p = &parse_listens(&line(r#""1""#)).unwrap()[0].play;
        assert_eq!((p.track_number, p.duration), (Some(1), Some(182)));
        assert_eq!(parse_listens(&line(r#""3/12""#)).unwrap()[0].play.track_number, Some(3));
        assert_eq!(parse_listens(&line(r#""A1""#)).unwrap()[0].play.track_number, None);
        assert_eq!(parse_listens(&line("0")).unwrap()[0].play.track_number, None);
    }

    /// A listen with no mapping at all still imports — most of anyone's older
    /// history is un-enriched, and dropping it would be the wrong trade.
    #[test]
    fn a_listen_with_no_mapping_still_imports() {
        let line = r#"{"listened_at":1,"track_metadata":{"track_name":"T","artist_name":"A"}}"#;
        let p = &parse_listens(line).unwrap()[0].play;
        assert!(p.mbid_recording.is_none() && p.caa_id.is_none());
        assert_eq!(p.title, "T");
    }

    // ── 0.135.2: the three reports from a Docker user ──

    /// One Spotify export row. `ts` is the end of the play, as the export
    /// writes it.
    #[cfg(not(feature = "postgres"))]
    fn spotify_row(ts: &str, ms_played: u64, title: &str, track: &str, reason_end: &str) -> String {
        format!(
            r#"{{"ts": "{ts}", "platform": "android", "ms_played": {ms_played},
                "master_metadata_track_name": "{title}", "master_metadata_album_artist_name": "Clara Luciani",
                "master_metadata_album_album_name": "Sainte-Victoire",
                "spotify_track_uri": "spotify:track:{track}", "spotify_episode_uri": null,
                "audiobook_uri": null, "reason_start": "clickrow", "reason_end": "{reason_end}", "skipped": false}}"#
        )
    }

    #[cfg(not(feature = "postgres"))]
    fn spotify_export(rows: &[String]) -> Vec<u8> {
        zipped(
            "Spotify Extended Streaming History/Streaming_History_Audio_2024.json",
            &format!("[{}]", rows.join(",")),
        )
    }

    /// A listen as a live client relaying Spotify's recently-played endpoint
    /// submits it: `played_at`, the end of the play, as `listened_at`.
    #[cfg(not(feature = "postgres"))]
    async fn live_at_end(db: &Database, uid: i64, end: i64, title: &str) {
        let mut p = play(end, title.into(), "Clara Luciani".into(), None, None);
        p.source_id = format!("ingest-{uid}-{end}-{title}");
        p.source_name = "ingest:multi-scrobbler".into();
        let provenance = ImportProvenance {
            submission_client: Some("multi-scrobbler".into()),
            ..Default::default()
        };
        db.import_listen_detailed(uid, &p, false, provenance).await.unwrap();
    }

    #[cfg(not(feature = "postgres"))]
    fn job_status(reg: &ImportRegistry, id: &str) -> String {
        reg.lock().unwrap().get(id).unwrap().status.clone()
    }

    /// GitHub issue 1. Live copies stamped at the end of each play, then the
    /// export: every play is held once, and the live rows learn what the
    /// export knew. A repeat is the hard case — the first play's live copy
    /// sits on the second play's start — so the second play's own copy is
    /// left out, and the second play must still be imported rather than
    /// swallowed by the first's copy.
    #[cfg(not(feature = "postgres"))]
    #[tokio::test]
    async fn a_spotify_export_finds_live_listens_stamped_at_the_end() {
        let (db, url) = scratch_db_at().await;
        let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
        // 2024-04-15T02:30:00Z, and three plays of 200 s back to back: a
        // track, then another on repeat twice.
        let t0 = 1713148200;
        live_at_end(&db, uid, t0 + 200, "La grenade").await;
        live_at_end(&db, uid, t0 + 400, "Tu et moi").await;
        // The repeat's live copy is missing: only the first play reached us.
        let export = spotify_export(&[
            spotify_row("2024-04-15T02:33:20Z", 200_000, "La grenade", "AAA", "trackdone"),
            spotify_row("2024-04-15T02:36:40Z", 200_000, "Tu et moi", "BBB", "trackdone"),
            spotify_row("2024-04-15T02:40:00Z", 200_000, "Tu et moi", "BBB", "trackdone"),
        ]);
        let reg: ImportRegistry = Default::default();
        let id = start(&reg, &db, "file", uid).await;
        run_file(&reg, &id, &db, uid, &export, "export.zip", None).await.unwrap();

        let rows = held_rows(&url).await;
        let seen: Vec<(i64, &str, &str)> =
            rows.iter().map(|r| (r.timestamp, r.title.as_str(), r.source_name.as_str())).collect();
        assert_eq!(
            seen,
            vec![
                (t0 + 200, "La grenade", "ingest:multi-scrobbler"),
                (t0 + 400, "Tu et moi", "ingest:multi-scrobbler"),
                (t0 + 400, "Tu et moi", "spotify"),
            ],
            "each play once; the repeat imported, not merged into the first copy"
        );
        // Blanks filled on the live rows, never the time they were sent with.
        assert_eq!(rows[0].spotify_track_id.as_deref(), Some("AAA"));
        assert_eq!(rows[0].duration, Some(200));
        assert_eq!(rows[0].listened_ms, Some(200_000));
        assert_eq!(rows[1].spotify_track_id.as_deref(), Some("BBB"));
        assert_eq!(
            job_status(&reg, &id),
            "Imported 1 new listen from Spotify; filled in metadata on 2 listens already held"
        );

        // And again: nothing new, nothing re-matched.
        let id = start(&reg, &db, "file", uid).await;
        run_file(&reg, &id, &db, uid, &export, "export.zip", None).await.unwrap();
        assert_eq!(db.get_all_scrobbles(uid).await.unwrap().len(), 3);
        assert_eq!(job_status(&reg, &id), "Imported 0 new listens from Spotify · 3 already held");
    }

    /// The other half of the end-of-play match: the old importer's relayed
    /// copies are `db::relayed`'s to remove, which keeps the play at its
    /// start. Matched at import instead, the copy would be kept at its end and
    /// the repair would never see the pair.
    #[cfg(not(feature = "postgres"))]
    #[tokio::test]
    async fn an_old_relayed_copy_is_left_for_the_repair() {
        let db = scratch_db().await;
        let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
        let old = play(1713148240, "La grenade".into(), "Clara Luciani".into(), None, None);
        db.import_listen(uid, &old).await.unwrap();

        let reg: ImportRegistry = Default::default();
        let id = start(&reg, &db, "file", uid).await;
        let spotify = zipped(
            "Spotify Extended Streaming History/Streaming_History_Audio_2024.json",
            SPOTIFY_ROW,
        );
        run_file(&reg, &id, &db, uid, &spotify, "export.zip", None).await.unwrap();
        assert_eq!(listens(&db, uid).await.len(), 2);
        assert_eq!(db.preview_relayed_copies(uid).await.unwrap().copies, 1);
    }

    /// GitHub issue 2. Back, back, next: three skips of one track a few
    /// seconds apart are three rows, each with its own key, and the summary
    /// accounts for every one of them.
    #[cfg(not(feature = "postgres"))]
    #[tokio::test]
    async fn distinct_skips_of_one_track_are_not_merged() {
        let (db, url) = scratch_db_at().await;
        let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
        let export = spotify_export(&[
            spotify_row("2024-04-15T02:30:00Z", 200_000, "La grenade", "AAA", "trackdone"),
            spotify_row("2024-04-15T02:30:05Z", 600, "La grenade", "AAA", "backbtn"),
            spotify_row("2024-04-15T02:30:16Z", 400, "La grenade", "AAA", "backbtn"),
            spotify_row("2024-04-15T02:30:40Z", 900, "La grenade", "AAA", "fwdbtn"),
        ]);
        let reg: ImportRegistry = Default::default();
        let id = start(&reg, &db, "file", uid).await;
        run_file(&reg, &id, &db, uid, &export, "export.zip", None).await.unwrap();
        let rows = held_rows(&url).await;
        assert_eq!(rows.iter().filter(|r| r.skipped).count(), 3, "{rows:?}");
        assert_eq!(rows.iter().filter(|r| !r.skipped).count(), 1);
        assert_eq!(job_status(&reg, &id), "Imported 1 new listen from Spotify · 3 skips recorded");
    }

    /// GitHub issue 3. A ListenBrainz-shaped file carrying the time heard and
    /// no track length — a Deezer export's shape: the time is stored apart
    /// from the length, under half a minute is a skip, an explicit `skipped`
    /// wins, and re-importing over listens held without it fills it in.
    #[cfg(not(feature = "postgres"))]
    #[tokio::test]
    async fn listened_ms_is_imported_apart_from_the_length() {
        let line = |ts: i64, title: &str, info: &str| {
            format!(
                r#"{{"listened_at": {ts}, "track_metadata": {{"track_name": "{title}", "artist_name": "Angèle", "additional_info": {{{info}}}}}}}"#
            )
        };
        let file = [
            line(1_700_000_000, "Balance ton quoi", r#""listened_ms": 40000"#),
            line(1_700_001_000, "Tout oublier", r#""listened_ms": "12000""#),
            line(1_700_002_000, "Flemme", r#""listened_ms": 200000, "skipped": true"#),
            line(1_700_003_000, "Ta reine", r#""listened_ms": 150000, "duration_ms": 200000"#),
        ]
        .join("\n");
        let (db, url) = scratch_db_at().await;
        let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
        let reg: ImportRegistry = Default::default();
        let id = start(&reg, &db, "file", uid).await;
        run_file(&reg, &id, &db, uid, file.as_bytes(), "deezer.jsonl", None).await.unwrap();
        let rows = held_rows(&url).await;
        let seen: Vec<(&str, Option<i64>, Option<i64>, bool)> =
            rows.iter().map(|r| (r.title.as_str(), r.listened_ms, r.duration, r.skipped)).collect();
        assert_eq!(
            seen,
            vec![
                ("Balance ton quoi", Some(40_000), None, false),
                ("Tout oublier", Some(12_000), None, true),
                ("Flemme", Some(200_000), None, true),
                ("Ta reine", Some(150_000), Some(200), false),
            ]
        );
        assert_eq!(job_status(&reg, &id), "Imported 2 new listens · 2 skips recorded");

        // Held without it, then re-imported with it: filled, not duplicated.
        let db = scratch_db().await;
        let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
        let bare = line(1_700_000_000, "Balance ton quoi", "");
        let id = start(&reg, &db, "file", uid).await;
        run_file(&reg, &id, &db, uid, bare.as_bytes(), "lb.jsonl", None).await.unwrap();
        let with = line(1_700_000_000, "Balance ton quoi", r#""listened_ms": 40000"#);
        let id = start(&reg, &db, "file", uid).await;
        run_file(&reg, &id, &db, uid, with.as_bytes(), "deezer.jsonl", None).await.unwrap();
        let rows = db.get_all_scrobbles(uid).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].listened_ms, Some(40_000));
        assert_eq!(
            job_status(&reg, &id),
            "Imported 0 new listens; filled in metadata on 1 listen already held"
        );
    }

    /// A relayed Spotify play carries `ms_played`, which is exactly the time
    /// heard — kept, along with the end it was stamped at.
    #[test]
    fn a_relayed_play_keeps_how_long_it_played() {
        let l = &parse_listens(RELAYED_LINE).unwrap()[0];
        assert_eq!(l.provenance.listened_ms, Some(191_430));
        assert_eq!(l.provenance.ended_at, Some(1713148240));
    }

    /// #132 and #133: Tapedeck's own JSON export, imported into an empty
    /// account, gives back the same listens with the same details — length,
    /// everyone credited, identifiers, the audio format — and the skips, still
    /// skips.
    #[cfg(not(feature = "postgres"))]
    #[tokio::test]
    async fn a_tapedeck_export_reimports_with_its_details_and_its_skips() {
        use crate::models::{AudioQuality, ListenDisposition};
        let db = scratch_db().await;
        let from = db.create_user("exporter", None, "pw", "user").await.unwrap();
        let to = db.create_user("restorer", None, "pw", "user").await.unwrap();

        let mut duet = Play::new(
            "Duet".into(),
            "Singer One".into(),
            1_700_000_000,
            "x-1".into(),
            "Plex".into(),
        );
        duet.album = Some("Two Voices".into());
        duet.duration = Some(214);
        duet.artists = Some(vec!["Singer One".into(), "Singer Two".into()]);
        duet.mbid_recording = Some("2f3f0b3f-9d1a-4f9a-8d3e-1c0b5b6a7c8d".into());
        duet.mbid_release = Some("3a4b5c6d-7e8f-4a0b-9c1d-2e3f4a5b6c7d".into());
        duet.isrc = Some("USRC17607839".into());
        duet.track_number = Some(4);
        let flac = AudioQuality {
            format_type: Some("flac".into()),
            codec: Some("flac".into()),
            sample_rate: Some(96_000),
            bit_depth: Some(24),
            bitrate: Some(2_400),
            channels: Some(2),
            is_lossless: Some(true),
            ..Default::default()
        };
        let mut cut = Play::new(
            "Cut Short".into(),
            "Singer One".into(),
            1_700_000_600,
            "x-2".into(),
            "Plex".into(),
        );
        cut.duration = Some(300);
        for (play, quality, skipped) in [(&duet, Some(&flac), false), (&cut, None, true)] {
            let d = ListenDisposition { skipped, ..ListenDisposition::LIVE };
            db.save_scrobble(from, play, quality, None, None, None, None, None, None, d)
                .await
                .unwrap();
        }

        let exported = db.export_page(from, 100, 0).await.unwrap();
        assert_eq!(exported.len(), 2, "the skip is in the backup");
        assert_eq!(exported.iter().filter(|r| r.skipped).count(), 1);
        let file = serde_json::to_string(&exported).unwrap();

        let mut claimed = HashSet::new();
        for l in parse_listens(&file).unwrap() {
            import_one(&db, to, &l, &mut claimed).await.unwrap();
        }
        let back = db.export_page(to, 100, 0).await.unwrap();
        assert_eq!(back.len(), 2);
        let pick = |rows: &[crate::db::ScrobbleRecord], t: &str| {
            let r = rows.iter().find(|r| r.title == t).unwrap();
            (
                r.timestamp,
                r.artist.clone(),
                r.album.clone(),
                r.duration,
                r.artist_credit.clone(),
                r.mbid_recording.clone(),
                r.mbid_release.clone(),
                r.isrc.clone(),
                r.track_number,
                (
                    r.format_type.clone(),
                    r.codec.clone(),
                    r.sample_rate,
                    r.bit_depth,
                    r.bitrate,
                    r.channels,
                ),
                r.skipped,
            )
        };
        for t in ["Duet", "Cut Short"] {
            assert_eq!(pick(&back, t), pick(&exported, t), "{t}");
        }
        assert_eq!(pick(&back, "Duet").4.as_deref(), Some("Singer One; Singer Two"));
        assert!(pick(&back, "Cut Short").10, "still a skip");

        // Restoring the same file again adds nothing.
        for l in parse_listens(&file).unwrap() {
            import_one(&db, to, &l, &mut HashSet::new()).await.unwrap();
        }
        assert_eq!(db.export_page(to, 100, 0).await.unwrap().len(), 2);
    }

    /// #107: a Spotify play and its copy relayed through a ListenBrainz
    /// archive come out the same in either import order. Here the Spotify
    /// export never saw the track finish, so it has no length and its
    /// thirty-second floor calls a minute a listen; the relayed copy knows the
    /// track runs 3:14, and by half-or-four-minutes a minute is a skip.
    #[cfg(not(feature = "postgres"))]
    #[tokio::test]
    async fn a_spotify_play_and_its_relayed_copy_agree_in_either_order() {
        const HEARD: &str = "60000";
        let spotify =
            SPOTIFY_ROW.replace("191430", HEARD).replace(r#""trackdone""#, r#""clickrow""#);
        let relayed =
            RELAYED_LINE.replace(r#""ms_played": 191430"#, &format!(r#""ms_played": {HEARD}"#));
        let entry = crate::spotify::parse(&[spotify.as_str()]).entries.remove(0);
        assert_eq!(entry.duration, None, "the export never saw it finish");
        assert!(!entry.skipped, "a minute, by the thirty-second floor");

        async fn from_spotify(db: &Database, uid: i64, e: &crate::spotify::Entry) {
            let (p, provenance) = spotify_listen(e);
            db.import_listen_in_run(uid, &p, e.skipped, provenance, &mut HashSet::new())
                .await
                .unwrap();
        }
        async fn from_archive(db: &Database, uid: i64, line: &str) {
            for l in parse_listens(line).unwrap() {
                import_one(db, uid, &l, &mut HashSet::new()).await.unwrap();
            }
        }

        let db = scratch_db().await;
        let first = db.create_user("spotify-first", None, "pw", "user").await.unwrap();
        let second = db.create_user("archive-first", None, "pw", "user").await.unwrap();
        from_spotify(&db, first, &entry).await;
        from_archive(&db, first, &relayed).await;
        from_archive(&db, second, &relayed).await;
        from_spotify(&db, second, &entry).await;

        for (who, uid) in [("Spotify first", first), ("archive first", second)] {
            let rows = db.export_page(uid, 10, 0).await.unwrap();
            let got: Vec<(bool, Option<i64>)> =
                rows.iter().map(|r| (r.skipped, r.duration)).collect();
            assert_eq!(
                got,
                vec![(true, Some(194))],
                "{who}: one play, a skip by half-or-four-minutes"
            );
        }
    }

    /// A Spotify export and a ListenBrainz archive relaying it, imported into
    /// two fresh databases in the two orders, each file then imported again:
    /// every row of each, oldest first. The second pass must change nothing.
    #[cfg(not(feature = "postgres"))]
    async fn both_orders(export: &str, archive: &str) -> [Vec<HeldRow>; 2] {
        async fn from_export(db: &Database, uid: i64, export: &str) {
            let mut claimed = HashSet::new();
            for e in &crate::spotify::parse(&[export]).entries {
                let (p, provenance) = spotify_listen(e);
                db.import_listen_in_run(uid, &p, e.skipped, provenance, &mut claimed)
                    .await
                    .unwrap();
            }
        }
        async fn from_archive(db: &Database, uid: i64, archive: &str) {
            let mut claimed = HashSet::new();
            for l in parse_listens(archive).unwrap() {
                import_one(db, uid, &l, &mut claimed).await.unwrap();
            }
        }
        let mut out: [Vec<HeldRow>; 2] = [Vec::new(), Vec::new()];
        for (i, export_first) in [true, false].into_iter().enumerate() {
            let (db, url) = scratch_db_at().await;
            let uid = db.create_user("orders", None, "pw", "user").await.unwrap();
            for _pass in 0..2 {
                if export_first {
                    from_export(&db, uid, export).await;
                    from_archive(&db, uid, archive).await;
                } else {
                    from_archive(&db, uid, archive).await;
                    from_export(&db, uid, export).await;
                }
                let rows = held_rows(&url).await;
                if out[i].is_empty() {
                    out[i] = rows;
                } else {
                    assert_eq!(rows, out[i], "imported again, export first: {export_first}");
                }
            }
        }
        out
    }

    /// #107, the guess: one cut-short play marked `trackdone` makes the
    /// export guess the track is 0:30, so thirty seconds is a listen; the
    /// relayed copy has Spotify's own 3:14, by which it is a skip. Spotify's
    /// figure decides, and takes the guess's place, whichever came first.
    #[cfg(not(feature = "postgres"))]
    #[tokio::test]
    async fn spotifys_own_length_beats_the_exports_guess_in_either_order() {
        let export = SPOTIFY_ROW
            .replace("191430", "30000")
            .replace(r#""reason_end": "logout""#, r#""reason_end": "trackdone""#);
        let archive = RELAYED_LINE.replace(r#""ms_played": 191430"#, r#""ms_played": 30000"#);
        let e = &crate::spotify::parse(&[export.as_str()]).entries[0];
        assert_eq!((e.duration, e.skipped), (Some(30), false), "the export's guess");

        for (who, rows) in
            ["export first", "archive first"].iter().zip(both_orders(&export, &archive).await)
        {
            let got: Vec<_> = rows.iter().map(|r| (r.skipped, r.duration, r.listened_ms)).collect();
            assert_eq!(got, vec![(true, Some(194), Some(30000))], "{who}");
        }
    }

    /// #107, the rounding: 97.1 s of a 194,480 ms track is under half of it,
    /// though over half of the 194 whole seconds stored. The export knows no
    /// length here, so the verdict comes from the relayed copy's figure, in
    /// its milliseconds, whichever came first.
    #[cfg(not(feature = "postgres"))]
    #[tokio::test]
    async fn a_merged_spotify_play_is_judged_in_milliseconds() {
        let export = SPOTIFY_ROW.replace("191430", "97100");
        let archive = RELAYED_LINE.replace(r#""ms_played": 191430"#, r#""ms_played": 97100"#);
        let e = &crate::spotify::parse(&[export.as_str()]).entries[0];
        assert_eq!((e.duration, e.skipped), (None, false), "no length: the thirty-second floor");

        for (who, rows) in
            ["export first", "archive first"].iter().zip(both_orders(&export, &archive).await)
        {
            let got: Vec<_> = rows.iter().map(|r| (r.skipped, r.duration)).collect();
            assert_eq!(got, vec![(true, Some(194))], "{who}");
        }
    }

    /// #107, the same second: a 0.2-second false start and the play after it
    /// begin in one second, so they share the play's key. Both are kept, the
    /// listen as a listen, and the relayed copy of the listen finds the
    /// listen, whichever file came first.
    #[cfg(not(feature = "postgres"))]
    #[tokio::test]
    async fn two_plays_begun_in_one_second_are_both_kept_in_either_order() {
        let false_start = r#"{"ts": "2024-04-15T02:27:29Z", "platform": "android", "ms_played": 212,
            "master_metadata_track_name": "La grenade", "master_metadata_album_artist_name": "Clara Luciani",
            "master_metadata_album_album_name": "Sainte-Victoire",
            "spotify_track_uri": "spotify:track:7ixCRBD0FZMRBeOBhTu2KD", "spotify_episode_uri": null,
            "audiobook_uri": null, "reason_start": "playbtn", "reason_end": "endplay", "skipped": false}"#;
        // The listen listed first, the false start after it: the order of
        // the file must not decide which takes the key either.
        let export = SPOTIFY_ROW.replacen("}]", &format!("}}, {false_start}]"), 1);
        let parsed = crate::spotify::parse(&[export.as_str()]);
        assert_eq!(parsed.duplicates, 0, "not one play listed twice");
        let starts: Vec<_> = parsed.entries.iter().map(|e| (e.timestamp, e.ms_played)).collect();
        assert_eq!(starts, vec![(1713148049, 212), (1713148049, 191430)]);

        for (who, rows) in
            ["export first", "archive first"].iter().zip(both_orders(&export, RELAYED_LINE).await)
        {
            let mut got: Vec<_> = rows.iter().map(|r| (r.skipped, r.listened_ms)).collect();
            got.sort_by_key(|r| r.1);
            assert_eq!(got, vec![(true, Some(212)), (false, Some(191430))], "{who}");
        }
    }

    /// #155: Tapedeck's own export carries a declared format as declared; a
    /// malformed one is nothing, and a foreign rule's id is not kept.
    #[test]
    fn a_declared_format_comes_back_as_declared() {
        let of = |l: serde_json::Value| exported_declared(&l).map(|(f, by)| (f.label(), by));
        assert_eq!(
            of(serde_json::json!({
                "declared_format": {"codec": "opus", "bitrate": 128}, "declared_by": "rule:7"
            })),
            Some(("Opus 128 kbps".into(), "rule".into()))
        );
        assert_eq!(of(serde_json::json!({"declared_format": {"bitrate": 128}})), None);
        assert_eq!(of(serde_json::json!({"declared_format": null})), None);
        assert_eq!(of(serde_json::json!({"codec": "flac"})), None);
    }
}
