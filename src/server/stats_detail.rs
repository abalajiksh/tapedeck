//! The Statistics page's v0.140.0 additions (#173). The rules and queries are
//! in `db::stats_detail`; ranges are `/api/v1/stats`' own (`range_after`).

use axum::{
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Json, Response},
    routing::get,
    Router,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use utoipa::{IntoParams, ToSchema};

use super::auth::ReadAuth;
use super::scrobbles::{range_after, SourceScope};
use super::AppState;
use crate::db::stats_detail::{
    ArtistTrend, GenreDetail, NamedPlays, PeriodTrack, TrackLength, WindowTotals,
};
use crate::openapi::{BadRequest, Forbidden, Unauthorized};
use crate::rhythm::{self, BusiestWeek, DayPlays, Streak};

const RANGES: &str = "range must be today, d7, week, month, last30, year or all";

/// `range` as `/api/v1/stats` takes it; a misspelt one is a 400, never all
/// time.
fn checked(range: Option<&str>) -> Result<Option<i64>, &'static str> {
    match range {
        None | Some("today" | "d7" | "week" | "month" | "last30" | "year" | "all") => {
            Ok(range_after(range))
        }
        Some(_) => Err(RANGES),
    }
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct DetailRange {
    /// As `/api/v1/stats`: `today`, `d7` (or `week`), `month` (or `last30`),
    /// `year`, or `all`, the default.
    #[param(pattern = "^(today|d7|week|month|last30|year|all)$", default = "all")]
    pub range: Option<String>,
}

/// The period against the one before it.
#[derive(Serialize, ToSchema)]
pub struct StatsCompare {
    /// The headline counts for the range.
    pub current: WindowTotals,
    /// The same counts for the equal stretch just before. Absent for `all`,
    /// which has nothing before it.
    pub previous: Option<WindowTotals>,
    /// The longest track played in the range.
    pub longest: Option<TrackLength>,
    /// The shortest, leaving out anything under 30 s.
    pub shortest: Option<TrackLength>,
    /// Artists with more plays than in the period before, by how many more.
    /// Only artists with at least 5 plays in one of the two periods. Empty
    /// for `all`.
    pub rising: Vec<ArtistTrend>,
    /// Artists with fewer, by how many fewer.
    pub falling: Vec<ArtistTrend>,
}

/// The range against the equal period before it.
///
/// Scope: `read` *(since v0.140)*. The headline counts for both (defined as
/// `/api/v1/stats` defines them, so a change compares like with like), the
/// longest and shortest track, and artists rising and falling. Skips are
/// never counted.
#[utoipa::path(
    get,
    path = "/api/v1/stats/compare",
    tag = "Statistics",
    security(("apiToken" = ["read"]), ("sessionCookie" = [])),
    params(DetailRange, SourceScope),
    responses(
        (status = 200, description = "OK.", body = StatsCompare),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
    )
)]
pub async fn stats_compare(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
    Query(q): Query<DetailRange>,
    Query(scope): Query<SourceScope>,
) -> Response {
    let src = scope.source();
    let after = match checked(q.range.as_deref()) {
        Ok(a) => a,
        Err(e) => return super::bad_input(e),
    };
    let db = &state.db;
    let uid = user.user_id;
    let current = match db.window_totals(uid, after, None, &src).await {
        Ok(t) => t,
        Err(e) => return super::read_failed("your statistics", &e).into_response(),
    };
    let (longest, shortest) = match db.track_lengths(uid, after, &src).await {
        Ok(l) => l,
        Err(e) => return super::read_failed("your statistics", &e).into_response(),
    };
    let (mut previous, mut rising, mut falling) = (None, Vec::new(), Vec::new());
    if let Some(since) = after {
        let before = since - (now() - since);
        previous = match db.window_totals(uid, Some(before), Some(since), &src).await {
            Ok(t) => Some(t),
            Err(e) => return super::read_failed("your statistics", &e).into_response(),
        };
        (rising, falling) = match db.artist_trends(uid, before, since, &src).await {
            Ok(t) => t,
            Err(e) => return super::read_failed("your statistics", &e).into_response(),
        };
    }
    Json(StatsCompare { current, previous, longest, shortest, rising, falling }).into_response()
}

#[derive(Serialize, ToSchema)]
pub struct GenreDetails {
    /// The 30 most-mentioned genres. `pct` is a share of **tag mentions, not
    /// listens**.
    pub genres: Vec<GenreDetail>,
}

/// Genres with how many artists each covers.
///
/// Scope: `read` *(since v0.140)*. The 30 most-mentioned genres in the range.
/// One listen carries several tags, so the percentages are shares of tag
/// mentions, never of plays.
#[utoipa::path(
    get,
    path = "/api/v1/stats/genres",
    tag = "Statistics",
    security(("apiToken" = ["read"]), ("sessionCookie" = [])),
    params(DetailRange, SourceScope),
    responses(
        (status = 200, description = "OK.", body = GenreDetails),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
    )
)]
pub async fn stats_genres(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
    Query(q): Query<DetailRange>,
    Query(scope): Query<SourceScope>,
) -> Response {
    let src = scope.source();
    let after = match checked(q.range.as_deref()) {
        Ok(a) => a,
        Err(e) => return super::bad_input(e),
    };
    match state.db.genre_details(user.user_id, after, 30, &src).await {
        Ok(genres) => Json(GenreDetails { genres }).into_response(),
        Err(e) => super::read_failed("your genres", &e).into_response(),
    }
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct GenreQuery {
    /// The genre, as `/api/v1/stats/genres` names it (any case).
    #[param(pattern = "\\S")]
    pub genre: String,
    #[param(pattern = "^(today|d7|week|month|last30|year|all)$", default = "all")]
    pub range: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct GenreArtists {
    /// Everyone credited on listens carrying the genre, by those listens.
    pub artists: Vec<NamedPlays>,
}

/// The artists behind one genre.
///
/// Scope: `read` *(since v0.140)*. Everyone credited on the listens in the
/// range that carry the genre, most played first, at most 200.
#[utoipa::path(
    get,
    path = "/api/v1/stats/genre-artists",
    tag = "Statistics",
    security(("apiToken" = ["read"]), ("sessionCookie" = [])),
    params(GenreQuery, SourceScope),
    responses(
        (status = 200, description = "OK.", body = GenreArtists),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
    )
)]
pub async fn stats_genre_artists(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
    Query(q): Query<GenreQuery>,
    Query(scope): Query<SourceScope>,
) -> Response {
    let src = scope.source();
    let after = match checked(q.range.as_deref()) {
        Ok(a) => a,
        Err(e) => return super::bad_input(e),
    };
    if q.genre.trim().is_empty() {
        return super::bad_input("genre is required");
    }
    match state.db.genre_artists(user.user_id, &q.genre, after, &src).await {
        Ok(artists) => Json(GenreArtists { artists }).into_response(),
        Err(e) => super::read_failed("that genre's artists", &e).into_response(),
    }
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct TracksQuery {
    /// An artist (any of its names): the tracks crediting them.
    pub artist: Option<String>,
    /// An album, with `album_artist`: its tracks.
    pub album: Option<String>,
    /// Who the album is filed under, as Top Albums gives it.
    pub album_artist: Option<String>,
    #[param(pattern = "^(today|d7|week|month|last30|year|all)$", default = "all")]
    pub range: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct PeriodTracks {
    /// Most played first, at most 200.
    pub tracks: Vec<PeriodTrack>,
}

/// The tracks behind one top artist or album, in the range.
///
/// Scope: `read` *(since v0.140.1; was `/api/v1/stats/tracks` in v0.140.0)*.
/// Give `artist`, or `album` with `album_artist`; anything else is a 400.
/// Counted as Top Artists and Top Albums count, so the plays add up to the
/// row that was opened.
// Renamed from `/api/v1/stats/tracks` (#184): EasyPrivacy, on by default in
// uBlock Origin, carries the plain substring rule `/v1/stats/track`, which
// blocks the old path and anything beginning with it. `songs` is clear of
// every default list (checked 2026-12-18); see `stats_tracks_v0_140_0`.
#[utoipa::path(
    get,
    path = "/api/v1/stats/songs",
    tag = "Statistics",
    security(("apiToken" = ["read"]), ("sessionCookie" = [])),
    params(TracksQuery, SourceScope),
    responses(
        (status = 200, description = "OK.", body = PeriodTracks),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
    )
)]
pub async fn stats_songs(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
    Query(q): Query<TracksQuery>,
    Query(scope): Query<SourceScope>,
) -> Response {
    let src = scope.source();
    let after = match checked(q.range.as_deref()) {
        Ok(a) => a,
        Err(e) => return super::bad_input(e),
    };
    fn given(v: &Option<String>) -> Option<&str> {
        v.as_deref().map(str::trim).filter(|s| !s.is_empty())
    }
    let found = match (given(&q.artist), given(&q.album), given(&q.album_artist)) {
        (Some(artist), None, None) => {
            state.db.artist_period_tracks(user.user_id, artist, after, &src).await
        }
        (None, Some(album), Some(by)) => {
            state.db.album_period_tracks(user.user_id, album, by, after, &src).await
        }
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(super::models::ErrorResponse {
                    code: 400,
                    error: "give artist, or album with album_artist".into(),
                }),
            )
                .into_response()
        }
    };
    match found {
        Ok(tracks) => Json(PeriodTracks { tracks }).into_response(),
        Err(e) => super::read_failed("those tracks", &e).into_response(),
    }
}

#[derive(Serialize, ToSchema)]
pub struct StatsRhythm {
    /// The most days in a row with a listen, within the range.
    pub longest_streak: Option<Streak>,
    /// The run still going, over the whole history. A run that ended
    /// yesterday still counts; absent when neither day has a listen.
    pub current_streak: Option<Streak>,
    pub busiest_day: Option<DayPlays>,
    /// By your week start. A week the range cuts counts its part.
    pub busiest_week: Option<BusiestWeek>,
    pub plays: i64,
    /// Of `plays`, those of a track you had played before, at any time.
    pub repeats: i64,
}

/// Streaks, the busiest day and week, and repeats.
///
/// Scope: `read` *(since v0.142)*. Days and weeks are in your timezone.
/// Skips are never counted.
#[utoipa::path(
    get,
    path = "/api/v1/stats/rhythm",
    tag = "Statistics",
    security(("apiToken" = ["read"]), ("sessionCookie" = [])),
    params(DetailRange, SourceScope),
    responses(
        (status = 200, description = "OK.", body = StatsRhythm),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
    )
)]
pub async fn stats_rhythm(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
    Query(q): Query<DetailRange>,
    Query(scope): Query<SourceScope>,
) -> Response {
    let src = scope.source();
    let after = match checked(q.range.as_deref()) {
        Ok(a) => a,
        Err(e) => return super::bad_input(e),
    };
    let uid = user.user_id;
    let read =
        tokio::try_join!(state.db.listen_stamps(uid, &src), state.db.repeats(uid, after, &src));
    let (stamps, (plays, repeats)) = match read {
        Ok(r) => r,
        Err(e) => return super::read_failed("your statistics", &e).into_response(),
    };
    let tz = super::scrobbles::user_tz_for(&state, uid).await;
    let week_start = super::scrobbles::user_week_start(&state, uid).await;
    let today = chrono::Utc::now().with_timezone(&tz).date_naive();
    let all = rhythm::by_day(stamps.iter().copied(), tz);
    let days = match after {
        Some(a) => rhythm::by_day(stamps.iter().copied().filter(|&t| t >= a), tz),
        None => all.clone(),
    };
    Json(StatsRhythm {
        longest_streak: rhythm::longest_streak(&days),
        current_streak: rhythm::current_streak(&all, today),
        busiest_day: days
            .iter()
            .max_by_key(|&(d, n)| (*n, *d))
            .map(|(&day, &plays)| DayPlays { day, plays }),
        busiest_week: rhythm::busiest_week(&days, week_start),
        plays,
        repeats,
    })
    .into_response()
}

#[derive(utoipa::OpenApi)]
#[openapi(paths(stats_compare, stats_genres, stats_genre_artists, stats_songs, stats_rhythm))]
pub struct Api;

pub fn create_stats_detail_router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/v1/stats/compare", get(stats_compare))
        .route("/api/v1/stats/genres", get(stats_genres))
        .route("/api/v1/stats/genre-artists", get(stats_genre_artists))
        .route("/api/v1/stats/songs", get(stats_songs))
        .route("/api/v1/stats/rhythm", get(stats_rhythm))
}
