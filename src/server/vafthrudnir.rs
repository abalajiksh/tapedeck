//! Configuring Vafthrudnir, and measuring how much of this history it can
//! answer for.
//!
//! The same three routes as [`super::amai`], for the same reasons, and
//! **server-wide, admin-only and session-only** like them: Vafthrudnir is one
//! box the operator runs over one library.
//!
//! Test asks twice — `/api/health` (no credential) and the summary (the
//! token) — and says which failed. Coverage measures the whole join on the
//! most-played tracks: listen → media-server item id → that server's file
//! path → Vafthrudnir's analysis. A failure to ask the media server or
//! Vafthrudnir is never counted as a miss.

use axum::{
    extract::{Query, State},
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post, put},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use utoipa::{IntoParams, ToSchema};

use super::auth::AuthUser;
use super::models::ErrorResponse;
use super::AppState;
use crate::instance_credentials as credentials;
use crate::openapi::Unauthorized;
use crate::server::JsonObject;
use crate::vafthrudnir::{self, Lookup, Summary, Vafthrudnir};

/// Where Vafthrudnir is, and never its token.
#[derive(Serialize, ToSchema)]
pub struct VafthrudnirSettings {
    pub configured: bool,
    pub url: Option<String>,
    pub has_token: bool,
    /// Something is saved, in `tapedeck.kdl` or the database.
    pub stored: bool,
    /// `TAPEDECK_VAFTHRUDNIR_URL` is set.
    pub from_env: bool,
    /// The names to give Vafthrudnir's path maps: one per media-server source.
    pub server_names: Vec<String>,
}

#[derive(Serialize, ToSchema)]
pub struct VafthrudnirConfigured {
    pub configured: bool,
}

/// Both halves of the check, reported separately.
#[derive(Serialize, ToSchema)]
pub struct VafthrudnirTest {
    pub ok: bool,
    pub reachable: bool,
    pub authenticated: bool,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<Summary>,
}

#[derive(Serialize, ToSchema)]
pub struct VafthrudnirMissing {
    pub artist: String,
    pub title: String,
    pub plays: i64,
    /// Vafthrudnir's reason, or the media server's.
    pub reason: String,
}

/// How much of this history Vafthrudnir can answer for. Every share is a
/// percentage, and null when its population is empty.
#[derive(Serialize, ToSchema)]
pub struct VafthrudnirCoverage {
    pub total_plays: i64,
    pub distinct_tracks: usize,
    /// Tracks that came off a media server, so could join at all.
    pub joinable_tracks: usize,
    pub joinable_plays: i64,
    pub joinable_share_of_listening: Option<f64>,
    /// Joinable tracks actually asked about, most-played first.
    pub asked: usize,
    pub analysed: usize,
    pub analysed_share_of_asked: Option<f64>,
    /// Weighted by plays.
    pub analysed_share_of_sampled_listening: Option<f64>,
    pub sample_share_of_listening: Option<f64>,
    pub sample_requested: usize,
    pub deadline_hit: bool,
    /// The first failed ask. A failed ask is never counted as a miss.
    pub error: Option<String>,
    /// Vafthrudnir's reasons for the misses, counted: `no_such_file` in
    /// quantity usually means a path map is missing on that side.
    pub not_analysed_by_reason: BTreeMap<String, usize>,
    /// Up to twenty.
    pub examples_not_analysed: Vec<VafthrudnirMissing>,
}

const DEFAULT_SAMPLE: usize = 100;
const MAX_SAMPLE: usize = 500;
/// Two requests per track (media server, then Vafthrudnir), so the handler
/// owns a budget rather than trusting N × two client timeouts.
const PROBE_DEADLINE: Duration = Duration::from_secs(20);

fn err(code: u16, msg: impl Into<String>) -> axum::response::Response {
    let status = StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (status, Json(ErrorResponse { code, error: msg.into() })).into_response()
}

/// The environment, then `tapedeck.kdl`, then the row, as amai's.
async fn configured(state: &AppState) -> Option<Vafthrudnir> {
    let read = |key| credentials::value(&state.db, &state.instance_config.sources, key);
    let url = read(credentials::VAFTHRUDNIR_URL).await.filter(|u| !u.is_empty())?;
    let token = read(credentials::VAFTHRUDNIR_TOKEN).await;
    match Vafthrudnir::new(&url, token) {
        Ok(v) => Some(v),
        Err(e) => {
            tracing::warn!("The stored Vafthrudnir address is unusable: {e}");
            None
        }
    }
}

fn is_media_server(kind: &str) -> bool {
    matches!(kind, "plex" | "jellyfin" | "emby" | "navidrome")
}

/// Whether Vafthrudnir is configured, and the names its path maps should use.
///
/// Admin, session-only. Returns the address and never the token.
#[utoipa::path(
    get,
    path = "/api/v1/vafthrudnir/settings",
    tag = "Settings",
    responses(
        (status = 200, description = "OK.", body = VafthrudnirSettings),
        (status = 401, response = Unauthorized),
        (status = 403, description = "Admin only.", body = ErrorResponse),
    )
)]
async fn get_vafthrudnir_settings(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
) -> impl IntoResponse {
    if !user.is_admin {
        return err(403, "Admin only");
    }
    let (mut stored, mut from_env) = (false, false);
    for key in [credentials::VAFTHRUDNIR_URL, credentials::VAFTHRUDNIR_TOKEN] {
        match credentials::get(&state.db, &state.instance_config.sources, key).await {
            Ok(None) => {}
            Ok(Some(f)) if f.from.is_environment() => {
                from_env |= key == credentials::VAFTHRUDNIR_URL
            }
            Ok(Some(f)) => stored |= !f.value.is_empty(),
            Err(e) => return super::read_failed("the Vafthrudnir settings", &e).into_response(),
        }
    }
    let server_names = match state.db.list_sources_for_user(user.user_id).await {
        Ok(sources) => sources
            .iter()
            .filter(|s| s.enabled && is_media_server(&s.kind))
            .map(vafthrudnir::server_name)
            .collect(),
        Err(e) => return super::read_failed("your sources", &e).into_response(),
    };
    let client = configured(&state).await;
    (
        StatusCode::OK,
        Json(VafthrudnirSettings {
            configured: client.is_some(),
            url: client.as_ref().map(|c| c.base_url().to_string()),
            has_token: client.as_ref().is_some_and(Vafthrudnir::has_token),
            stored,
            from_env,
            server_names,
        }),
    )
        .into_response()
}

/// Each field is written only when present; an empty string clears it.
#[derive(Debug, Deserialize, ToSchema)]
pub struct VafthrudnirUpdate {
    /// `http://host:8780`. Empty clears it. No scheme is a 400 rather than a guess.
    #[serde(default)]
    #[schema(pattern = "^\\s*$|^\\s*https?://")]
    pub url: Option<String>,
    /// The token made in Vafthrudnir's Settings → Tapedeck. Empty clears it.
    #[serde(default)]
    pub token: Option<String>,
}

/// Point this instance at a Vafthrudnir instance.
///
/// Admin, session-only. Server-wide. Saved to `tapedeck.kdl`, or to the
/// database when there is no such file. One that `TAPEDECK_VAFTHRUDNIR_URL`
/// or `_TOKEN` sets can't be saved here (**409**): the variable wins.
#[utoipa::path(
    put,
    path = "/api/v1/vafthrudnir/settings",
    tag = "Settings",
    request_body = VafthrudnirUpdate,
    responses(
        (status = 200, description = "Saved.", body = VafthrudnirConfigured),
        (status = 400, description = "The address is unusable.", body = ErrorResponse),
        (status = 401, response = Unauthorized),
        (status = 403, description = "Admin only.", body = ErrorResponse),
        (status = 409, description = "Can't be saved: set by the environment, or the file can't \
            be written.", body = ErrorResponse),
    )
)]
async fn set_vafthrudnir_settings(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    JsonObject(body): JsonObject<VafthrudnirUpdate>,
) -> impl IntoResponse {
    if !user.is_admin {
        return err(403, "Admin only");
    }
    if let Some(u) = body.url.as_ref().map(|u| u.trim()) {
        if !u.is_empty() {
            if let Err(e) = Vafthrudnir::new(u, None) {
                return err(400, e.to_string());
            }
        }
    }
    let values: Vec<(&'static str, String)> =
        [(credentials::VAFTHRUDNIR_URL, body.url), (credentials::VAFTHRUDNIR_TOKEN, body.token)]
            .into_iter()
            .filter_map(|(key, v)| v.map(|v| (key, v)))
            .collect();
    match credentials::put(&state.db, &state.instance_config.sources, &values).await {
        Ok(()) => {}
        Err(credentials::PutError::Locked(why)) => return err(409, why),
        Err(credentials::PutError::Failed(why)) => return err(500, why),
    }
    let configured = configured(&state).await.is_some();
    (StatusCode::OK, Json(VafthrudnirConfigured { configured })).into_response()
}

/// Is Vafthrudnir there, and does the token work?
///
/// Admin, session-only. Two questions, reported separately. A rejection is a
/// 200 with `ok: false`: the request to Tapedeck succeeded and the answer is "no".
#[utoipa::path(
    post,
    path = "/api/v1/vafthrudnir/test",
    tag = "Settings",
    responses(
        (status = 200, description = "Result of the check.", body = VafthrudnirTest),
        (status = 401, response = Unauthorized),
        (status = 403, description = "Admin only.", body = ErrorResponse),
        (status = 503, description = "Vafthrudnir is not configured on this server.", body = ErrorResponse),
    )
)]
async fn test_vafthrudnir(State(state): State<Arc<AppState>>, user: AuthUser) -> impl IntoResponse {
    if !user.is_admin {
        return err(403, "Admin only");
    }
    let Some(client) = configured(&state).await else {
        return err(503, "Vafthrudnir isn't configured on this server");
    };
    if let Err(e) = client.reachable().await {
        return (
            StatusCode::OK,
            Json(VafthrudnirTest {
                ok: false,
                reachable: false,
                authenticated: false,
                message: format!("Could not reach {}: {e}", client.base_url()),
                summary: None,
            }),
        )
            .into_response();
    }
    let (ok, message, summary) = match client.summary().await {
        Ok(s) => (
            true,
            format!(
                "Working — reachable, token accepted. Vafthrudnir {} has analysed {} of its files' tracks, {} queued.",
                s.version, s.analyses.done, s.analyses.queued
            ),
            Some(s),
        ),
        Err(e) => (false, e.to_string(), None),
    };
    (
        StatusCode::OK,
        Json(VafthrudnirTest { ok, reachable: true, authenticated: ok, message, summary }),
    )
        .into_response()
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct CoverageQuery {
    /// How many of the most-played joinable tracks to ask about. Default 100, at most 500.
    #[serde(default)]
    #[param(minimum = 1, maximum = 500)]
    pub sample: Option<usize>,
}

/// How much of this history can Vafthrudnir answer for?
///
/// Admin, session-only. The structural ceiling (listens that came off a
/// media server), then the whole join measured on the most-played tracks,
/// then what share of listening that sample is. Misses are counted by
/// Vafthrudnir's reason; a failed ask is never a miss, and `error` carries
/// the first one.
#[utoipa::path(
    get,
    path = "/api/v1/vafthrudnir/coverage",
    tag = "Settings",
    params(CoverageQuery),
    responses(
        (status = 200, description = "The measurement.", body = VafthrudnirCoverage),
        (status = 400, description = "There are no listens to measure.", body = ErrorResponse),
        (status = 401, response = Unauthorized),
        (status = 403, description = "Admin only.", body = ErrorResponse),
        (status = 503, description = "Vafthrudnir is not configured on this server.", body = ErrorResponse),
    )
)]
async fn vafthrudnir_coverage(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Query(q): Query<CoverageQuery>,
) -> impl IntoResponse {
    if !user.is_admin {
        return err(403, "Admin only");
    }
    let Some(client) = configured(&state).await else {
        return err(503, "Vafthrudnir isn't configured on this server");
    };
    let want = match super::bounded(
        "sample",
        q.sample.map(|n| i64::try_from(n).unwrap_or(i64::MAX)),
        DEFAULT_SAMPLE as i64,
        1..=MAX_SAMPLE as i64,
    ) {
        Ok(n) => n as usize,
        Err(e) => return err(400, e),
    };
    let tracks = match state.db.tracks_by_plays(user.user_id).await {
        Ok(t) => t,
        Err(e) => return err(500, e.to_string()),
    };
    if tracks.is_empty() {
        return err(400, "There are no listens to measure yet");
    }
    let sources = match state.db.list_sources_for_user(user.user_id).await {
        Ok(s) => s,
        Err(e) => return err(500, e.to_string()),
    };

    let total_plays: i64 = tracks.iter().map(|t| t.plays).sum();
    let joinable: Vec<&crate::db::TrackByPlays> = tracks
        .iter()
        .filter(|t| super::artwork::remote_item_id(&t.source_name, &t.source_id).is_some())
        .collect();
    let joinable_plays: i64 = joinable.iter().map(|t| t.plays).sum();

    let started = Instant::now();
    let (mut asked, mut analysed, mut analysed_plays, mut asked_plays) =
        (0usize, 0usize, 0i64, 0i64);
    let mut first_error: Option<String> = None;
    let mut by_reason: BTreeMap<String, usize> = BTreeMap::new();
    let mut missing: Vec<VafthrudnirMissing> = Vec::new();

    for t in joinable.iter().take(want) {
        if started.elapsed() >= PROBE_DEADLINE {
            break;
        }
        let Some(id) = super::artwork::remote_item_id(&t.source_name, &t.source_id) else {
            continue;
        };
        // The listen names the kind of server, not which one: with two of a
        // kind, the first that has a file for the item is the one.
        let kind = t.source_name.to_lowercase();
        let mut outcome: Option<Result<(String, Lookup<vafthrudnir::Analysis>), String>> = None;
        for s in sources.iter().filter(|s| s.enabled && s.kind == kind) {
            match vafthrudnir::item_path(s, &id).await {
                Ok(Some(path)) => {
                    outcome = Some(
                        client
                            .analysis(&vafthrudnir::server_name(s), &path, None)
                            .await
                            .map(|l| (path, l))
                            .map_err(|e| e.to_string()),
                    );
                    break;
                }
                Ok(None) => {}
                Err(e) => {
                    outcome.get_or_insert(Err(format!("{}: {e}", vafthrudnir::server_name(s))));
                }
            }
        }
        let reason = match outcome {
            Some(Ok((_, Lookup::Found(_)))) => {
                analysed += 1;
                analysed_plays += t.plays;
                None
            }
            Some(Ok((_, Lookup::NotAnalysed { reason, .. }))) => Some(reason),
            None => Some("no_media_server_file".to_string()),
            Some(Err(e)) => {
                first_error.get_or_insert(e);
                continue;
            }
        };
        if let Some(reason) = reason {
            *by_reason.entry(reason.clone()).or_default() += 1;
            if missing.len() < 20 {
                missing.push(VafthrudnirMissing {
                    artist: t.artist.clone(),
                    title: t.title.clone(),
                    plays: t.plays,
                    reason,
                });
            }
        }
        asked += 1;
        asked_plays += t.plays;
    }

    let pct = |part: i64, whole: i64| -> Option<f64> {
        (whole > 0).then(|| (part as f64 / whole as f64) * 100.0)
    };
    (
        StatusCode::OK,
        Json(VafthrudnirCoverage {
            total_plays,
            distinct_tracks: tracks.len(),
            joinable_tracks: joinable.len(),
            joinable_plays,
            joinable_share_of_listening: pct(joinable_plays, total_plays),
            asked,
            analysed,
            analysed_share_of_asked: pct(analysed as i64, asked as i64),
            analysed_share_of_sampled_listening: pct(analysed_plays, asked_plays),
            sample_share_of_listening: pct(asked_plays, total_plays),
            sample_requested: want,
            deadline_hit: started.elapsed() >= PROBE_DEADLINE,
            error: first_error,
            not_analysed_by_reason: by_reason,
            examples_not_analysed: missing,
        }),
    )
        .into_response()
}

#[derive(utoipa::OpenApi)]
#[openapi(paths(
    get_vafthrudnir_settings,
    set_vafthrudnir_settings,
    test_vafthrudnir,
    vafthrudnir_coverage
))]
pub struct Api;

pub fn create_vafthrudnir_router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/v1/vafthrudnir/settings", get(get_vafthrudnir_settings))
        .route("/api/v1/vafthrudnir/settings", put(set_vafthrudnir_settings))
        .route("/api/v1/vafthrudnir/test", post(test_vafthrudnir))
        .route("/api/v1/vafthrudnir/coverage", get(vafthrudnir_coverage))
}
