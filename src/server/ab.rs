//! Same tracks, two chains (#166). The rules are in `db::ab`; this reads the
//! two sides, and renders the liner notes each side gathered.

use axum::{
    extract::{Query, State},
    response::{IntoResponse, Json, Response},
    routing::get,
    Router,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use utoipa::{IntoParams, ToSchema};

use super::auth::ReadAuth;
use super::notes::{render, NoteCtx};
use super::AppState;
use crate::db::ab::{AbNote, AbSide, AbSummary, AbTrack};
use crate::openapi::{BadRequest, Forbidden, Unauthorized};

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct AbQuery {
    /// Side A: `chain:<id>` or `gear:<id>`.
    #[param(pattern = "^(chain|gear):[0-9]+$", example = "chain:3")]
    pub a: String,
    /// Side B, the same way.
    #[param(pattern = "^(chain|gear):[0-9]+$", example = "gear:12")]
    pub b: String,
    /// Only listens at or after this, unix seconds.
    pub since: Option<i64>,
    /// Only listens before this, unix seconds.
    pub until: Option<i64>,
    /// Only the tracks of this saved playlist.
    pub playlist: Option<i64>,
}

/// One side, summed, with its liner notes.
#[derive(Serialize, ToSchema)]
pub struct AbSideOut {
    #[serde(flatten)]
    pub summary: AbSummary,
    /// Notes written on this side's listens in the span, oldest first.
    pub notes: Vec<AbNote>,
}

/// The two sides laid out; no verdict.
#[derive(Serialize, ToSchema)]
pub struct AbCompare {
    /// Tracks played through both sides, most recently compared first.
    pub tracks: Vec<AbTrack>,
    /// More tracks were in common than the 500 listed.
    pub truncated: bool,
    pub a: AbSideOut,
    pub b: AbSideOut,
}

fn side(s: &str) -> Option<AbSide> {
    let (kind, id) = s.split_once(':')?;
    let id: i64 = id.parse().ok()?;
    match kind {
        "chain" => Some(AbSide::Chain(id)),
        "gear" => Some(AbSide::Gear(id)),
        _ => None,
    }
}

/// Compare two chains, or two pieces of gear, on the same tracks.
///
/// Scope: `read` *(since v0.140)*. Lists every track played (not only
/// skipped) through both sides, with each listen's time, how far it got,
/// whether it was skipped and the format it arrived in, and sums each side:
/// listens, skips, lossless share and formats. A piece of gear counts a
/// listen when the gear was in that listen's path, its chain's variant
/// applied. Sittings play no part. Liner notes on each side's listens are
/// gathered per side. Nothing here judges which side is better.
#[utoipa::path(
    get,
    path = "/api/v1/compare/chains",
    tag = "Chains",
    security(("apiToken" = ["read"]), ("sessionCookie" = [])),
    params(AbQuery),
    responses(
        (status = 200, description = "OK.", body = AbCompare),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
        (status = 404, description = "A side, or the playlist, is not yours.", body = super::models::ErrorResponse),
    )
)]
pub async fn compare_chains(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
    Query(q): Query<AbQuery>,
) -> Response {
    let (Some(a), Some(b)) = (side(&q.a), side(&q.b)) else {
        return super::bad_input("a and b are each chain:<id> or gear:<id>");
    };
    if a == b {
        return super::bad_input("a and b are the same side");
    }
    if let (Some(s), Some(u)) = (q.since, q.until) {
        if s >= u {
            return super::bad_input("since must be before until");
        }
    }
    if let Some(pid) = q.playlist {
        match state.db.playlist_tracks(user.user_id, pid).await {
            Ok(t) if !t.is_empty() => {}
            Ok(_) => return not_found("No such playlist"),
            Err(e) => return super::read_failed("that playlist", &e).into_response(),
        }
    }
    let found = state.db.ab_compare(user.user_id, a, b, q.since, q.until, q.playlist).await;
    let mut r = match found {
        Ok(Some(r)) => r,
        Ok(None) => return not_found("No such chain or gear"),
        Err(e) => return super::read_failed("the comparison", &e).into_response(),
    };
    let lyrics = state.lyrics.as_deref();
    for n in r.a_notes.iter_mut().chain(r.b_notes.iter_mut()) {
        let ctx =
            NoteCtx { artist: Some(n.artist.clone()), album: None, track: Some(n.title.clone()) };
        n.body_html = render(&state.db, lyrics, user.user_id, &n.body_md, &ctx).await;
    }
    // The same notes again on their listens, so a row can show its own.
    let html: std::collections::HashMap<i64, String> = r
        .a_notes
        .iter()
        .chain(r.b_notes.iter())
        .map(|n| (n.scrobble_id, n.body_html.clone()))
        .collect();
    for t in &mut r.tracks {
        for l in t.a.iter_mut().chain(t.b.iter_mut()) {
            l.note_html = html.get(&l.id).cloned();
        }
    }
    Json(AbCompare {
        tracks: r.tracks,
        truncated: r.truncated,
        a: AbSideOut { summary: r.a, notes: r.a_notes },
        b: AbSideOut { summary: r.b, notes: r.b_notes },
    })
    .into_response()
}

fn not_found(what: &str) -> Response {
    (
        axum::http::StatusCode::NOT_FOUND,
        Json(super::models::ErrorResponse { code: 404, error: what.into() }),
    )
        .into_response()
}

#[derive(utoipa::OpenApi)]
#[openapi(paths(compare_chains))]
pub struct Api;

pub fn create_ab_router() -> Router<Arc<AppState>> {
    Router::new().route("/api/v1/compare/chains", get(compare_chains))
}
