//! `/api/v1/preprocessing` (#207): each person's own rules for what a listen
//! becomes before it is recorded, and the listens those rules hold back.

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Json, Response},
    routing::{get, post},
    Router,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use utoipa::{IntoParams, ToSchema};

use super::auth::AuthUser;
use super::models::OkResponse;
use super::{AppState, JsonObject};
use crate::db::preprocess::{HeldListen, Spelling};
use crate::models::{Heard, Play};
use crate::openapi::{BadRequest, NotFound, Unauthorized};
use crate::preprocess::{builtin_delimiters, Document, Rules};

/// How far back a preview looks, and how much of what it finds it lists.
const PREVIEW_LISTENS: i64 = 20_000;
const PREVIEW_ROWS: usize = 100;
const HELD_ROWS: i64 = 100;

#[derive(Serialize, ToSchema)]
pub struct Preprocessing {
    pub rules: Document,
    /// What splits a joined artist string when `rules.artists.delimiters` is
    /// empty.
    pub builtin_delimiters: Vec<String>,
}

/// A listen's three editable fields.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
#[schema(as = PreprocessedNames)]
pub struct Names {
    pub title: String,
    /// Everyone credited, primary first.
    pub artists: Vec<String>,
    pub album: Option<String>,
}

#[derive(Serialize, ToSchema)]
#[schema(as = PreprocessingChange)]
pub struct Change {
    /// As recorded without any rules.
    pub before: Names,
    pub after: Names,
    /// Listens it would have changed.
    pub plays: i64,
    /// Whether a review rule would have held them. The rules about how long a
    /// listen was heard are not tried here.
    pub held: bool,
}

#[derive(Serialize, ToSchema)]
pub struct PreprocessingPreview {
    /// How many of your latest listens were looked at.
    pub listens: i64,
    /// Of those, how many the rules would have changed or held.
    pub affected: i64,
    /// Most played first, at most 100.
    pub changes: Vec<Change>,
}

#[derive(Serialize, ToSchema)]
pub struct HeldListens {
    /// Newest first, at most 100.
    pub listens: Vec<HeldListen>,
    pub total: i64,
}

fn not_saved(e: sqlx::Error) -> Response {
    tracing::warn!("preprocessing: {}", crate::logging::error_chain(&e));
    let body = super::models::ErrorResponse { code: 500, error: "Could not save that".into() };
    (StatusCode::INTERNAL_SERVER_ERROR, Json(body)).into_response()
}

/// Your preprocessing rules.
///
/// Session-only *(since v0.142)*.
#[utoipa::path(
    get,
    path = "/api/v1/preprocessing",
    tag = "Settings",
    responses(
        (status = 200, description = "OK.", body = Preprocessing),
        (status = 401, response = Unauthorized),
    )
)]
async fn get_preprocessing(State(state): State<Arc<AppState>>, user: AuthUser) -> Response {
    match state.db.preprocessing(user.user_id).await {
        Ok(rules) => {
            Json(Preprocessing { rules, builtin_delimiters: builtin_delimiters() }).into_response()
        }
        Err(e) => super::read_failed("your preprocessing rules", &e).into_response(),
    }
}

/// Replace your preprocessing rules.
///
/// Session-only *(since v0.142)*. They run on every listen from now on,
/// imports included, in the order edits, artists, review. What was sent is
/// kept on the listen, so a rule never doubles one. Listens already recorded
/// stay as they are. An empty object removes every rule. **400** names the
/// rule that could not run.
#[utoipa::path(
    put,
    path = "/api/v1/preprocessing",
    tag = "Settings",
    request_body(content = Document, example = json!({
        "edits": [{"field": "title", "search": "/ - Remastered( \\d{4})?$/i"}],
        "artists": {"delimiters_extra": ["&"], "ignore": ["Simon & Garfunkel"]},
        "review": [{"name": "Live takes", "when": [{"field": "title", "matches": "(Live)"}]}]
    })),
    responses(
        (status = 200, description = "Saved.", body = OkResponse),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
    )
)]
async fn put_preprocessing(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    JsonObject(doc): JsonObject<Document>,
) -> Response {
    if let Err(e) = Rules::compile(&doc) {
        return super::bad_input(e);
    }
    match state.db.set_preprocessing(user.user_id, &doc).await {
        Ok(()) => OkResponse::new("ok").into_response(),
        Err(e) => not_saved(e),
    }
}

fn names(p: &Play) -> Names {
    let artists = p.artists.clone().filter(|a| a.len() > 1);
    Names {
        title: p.title.clone(),
        artists: artists.unwrap_or_else(|| vec![p.artist.clone()]),
        album: p.album.clone(),
    }
}

fn play_of(s: &Spelling) -> Play {
    let mut p =
        Play::new(s.title.clone(), s.artist.clone(), 0, String::new(), s.source_name.clone());
    p.album = s.album.clone();
    p.album_artist = s.album_artist.clone();
    p.artists = s.artist_credit.as_deref().map(|c| c.split("; ").map(String::from).collect());
    p.heard = Heard {
        player: s.media_player.clone(),
        service: s.music_service_name.clone(),
        listened_ms: None,
    };
    p
}

/// What a set of rules would do.
///
/// Session-only *(since v0.142)*. Runs the rules sent, not the saved ones,
/// over your latest 20,000 listens as they were sent. Nothing is changed.
#[utoipa::path(
    post,
    path = "/api/v1/preprocessing/preview",
    tag = "Settings",
    request_body(content = Document, example = json!({
        "edits": [{"field": "title", "search": "/ - Remastered( \\d{4})?$/i"}]
    })),
    responses(
        (status = 200, description = "OK.", body = PreprocessingPreview),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
    )
)]
async fn preview_preprocessing(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    JsonObject(doc): JsonObject<Document>,
) -> Response {
    let rules = match Rules::compile(&doc) {
        Ok(r) => r,
        Err(e) => return super::bad_input(e),
    };
    let seen = match state.db.recent_spellings(user.user_id, PREVIEW_LISTENS).await {
        Ok(s) => s,
        Err(e) => return super::read_failed("your listens", &e).into_response(),
    };
    // Up to 20,000 listens through up to 200 expressions.
    let done = tokio::task::spawn_blocking(move || {
        let plain = Rules::default();
        let mut out = PreprocessingPreview { listens: 0, affected: 0, changes: Vec::new() };
        for s in &seen {
            out.listens += s.plays;
            let (p, client) = (play_of(s), s.submission_client.as_deref());
            let (before, after) = (plain.prepare(&p, client), rules.prepare(&p, client));
            let (was, is, held) = (names(&before.play), names(&after.play), after.review.is_some());
            if was == is && !held {
                continue;
            }
            out.affected += s.plays;
            if let Some(c) = out.changes.iter_mut().find(|c| c.before == was && c.after == is) {
                c.plays += s.plays;
            } else if out.changes.len() < PREVIEW_ROWS {
                out.changes.push(Change { before: was, after: is, plays: s.plays, held });
            }
        }
        out
    })
    .await;
    match done {
        Ok(p) => Json(p).into_response(),
        Err(e) => super::read_failed("that preview", &e).into_response(),
    }
}

/// Listens a rule held for review.
///
/// Session-only *(since v0.142)*. They are recorded and counted already; only
/// their forwarding waits. Correct one with `PATCH /api/v1/scrobbles/{id}`,
/// then release it.
#[utoipa::path(
    get,
    path = "/api/v1/preprocessing/held",
    tag = "Settings",
    responses(
        (status = 200, description = "OK.", body = HeldListens),
        (status = 401, response = Unauthorized),
    )
)]
async fn held_listens(State(state): State<Arc<AppState>>, user: AuthUser) -> Response {
    match state.db.held_listens(user.user_id, HELD_ROWS).await {
        Ok((listens, total)) => Json(HeldListens { listens, total }).into_response(),
        Err(e) => super::read_failed("the listens held for review", &e).into_response(),
    }
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct Release {
    /// `false` keeps the listen here and never forwards it.
    #[param(default = true)]
    pub forward: Option<bool>,
}

/// Release a held listen.
///
/// Session-only *(since v0.142)*. It is forwarded to your connected services
/// as it is recorded now, unless `forward=false`. Last.fm refuses a listen
/// more than two weeks old. **404** when it is not held.
#[utoipa::path(
    post,
    path = "/api/v1/preprocessing/held/{id}/release",
    tag = "Settings",
    params(("id" = i64, Path, description = "The listen's id."), Release),
    responses(
        (status = 200, description = "Released.", body = OkResponse),
        (status = 401, response = Unauthorized),
        (status = 404, response = NotFound),
    )
)]
async fn release_held_listen(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<i64>,
    Query(q): Query<Release>,
) -> Response {
    match state.db.release_listen(user.user_id, id, q.forward.unwrap_or(true)).await {
        Ok(true) => OkResponse::new("ok").into_response(),
        Ok(false) => {
            let error = "That listen is not held for review".into();
            let body = super::models::ErrorResponse { code: 404, error };
            (StatusCode::NOT_FOUND, Json(body)).into_response()
        }
        Err(e) => not_saved(e),
    }
}

#[derive(utoipa::OpenApi)]
#[openapi(paths(
    get_preprocessing,
    put_preprocessing,
    preview_preprocessing,
    held_listens,
    release_held_listen
))]
pub struct Api;

pub fn create_preprocess_router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/v1/preprocessing", get(get_preprocessing).put(put_preprocessing))
        .route("/api/v1/preprocessing/preview", post(preview_preprocessing))
        .route("/api/v1/preprocessing/held", get(held_listens))
        .route("/api/v1/preprocessing/held/:id/release", post(release_held_listen))
}
