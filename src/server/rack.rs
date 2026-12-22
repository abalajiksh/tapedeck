//! `GET /api/v1/artists`: the wall of cassettes on the Artists page.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::{
    extract::{Query, State},
    http::StatusCode,
    response::IntoResponse,
    routing::get,
    Json, Router,
};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use super::{auth::ReadAuth, models::ErrorResponse, AppState};
use crate::rack::{Family, Sort, Tape};

#[derive(utoipa::OpenApi)]
#[openapi(paths(list_artists))]
pub struct Api;

/// The wall is every artist in the history, which takes a full read. A first
/// page always reads it; the pages scrolled to after it come from here.
const KEEP: Duration = Duration::from_secs(600);
/// Walls held at once, over all users.
const HELD: usize = 16;

#[derive(Default)]
pub struct Walls(Mutex<HashMap<i64, (Instant, Arc<Vec<Tape>>)>>);

impl Walls {
    fn get(&self, user_id: i64) -> Option<Arc<Vec<Tape>>> {
        let held = self.0.lock().unwrap_or_else(|e| e.into_inner());
        held.get(&user_id).filter(|(at, _)| at.elapsed() < KEEP).map(|(_, w)| w.clone())
    }

    fn put(&self, user_id: i64, wall: Arc<Vec<Tape>>) {
        let mut held = self.0.lock().unwrap_or_else(|e| e.into_inner());
        held.retain(|_, (at, _)| at.elapsed() < KEEP);
        if held.len() >= HELD && !held.contains_key(&user_id) {
            let oldest = held.iter().min_by_key(|(_, (at, _))| *at).map(|(k, _)| *k);
            oldest.map(|k| held.remove(&k));
        }
        held.insert(user_id, (Instant::now(), wall));
    }
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct RackQuery {
    /// `plays` (the default) or `hours`, most first; `az`, with accented
    /// letters filed under the plain one; or `first_heard`, earliest first.
    #[param(pattern = "^(plays|hours|az|first_heard)$", default = "plays")]
    pub sort: Option<String>,
    /// One genre family only: `french`, `pop`, `tamil`, `rock` or `other`.
    #[param(pattern = "^(french|pop|tamil|rock|other)$")]
    pub family: Option<String>,
    /// How many artists to pass over.
    #[param(minimum = 0, default = 0)]
    pub offset: Option<i64>,
    /// 120 by default, at most 480.
    #[param(minimum = 1, maximum = 480, default = 120)]
    pub limit: Option<i64>,
    /// An artist to look for: `found` says where in this order they are.
    pub find: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct RackArtist {
    pub name: String,
    pub plays: i64,
    /// Seconds of listening.
    pub seconds: i64,
    /// Their place by plays in your whole history, whatever the order here.
    pub rank: i64,
    /// `french`, `pop`, `tamil`, `rock` or `other`, from the genre tags on
    /// your listens.
    pub family: &'static str,
    /// Unix seconds.
    pub first_heard: i64,
}

#[derive(Serialize, ToSchema)]
pub struct RackFamily {
    pub family: &'static str,
    pub artists: i64,
}

#[derive(Serialize, ToSchema)]
pub struct RackPage {
    /// Artists in this order, the `family` filter applied.
    pub total: i64,
    /// Artists in the whole history.
    pub artists: i64,
    pub offset: i64,
    pub items: Vec<RackArtist>,
    /// Where `find` is, counted from 0. Null when they are not in this order,
    /// or nobody was asked for.
    pub found: Option<i64>,
    /// How many artists each family has.
    pub families: Vec<RackFamily>,
    /// The fewest and the most plays any artist has.
    pub min_plays: i64,
    pub max_plays: i64,
}

fn bad(msg: &str) -> axum::response::Response {
    (StatusCode::BAD_REQUEST, Json(ErrorResponse { code: 400, error: msg.into() })).into_response()
}

/// Every artist you have played.
///
/// Scope: `read`. Everyone credited on a listen counts, not only its first
/// artist. Skips are not counted. A first page (`offset` 0) is always read
/// afresh; later pages belong to the same reading for up to ten minutes, so
/// scrolling does not shift under you when a listen arrives.
#[utoipa::path(
    get,
    path = "/api/v1/artists",
    tag = "Library",
    security(("apiToken" = ["read"]), ("sessionCookie" = [])),
    params(RackQuery),
    responses(
        (status = 200, description = "OK.", body = RackPage),
        (status = 400, description = "An unknown order or family, or a number out of range.", body = ErrorResponse),
        (status = 401, description = "Not signed in.", body = ErrorResponse),
        (status = 403, description = "The token lacks the `read` scope.", body = ErrorResponse),
    )
)]
pub async fn list_artists(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
    Query(q): Query<RackQuery>,
) -> impl IntoResponse {
    let Some(sort) = Sort::parse(q.sort.as_deref().unwrap_or("plays")) else {
        return bad("sort is plays, hours, az or first_heard");
    };
    let family = match q.family.as_deref() {
        None => None,
        Some(f) => match Family::parse(f) {
            Some(f) => Some(f),
            None => return bad("family is french, pop, tamil, rock or other"),
        },
    };
    let (offset, limit) = (q.offset.unwrap_or(0), q.limit.unwrap_or(120));
    if offset < 0 || !(1..=480).contains(&limit) {
        return bad("offset is 0 or more, and limit 1 to 480");
    }
    let held = if offset > 0 { state.walls.get(user.user_id) } else { None };
    let wall = match held {
        Some(w) => w,
        None => {
            let artists = state.db.artist_map_history(user.user_id).await;
            let times = state.db.artist_times(user.user_id).await;
            match (artists, times) {
                (Ok(a), Ok(t)) => {
                    let w = Arc::new(crate::rack::wall(a, &t));
                    state.walls.put(user.user_id, w.clone());
                    w
                }
                (Err(e), _) | (_, Err(e)) => {
                    return super::read_failed("your artists", &e).into_response()
                }
            }
        }
    };
    let shelved = crate::rack::shelve(&wall, sort, family);
    let found = q.find.as_deref().and_then(|name| {
        let key = crate::db::Database::artist_key(name);
        shelved.iter().position(|t| t.key == key).map(|i| i as i64)
    });
    let families = Family::ALL
        .into_iter()
        .map(|f| RackFamily {
            family: f.as_str(),
            artists: wall.iter().filter(|t| t.family == f).count() as i64,
        })
        .collect();
    let items = shelved
        .iter()
        .skip(usize::try_from(offset).unwrap_or(usize::MAX))
        .take(limit as usize)
        .map(|t| RackArtist {
            name: t.name.clone(),
            plays: t.plays,
            seconds: t.seconds,
            rank: t.rank,
            family: t.family.as_str(),
            first_heard: t.first_heard,
        })
        .collect();
    Json(RackPage {
        total: shelved.len() as i64,
        artists: wall.len() as i64,
        offset,
        items,
        found,
        families,
        min_plays: wall.last().map_or(0, |t| t.plays),
        max_plays: wall.first().map_or(0, |t| t.plays),
    })
    .into_response()
}

pub fn create_rack_router() -> Router<Arc<AppState>> {
    Router::new().route("/api/v1/artists", get(list_artists))
}
