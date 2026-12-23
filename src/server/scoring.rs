//! `/api/v1/scoring`: a member's own scoring script (#181, design/0009).
//!
//! A script is only ever put in use from a preview that ran over the whole
//! history without a failure, so what is applied is exactly what was tried.

use std::sync::atomic::Ordering;
use std::sync::Arc;

use axum::{
    extract::{Path, State},
    http::{header, StatusCode},
    response::{IntoResponse, Json, Response},
    routing::{get, post},
    Router,
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::auth::{ReadAuth, WriteAuth};
use super::models::ErrorResponse;
use super::radio::{err, save_failed};
use super::{AppState, JsonObject};
use crate::luau::engine::{API_VERSION, MAX_SOURCE};
use crate::luau::preview::{Preview, PreviewState, ScriptPreviewResult};
use crate::luau::{policy, Policy};
use crate::openapi::{BadRequest, Forbidden, NotFound, Unauthorized};

/// What a new script starts from: the standard score, written out.
pub const STARTER: &str = include_str!("../luau/starter.luau");

#[derive(utoipa::OpenApi)]
#[openapi(paths(
    get_scoring_script,
    save_scoring_script,
    delete_scoring_script,
    export_scoring_script,
    preview_scoring_script,
    get_scoring_preview
))]
pub struct Api;

/// Your scoring script and how it is doing.
#[derive(Debug, Serialize, ToSchema)]
pub struct ScoringScript {
    /// Whether you may use one here. An admin decides, for the instance and
    /// for each member.
    pub allowed: bool,
    /// The data API scripts are written against.
    pub api_version: i64,
    /// A script to start from: the standard score, written out in Luau.
    pub starter: &'static str,
    /// The one in use; null when there is none.
    pub script: Option<ScriptInUse>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ScriptInUse {
    pub source: String,
    /// The start of its SHA-256.
    pub version: String,
    /// The data API it is written against.
    pub api_version: i64,
    /// `active`, or `paused` after 20 failures in a row, when the standard
    /// score is used until you apply a script again.
    pub status: String,
    /// It reads `ctx.now`, so everything is scored again each night.
    pub drifting: bool,
    /// Which of `listen`, `session`, `album` and `artist` it scores.
    pub scores: Vec<String>,
    /// It has been over the whole history. Until then what it has not reached
    /// keeps the score it had.
    pub up_to_date: bool,
    /// Failures in a row.
    pub failures: i64,
    /// The last failure: what it was scoring, the line and the error.
    pub last_error: Option<String>,
    /// When it was applied, Unix seconds.
    pub updated_at: i64,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct PreviewScript {
    /// The whole script, at most 256 KB.
    #[schema(min_length = 1, max_length = 262144)]
    pub source: String,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct ApplyScript {
    /// A preview of yours that ended `ready`. The script it ran is what is put
    /// in use.
    #[schema(example = "5f0c2a9be1d74c6f8a3b90d2e47c1f65")]
    pub preview_id: String,
}

/// A preview, running or done.
#[derive(Debug, Serialize, ToSchema)]
pub struct ScriptPreview {
    pub id: String,
    pub state: PreviewState,
    /// How many things there are to score, and how many have been. 0 until
    /// `prepare()` is through.
    pub total: usize,
    pub done: usize,
    /// Null until it has run.
    pub result: Option<ScriptPreviewResult>,
}

impl From<Preview> for ScriptPreview {
    fn from(p: Preview) -> Self {
        ScriptPreview {
            id: p.id,
            state: p.state,
            total: p.total.load(Ordering::Relaxed),
            done: p.done.load(Ordering::Relaxed),
            result: p.result,
        }
    }
}

async fn allowed(state: &AppState, user_id: i64) -> Result<bool, sqlx::Error> {
    Ok(match policy() {
        Policy::Off => false,
        Policy::Everyone => true,
        Policy::Chosen => state.db.scripting_allowed(user_id).await?,
    })
}

/// `None` when they may; the refusal when they may not.
async fn refused(state: &AppState, user_id: i64) -> Option<Response> {
    match allowed(state, user_id).await {
        Ok(true) => None,
        Ok(false) => Some(err(403, "scripting not allowed: an admin has to turn it on for you")),
        Err(e) => Some(super::read_failed("whether scripts are allowed", &e).into_response()),
    }
}

async fn standing(state: &AppState, user_id: i64) -> Result<ScoringScript, sqlx::Error> {
    let script = state.db.user_script(user_id).await?.map(|s| ScriptInUse {
        up_to_date: s.done.as_deref() == Some(&s.tag()),
        scores: s.scores.split(',').filter(|s| !s.is_empty()).map(String::from).collect(),
        source: s.source,
        version: s.version,
        api_version: s.api_version,
        status: s.status,
        drifting: s.drifting,
        failures: s.failures,
        last_error: s.last_error,
        updated_at: s.updated_at,
    });
    Ok(ScoringScript {
        allowed: allowed(state, user_id).await?,
        api_version: API_VERSION,
        starter: STARTER,
        script,
    })
}

/// Your scoring script.
///
/// Scope: `read`. Answers for a member who may not use one too, with `allowed`
/// false.
#[utoipa::path(
    get,
    path = "/api/v1/scoring/script",
    tag = "Scoring",
    security(("sessionCookie" = []), ("apiToken" = ["read"])),
    responses(
        (status = 200, description = "The script in use, if any, and one to start from.", body = ScoringScript),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
    )
)]
pub async fn get_scoring_script(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
) -> Response {
    match standing(&state, user.user_id).await {
        Ok(s) => Json(s).into_response(),
        Err(e) => super::read_failed("your scoring script", &e).into_response(),
    }
}

/// Put a previewed script in use.
///
/// Scope: `write`. Your whole history is scored with it in the background;
/// until that is done, what has not been reached keeps the score it had.
#[utoipa::path(
    put,
    path = "/api/v1/scoring/script",
    tag = "Scoring",
    security(("sessionCookie" = []), ("apiToken" = ["write"])),
    request_body = ApplyScript,
    responses(
        (status = 200, description = "In use.", body = ScoringScript),
        (status = 400, description = "The preview has not finished, or the script failed in it.", body = ErrorResponse),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
        (status = 404, response = NotFound),
    )
)]
pub async fn save_scoring_script(
    State(state): State<Arc<AppState>>,
    WriteAuth { user }: WriteAuth,
    JsonObject(body): JsonObject<ApplyScript>,
) -> Response {
    let uid = user.user_id;
    if let Some(no) = refused(&state, uid).await {
        return no;
    }
    let Some(p) = state.script_previews.get(uid, &body.preview_id) else {
        return err(404, "No such preview. They are kept until the next one, or a restart");
    };
    match p.state {
        PreviewState::Ready => {}
        PreviewState::Queued | PreviewState::Running => {
            return super::bad_input("The preview is still running")
        }
        PreviewState::Failed => {
            return super::bad_input("The script failed in its preview, so it can't be used")
        }
        PreviewState::Broken => {
            return super::bad_input("The preview could not be run. Start another")
        }
    }
    let drifting = p.result.as_ref().is_some_and(|r| r.drifting);
    let saved = async {
        state.db.save_user_script(uid, &p.source, &p.version, drifting, p.scores).await?;
        standing(&state, uid).await
    };
    match saved.await {
        Ok(s) => {
            crate::luau::worker::wake();
            Json(s).into_response()
        }
        Err(e) => save_failed(e),
    }
}

/// Remove your script and go back to the standard score.
///
/// Scope: `write`. Everything it scored is forgotten at once.
#[utoipa::path(
    delete,
    path = "/api/v1/scoring/script",
    tag = "Scoring",
    security(("sessionCookie" = []), ("apiToken" = ["write"])),
    responses(
        (status = 204, description = "Removed."),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
        (status = 404, response = NotFound),
    )
)]
pub async fn delete_scoring_script(
    State(state): State<Arc<AppState>>,
    WriteAuth { user }: WriteAuth,
) -> Response {
    // Also for someone who may no longer use one: it is still theirs.
    state.script_previews.forget(user.user_id);
    match state.db.delete_user_script(user.user_id).await {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => err(404, "You have no scoring script"),
        Err(e) => save_failed(e),
    }
}

/// Your script as a file.
///
/// Scope: `read`.
#[utoipa::path(
    get,
    path = "/api/v1/scoring/script/export",
    tag = "Scoring",
    security(("sessionCookie" = []), ("apiToken" = ["read"])),
    responses(
        (status = 200, description = "An attachment, `scoring.luau`.", content((String = "text/plain"))),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
        (status = 404, response = NotFound),
    )
)]
pub async fn export_scoring_script(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
) -> Response {
    match state.db.user_script(user.user_id).await {
        Ok(Some(s)) => (
            [
                (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
                (header::CONTENT_DISPOSITION, "attachment; filename=\"scoring.luau\""),
            ],
            s.source,
        )
            .into_response(),
        Ok(None) => err(404, "You have no scoring script"),
        Err(e) => super::read_failed("your scoring script", &e).into_response(),
    }
}

/// Try a script on your whole history.
///
/// Scope: `write`. It runs in the background and changes nothing: poll the
/// preview it answers with. Starting another gives up the last. One script
/// runs at a time on the whole instance.
#[utoipa::path(
    post,
    path = "/api/v1/scoring/script/preview",
    tag = "Scoring",
    security(("sessionCookie" = []), ("apiToken" = ["write"])),
    request_body(content = PreviewScript, example = json!({
        "source": "return { score_listen = function(listen) return listen.standard_score end }"
    })),
    responses(
        (status = 202, description = "Started.", body = ScriptPreview),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
        (status = 413, description = "The request is too large to read.", body = ErrorResponse),
    )
)]
pub async fn preview_scoring_script(
    State(state): State<Arc<AppState>>,
    WriteAuth { user }: WriteAuth,
    JsonObject(body): JsonObject<PreviewScript>,
) -> Response {
    if let Some(no) = refused(&state, user.user_id).await {
        return no;
    }
    if body.source.trim().is_empty() {
        return super::bad_input("The script is empty");
    }
    if body.source.len() > MAX_SOURCE {
        return super::bad_input("The script is longer than 256 KB");
    }
    let p = state.script_previews.start(state.db.clone(), user.user_id, body.source);
    (StatusCode::ACCEPTED, Json(ScriptPreview::from(p))).into_response()
}

/// How a preview is getting on, and what it found.
///
/// Scope: `write`, as for starting one.
#[utoipa::path(
    get,
    path = "/api/v1/scoring/preview/{id}",
    tag = "Scoring",
    security(("sessionCookie" = []), ("apiToken" = ["write"])),
    params(("id" = String, Path, description = "The preview.")),
    responses(
        (status = 200, description = "Where it is.", body = ScriptPreview),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
        (status = 404, response = NotFound),
    )
)]
pub async fn get_scoring_preview(
    State(state): State<Arc<AppState>>,
    WriteAuth { user }: WriteAuth,
    Path(id): Path<String>,
) -> Response {
    match state.script_previews.get(user.user_id, &id) {
        Some(p) => Json(ScriptPreview::from(p)).into_response(),
        None => err(404, "No such preview. They are kept until the next one, or a restart"),
    }
}

pub fn create_scoring_router() -> Router<Arc<AppState>> {
    Router::new()
        .route(
            "/api/v1/scoring/script",
            get(get_scoring_script).put(save_scoring_script).delete(delete_scoring_script),
        )
        .route("/api/v1/scoring/script/export", get(export_scoring_script))
        .route("/api/v1/scoring/script/preview", post(preview_scoring_script))
        .route("/api/v1/scoring/preview/:id", get(get_scoring_preview))
}
