//! The Statistics tabs: one endpoint a tab, each one pass over the history
//! (`crate::statistics` has the folds and says what counts as what).

use axum::{
    extract::{Query, State},
    response::{IntoResponse, Json, Response},
    routing::get,
    Router,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use utoipa::IntoParams;

use super::auth::ReadAuth;
use super::scrobbles::SourceScope;
use super::AppState;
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

/// Read the history, fold it off the async workers, answer with the result.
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
    let cap = state.analytics_row_cap;
    let rows = match state.db.stat_rows(user_id, cap, &scope.source()).await {
        Ok(r) => r,
        Err(e) => return super::read_failed("your statistics", &e).into_response(),
    };
    let capped = rows.len() as i64 >= cap;
    let done =
        tokio::task::spawn_blocking(move || fold(&History::new(rows, tz, now, capped), &window));
    match done.await {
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

#[derive(utoipa::OpenApi)]
#[openapi(paths(stats_tape))]
pub struct Api;

pub fn create_statistics_router() -> Router<Arc<AppState>> {
    Router::new().route("/api/v1/stats/tape", get(stats_tape))
}
