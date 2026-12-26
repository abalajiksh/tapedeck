//! The Statistics tabs: one endpoint a tab, each one pass over the history
//! (`crate::statistics` has the folds and says what counts as what).

use axum::{
    extract::{Query, State},
    response::{IntoResponse, Json, Response},
    routing::get,
    Router,
};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use utoipa::IntoParams;

use super::auth::ReadAuth;
use super::scrobbles::SourceScope;
use super::AppState;
use crate::db::ChartSource;
use crate::openapi::{BadRequest, Forbidden, Unauthorized};
use crate::statistics::{self as stats, History, Window};

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct WindowQuery {
    /// `d7` or `last30`, rolling back from now; `this_year`, from 1 January;
    /// `all`, the default; or one calendar period: a year (`2025`), a month
    /// (`2026-08`) or an ISO week (`2026-W31`), in your timezone.
    #[param(
        pattern = "^(d7|last30|this_year|all|[0-9]{4}|[0-9]{4}-(0[1-9]|1[0-2])|[0-9]{4}-W[0-9]{2})$",
        default = "all"
    )]
    pub range: Option<String>,
}

/// How long one reading of a history is kept. A tab and the tape above it ask
/// within a moment of each other, and so does the next tab.
const KEEP: Duration = Duration::from_secs(60);

#[derive(PartialEq)]
struct Asked {
    user_id: i64,
    src: ChartSource,
    tz: Tz,
    week_start: u32,
    /// `Database::listens_mark`: a new or deleted listen is a new history.
    mark: (i64, i64),
}

/// The last history read. One, not one per person: it is the size of the
/// whole history, and a small box has room for one. The lock is held while it
/// is read, so two requests at once are one read.
#[derive(Default)]
pub struct LastHistory(Mutex<Option<(Asked, Instant, Arc<History>)>>);

async fn history(
    state: &AppState,
    user_id: i64,
    scope: &SourceScope,
    tz: Tz,
) -> Result<Arc<History>, Box<dyn std::error::Error + Send + Sync>> {
    let mark = state.db.listens_mark(user_id).await?;
    let week_start = super::scrobbles::user_week_start(state, user_id).await;
    let asked = Asked { user_id, src: scope.source(), tz, week_start, mark };
    let mut last = state.last_history.0.lock().await;
    if let Some((held, at, h)) = last.as_ref() {
        if *held == asked && at.elapsed() < KEEP {
            return Ok(h.clone());
        }
    }
    // Let the old one go before the new one is read: never two at once.
    *last = None;
    let cap = state.analytics_row_cap;
    let rows = state.db.stat_rows(user_id, cap, &asked.src).await?;
    let portraits = state.db.artist_portraits(user_id).await?;
    let h = tokio::task::spawn_blocking(move || {
        let capped = rows.len() as i64 >= cap;
        let now = chrono::Utc::now().timestamp();
        Arc::new(History::new(rows, &portraits, (tz, week_start), now, capped))
    })
    .await?;
    *last = Some((asked, Instant::now(), h.clone()));
    Ok(h)
}

/// The history, folded off the async workers.
async fn folded<T, F>(
    state: &AppState,
    user_id: i64,
    q: &WindowQuery,
    scope: &SourceScope,
    fold: F,
) -> Response
where
    T: Serialize + Send + 'static,
    F: FnOnce(&History, &Window) -> T + Send + 'static,
{
    let now = chrono::Utc::now().timestamp();
    let tz = super::scrobbles::user_tz_for(state, user_id).await;
    let Some(window) = Window::parse(q.range.as_deref(), now, tz) else {
        return super::bad_input(stats::RANGES);
    };
    let h = match history(state, user_id, scope, tz).await {
        Ok(h) => h,
        Err(e) => return super::read_failed("your statistics", e.as_ref()).into_response(),
    };
    match tokio::task::spawn_blocking(move || fold(&h, &window)).await {
        Ok(out) => Json(out).into_response(),
        Err(e) => super::read_failed("your statistics", &e).into_response(),
    }
}

/// The history as a strip of months.
///
/// Scope: `read` *(since v0.144)*. Plays and hours for every month there is,
/// and for the window asked about. Skips are never counted.
#[utoipa::path(
    get,
    path = "/api/v1/stats/tape",
    tag = "Statistics",
    security(("apiToken" = ["read"]), ("sessionCookie" = [])),
    params(WindowQuery, SourceScope),
    responses(
        (status = 200, description = "OK.", body = stats::Tape),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
    )
)]
pub async fn stats_tape(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
    Query(q): Query<WindowQuery>,
    Query(scope): Query<SourceScope>,
) -> Response {
    folded(&state, user.user_id, &q, &scope, stats::tape).await
}

/// What was new, and whether it stayed.
///
/// Scope: `read` *(since v0.144)*. New artists, albums and tracks year by
/// year, how widely each month roamed, the months with the most first-time
/// artists, what became of the window's new artists, and when its favourites
/// were first heard.
#[utoipa::path(
    get,
    path = "/api/v1/stats/discovery",
    tag = "Statistics",
    security(("apiToken" = ["read"]), ("sessionCookie" = [])),
    params(WindowQuery, SourceScope),
    responses(
        (status = 200, description = "OK.", body = stats::Discovery),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
    )
)]
pub async fn stats_discovery(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
    Query(q): Query<WindowQuery>,
    Query(scope): Query<SourceScope>,
) -> Response {
    folded(&state, user.user_id, &q, &scope, stats::discovery).await
}

/// What is come back to.
///
/// Scope: `read` *(since v0.144)*. Who was played in every year and who
/// missed one, returns after a year or more, each year's favourites month by
/// month, the biggest seven days, regulars, deep discographies and one-hit
/// wonders. Habits, anchor songs, the long tail and album spread are in
/// `/api/v1/stats/graphs`.
#[utoipa::path(
    get,
    path = "/api/v1/stats/returning",
    tag = "Statistics",
    security(("apiToken" = ["read"]), ("sessionCookie" = [])),
    params(WindowQuery, SourceScope),
    responses(
        (status = 200, description = "OK.", body = stats::Returning),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
    )
)]
pub async fn stats_returning(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
    Query(q): Query<WindowQuery>,
    Query(scope): Query<SourceScope>,
) -> Response {
    folded(&state, user.user_id, &q, &scope, stats::returning).await
}

#[derive(utoipa::OpenApi)]
#[openapi(paths(stats_tape, stats_discovery, stats_returning))]
pub struct Api;

pub fn create_statistics_router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/v1/stats/tape", get(stats_tape))
        .route("/api/v1/stats/discovery", get(stats_discovery))
        .route("/api/v1/stats/returning", get(stats_returning))
}
