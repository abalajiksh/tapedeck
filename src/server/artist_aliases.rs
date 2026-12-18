//! Artist aliases in the Sanitiser (#154): one artist under several names.
//! The rules are in `db::aliases`.

use axum::{
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Json, Response},
    routing::{get, post},
    Router,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use utoipa::{IntoParams, ToSchema};

use super::auth::AuthUser;
use super::models::{ErrorResponse, OkResponse};
use super::AppState;
use crate::db::aliases::{AliasRefusal, AliasSuggestion, ArtistAliasRow};
use crate::openapi::{BadRequest, Unauthorized};
use crate::server::JsonObject;

fn err(code: StatusCode, msg: impl Into<String>) -> Response {
    (code, Json(ErrorResponse { code: code.as_u16(), error: msg.into() })).into_response()
}

#[derive(Serialize, ToSchema)]
pub struct ArtistAliases {
    /// Spellings counted under another name.
    pub aliases: Vec<ArtistAliasRow>,
    /// Spellings with no MusicBrainz ID that MusicBrainz lists as a name of
    /// an artist you have. Nothing happens until you answer.
    pub suggestions: Vec<AliasSuggestion>,
}

/// Two spellings of one artist.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AliasPair {
    /// The spelling to fold away.
    #[schema(pattern = "\\S")]
    pub alias: String,
    /// The artist to count its listens under.
    #[schema(pattern = "\\S")]
    pub canonical: String,
}

#[derive(Serialize, ToSchema)]
pub struct AliasMoved {
    /// Artist credits moved (or, on undo, moved back).
    pub moved: u64,
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct AliasListQuery {
    /// Only the names counted under this artist, and suggestions for it
    /// (the artist page, #172). Any of its names will do.
    pub artist: Option<String>,
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct AliasQuery {
    /// The alias to undo, as listed.
    pub alias: String,
}

/// Your artist aliases, and suggestions.
///
/// Session-only. Spellings that share a MusicBrainz artist ID are folded
/// automatically — but only spellings MusicBrainz lists as one of that
/// artist's names. A spelling with no ID is folded only once you confirm it.
/// Which name is shown is the `artist_names` preference. With `artist`,
/// only that artist's names and suggestions.
#[utoipa::path(
    get,
    path = "/api/v1/artist-aliases",
    tag = "Maintenance",
    params(AliasListQuery),
    responses(
        (status = 200, description = "OK.", body = ArtistAliases),
        (status = 401, response = Unauthorized),
    )
)]
pub async fn list_artist_aliases(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Query(q): Query<AliasListQuery>,
) -> Response {
    let artist = q.artist.as_deref().map(str::trim).filter(|a| !a.is_empty());
    let aliases = match artist {
        Some(a) => state.db.aliases_of(user.user_id, a).await,
        None => state.db.artist_aliases(user.user_id).await,
    };
    let aliases = match aliases {
        Ok(a) => a,
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let mut suggestions = match state.db.artist_alias_suggestions(user.user_id).await {
        Ok(s) => s,
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    if let Some(a) = artist {
        let key = match state.db.counted_artist_key(user.user_id, a).await {
            Ok(k) => k,
            Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        };
        suggestions.retain(|s| crate::db::Database::artist_key(&s.canonical) == key);
    }
    Json(ArtistAliases { aliases, suggestions }).into_response()
}

/// Count one spelling's listens under another artist.
///
/// Session-only. Both must be artists in your history. Nothing in the
/// listens themselves changes — what each source sent is kept, which is how
/// an alias is undone. **400** for one artist given twice; **404** when
/// either has no listens.
#[utoipa::path(
    post,
    path = "/api/v1/artist-aliases",
    tag = "Maintenance",
    request_body = AliasPair,
    responses(
        (status = 200, description = "Folded.", body = AliasMoved),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 404, description = "One of them has no listens.", body = ErrorResponse),
    )
)]
pub async fn confirm_artist_alias(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    JsonObject(body): JsonObject<AliasPair>,
) -> Response {
    match state.db.confirm_artist_alias(user.user_id, &body.alias, &body.canonical).await {
        Ok(Ok(moved)) => {
            tracing::info!(
                "🎭 {} counted “{}” as {}",
                user.username,
                body.alias.trim(),
                body.canonical.trim()
            );
            Json(AliasMoved { moved }).into_response()
        }
        Ok(Err(AliasRefusal::Same)) => {
            err(StatusCode::BAD_REQUEST, "Those are the same artist already")
        }
        Ok(Err(AliasRefusal::NoListens(which))) => {
            let name = if which == "alias" { &body.alias } else { &body.canonical };
            err(StatusCode::NOT_FOUND, format!("No listens credit “{}”", name.trim()))
        }
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

/// Answer a suggestion "not the same artist".
///
/// Session-only. The pair is never suggested, or folded by MusicBrainz ID,
/// again.
#[utoipa::path(
    post,
    path = "/api/v1/artist-aliases/reject",
    tag = "Maintenance",
    request_body = AliasPair,
    responses(
        (status = 200, description = "Recorded.", body = OkResponse),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
    )
)]
pub async fn reject_artist_alias(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    JsonObject(body): JsonObject<AliasPair>,
) -> Response {
    if body.alias.trim().is_empty() || body.canonical.trim().is_empty() {
        return err(StatusCode::BAD_REQUEST, "alias and canonical are required");
    }
    match state.db.reject_artist_alias(user.user_id, &body.alias, &body.canonical).await {
        Ok(()) => OkResponse::new("recorded").into_response(),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

/// Undo an alias.
///
/// Session-only. Every listen whose source sent that spelling is credited
/// under it again, and the pair is recorded as "not the same", so the
/// automatic pass does not fold it back.
#[utoipa::path(
    delete,
    path = "/api/v1/artist-aliases",
    tag = "Maintenance",
    params(AliasQuery),
    responses(
        (status = 200, description = "Undone.", body = AliasMoved),
        (status = 401, response = Unauthorized),
        (status = 404, description = "No such alias.", body = ErrorResponse),
    )
)]
pub async fn remove_artist_alias(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Query(q): Query<AliasQuery>,
) -> Response {
    match state.db.remove_artist_alias(user.user_id, &q.alias).await {
        Ok(Some(moved)) => {
            tracing::info!("🎭 {} undid the alias “{}”", user.username, q.alias.trim());
            Json(AliasMoved { moved }).into_response()
        }
        Ok(None) => err(StatusCode::NOT_FOUND, "No such alias"),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

#[derive(utoipa::OpenApi)]
#[openapi(paths(
    list_artist_aliases,
    confirm_artist_alias,
    reject_artist_alias,
    remove_artist_alias
))]
pub struct Api;

pub fn create_artist_aliases_router() -> Router<Arc<AppState>> {
    Router::new()
        .route(
            "/api/v1/artist-aliases",
            get(list_artist_aliases).post(confirm_artist_alias).delete(remove_artist_alias),
        )
        .route("/api/v1/artist-aliases/reject", post(reject_artist_alias))
}
