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
use super::models::ErrorResponse;
use super::scrobbles::SourceScope;
use super::AppState;
use crate::db::ChartSource;
use crate::logging::OrWarn;
use crate::openapi::{BadRequest, Forbidden, Unauthorized};
use crate::statistics::{self as stats, History, Subject, Window};

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct WindowQuery {
    /// `d7` or `last30`, rolling back from now; `this_year`, from 1 January;
    /// `all`, the default; or one calendar period: a year (`2025`), a month
    /// (`2026-08`) or an ISO week (`2026-W31`), in your timezone.
    #[param(
        pattern = "^(d7|last30|this_year|all|[0-9]{4}|[0-9]{4}-(0[1-9]|1[0-2])|[0-9]{4}-W(0[1-9]|[1-4][0-9]|5[0-3]))$",
        default = "all"
    )]
    pub range: Option<String>,
}

const YOURS: &str = "your statistics";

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

/// The window asked for and the history it is about, or what to answer
/// instead.
async fn asked(
    state: &AppState,
    user_id: i64,
    range: Option<&str>,
    scope: &SourceScope,
) -> Result<(Arc<History>, Window), Response> {
    let now = chrono::Utc::now().timestamp();
    let tz = super::scrobbles::user_tz_for(state, user_id).await;
    let window = Window::parse(range, now, tz).ok_or_else(|| super::bad_input(stats::RANGES))?;
    let h = history(state, user_id, scope, tz)
        .await
        .map_err(|e| super::read_failed(YOURS, e.as_ref()).into_response())?;
    Ok((h, window))
}

/// Off the async workers: there are four of them on a Pi.
async fn answer<T: Serialize + Send + 'static>(
    fold: impl FnOnce() -> T + Send + 'static,
) -> Response {
    match tokio::task::spawn_blocking(fold).await {
        Ok(out) => Json(out).into_response(),
        Err(e) => super::read_failed(YOURS, &e).into_response(),
    }
}

/// The tabs that need nothing but the history.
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
    match asked(state, user_id, q.range.as_deref(), scope).await {
        Ok((h, window)) => answer(move || fold(&h, &window)).await,
        Err(no) => no,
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

/// The headline counts, and the top of everything.
///
/// Scope: `read` *(since v0.144)*. The five totals against the
/// stretch before, plays over the window, the top five by plays and by hours,
/// artists rising and falling, rhythm, what was new, and one fact from each
/// of the other tabs. Skips are never counted but in `library.skipped`.
#[utoipa::path(
    get,
    path = "/api/v1/stats/overview",
    tag = "Statistics",
    security(("apiToken" = ["read"]), ("sessionCookie" = [])),
    params(WindowQuery, SourceScope),
    responses(
        (status = 200, description = "OK.", body = stats::Overview),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
    )
)]
pub async fn stats_overview(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
    Query(q): Query<WindowQuery>,
    Query(scope): Query<SourceScope>,
) -> Response {
    let (h, w) = match asked(&state, user.user_id, q.range.as_deref(), &scope).await {
        Ok(a) => a,
        Err(no) => return no,
    };
    let src = scope.source();
    match state.db.window_extras(user.user_id, w.start, w.before, &src).await {
        Ok(extras) => answer(move || stats::overview(&h, &w, &extras)).await,
        Err(e) => super::read_failed(YOURS, &e).into_response(),
    }
}

/// Every day, and the round-number plays.
///
/// Scope: `read` *(since v0.144)*. Plays on every day since
/// the first listen, the plays that made round numbers, and the window's
/// hours of the week. `/api/v1/stats/day` has one day.
#[utoipa::path(
    get,
    path = "/api/v1/stats/calendar",
    tag = "Statistics",
    security(("apiToken" = ["read"]), ("sessionCookie" = [])),
    params(WindowQuery, SourceScope),
    responses(
        (status = 200, description = "OK.", body = stats::Calendar),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
    )
)]
pub async fn stats_calendar(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
    Query(q): Query<WindowQuery>,
    Query(scope): Query<SourceScope>,
) -> Response {
    folded(&state, user.user_id, &q, &scope, stats::calendar).await
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct DayQuery {
    /// The day, `YYYY-MM-DD`, in your timezone.
    #[param(format = Date, example = "2026-11-17")]
    pub day: String,
}

/// One day, and the same date in earlier years.
///
/// Scope: `read` *(since v0.144)*. What was played most on
/// the day, and on its date in every year back to the first listen.
#[utoipa::path(
    get,
    path = "/api/v1/stats/day",
    tag = "Statistics",
    security(("apiToken" = ["read"]), ("sessionCookie" = [])),
    params(DayQuery, SourceScope),
    responses(
        (status = 200, description = "OK.", body = stats::Day),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
    )
)]
pub async fn stats_day(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
    Query(q): Query<DayQuery>,
    Query(scope): Query<SourceScope>,
) -> Response {
    let Ok(date) = q.day.parse::<chrono::NaiveDate>() else {
        return super::bad_input("day must be a date, YYYY-MM-DD");
    };
    match asked(&state, user.user_id, None, &scope).await {
        Ok((h, _)) => answer(move || stats::day(&h, date)).await,
        Err(no) => no,
    }
}

/// When the music came out.
///
/// Scope: `read` *(since v0.144)*. Plays by release year and era, how each
/// year of listening was split between them, and the artists whose plays go
/// furthest back. Only listens with a release year count. With them, how old
/// albums were when they were first heard, for those whose release date is known.
#[utoipa::path(
    get,
    path = "/api/v1/stats/eras",
    tag = "Statistics",
    security(("apiToken" = ["read"]), ("sessionCookie" = [])),
    params(WindowQuery, SourceScope),
    responses(
        (status = 200, description = "OK.", body = stats::Eras),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
    )
)]
pub async fn stats_eras(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
    Query(q): Query<WindowQuery>,
    Query(scope): Query<SourceScope>,
) -> Response {
    let releases = match state.db.release_issues().await {
        Ok(r) => r,
        Err(e) => return super::read_failed(YOURS, &e).into_response(),
    };
    folded(&state, user.user_id, &q, &scope, move |h, w| stats::eras(h, w, &releases)).await
}

/// What it is, and how it was heard.
///
/// Scope: `read` *(since v0.144)*. Genres and how widely they are
/// spread, languages, labels, formats, services, players and signal chains.
/// Each breakdown
/// says how many listens it knows about.
#[utoipa::path(
    get,
    path = "/api/v1/stats/sound",
    tag = "Statistics",
    security(("apiToken" = ["read"]), ("sessionCookie" = [])),
    params(WindowQuery, SourceScope),
    responses(
        (status = 200, description = "OK.", body = stats::Sound),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
    )
)]
pub async fn stats_sound(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
    Query(q): Query<WindowQuery>,
    Query(scope): Query<SourceScope>,
) -> Response {
    let (h, w) = match asked(&state, user.user_id, q.range.as_deref(), &scope).await {
        Ok(a) => a,
        Err(no) => return no,
    };
    let src = scope.source();
    let rows = match state.db.sound_rows(user.user_id, w.start, w.before, &src).await {
        Ok(r) => r,
        Err(e) => return super::read_failed(YOURS, &e).into_response(),
    };
    let releases = match state.db.release_issues().await {
        Ok(r) => r,
        Err(e) => return super::read_failed(YOURS, &e).into_response(),
    };
    let done = tokio::task::spawn_blocking(move || {
        let counts: Vec<(String, i64)> = stats::genre_counts(&h, h.within(&w))
            .into_iter()
            .map(|(g, (plays, _))| (h.genres[g as usize].clone(), plays))
            .collect();
        (stats::sound(&h, &w, &rows, &releases), counts)
    });
    let (mut sound, counts) = match done.await {
        Ok(s) => s,
        Err(e) => return super::read_failed(YOURS, &e).into_response(),
    };
    if !counts.is_empty() {
        let names: Vec<String> = counts.iter().map(|(n, _)| n.clone()).collect();
        let coords = state.everynoise.coordinates_for(&names).await.unwrap_or_default();
        let spread = state.everynoise.spread().await.unwrap_or(0.0);
        sound.breadth = Some(super::everynoise::breadth(&counts, &coords, spread));
    }
    Json(sound).into_response()
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct TapesQuery {
    /// `month`, the default, or `week`.
    #[param(pattern = "^(month|week)$", default = "month")]
    pub unit: Option<String>,
}

/// Every report there is, and who was played most in each.
///
/// Scope: `read` *(since v0.144)*. One entry for every month, or ISO week,
/// with plays, and one for every year. Each one's `key` opens it on
/// `GET /api/v1/reports`.
#[utoipa::path(
    get,
    path = "/api/v1/stats/tapes",
    tag = "Statistics",
    security(("apiToken" = ["read"]), ("sessionCookie" = [])),
    params(TapesQuery),
    responses(
        (status = 200, description = "OK.", body = stats::Tapes),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
    )
)]
pub async fn stats_tapes(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
    Query(q): Query<TapesQuery>,
) -> Response {
    let weeks = match q.unit.as_deref() {
        None | Some("month") => false,
        Some("week") => true,
        Some(_) => return super::bad_input("unit must be month or week"),
    };
    // A report is about everything, whatever the Statistics filter says.
    match asked(&state, user.user_id, None, &SourceScope::default()).await {
        Ok((h, _)) => answer(move || stats::tapes(&h, weeks)).await,
        Err(no) => no,
    }
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct AboutQuery {
    #[param(pattern = "^(artist|album|track|genre|label)$")]
    pub kind: String,
    /// The artist, album, track or genre; any case. Needed for all but a label.
    pub name: Option<String>,
    /// Whose album or track it is, as `artist` names it in every other answer.
    /// Needed for those two.
    pub artist: Option<String>,
    /// A label's MusicBrainz ID, which it goes by. Needed for a label.
    pub mbid: Option<String>,
}

/// One artist, album, track, genre or label.
///
/// Scope: `read` *(since v0.144)*. Its plays, days, repeats and place among
/// its kind, all time and by year, over your whole history.
#[utoipa::path(
    get,
    path = "/api/v1/stats/about",
    tag = "Statistics",
    security(("apiToken" = ["read"]), ("sessionCookie" = [])),
    params(AboutQuery),
    responses(
        (status = 200, description = "OK.", body = stats::About),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
        (status = 404, description = "You have not played it.", body = ErrorResponse),
    )
)]
pub async fn stats_about(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
    Query(q): Query<AboutQuery>,
) -> Response {
    let Some(subject) = Subject::parse(&q.kind) else {
        return super::bad_input("kind must be artist, album, track, genre or label");
    };
    let want = stats::Wanted {
        name: q.name.unwrap_or_default(),
        artist: q.artist.unwrap_or_default(),
        mbid: q.mbid.unwrap_or_default(),
    };
    let missing = match subject {
        Subject::Label => want.mbid.trim().is_empty().then_some("a label needs its mbid"),
        Subject::Album | Subject::Track if want.artist.trim().is_empty() => {
            Some("an album or a track needs its artist")
        }
        _ => want.name.trim().is_empty().then_some("name is missing"),
    };
    if let Some(what) = missing {
        return super::bad_input(what);
    }
    let releases = match state.db.release_issues().await {
        Ok(r) => r,
        Err(e) => return super::read_failed(YOURS, &e).into_response(),
    };
    let h = match asked(&state, user.user_id, None, &SourceScope::default()).await {
        Ok((h, _)) => h,
        Err(no) => return no,
    };
    let found = tokio::task::spawn_blocking(move || stats::about(&h, subject, &want, &releases));
    let mut about = match found.await {
        Ok(Some(a)) => a,
        Ok(None) => {
            let status = axum::http::StatusCode::NOT_FOUND;
            let error = "You have not played this.".to_string();
            return (status, Json(ErrorResponse { code: status.as_u16(), error })).into_response();
        }
        Err(e) => return super::read_failed(YOURS, &e).into_response(),
    };
    let (name, artist) = (&about.item.name, about.item.artist.as_deref().unwrap_or(""));
    let mbid = match subject {
        Subject::Artist => state.db.artist_mbid_for(user.user_id, name).await,
        Subject::Track => state.db.recording_mbid_for(user.user_id, artist, name).await,
        _ => Ok(about.mbid.take()),
    };
    // Without it the page only loses a direct link.
    about.mbid = mbid.or_warn("stats_about: mbid").flatten();
    Json(about).into_response()
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct RankingQuery {
    #[param(pattern = "^(artists|albums|tracks|genres|labels)$")]
    pub kind: String,
    /// `plays`, the default, or `hours`.
    #[param(pattern = "^(plays|hours)$", default = "plays")]
    pub by: Option<String>,
    #[param(minimum = 1, maximum = 200, default = 100)]
    pub limit: Option<usize>,
    #[param(minimum = 0, default = 0)]
    pub offset: Option<usize>,
}

/// Everything of one kind you played, most played first.
///
/// Scope: `read` *(since v0.144)*. The ranking that the places in
/// `GET /api/v1/stats/about` are places in. Top Charts leaves classical music
/// and scores to their own pages; this leaves nothing out.
#[utoipa::path(
    get,
    path = "/api/v1/stats/ranking",
    tag = "Statistics",
    security(("apiToken" = ["read"]), ("sessionCookie" = [])),
    params(RankingQuery, WindowQuery, SourceScope),
    responses(
        (status = 200, description = "OK.", body = stats::Ranking),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
    )
)]
pub async fn stats_ranking(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
    Query(q): Query<RankingQuery>,
    Query(w): Query<WindowQuery>,
    Query(scope): Query<SourceScope>,
) -> Response {
    let Some(subject) = Subject::parse(&q.kind) else {
        return super::bad_input("kind must be artists, albums, tracks, genres or labels");
    };
    let by_hours = match q.by.as_deref() {
        None | Some("plays") => false,
        Some("hours") => true,
        Some(_) => return super::bad_input("by must be plays or hours"),
    };
    let limit = match super::bounded("limit", q.limit.map(|n| n as i64), 100, 1..=200) {
        Ok(n) => n as usize,
        Err(e) => return super::bad_input(e),
    };
    let page = (q.offset.unwrap_or(0), limit);
    let releases = match state.db.release_issues().await {
        Ok(r) => r,
        Err(e) => return super::read_failed(YOURS, &e).into_response(),
    };
    folded(&state, user.user_id, &w, &scope, move |h, w| {
        stats::ranking(h, w, subject, &releases, by_hours, page)
    })
    .await
}

#[derive(utoipa::OpenApi)]
#[openapi(paths(
    stats_tape,
    stats_overview,
    stats_discovery,
    stats_returning,
    stats_calendar,
    stats_day,
    stats_eras,
    stats_sound,
    stats_tapes,
    stats_about,
    stats_ranking
))]
pub struct Api;

pub fn create_statistics_router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/v1/stats/tape", get(stats_tape))
        .route("/api/v1/stats/discovery", get(stats_discovery))
        .route("/api/v1/stats/returning", get(stats_returning))
        .route("/api/v1/stats/overview", get(stats_overview))
        .route("/api/v1/stats/calendar", get(stats_calendar))
        .route("/api/v1/stats/day", get(stats_day))
        .route("/api/v1/stats/eras", get(stats_eras))
        .route("/api/v1/stats/sound", get(stats_sound))
        .route("/api/v1/stats/tapes", get(stats_tapes))
        .route("/api/v1/stats/about", get(stats_about))
        .route("/api/v1/stats/ranking", get(stats_ranking))
}
