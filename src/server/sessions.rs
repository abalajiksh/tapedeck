//! Listening sessions as something you can look at and edit.
//!
//! A session ("sitting") is contiguous listening: a silence longer than the
//! user's gap starts a new one, and so does a change of device when both
//! listens name theirs. Since v0.138.0 (#102) the grouping is **derived**:
//! `scrobbles.session_id` is a cache the background settler (`db::sessions`)
//! keeps in step with the listens, the gap and the user's hand edits, and no
//! request has to ask for a regroup. The rules are in `crate::sittings`.
//!
//! The two edits a heuristic can't get right on its own are marks on the
//! edges between listens, not rewrites of the grouping, so they survive any
//! later change of gap:
//!
//! * **Merge**, when one sitting was split by a long pause, a phone call, or
//!   swapping apps mid-record.
//! * **Split**, when two unrelated sittings ran together because you never
//!   stopped for thirty minutes.

use crate::logging::OrWarn;
use crate::server::JsonObject;
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Json},
    routing::{get, post},
    Router,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use super::auth::{AuthUser, ReadAuth};
use super::models::ErrorResponse;
use super::AppState;
use crate::db::{ScrobbleRecord, SessionRow};
use crate::openapi::{BadRequest, Forbidden, NotFound, Unauthorized};
use utoipa::{IntoParams, ToSchema};

fn err(code: StatusCode, msg: impl Into<String>) -> axum::response::Response {
    (code, Json(ErrorResponse { code: code.as_u16(), error: msg.into() })).into_response()
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListQuery {
    /// Page size. 50 by default, at most 200.
    #[param(minimum = 1, maximum = 200, default = 50)]
    pub limit: Option<i64>,
    #[param(minimum = 0, default = 0)]
    pub offset: Option<i64>,
}

/// A page of sessions, newest first.
#[derive(Serialize, ToSchema)]
pub struct SessionList {
    pub sessions: Vec<SessionRow>,
    /// Rows in this page.
    pub count: usize,
    /// Sessions across every page.
    pub total: i64,
    /// Whether some listens are still waiting for the background settler —
    /// just after a change of gap, an import, or a burst of listens. The page
    /// can say "grouping…" and look again in a moment.
    pub settling: bool,
    /// Hours of history waiting to settle. Zero when `settling` is false.
    pub waiting_hours: i64,
}

/// One session and its listens, in play order.
#[derive(Serialize, ToSchema)]
pub struct SessionDetail {
    pub session: SessionRow,
    pub scrobbles: Vec<ScrobbleRecord>,
}

/// A session, as it stands after an edit.
#[derive(Serialize, ToSchema)]
pub struct OneSession {
    pub session: SessionRow,
}

/// The fallback answer to a merge whose surviving session could not be read
/// back.
#[derive(Serialize, ToSchema)]
pub struct MergedId {
    /// The surviving session.
    pub id: i64,
}

/// A merge's outcome: the surviving session, or just its id.
#[derive(Serialize, ToSchema)]
#[serde(untagged)]
#[allow(dead_code, clippy::large_enum_variant)] // describes the two bodies `merge` sends
pub enum Merged {
    Session(OneSession),
    Id(MergedId),
}

/// Both halves of a split, as they stand now.
#[derive(Serialize, ToSchema)]
pub struct SplitSessions {
    /// The original session, now ending before the split.
    pub session: Option<SessionRow>,
    /// The new session, starting at the listen you split at.
    pub new_session: Option<SessionRow>,
}

/// Listening sessions.
///
/// Scope: `read` *(since v0.120)*. Contiguous listening: a silence longer than your
/// session gap (30 minutes unless you chose another, `session_gap_secs` in
/// preferences) starts a new session, and so does a change of device when both
/// listens name theirs.
///
/// *(since v0.138.0)* Grouping happens in the background as listens arrive. A
/// listen can be without a session for a second or two, and for longer after a
/// change of gap; `settling` says when that is the case.
#[utoipa::path(
    get,
    path = "/api/v1/sessions",
    tag = "Sessions",
    security(("apiToken" = ["read"]), ("sessionCookie" = [])),
    params(ListQuery),
    responses(
        (status = 200, description = "OK.", body = SessionList),
        (status = 401, response = Unauthorized),
    )
)]
pub async fn list_sessions(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
    Query(q): Query<ListQuery>,
) -> impl IntoResponse {
    let (limit, offset) = match (
        super::bounded("limit", q.limit, 50, 1..=200),
        super::bounded("offset", q.offset, 0, 0..=i64::MAX),
    ) {
        (Ok(l), Ok(o)) => (l, o),
        (Err(e), _) | (_, Err(e)) => return super::bad_input(e),
    };
    let page = state.db.list_sessions(user.user_id, limit, offset);
    match tokio::try_join!(
        page,
        state.db.count_sessions(user.user_id),
        state.db.unsettled_session_hours(user.user_id)
    ) {
        Ok((sessions, total, waiting_hours)) => (
            StatusCode::OK,
            Json(SessionList {
                count: sessions.len(),
                total,
                sessions,
                settling: waiting_hours > 0,
                waiting_hours,
            }),
        )
            .into_response(),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

// GET /api/v1/sessions/:id — the session plus the listens in it, in play order.
/// One session and its listens.
///
/// Scope: `read` *(since v0.120)*.
#[utoipa::path(
    get,
    path = "/api/v1/sessions/{id}",
    tag = "Sessions",
    security(("apiToken" = ["read"]), ("sessionCookie" = [])),
    params(("id" = i64, Path)),
    responses(
        (status = 200, description = "OK.", body = SessionDetail),
        (status = 401, response = Unauthorized),
        (status = 404, response = NotFound),
    )
)]
async fn get_session(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
    Path(id): Path<i64>,
) -> impl IntoResponse {
    let session = match state.db.get_session(user.user_id, id).await {
        Ok(Some(s)) => s,
        Ok(None) => return err(StatusCode::NOT_FOUND, "Session not found"),
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    // A session shown with no listens would be a different session.
    let scrobbles = match state.db.session_scrobbles(user.user_id, id).await {
        Ok(v) => v,
        Err(e) => return super::read_failed("that session's listens", &e).into_response(),
    };
    (StatusCode::OK, Json(SessionDetail { session, scrobbles })).into_response()
}

/// A sitting's statistics, as served.
#[derive(Debug, Serialize, ToSchema)]
pub struct SessionStatsResponse {
    pub session_id: i64,
    /// False while the sitting is still settling or waiting for the
    /// statistics worker (a few minutes after its last listen). `stats` is
    /// null until then.
    pub ready: bool,
    /// Unix seconds.
    pub computed_at: Option<i64>,
    pub stats: Option<crate::session_stats::SessionStats>,
    /// At most five, in priority order after the reader's pins and hides.
    pub headlines: Vec<crate::session_stats::Headline>,
    /// "N metadata issues to fix", shown apart from the headlines.
    pub badge: Option<crate::session_stats::Headline>,
    /// Where the sitting stands among the user's others, read live.
    pub standing: crate::session_stats::Standing,
    /// Fixable metadata, open first. Advisory: nothing changes on its own.
    pub hygiene: Vec<crate::db::HygieneRow>,
}

// GET /api/v1/sessions/:id/stats — computed by the background worker once a
// sitting settles (`db::session_stats`); the percentiles are read live.
/// One session's statistics.
///
/// Every share carries the population it is a share *of* (`population`,
/// `k`, `n`, `coverage`), and a statistic whose minimum sample is not met is
/// `suppressed` with a `reason`. Genre statistics are artist-level. Skips are
/// counted apart and say nothing about why.
///
/// Scope: `read` *(since v0.139)*.
#[utoipa::path(
    get,
    path = "/api/v1/sessions/{id}/stats",
    tag = "Sessions",
    security(("apiToken" = ["read"]), ("sessionCookie" = [])),
    params(("id" = i64, Path, example = 1)),
    responses(
        (status = 200, description = "OK.", body = SessionStatsResponse),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
        (status = 404, response = NotFound),
    )
)]
pub(crate) async fn session_stats(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
    Path(id): Path<i64>,
) -> impl IntoResponse {
    match state.db.get_session(user.user_id, id).await {
        Ok(Some(_)) => {}
        Ok(None) => return err(StatusCode::NOT_FOUND, "Session not found"),
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
    match session_stats_body(&state, user.user_id, id).await {
        Ok(body) => (StatusCode::OK, Json(body)).into_response(),
        Err(e) => super::read_failed("that session's statistics", &e).into_response(),
    }
}

/// The response body, shared with the MCP tool.
pub(crate) async fn session_stats_body(
    state: &AppState,
    user_id: i64,
    id: i64,
) -> Result<SessionStatsResponse, sqlx::Error> {
    let hygiene = state.db.session_hygiene_of(user_id, id).await?;
    let Some(stored) = state.db.session_stats_of(user_id, id).await? else {
        return Ok(SessionStatsResponse {
            session_id: id,
            ready: false,
            computed_at: None,
            stats: None,
            headlines: Vec::new(),
            badge: None,
            standing: Default::default(),
            hygiene,
        });
    };
    let tz = super::scrobbles::user_tz_for(state, user_id).await;
    let standing = state.db.session_standing(user_id, &stored, tz).await?;
    let prefs = state.db.headline_prefs(user_id).await;
    let (headlines, badge) =
        crate::session_stats::with_population(&stored.stats.headlines, &standing, &prefs);
    Ok(SessionStatsResponse {
        session_id: id,
        ready: true,
        computed_at: Some(stored.computed_at),
        stats: Some(stored.stats),
        headlines,
        badge,
        standing,
        hygiene,
    })
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct OverviewQuery {
    /// `90d`, `1y` (the default), `all`, or a report period's key: `2026`,
    /// `2026-08`, `2026-W31`.
    #[param(
        example = "1y",
        pattern = "^(90d|1y|all|[0-9]{4}(-(0?[1-9]|1[0-2])|-W(0?[1-9]|[1-4][0-9]|5[0-3]))?)$"
    )]
    pub range: Option<String>,
}

/// `90d`, `1y`, `all`, or a report key: four-digit year, then `-MM` or
/// `-Www` (one or two digits), as `OverviewQuery::range` publishes.
fn overview_range_ok(r: &str) -> bool {
    if matches!(r, "90d" | "1y" | "all") {
        return true;
    }
    let digits = |s: &str, n: std::ops::RangeInclusive<usize>| {
        n.contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit())
    };
    match r.split_once('-') {
        None => digits(r, 4..=4),
        Some((y, rest)) => {
            digits(y, 4..=4) && digits(rest.strip_prefix('W').unwrap_or(rest), 1..=2)
        }
    }
}

/// The Sessions overview.
///
/// *(since v0.139.0)* Seven modules over your settled sittings, read from
/// their stored statistics: your typical session, where the hours go (share
/// of sittings against share of listening hours by length), when sessions
/// happen and your recurring slots, how you listen (albums, artist dives,
/// mixes, loops) over time, comfort against exploration, the kinds of
/// session clustering finds, and sittings worth remembering. Drop-ins of 1–2
/// listens are counted and kept out of every shape figure. A module without
/// enough sittings is null, with the reason in `empty`; every takeaway
/// sentence comes from a template. Not scoped by service or player.
#[utoipa::path(
    get,
    path = "/api/v1/sessions/overview",
    tag = "Sessions",
    security(("apiToken" = ["read"]), ("sessionCookie" = [])),
    params(OverviewQuery),
    responses(
        (status = 200, description = "OK.", body = crate::session_stats::overview::Overview),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
    )
)]
pub(crate) async fn sessions_overview(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
    Query(q): Query<OverviewQuery>,
) -> impl IntoResponse {
    let range = q.range.as_deref().unwrap_or("1y");
    // The published pattern, checked: `period_bounds` alone took `0` or
    // `+7652328703554` as a year (Schemathesis, v0.140.0).
    if !overview_range_ok(range) {
        return err(
            StatusCode::BAD_REQUEST,
            "range must be 90d, 1y, all, or a period key such as 2026, 2026-08 or 2026-W31",
        );
    }
    match state.db.sessions_overview(user.user_id, range).await {
        Ok(Some(o)) => (StatusCode::OK, Json(o)).into_response(),
        Ok(None) => err(
            StatusCode::BAD_REQUEST,
            "range must be 90d, 1y, all, or a period key such as 2026, 2026-08 or 2026-W31",
        ),
        Err(e) => super::read_failed("the sessions overview", &e).into_response(),
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct MergeRequest {
    /// Two or more session ids. The earliest survives.
    #[schema(min_items = 2)]
    pub ids: Vec<i64>,
}

/// Merge sessions.
///
/// Keeps the **earliest** session's identity — its id and uuid are what
/// anything else already refers to. Ownership is checked for every id
/// before anything moves, so a merge naming someone else's session changes
/// nothing rather than half-completing.
///
/// *(since v0.138.0)* A merge is remembered as a "join" between each pair of
/// listens from the first session's start to the last one's end, so it
/// survives any later change of gap. A session lying between the ones named
/// is folded in too: a session is contiguous. A folded session's name and
/// notes carry over where the survivor has none.
#[utoipa::path(
    post,
    path = "/api/v1/sessions/merge",
    tag = "Sessions",
    request_body = MergeRequest,
    responses(
        (status = 200, description = "Merged. The surviving session.", body = Merged),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 404, description = "A session is not yours.", body = ErrorResponse),
    )
)]
async fn merge(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    JsonObject(mut body): JsonObject<MergeRequest>,
) -> impl IntoResponse {
    // The same sitting named twice is one sitting. Merging it with itself
    // would mark a join on every listen in it, which outlives any later split.
    body.ids.sort_unstable();
    body.ids.dedup();
    if body.ids.len() < 2 {
        return err(StatusCode::BAD_REQUEST, "Merging takes at least two different sessions");
    }
    match state.db.merge_sessions(user.user_id, &body.ids).await {
        // `None` means one of the ids wasn't the caller's — nothing was moved.
        // One of them is not yours, or does not exist: a 404, as for any id.
        Ok(None) => err(StatusCode::NOT_FOUND, "Those sessions can't be merged"),
        Ok(Some(id)) => match state.db.get_session(user.user_id, id).await {
            Ok(Some(s)) => (StatusCode::OK, Json(OneSession { session: s })).into_response(),
            _ => (StatusCode::OK, Json(MergedId { id })).into_response(),
        },
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct SplitRequest {
    /// The listen that starts the new session.
    pub at_scrobble_id: i64,
}

/// Split a session at a listen.
///
/// Splitting at the *first* listen is a no-op, not an error — it would
/// leave one empty half, which is the session you already had. Aggregates
/// are recomputed from the listens rather than adjusted arithmetically.
///
/// *(since v0.138.0)* A split is remembered as a "cut" before that listen, so
/// it survives any later change of gap. The first half keeps the session's
/// id, uuid, name and notes.
#[utoipa::path(
    post,
    path = "/api/v1/sessions/{id}/split",
    tag = "Sessions",
    params(("id" = i64, Path)),
    request_body = SplitRequest,
    responses(
        (status = 200, description = "Split.", body = SplitSessions),
        (status = 400, description = "That listen is not in this session, or is already its first.", body = ErrorResponse),
        (status = 401, response = Unauthorized),
        (status = 404, response = NotFound),
        (status = 409, description = "That listen is not in this session, or is already its first.", body = ErrorResponse),
    )
)]
async fn split(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<i64>,
    JsonObject(body): JsonObject<SplitRequest>,
) -> impl IntoResponse {
    match state.db.split_session(user.user_id, id, body.at_scrobble_id).await {
        Ok(None) => err(
            StatusCode::CONFLICT,
            "Nothing to split there — that listen isn't in this session, or it's already the first",
        ),
        Ok(Some(new_id)) => {
            let new = state
                .db
                .get_session(user.user_id, new_id)
                .await
                .or_warn("split: get_session")
                .flatten();
            let old = state
                .db
                .get_session(user.user_id, id)
                .await
                .or_warn("split: get_session")
                .flatten();
            (StatusCode::OK, Json(SplitSessions { session: old, new_session: new })).into_response()
        }
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

/// Every field is optional and distinguishes absent ("leave alone") from an
/// explicit `null` ("clear").
#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateSession {
    /// Retag every listen in the sitting with this chain. Present-and-null
    /// clears the chain; absent leaves it alone. Must be one of your chains.
    #[serde(default, deserialize_with = "double_option")]
    #[schema(value_type = Option<i64>)]
    pub chain_id: Option<Option<i64>>,
    /// Name the sitting.
    #[serde(default, deserialize_with = "double_option_str")]
    #[schema(value_type = Option<String>)]
    pub title: Option<Option<String>>,
    /// Which variant of the chain — "with the microlinear", "on the Hexas".
    /// Only read alongside `chain_id`, and rewritten whenever it is, since a
    /// variant belongs to one chain.
    #[serde(default, deserialize_with = "double_option")]
    #[schema(value_type = Option<i64>)]
    pub chain_variant_id: Option<Option<i64>>,
    /// A note about the sitting. Not a liner note about a record — that is
    /// `/api/v1/notes`, which hangs off an entity or a single listen.
    #[serde(default, deserialize_with = "double_option_str")]
    #[schema(value_type = Option<String>)]
    pub notes: Option<Option<String>>,
}

fn double_option<'de, D>(de: D) -> Result<Option<Option<i64>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<i64>::deserialize(de).map(Some)
}

fn double_option_str<'de, D>(de: D) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<String>::deserialize(de).map(Some)
}

// PATCH /api/v1/sessions/:id — retag the whole sitting, or name it.
/// Retag, name or annotate a whole sitting.
///
/// Session-only. Setting `chain_id` rewrites the chain on every listen in the
/// sitting.
#[utoipa::path(
    patch,
    path = "/api/v1/sessions/{id}",
    tag = "Sessions",
    params(("id" = i64, Path)),
    request_body = UpdateSession,
    responses(
        (status = 200, description = "Updated. The session as it now stands.", body = OneSession),
        (status = 400, description = "A variant of another chain, or a variant without a chain.", body = ErrorResponse),
        (status = 401, response = Unauthorized),
        (status = 404, response = NotFound),
    )
)]
async fn update_session(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<i64>,
    JsonObject(body): JsonObject<UpdateSession>,
) -> impl IntoResponse {
    match state.db.get_session(user.user_id, id).await {
        Ok(Some(_)) => {}
        Ok(None) => return err(StatusCode::NOT_FOUND, "Session not found"),
        Err(e) => return super::read_failed("that session", &e).into_response(),
    }

    if let Some(chain) = body.chain_id {
        // A chain id from a request body is user input — check it's theirs.
        if let Some(cid) = chain {
            match state.db.get_chain(user.user_id, cid).await {
                Ok(Some(_)) => {}
                Ok(None) => return err(StatusCode::NOT_FOUND, "Unknown signal chain"),
                Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
            }
        }
        // A variant has to belong to the chain it is being paired with, or the
        // listen resolves to components that were never fitted together.
        let variant = body.chain_variant_id.flatten();
        if let (Some(cid), Some(vid)) = (chain, variant) {
            match state.db.variant_fits_chain(user.user_id, vid, cid).await {
                Ok(true) => {}
                Ok(false) => {
                    return err(StatusCode::BAD_REQUEST, "That variant belongs to another chain")
                }
                Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
            }
        }
        if variant.is_some() && chain.is_none() {
            return err(StatusCode::BAD_REQUEST, "A variant needs a chain");
        }
        if let Err(e) = state.db.set_session_chain(user.user_id, id, chain, variant).await {
            return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
        }
    }

    if let Some(notes) = body.notes {
        if let Err(e) = state.db.set_session_notes(user.user_id, id, notes.as_deref()).await {
            return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
        }
    }

    if let Some(title) = body.title {
        if let Err(e) = state.db.set_session_title(user.user_id, id, title.as_deref()).await {
            return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
        }
    }

    match state.db.get_session(user.user_id, id).await {
        Ok(Some(s)) => (StatusCode::OK, Json(OneSession { session: s })).into_response(),
        _ => err(StatusCode::NOT_FOUND, "Session not found"),
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct RebuildRequest {
    /// Seconds of silence that start a new session. Saved as your
    /// `session_gap_secs` preference. Between 5 minutes and 4 hours; your
    /// current gap when absent.
    #[schema(minimum = 300, maximum = 14400)]
    pub gap_seconds: Option<i64>,
}

// ── Regrouping a whole history ──
//
// Until v0.138.0 this rewrote `session_id` on every listen in a background
// task and discarded hand edits. Sittings are derived now (#102): this saves
// the gap, marks the whole history, and the settler does the work in short
// transactions, newest first. The job here only watches the marks drain, so a
// restart loses the progress report and nothing else — the marks are in the
// database and the settler carries on.

/// One regroup, as it runs.
#[derive(Clone, Serialize, ToSchema)]
pub struct RebuildJob {
    pub job_id: String,
    #[serde(skip)]
    pub user_id: i64,
    /// `running`, `done` or `error`.
    pub state: String,
    /// Sessions there are now. Only meaningful once `state` is `done`.
    pub sessions: u64,
    /// Listens in a session. Only meaningful once `state` is `done`.
    pub listens: u64,
    /// A sentence saying how it went — the error, when `state` is `error`.
    pub status: String,
    /// Unix seconds.
    pub started_at: i64,
}

/// A regroup, begun.
#[derive(Serialize, ToSchema)]
pub struct RebuildStarted {
    /// Poll `/api/v1/sessions/rebuild/{job_id}` with this.
    pub job_id: String,
    /// Always `running`.
    pub state: &'static str,
}

/// A regroup is already running; attach to it.
#[derive(Serialize, ToSchema)]
pub struct RebuildRunning {
    /// Always 409.
    pub code: u16,
    pub error: &'static str,
    /// The running regroup.
    pub job_id: String,
}

pub type RebuildRegistry = Arc<Mutex<HashMap<String, RebuildJob>>>;

fn now_secs() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs()
        as i64
}

/// Regroup every listen into sessions.
///
/// Session-only. Saves `gap_seconds` as your session gap and regroups the
/// whole history by it, in the background. **Not destructive** *(since
/// v0.138.0)*: merges and splits are remembered as marks between listens and
/// survive, and a session keeps its name, notes and uuid when it still opens
/// on the same listen.
///
/// Rarely needed: listens are grouped as they arrive, and changing
/// `session_gap_secs` in preferences regroups by itself. Answers `202` with a
/// `job_id`; poll `/api/v1/sessions/rebuild/{job_id}`. One per user at a time —
/// a second request while one runs is a **409** carrying the running `job_id`.
#[utoipa::path(
    post,
    path = "/api/v1/sessions/rebuild",
    tag = "Sessions",
    request_body = RebuildRequest,
    responses(
        (status = 202, description = "Started.", body = RebuildStarted),
        (status = 400, response = BadRequest),
        (status = 409, description = "A regroup is already running; the body carries its `job_id`.", body = RebuildRunning),
        (status = 401, response = Unauthorized),
    )
)]
async fn rebuild(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    JsonObject(body): JsonObject<RebuildRequest>,
) -> impl IntoResponse {
    let current = match state.db.session_gap(user.user_id).await {
        Ok(g) => g,
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let gap = match super::bounded(
        "gap_seconds",
        body.gap_seconds,
        current.clamp(crate::sittings::MIN_GAP_SECS, crate::sittings::MAX_GAP_SECS),
        crate::sittings::MIN_GAP_SECS..=crate::sittings::MAX_GAP_SECS,
    ) {
        Ok(g) => g,
        Err(e) => return super::bad_input(e),
    };

    let job_id = {
        use rand::Rng;
        hex::encode(rand::rng().random::<[u8; 8]>())
    };
    // One at a time per user, decided under a single lock acquisition, so two
    // clicks cannot both start one.
    let claimed = {
        let Ok(mut m) = state.rebuilds.lock() else {
            return err(StatusCode::INTERNAL_SERVER_ERROR, "Could not read the rebuild registry");
        };
        match m.values().find(|j| j.user_id == user.user_id && j.state == "running") {
            Some(running) => Err(running.job_id.clone()),
            None => {
                m.retain(|_, j| j.state == "running" || j.user_id != user.user_id);
                m.insert(
                    job_id.clone(),
                    RebuildJob {
                        job_id: job_id.clone(),
                        user_id: user.user_id,
                        state: "running".into(),
                        sessions: 0,
                        listens: 0,
                        status: "Regrouping your listens…".into(),
                        started_at: now_secs(),
                    },
                );
                Ok(())
            }
        }
    };
    if let Err(running) = claimed {
        return (
            StatusCode::CONFLICT,
            Json(RebuildRunning {
                code: 409,
                error: "A rebuild is already running",
                job_id: running,
            }),
        )
            .into_response();
    }

    let saved = state
        .db
        .merge_preferences(user.user_id, &serde_json::json!({ "session_gap_secs": gap }))
        .await;
    let marked = match saved {
        Ok(_) => state.db.mark_all_sessions(user.user_id).await,
        Err(e) => Err(e),
    };
    if let Err(e) = marked {
        if let Ok(mut m) = state.rebuilds.lock() {
            m.remove(&job_id);
        }
        return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    (StatusCode::ACCEPTED, Json(RebuildStarted { job_id, state: "running" })).into_response()
}

/// How a running regroup is going.
///
/// Session-only, and scoped to the caller — an unknown id and someone
/// else's are the same 404, so polling cannot be used to learn that a job
/// exists. `done` once no hour of your history is waiting to settle.
///
/// The registry is in memory, so a job is lost if the process restarts. The
/// regroup is not: what is left to do is recorded in the database, and the
/// settler picks it up again on start.
#[utoipa::path(
    get,
    path = "/api/v1/sessions/rebuild/{job_id}",
    tag = "Sessions",
    params(("job_id" = String, Path, description = "From the `202` that started it.")),
    responses(
        (status = 200, description = "OK.", body = RebuildJob),
        (status = 401, response = Unauthorized),
        (status = 404, response = NotFound),
    )
)]
async fn rebuild_status(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(job_id): Path<String>,
) -> impl IntoResponse {
    let job = state
        .rebuilds
        .lock()
        .ok()
        .and_then(|m| m.get(&job_id).cloned())
        .filter(|j| j.user_id == user.user_id);
    let Some(mut job) = job else {
        return err(
            StatusCode::NOT_FOUND,
            "No such rebuild — it may have finished before this process restarted",
        );
    };
    if job.state == "running" {
        match state.db.unsettled_session_hours(user.user_id).await {
            Ok(0) => {
                let listed = state
                    .db
                    .count_sessions(user.user_id)
                    .await
                    .or_warn("rebuild: count")
                    .unwrap_or(0);
                let linked = state
                    .db
                    .linked_listens(user.user_id)
                    .await
                    .or_warn("rebuild: linked")
                    .unwrap_or(0);
                job.state = "done".into();
                job.sessions = listed as u64;
                job.listens = linked as u64;
                job.status = format!(
                    "Regrouped {linked} listen{} into {listed} session{}",
                    if linked == 1 { "" } else { "s" },
                    if listed == 1 { "" } else { "s" }
                );
            }
            Ok(waiting) => {
                job.status = format!(
                    "Regrouping your listens… {waiting} hour{} of history to go",
                    if waiting == 1 { "" } else { "s" }
                );
            }
            Err(e) => {
                job.state = "error".into();
                job.status = e.to_string();
            }
        }
        if let Ok(mut m) = state.rebuilds.lock() {
            m.insert(job.job_id.clone(), job.clone());
        }
    }
    (StatusCode::OK, Json(job)).into_response()
}

// ── The gap preview ──

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct GapPreviewQuery {
    /// The gap to preview, in seconds: 5 minutes to 4 hours. Your current gap
    /// when absent.
    #[param(minimum = 300, maximum = 14400)]
    pub gap_seconds: Option<i64>,
}

/// What one gap makes of your history.
#[derive(Serialize, ToSchema)]
pub struct GapShape {
    /// Seconds.
    pub gap_seconds: i64,
    pub sessions: usize,
    /// Listens in the median session.
    pub median_listens: usize,
    /// Listens in the longest session.
    pub longest_listens: usize,
    /// Breaks between sessions that lie within five minutes of this gap either
    /// way: the ones a small change of gap, or of a clock, would flip.
    pub fragile_breaks: usize,
}

/// Where your own pauses suggest the gap goes.
#[derive(Serialize, ToSchema)]
pub struct GapSuggestion {
    /// Seconds, a whole number of minutes.
    pub gap_seconds: i64,
    /// Whether your history has a real break there. When false the suggestion
    /// is only the shallowest point of a flat landscape, and the default is as
    /// good as any.
    pub clear: bool,
    /// How common pauses of about that length are, relative to the typical
    /// length between 10 and 90 minutes. Lower is a clearer break.
    pub depth: f64,
    /// Pauses between 5 minutes and 6 hours the estimate was made from.
    pub pauses: usize,
}

/// One listen, for an example.
#[derive(Serialize, ToSchema)]
pub struct GapListen {
    pub title: String,
    pub artist: String,
    /// Unix seconds.
    pub at: i64,
}

/// A session the previewed gap would treat differently.
#[derive(Serialize, ToSchema)]
pub struct GapChange {
    /// `split`: one of today's sessions would break in two here. `join`: two of
    /// today's sessions would become one.
    pub kind: &'static str,
    /// The pause, in seconds.
    pub pause_seconds: i64,
    /// The last listen before the pause and the first after it.
    pub before: GapListen,
    pub after: GapListen,
    /// Today's session (for a split) or the span of both (for a join).
    pub from: i64,
    pub to: i64,
    pub listens: usize,
    /// The name of a named session this touches.
    pub named: Option<String>,
}

/// What a session gap would make of your history, before you choose it.
#[derive(Serialize, ToSchema)]
pub struct GapPreview {
    /// Your gap now.
    pub current: GapShape,
    /// The gap asked about.
    pub preview: GapShape,
    /// From your own pauses. Absent with too little history to say.
    pub suggestion: Option<GapSuggestion>,
    /// One plain sentence about the suggestion.
    pub verdict: String,
    /// The newest sessions the previewed gap would split or join, from the
    /// last 90 days. At most eight.
    pub changes: Vec<GapChange>,
    /// How many splits and joins there would be in the last 90 days.
    pub changes_recent: usize,
    /// Named sessions in your whole history the change would touch.
    pub named: Vec<String>,
}

/// Preview a session gap.
///
/// Scope: `read` *(since v0.138.0)*. Reads only. Says what the gap would make
/// of your history — how many sessions, how long, how many breaks lie close to
/// the line — beside your current gap, with the newest sessions it would split
/// or join as examples, and where your own pauses suggest the gap goes.
#[utoipa::path(
    get,
    path = "/api/v1/sessions/gap-preview",
    tag = "Sessions",
    security(("apiToken" = ["read"]), ("sessionCookie" = [])),
    params(GapPreviewQuery),
    responses(
        (status = 200, description = "OK.", body = GapPreview),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
    )
)]
async fn gap_preview(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
    Query(q): Query<GapPreviewQuery>,
) -> impl IntoResponse {
    use crate::sittings::{MAX_GAP_SECS, MIN_GAP_SECS};
    let current = match state.db.session_gap(user.user_id).await {
        Ok(g) => g,
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let gap = match super::bounded(
        "gap_seconds",
        q.gap_seconds,
        current.clamp(MIN_GAP_SECS, MAX_GAP_SECS),
        MIN_GAP_SECS..=MAX_GAP_SECS,
    ) {
        Ok(g) => g,
        Err(e) => return super::bad_input(e),
    };
    let rows = match state.db.session_preview_rows(user.user_id).await {
        Ok(r) => r,
        Err(e) => return super::read_failed("your listens", &e).into_response(),
    };
    let named = match state.db.named_session_titles(user.user_id).await {
        Ok(n) => n,
        Err(e) => return super::read_failed("your sessions", &e).into_response(),
    };
    let now = now_secs();
    match tokio::task::spawn_blocking(move || preview(&rows, &named, current, gap, now)).await {
        Ok(p) => (StatusCode::OK, Json(p)).into_response(),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

/// The preview's arithmetic, off the async workers.
fn preview(
    rows: &[(crate::sittings::Listen, String, String)],
    named: &HashMap<i64, String>,
    current: i64,
    gap: i64,
    now: i64,
) -> GapPreview {
    use crate::sittings as s;
    let listens: Vec<s::Listen> = rows.iter().map(|r| r.0.clone()).collect();
    let edges = s::edges(&listens);
    let shape_of = |g: i64| {
        let sh = s::shape(&listens, &edges, g);
        GapShape {
            gap_seconds: g,
            sessions: sh.sittings,
            median_listens: sh.median_listens,
            longest_listens: sh.longest_listens,
            fragile_breaks: sh.fragile,
        }
    };
    let suggestion = s::suggest(&edges);
    let minutes = |g: i64| g / 60;
    let verdict = match &suggestion {
        None => {
            "Not enough listening yet to say where your sessions break. 30 minutes is a sensible \
                 start."
                .to_string()
        }
        Some(sg) if sg.clear => format!(
            "Your history has a clear break around {} minutes: pauses that long are rare for you \
             ({:.0}% of the usual), so a gap there separates your sessions cleanly.",
            minutes(sg.gap),
            sg.depth * 100.0
        ),
        Some(sg) => format!(
            "Your history has no clear break: pauses from about 15 minutes to an hour are all \
             about as common, so any gap in that range fits about as well. The shallowest point \
             is {} minutes ({:.0}% of the usual) — 30 minutes is as good a choice as any.",
            minutes(sg.gap),
            sg.depth * 100.0
        ),
    };

    // Which of today's sessions each listen is in, and each session's span.
    let mut group_of = vec![0usize; listens.len()];
    let mut spans: Vec<(usize, usize)> = Vec::new();
    if !listens.is_empty() {
        let mut start = 0usize;
        for e in &edges {
            if s::edge_opens(e, current) {
                spans.push((start, e.index - 1));
                start = e.index;
            }
        }
        spans.push((start, listens.len() - 1));
        for (g, &(a, b)) in spans.iter().enumerate() {
            for slot in &mut group_of[a..=b] {
                *slot = g;
            }
        }
    }
    let name_of = |i: usize| listens[i].session_id.and_then(|sid| named.get(&sid).cloned());
    let listen = |i: usize| GapListen {
        title: rows[i].1.clone(),
        artist: rows[i].2.clone(),
        at: listens[i].ts,
    };

    let recent_from = now - 90 * 86_400;
    let mut changes = Vec::new();
    let mut changes_recent = 0usize;
    let mut touched_names: Vec<String> = Vec::new();
    for e in edges.iter().rev() {
        let (was, will) = (s::edge_opens(e, current), s::edge_opens(e, gap));
        if was == will {
            continue;
        }
        let i = e.index;
        let (from_g, to_g) =
            if will { (group_of[i], group_of[i]) } else { (group_of[i - 1], group_of[i]) };
        let (a, b) = (spans[from_g].0, spans[to_g].1);
        let names: Vec<String> =
            [name_of(spans[from_g].0), name_of(spans[to_g].0)].into_iter().flatten().collect();
        for n in &names {
            if !touched_names.contains(n) {
                touched_names.push(n.clone());
            }
        }
        if listens[i].ts < recent_from {
            continue;
        }
        changes_recent += 1;
        if changes.len() < 8 {
            changes.push(GapChange {
                kind: if will { "split" } else { "join" },
                pause_seconds: e.silence,
                before: listen(i - 1),
                after: listen(i),
                from: listens[a].ts,
                to: listens[b].end(),
                listens: b + 1 - a,
                named: names.first().cloned(),
            });
        }
    }

    GapPreview {
        current: shape_of(current),
        preview: shape_of(gap),
        suggestion: suggestion.map(|sg| GapSuggestion {
            gap_seconds: sg.gap,
            clear: sg.clear,
            depth: sg.depth,
            pauses: sg.silences,
        }),
        verdict,
        changes,
        changes_recent,
        named: touched_names,
    }
}

#[derive(utoipa::OpenApi)]
#[openapi(paths(
    list_sessions,
    get_session,
    session_stats,
    sessions_overview,
    update_session,
    merge,
    split,
    rebuild,
    rebuild_status,
    gap_preview
))]
pub struct Api;

pub fn create_sessions_router() -> Router<Arc<AppState>> {
    Router::new()
        // `merge` is registered before `/:id` — matchit prefers a static
        // sibling, but the order is kept explicit the way `sources.rs` does it.
        .route("/api/v1/sessions/merge", post(merge))
        .route("/api/v1/sessions/rebuild", post(rebuild))
        // A literal segment deeper than "/:id", so matchit tells them apart.
        .route("/api/v1/sessions/rebuild/:job_id", get(rebuild_status))
        .route("/api/v1/sessions/gap-preview", get(gap_preview))
        .route("/api/v1/sessions/overview", get(sessions_overview))
        .route("/api/v1/sessions", get(list_sessions))
        .route("/api/v1/sessions/:id", get(get_session).patch(update_session))
        .route("/api/v1/sessions/:id/split", post(split))
        .route("/api/v1/sessions/:id/stats", get(session_stats))
}

#[cfg(test)]
mod tests {
    use super::overview_range_ok;

    #[test]
    fn overview_range_takes_what_the_spec_publishes() {
        for ok in ["90d", "1y", "all", "2026", "2026-08", "2026-8", "2026-W31", "2026-W1"] {
            assert!(overview_range_ok(ok), "{ok}");
        }
        for bad in [
            "",
            "0",
            "+2026",
            "20260",
            "2026-",
            "2026-123",
            "2026-W",
            "+7652328703554-W2964",
            "30d",
        ] {
            assert!(!overview_range_ok(bad), "{bad}");
        }
    }
}
