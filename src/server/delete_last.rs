//! "Delete my last N listens" (#153), in two calls so nobody wipes their
//! history by accident.
//!
//! The first call deletes nothing. It answers with exactly the listens that
//! would go and a confirmation token. Only a second call carrying that token
//! deletes, and it deletes **the listens the first call listed**, not "the
//! last N" read again: anything that arrived in between is left alone. A
//! token is single-use, lasts ten minutes, belongs to one person, and asking
//! again replaces it.

use axum::{
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Json, Response},
    routing::post,
    Router,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use utoipa::ToSchema;

use super::auth::WriteAuth;
use super::models::ErrorResponse;
use super::AppState;
use crate::server::JsonObject;

const MAX_COUNT: i64 = 200;
const TOKEN_SECS: i64 = 600;

struct Pending {
    token: String,
    count: i64,
    ids: Vec<i64>,
    expires_at: i64,
}

fn pending() -> &'static Mutex<HashMap<i64, Pending>> {
    static P: OnceLock<Mutex<HashMap<i64, Pending>>> = OnceLock::new();
    P.get_or_init(Default::default)
}

fn err(code: StatusCode, msg: impl Into<String>) -> Response {
    (code, Json(ErrorResponse { code: code.as_u16(), error: msg.into() })).into_response()
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct DeleteLast {
    /// How many of your most recent listens, 1 to 200.
    #[schema(minimum = 1, maximum = 200)]
    pub count: i64,
    /// The token the first call returned. Absent: nothing is deleted, and
    /// the answer lists what would be.
    pub confirm: Option<String>,
}

/// One listen that would go.
#[derive(Serialize, ToSchema)]
pub struct DoomedListen {
    pub id: i64,
    pub title: String,
    pub artist: String,
    pub album: Option<String>,
    /// Unix seconds.
    pub timestamp: i64,
}

/// What a first call answers, or what a second call did.
#[derive(Serialize, ToSchema)]
pub struct DeleteLastAnswer {
    /// `preview` (nothing deleted) or `deleted`.
    pub status: &'static str,
    /// Preview: every listen that would be deleted, newest first.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub listens: Option<Vec<DoomedListen>>,
    /// Preview: send this back as `confirm` to delete exactly those.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confirm: Option<String>,
    /// Preview: when `confirm` stops working, Unix seconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    /// Deleted: how many went. Fewer than listed means some were already
    /// gone.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deleted: Option<u64>,
    pub note: &'static str,
}

/// Delete your most recent listens, after seeing exactly which.
///
/// Scope: `write`. **Two calls.** Without `confirm` nothing is deleted: the
/// answer lists the `count` most recent listens (skips are not listens and
/// are left alone) with a `confirm` token. Send the same `count` with that
/// token within ten minutes to delete exactly those listens, and nothing
/// that arrived since. A token works once; asking again replaces it.
///
/// Deleting a listen also deletes notes written on that listen. It cannot be
/// undone, and it is not sent on to Last.fm or ListenBrainz.
#[utoipa::path(
    post,
    path = "/api/v1/scrobbles/delete-last",
    tag = "Listens",
    security(("apiToken" = ["write"]), ("sessionCookie" = [])),
    request_body = DeleteLast,
    responses(
        (status = 200, description = "A preview, or what was deleted.", body = DeleteLastAnswer),
        (status = 400, response = crate::openapi::BadRequest),
        (status = 401, response = crate::openapi::Unauthorized),
        (status = 403, response = crate::openapi::Forbidden),
        (status = 409, description = "The token is wrong, used, expired or for another count. Nothing was deleted.", body = ErrorResponse),
    )
)]
pub async fn delete_last(
    State(state): State<Arc<AppState>>,
    WriteAuth { user }: WriteAuth,
    JsonObject(body): JsonObject<DeleteLast>,
) -> Response {
    if !(1..=MAX_COUNT).contains(&body.count) {
        return err(StatusCode::BAD_REQUEST, format!("count must be between 1 and {MAX_COUNT}"));
    }
    let now = crate::db::Database::now_secs();

    let Some(token) = body.confirm.as_deref().map(str::trim).filter(|t| !t.is_empty()) else {
        let listens = match state.db.latest_listens(user.user_id, body.count).await {
            Ok(l) => l,
            Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        };
        let token: String = rand::random::<[u8; 16]>().iter().map(|b| format!("{b:02x}")).collect();
        let ids = listens.iter().map(|l| l.0).collect();
        pending().lock().unwrap_or_else(|p| p.into_inner()).insert(
            user.user_id,
            Pending { token: token.clone(), count: body.count, ids, expires_at: now + TOKEN_SECS },
        );
        let listens = listens
            .into_iter()
            .map(|(id, title, artist, album, timestamp)| DoomedListen {
                id,
                title,
                artist,
                album,
                timestamp,
            })
            .collect();
        return Json(DeleteLastAnswer {
            status: "preview",
            listens: Some(listens),
            confirm: Some(token),
            expires_at: Some(now + TOKEN_SECS),
            deleted: None,
            note: "Nothing has been deleted. Send the same count with this confirm token to delete exactly these listens.",
        })
        .into_response();
    };

    // Taken out whether it matches or not: a wrong guess spends the token.
    let held = pending().lock().unwrap_or_else(|p| p.into_inner()).remove(&user.user_id);
    let ids = match held {
        Some(p) if p.token == token && p.expires_at >= now && p.count == body.count => p.ids,
        _ => {
            return err(
                StatusCode::CONFLICT,
                "That confirmation is wrong, used, expired or for another count. Nothing was \
                 deleted; ask again without confirm to see the list.",
            )
        }
    };
    let mut deleted = 0u64;
    for id in &ids {
        match state.db.delete_scrobble(user.user_id, *id).await {
            Ok(true) => deleted += 1,
            Ok(false) => {}
            Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        }
    }
    tracing::info!("🗑️ {} deleted their last {} listen(s)", user.username, deleted);
    Json(DeleteLastAnswer {
        status: "deleted",
        listens: None,
        confirm: None,
        expires_at: None,
        deleted: Some(deleted),
        note: "Deleted. This cannot be undone.",
    })
    .into_response()
}

#[derive(utoipa::OpenApi)]
#[openapi(paths(delete_last))]
pub struct Api;

pub fn create_delete_last_router() -> Router<Arc<AppState>> {
    Router::new().route("/api/v1/scrobbles/delete-last", post(delete_last))
}
