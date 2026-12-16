//! Acting on the track on the deck (#153): re-tag the chain it is playing
//! through. (Love and hate are in `feedback`; a quick note is an ordinary
//! liner note on the track, written through `/api/v1/notes`.)

use axum::{
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Json, Response},
    routing::post,
    Router,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use utoipa::ToSchema;

use super::auth::WriteAuth;
use super::models::ErrorResponse;
use super::AppState;
use crate::db::deck::DeckRetag;
use crate::server::JsonObject;

fn err(code: StatusCode, msg: impl Into<String>) -> Response {
    (code, Json(ErrorResponse { code: code.as_u16(), error: msg.into() })).into_response()
}

/// The chain to file the playing track under.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct DeckChain {
    /// One of your chains.
    pub signal_chain_id: i64,
    /// An option of that chain, when it has them.
    pub chain_variant_id: Option<i64>,
}

#[derive(Serialize, ToSchema)]
pub struct DeckRetagged {
    pub chain_id: i64,
    pub chain_name: String,
    /// Listens already saved for this track that changed chain now. The
    /// rest happen when the listen lands.
    pub applied: u64,
}

/// File the track on the deck under another chain.
///
/// Scope: `write`. The deck shows the new chain at once and keeps it for the
/// rest of the track. The listen is usually saved later, when the track ends
/// or counts; it is filed under this chain when it lands (within a minute),
/// and the choice is dropped unused once the track is long over. Chain hours
/// follow, since they are derived from listens. **409** when nothing is
/// playing; **404** for a chain that is not yours.
#[utoipa::path(
    post,
    path = "/api/v1/now-playing/chain",
    tag = "Listens",
    security(("apiToken" = ["write"]), ("sessionCookie" = [])),
    request_body = DeckChain,
    responses(
        (status = 200, description = "Re-tagged.", body = DeckRetagged),
        (status = 400, response = crate::openapi::BadRequest),
        (status = 401, response = crate::openapi::Unauthorized),
        (status = 403, response = crate::openapi::Forbidden),
        (status = 404, description = "No such chain of yours.", body = ErrorResponse),
        (status = 409, description = "Nothing is playing.", body = ErrorResponse),
    )
)]
pub async fn retag_deck(
    State(state): State<Arc<AppState>>,
    WriteAuth { user }: WriteAuth,
    JsonObject(body): JsonObject<DeckChain>,
) -> Response {
    let chain = match state.db.get_chain(user.user_id, body.signal_chain_id).await {
        Ok(Some(c)) => c,
        Ok(None) => return err(StatusCode::NOT_FOUND, "No such signal chain"),
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    if let Some(v) = body.chain_variant_id {
        match state.db.variant_fits_chain(user.user_id, v, body.signal_chain_id).await {
            Ok(true) => {}
            Ok(false) => {
                return err(StatusCode::BAD_REQUEST, "That option belongs to a different chain")
            }
            Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        }
    }
    let Some((np, position)) = state.now_playing.get(user.user_id) else {
        return err(StatusCode::CONFLICT, "Nothing is playing");
    };
    let now = crate::db::Database::now_secs();
    let left = np.duration.map_or(0, |d| d.saturating_sub(position)) as i64;
    let retag = DeckRetag {
        artist: &np.artist,
        title: &np.title,
        chain_id: body.signal_chain_id,
        chain_variant_id: body.chain_variant_id,
        // A minute of slack either side: a source stamps the listen with
        // its own idea of when the track began.
        since: now - position as i64 - 60,
        expires_at: now + left + if np.duration.is_some() { 900 } else { 1800 },
    };
    let applied = match state.db.set_deck_retag(user.user_id, &retag).await {
        Ok(n) => n,
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    state.now_playing.retag(user.user_id, Some(body.signal_chain_id), Some(chain.name.clone()));
    tracing::info!("🔗 {} re-tagged the deck's {} to {}", user.username, np.title, chain.name);
    Json(DeckRetagged { chain_id: body.signal_chain_id, chain_name: chain.name, applied })
        .into_response()
}

#[derive(utoipa::OpenApi)]
#[openapi(paths(retag_deck))]
pub struct Api;

pub fn create_deck_router() -> Router<Arc<AppState>> {
    Router::new().route("/api/v1/now-playing/chain", post(retag_deck))
}
