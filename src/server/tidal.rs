//! Connecting a TIDAL account, so a playlist can be pushed to it.
//!
//! Authorization Code + PKCE. The instance is the client, the operator
//! registered the app, and the token that comes back belongs to one user —
//! stored in `user_connections` under `tidal::SERVICE`, encrypted at rest like
//! every other credential this application replays.
//!
//! **Session-only, permanently.** Connecting spends nothing but reaches the
//! user's streaming account, and disconnecting revokes it; both sit on the same
//! side of the line as `/api/v1/sources`, which is the line `WriteAuth`
//! deliberately does not cross. A scrobble client has no business connecting a
//! TIDAL account.

use crate::logging::OrWarn;
use crate::server::JsonObject;
use axum::{
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Redirect},
    routing::{get, post},
    Json, Router,
};
use base64::Engine;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{OnceLock, RwLock};
use tracing::{info, warn};
use utoipa::{IntoParams, ToSchema};

use super::auth::AuthUser;
use super::models::ErrorResponse;
use super::AppState;
use crate::openapi::{Forbidden, Unauthorized};

/// Whether TIDAL can be used here, and whether you have.
#[derive(Serialize, ToSchema)]
pub struct TidalStatus {
    /// The operator has registered an app. Without it there is no button to
    /// offer — a different thing from an account nobody has linked.
    pub configured: bool,
    pub connected: bool,
}

/// Where to send the browser.
#[derive(Serialize, ToSchema)]
pub struct TidalConnect {
    /// TIDAL's authorize URL, carrying a PKCE `S256` challenge and a
    /// single-use `state` that expires in ten minutes. Open it in a new tab.
    pub authorize_url: String,
}

#[derive(Serialize, ToSchema)]
pub struct TidalDisconnected {
    /// Whether there was a connection to forget.
    pub disconnected: bool,
}

/// The app registration, without its credentials.
#[derive(Serialize, ToSchema)]
pub struct TidalSettings {
    /// Stored or from the environment.
    pub configured: bool,
    /// The client id was saved here: in `tapedeck.kdl`, or in the database when
    /// there is no such file.
    pub stored: bool,
    /// The client id has a secret beside it.
    pub has_secret: bool,
    /// The client id comes from the environment, which wins, so it can't be
    /// changed here.
    pub from_env: bool,
    /// The exact redirect URI TIDAL must have registered — the one the flow
    /// will send.
    pub redirect_uri: String,
}

/// Whether TIDAL is configured now.
#[derive(Serialize, ToSchema)]
pub struct TidalConfigured {
    pub configured: bool,
}
use crate::instance_credentials as credentials_store;
use crate::tidal::{self, TidalApp, TidalCredentials};

/// How long a half-finished connect attempt is worth remembering.
const PENDING_TTL_SECS: i64 = 600;

/// The PKCE verifier, between the user clicking Connect and TIDAL redirecting
/// back.
///
/// **In memory rather than in the database**, and the trade is deliberate: this
/// is a ten-minute window, the whole of it lives inside one browser round trip,
/// and the cost of losing it to a restart is that the user clicks Connect
/// again. A table would be schema and a migration for state that is worthless
/// sixty seconds later. Same call `server/import.rs` makes for live job
/// progress.
struct Pending {
    user_id: i64,
    verifier: String,
    created_at: i64,
}

fn pending() -> &'static RwLock<HashMap<String, Pending>> {
    static P: OnceLock<RwLock<HashMap<String, Pending>>> = OnceLock::new();
    P.get_or_init(|| RwLock::new(HashMap::new()))
}

fn err(code: u16, msg: impl Into<String>) -> axum::response::Response {
    let status = StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (status, Json(ErrorResponse { code, error: msg.into() })).into_response()
}

fn random_token() -> String {
    use rand::Rng;
    let bytes: [u8; 32] = rand::rng().random();
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// The redirect URI, which must match what is registered at TIDAL **exactly**.
///
/// Derived from `PUBLIC_URL` rather than from the request, for the reason
/// v0.63.2 records: behind a tunnel the origin is reached over plain HTTP while
/// the browser is on HTTPS, and an `http://` redirect either fails the exact
/// match or hands an authorization code to a plaintext URL.
fn redirect_uri(state: &AppState, headers: &HeaderMap) -> String {
    format!("{}/api/v1/tidal/callback", super::mcp::public_origin(state, headers))
}

async fn app_or_err(state: &AppState) -> Result<TidalApp, Box<axum::response::Response>> {
    TidalApp::resolve(&state.db, &state.instance_config.sources).await.ok_or_else(|| {
        Box::new(err(
            501,
            "TIDAL is not configured on this instance — set TAPEDECK_TIDAL_CLIENT_ID and \
             secret in Settings → Connections, from an app registered at developer.tidal.com",
        ))
    })
}

// GET /api/v1/tidal/status — whether this user has TIDAL connected.
//
// Reports `configured` separately from `connected`: an instance whose operator
// has set no client id cannot offer the button at all, and that is a different
// thing from an account nobody has linked yet. Saying so is the same courtesy
// Discogs gets for "not configured".
/// Whether TIDAL is configured and connected.
///
/// Session-only. `configured` is about the *instance* — whether the
/// operator registered an app at developer.tidal.com and set
/// `TAPEDECK_TIDAL_CLIENT_ID` — and `connected` is about this user. They are
/// separate because an instance that cannot offer the button at all is a
/// different thing from an account nobody has linked yet.
#[utoipa::path(
    operation_id = "tidal_status",
    get,
    path = "/api/v1/tidal/status",
    tag = "Connections",
    responses(
        (status = 200, description = "OK.", body = TidalStatus),
        (status = 401, response = Unauthorized),
    )
)]
async fn status(
    State(state): State<std::sync::Arc<AppState>>,
    user: AuthUser,
) -> impl IntoResponse {
    let configured = TidalApp::resolve(&state.db, &state.instance_config.sources).await.is_some();
    let connected = state
        .db
        .list_connections(user.user_id)
        .await
        .map(|rows| rows.iter().any(|(s, _, _)| s == tidal::SERVICE))
        .unwrap_or(false);
    (StatusCode::OK, Json(TidalStatus { configured, connected })).into_response()
}

// POST /api/v1/tidal/connect — begin the flow, and hand back the URL to open.
//
// The browser is sent to TIDAL rather than redirected from here so the SPA can
// open it in a new tab and keep its own state, which is the shape the Last.fm
// connect flow already uses.
/// Begin connecting a TIDAL account.
///
/// Session-only. Returns the URL to open. Authorization Code + PKCE with
/// `S256`; the verifier is held in memory for ten minutes and the `state`
/// token is single-use.
///
/// Scopes asked for are the minimum a push needs — `playlists.write`,
/// `playlists.read`, `search.read`, `user.read` — and no `collection.*` or
/// `playback`.
#[utoipa::path(
    post,
    path = "/api/v1/tidal/connect",
    tag = "Connections",
    responses(
        (status = 200, description = "OK.", body = TidalConnect),
        (status = 401, response = Unauthorized),
        (status = 501, description = "TIDAL is not configured on this instance.", body = ErrorResponse),
    )
)]
async fn connect(
    State(state): State<std::sync::Arc<AppState>>,
    user: AuthUser,
    headers: HeaderMap,
) -> impl IntoResponse {
    let app = match app_or_err(&state).await {
        Ok(a) => a,
        Err(r) => return *r,
    };

    // PKCE. `S256` only — `plain` is in RFC 7636 and is no protection at all
    // against the interception the mechanism exists for.
    let verifier = random_token();
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(Sha256::digest(verifier.as_bytes()));
    let csrf = random_token();

    if let Ok(mut map) = pending().write() {
        let now = tidal::now_secs();
        map.retain(|_, p| now - p.created_at < PENDING_TTL_SECS);
        map.insert(csrf.clone(), Pending { user_id: user.user_id, verifier, created_at: now });
    }

    let url = format!(
        "{}?response_type=code&client_id={}&redirect_uri={}&scope={}&code_challenge_method=S256&code_challenge={}&state={}",
        tidal::AUTHORIZE_URL,
        tidal::urlencoding(&app.client_id),
        tidal::urlencoding(&redirect_uri(&state, &headers)),
        tidal::urlencoding(tidal::SCOPES),
        tidal::urlencoding(&challenge),
        tidal::urlencoding(&csrf),
    );
    (StatusCode::OK, Json(TidalConnect { authorize_url: url })).into_response()
}

/// What TIDAL appends when it sends the browser back.
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
struct CallbackQuery {
    code: Option<String>,
    /// The single-use token minted by `connect`. It identifies the account.
    state: Option<String>,
    /// Set when the user declined.
    error: Option<String>,
    error_description: Option<String>,
}

// GET /api/v1/tidal/callback — where TIDAL sends the browser back.
//
// **Deliberately takes no `AuthUser`.** The owner comes from the `state` token
// minted at connect time, which is single-use and expires; requiring a session
// cookie here would additionally depend on it surviving a cross-site
// navigation from `login.tidal.com`, which is a `SameSite` question with no
// good answer. The state token *is* the CSRF protection, which is what it is
// for.
/// Where TIDAL sends the browser back.
///
/// **Takes no session.** The owner comes from the single-use `state` token
/// minted at connect time, which is also the CSRF protection; requiring a
/// cookie here would additionally depend on it surviving a cross-site
/// navigation from `login.tidal.com`. Redirects to Settings either way —
/// the user declining is a normal outcome, not an error.
#[utoipa::path(
    get,
    path = "/api/v1/tidal/callback",
    security(),
    tag = "Connections",
    params(CallbackQuery),
    responses(
        (status = 303, description = "Back to Settings, with `tidal=connected` or `tidal=denied`."),
        (status = 400, description = "The sign-in expired, was already used, or carried no code.", body = ErrorResponse),
        (status = 502, description = "TIDAL refused the token exchange.", body = ErrorResponse),
    )
)]
async fn callback(
    State(state): State<std::sync::Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<CallbackQuery>,
) -> impl IntoResponse {
    // The user declining is a normal outcome, not a failure.
    if let Some(e) = q.error {
        let detail = q.error_description.unwrap_or(e);
        warn!("TIDAL authorization was refused: {}", detail);
        return Redirect::to("/settings?section=connections&tidal=denied").into_response();
    }
    let (Some(code), Some(csrf)) = (q.code, q.state) else {
        return err(400, "TIDAL sent no authorization code");
    };

    // Single use in both directions: taken out of the map whether or not the
    // exchange then succeeds, so a code cannot be replayed against it.
    let claimed = pending().write().ok().and_then(|mut m| m.remove(&csrf));
    let Some(p) = claimed else {
        return err(400, "That TIDAL sign-in has expired or was already used — start again");
    };
    if tidal::now_secs() - p.created_at >= PENDING_TTL_SECS {
        return err(400, "That TIDAL sign-in took too long — start again");
    }

    let app = match app_or_err(&state).await {
        Ok(a) => a,
        Err(r) => return *r,
    };
    let creds =
        match tidal::exchange_code(&app, &code, &p.verifier, &redirect_uri(&state, &headers)).await
        {
            Ok(c) => c,
            Err(e) => return err(502, e),
        };

    if let Err(e) = store(&state, p.user_id, &creds, None).await {
        return err(500, e);
    }
    info!("🎵 TIDAL connected for user {}", p.user_id);
    Redirect::to("/settings?section=connections&tidal=connected").into_response()
}

// DELETE /api/v1/tidal/disconnect — forget the account.
/// Forget the connected TIDAL account.
///
/// Session-only.
#[utoipa::path(
    operation_id = "tidal_disconnect",
    delete,
    path = "/api/v1/tidal/disconnect",
    tag = "Connections",
    responses(
        (status = 200, description = "OK.", body = TidalDisconnected),
        (status = 401, response = Unauthorized),
    )
)]
async fn disconnect(
    State(state): State<std::sync::Arc<AppState>>,
    user: AuthUser,
) -> impl IntoResponse {
    match state.db.delete_connection(user.user_id, tidal::SERVICE).await {
        Ok(removed) => {
            (StatusCode::OK, Json(TidalDisconnected { disconnected: removed })).into_response()
        }
        Err(e) => err(500, e.to_string()),
    }
}

/// Persist credentials, encrypted, under this user's TIDAL connection.
pub async fn store(
    state: &AppState,
    user_id: i64,
    creds: &TidalCredentials,
    username: Option<&str>,
) -> Result<(), String> {
    let json = serde_json::to_string(creds).map_err(|e| e.to_string())?;
    state
        .db
        .set_connection(user_id, tidal::SERVICE, &json, username)
        .await
        .map_err(|e| e.to_string())
}

/// This user's stored TIDAL credentials, if they have connected one.
pub async fn credentials(state: &AppState, user_id: i64) -> Option<TidalCredentials> {
    let rows = state
        .db
        .get_connections_for_forwarding(user_id)
        .await
        .or_warn("credentials: get_connections_for_forwarding")?;
    rows.into_iter()
        .find(|(service, _)| service == tidal::SERVICE)
        .and_then(|(_, blob)| serde_json::from_str(&blob).ok())
}

// ════════════════════════════════════════════════════════════
//  The app registration (admin, server-wide)
// ════════════════════════════════════════════════════════════

// GET /api/v1/tidal/settings — is a registration configured, and from where?
//
// Never returns the credential itself, the same rule source credentials and
// the Discogs pair follow. `stored` and `from_env` are reported separately so
// the screen can say which one is in effect rather than leaving an operator
// wondering why the value they exported is being ignored.
/// The TIDAL app registration for this server.
///
/// **Admin only.** Never returns the credential itself, the same rule the
/// Discogs pair and every source credential follow. `stored` and `from_env`
/// are reported separately so the screen can say which is in effect rather
/// than leaving an operator wondering why an exported variable is being
/// ignored — a stored value wins.
///
/// `redirect_uri` is the exact string TIDAL must have registered, derived
/// from `PUBLIC_URL` so it is the same one the flow will actually send.
#[utoipa::path(
    operation_id = "tidal_get_settings",
    get,
    path = "/api/v1/tidal/settings",
    tag = "Connections",
    responses(
        (status = 200, description = "OK.", body = TidalSettings),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
    )
)]
async fn get_settings(
    State(state): State<std::sync::Arc<AppState>>,
    user: AuthUser,
    headers: HeaderMap,
) -> impl IntoResponse {
    if !user.is_admin {
        return err(403, "Admin only");
    }
    // What is set is the answer: unread, it would say "not configured".
    let sources = &state.instance_config.sources;
    let read = |key| credentials_store::get(&state.db, sources, key);
    let (id, secret) = match (
        read(credentials_store::TIDAL_CLIENT_ID).await,
        read(credentials_store::TIDAL_CLIENT_SECRET).await,
    ) {
        (Ok(id), Ok(secret)) => (id, secret),
        (Err(e), _) | (_, Err(e)) => {
            return super::read_failed("the TIDAL settings", &e).into_response()
        }
    };
    let from_env = id.as_ref().is_some_and(|f| f.from.is_environment());
    (
        StatusCode::OK,
        Json(TidalSettings {
            configured: id.is_some(),
            stored: id.is_some() && !from_env,
            has_secret: id.is_some() && secret.is_some(),
            from_env,
            // The exact string TIDAL must have registered, built by the same
            // function the flow sends. It was `PUBLIC_URL` alone, so with that
            // unset this showed a bare path while the flow sent an origin
            // derived from the request — and the operator registered the wrong
            // one.
            redirect_uri: redirect_uri(&state, &headers),
        }),
    )
        .into_response()
}

/// Each field is written only when present, so saving one does not wipe the
/// other. An explicit empty string clears.
#[derive(Deserialize, ToSchema)]
pub struct SettingsUpdate {
    #[serde(default)]
    pub client_id: Option<String>,
    #[serde(default)]
    pub client_secret: Option<String>,
}

// PUT /api/v1/tidal/settings — store the registration.
//
// Each field is written only when present, so saving one does not silently
// wipe the other — the rule the Discogs pair already follows. Clearing is an
// explicit empty string.
//
// **Changing the registration disconnects every account**, and that is not
// tidiness: the stored access and refresh tokens were issued *by the old app*
// and are meaningless to a new one, so leaving them would offer people a
// connection that silently fails on the next push.
/// Store the TIDAL app registration.
///
/// **Admin only.** Each field is written only when present, so saving one
/// does not wipe the other; clearing is an explicit empty string. Saved in
/// `tapedeck.kdl`, or encrypted in the database when there is no such file.
///
/// **Changing the client id disconnects every account on the instance** —
/// the stored tokens were issued by the old app and are meaningless to a
/// new one, so keeping them would offer a connection that fails on the next
/// push.
#[utoipa::path(
    operation_id = "tidal_set_settings",
    put,
    path = "/api/v1/tidal/settings",
    tag = "Connections",
    request_body = SettingsUpdate,
    responses(
        (status = 200, description = "OK.", body = TidalConfigured),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
        (status = 409, description = "Set by the environment, or the file can't be written.",
            body = ErrorResponse),
    )
)]
async fn set_settings(
    State(state): State<std::sync::Arc<AppState>>,
    user: AuthUser,
    JsonObject(body): JsonObject<SettingsUpdate>,
) -> impl IntoResponse {
    if !user.is_admin {
        return err(403, "Admin only");
    }
    let sources = &state.instance_config.sources;
    // Read before the save, or nothing is compared: a failed read looks like
    // "none", and would drop every connection for an unchanged registration.
    let before = match registration(&state).await {
        Ok(v) => v,
        Err(e) => return super::read_failed("the TIDAL settings", &e).into_response(),
    };
    let values: Vec<_> = [
        (credentials_store::TIDAL_CLIENT_ID, body.client_id),
        (credentials_store::TIDAL_CLIENT_SECRET, body.client_secret),
    ]
    .into_iter()
    .filter_map(|(k, v)| v.map(|v| (k, v)))
    .collect();
    if let Err(e) = credentials_store::put(&state.db, sources, &values).await {
        return put_failed(e);
    }
    if let Err(e) = drop_stale_connections(&state, before).await {
        return super::read_failed("the TIDAL settings back after saving them", &e).into_response();
    }
    let configured = TidalApp::resolve(&state.db, sources).await.is_some();
    (StatusCode::OK, Json(TidalConfigured { configured })).into_response()
}

fn put_failed(e: credentials_store::PutError) -> axum::response::Response {
    match e {
        credentials_store::PutError::Locked(why) => err(409, why),
        credentials_store::PutError::Failed(why) => err(500, why),
    }
}

/// The client id in force.
pub(super) async fn registration(state: &AppState) -> Result<Option<String>, sqlx::Error> {
    let sources = &state.instance_config.sources;
    Ok(credentials_store::get(&state.db, sources, credentials_store::TIDAL_CLIENT_ID)
        .await?
        .map(|f| f.value))
}

/// Tokens issued by another registration mean nothing to this one: after the
/// client id changed from `before`, every TIDAL connection goes.
pub(super) async fn drop_stale_connections(
    state: &AppState,
    before: Option<String>,
) -> Result<(), sqlx::Error> {
    if registration(state).await? == before {
        return Ok(());
    }
    match state.db.delete_connections_for_service(tidal::SERVICE).await {
        Ok(n) if n > 0 => {
            info!("TIDAL registration changed — dropped {n} now-invalid connection(s)")
        }
        Ok(_) => {}
        Err(e) => warn!("Could not clear stale TIDAL connections: {e}"),
    }
    Ok(())
}

#[derive(utoipa::OpenApi)]
#[openapi(paths(status, connect, callback, disconnect, get_settings, set_settings))]
pub struct Api;

pub fn create_tidal_router() -> Router<std::sync::Arc<AppState>> {
    Router::new()
        .route("/api/v1/tidal/status", get(status))
        .route("/api/v1/tidal/connect", post(connect))
        .route("/api/v1/tidal/callback", get(callback))
        .route("/api/v1/tidal/disconnect", axum::routing::delete(disconnect))
        .route("/api/v1/tidal/settings", get(get_settings).put(set_settings))
}
