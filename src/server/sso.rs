//! Signing in through a provider or directory (#96): the browser's round trip,
//! connecting an identity to an account, and an admin's connection tests.
//!
//! The rules are in `crate::auth`; this is what carries them over HTTP. A
//! directory password comes in through the ordinary `/api/v1/auth/login`
//! (`users::login`), so every client that has a login form has this too.
//!
//! **Everything about a sign-in that failed goes to the log, and one word of
//! it to the browser.** The page a stranger lands on says that it didn't work,
//! not what the provider's certificate looked like.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::{
    extract::{ConnectInfo, Path, Query, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Redirect, Response},
    routing::{delete, get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use super::auth::AuthUser;
use super::models::{ErrorResponse, OkResponse};
use super::users::{cookie_is_secure, session_set_cookie};
use super::{AppState, JsonObject};
use crate::auth::{self, ldap, oidc, Refused, Settings};
use crate::openapi::{BadRequest, Forbidden, NotFound, Unauthorized};

/// Ties a sign-in to the browser it began in.
const COOKIE: &str = "td_sso";
const COOKIE_PATH: &str = "/api/auth/oidc";

fn err(status: StatusCode, msg: impl Into<String>) -> Response {
    (status, Json(ErrorResponse { code: status.as_u16(), error: msg.into() })).into_response()
}

fn failed(e: sqlx::Error) -> Response {
    tracing::error!("🔑 Sign-in: {}", crate::logging::error_chain(&e));
    err(StatusCode::INTERNAL_SERVER_ERROR, "Something went wrong here. Try again.")
}

pub(super) fn settings(state: &AppState) -> Settings {
    Settings::load(&state.instance_config.sources)
}

fn cookie(value: &str, max_age: i64, secure: bool) -> HeaderValue {
    let secure = if secure { "; Secure" } else { "" };
    format!(
        "{COOKIE}={value}; HttpOnly; SameSite=Lax; Path={COOKIE_PATH}; Max-Age={max_age}{secure}"
    )
    .parse()
    .expect("hex and constants are a header value")
}

fn browser_of(headers: &HeaderMap) -> Option<String> {
    let all = headers.get(header::COOKIE)?.to_str().ok()?;
    let v = all.split(';').find_map(|c| c.trim().strip_prefix(COOKIE)?.strip_prefix('='))?;
    (v.len() == 64 && v.bytes().all(|b| b.is_ascii_hexdigit())).then(|| v.to_string())
}

fn new_browser() -> String {
    use rand::Rng;
    let raw: [u8; 32] = rand::rng().random();
    hex::encode(raw)
}

/// `to` with `key=value` added to its query.
fn with_query(to: &str, key: &str, value: &str) -> String {
    let (path, fragment) = to.split_once('#').map_or((to, None), |(p, f)| (p, Some(f)));
    let joint = if path.contains('?') { '&' } else { '?' };
    let fragment = fragment.map(|f| format!("#{f}")).unwrap_or_default();
    format!("{path}{joint}{key}={}{fragment}", urlencoding::encode(value))
}

fn redirect_uri(state: &AppState, headers: &HeaderMap, id: &str) -> String {
    let origin = super::mcp::public_origin(state, headers);
    format!("{}/api/auth/oidc/{id}/callback", origin.trim_end_matches('/'))
}

// ── What there is ────────────────────────────────────────────────────────

/// An OpenID Connect provider's button.
#[derive(Serialize, ToSchema)]
struct OidcButton {
    /// For `/api/auth/oidc/{provider}/login`.
    #[schema(example = "sso")]
    id: String,
    /// For "Sign in with …".
    #[schema(example = "Authelia")]
    name: String,
}

/// The ways to sign in to this instance.
#[derive(Serialize, ToSchema)]
struct AuthProviders {
    /// Members may use a Tapedeck password. Admins who have one always may.
    password: bool,
    /// The sign-in form also takes a directory's name and password.
    ldap: bool,
    oidc: Vec<OidcButton>,
}

/// The ways to sign in to this instance.
///
/// Open, for a sign-in screen to draw itself. Names no address and no group.
/// Post a password to `/api/v1/auth/login`, the directory's included.
#[utoipa::path(
    get,
    path = "/api/auth/providers",
    tag = "Auth",
    security(),
    responses((status = 200, description = "OK.", body = AuthProviders))
)]
async fn auth_providers(State(state): State<Arc<AppState>>) -> Json<AuthProviders> {
    let s = settings(&state);
    Json(AuthProviders {
        password: s.members_use_passwords(),
        ldap: s.ldap.is_some(),
        oidc: s
            .oidc
            .iter()
            .map(|c| OidcButton { id: c.id.clone(), name: c.name.clone() })
            .collect(),
    })
}

// ── OpenID Connect ───────────────────────────────────────────────────────

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
struct LoginQuery {
    /// Where to land afterwards: a path on this site. Anything else is `/`.
    redirect_to: Option<String>,
}

/// Leave for the provider: its address, and the cookie that says it was this
/// browser.
async fn leave(
    state: &AppState,
    headers: &HeaderMap,
    provider: &str,
    redirect_to: String,
    link_user_id: Option<i64>,
) -> Result<(String, HeaderValue), Response> {
    let s = settings(state);
    let Some(c) = s.oidc.filter(|c| c.id == provider) else {
        return Err(err(StatusCode::NOT_FOUND, "No such provider"));
    };
    let (url, csrf, keep) = c
        .begin(redirect_uri(state, headers, &c.id), redirect_to, link_user_id)
        .await
        .map_err(|e| {
            tracing::warn!("🔑 {}: {e}", c.issuer);
            err(StatusCode::BAD_GATEWAY, "The sign-in provider can't be reached right now.")
        })?;
    // Kept from an earlier start, so two tabs don't cancel each other.
    let browser = browser_of(headers).unwrap_or_else(new_browser);
    state.db.put_oidc_state(&csrf, &browser, &keep).await.map_err(failed)?;
    Ok((url, cookie(&browser, 600, cookie_is_secure(headers, state.proxy))))
}

/// Sign in with an OpenID Connect provider.
///
/// Open this in a browser: it answers with a redirect to the provider, which
/// sends the person back signed in. A provider that can't be reached sends
/// them to the sign-in page instead.
#[utoipa::path(
    get,
    path = "/api/auth/oidc/{provider}/login",
    tag = "Auth",
    security(),
    params(
        ("provider" = String, Path, description = "An `id` from `/api/auth/providers`."),
        LoginQuery,
    ),
    responses(
        (status = 303, description = "To the provider, or back to the sign-in page."),
        (status = 404, response = NotFound),
        (status = 429, description = "Too many sign-ins begun from this address.",
            body = ErrorResponse),
    )
)]
async fn oidc_login(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(provider): Path<String>,
    Query(q): Query<LoginQuery>,
) -> Response {
    // Each one is a row and perhaps a request to the provider.
    let ip = state.proxy.client_ip(&headers, addr.ip());
    if let Some(wait) = state.sso_limiter.blocked_for(&ip) {
        let mut r = err(StatusCode::TOO_MANY_REQUESTS, format!("Try again in {wait}s."));
        r.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from(wait));
        return r;
    }
    state.sso_limiter.record_failure(&ip);

    let to = q.redirect_to.filter(|p| auth::is_local_path(p)).unwrap_or_else(|| "/".into());
    match leave(&state, &headers, &provider, to, None).await {
        Ok((url, cookie)) => ([(header::SET_COOKIE, cookie)], Redirect::to(&url)).into_response(),
        Err(r) if r.status() == StatusCode::BAD_GATEWAY => {
            Redirect::to("/login?sso=unreachable").into_response()
        }
        Err(r) => r,
    }
}

// All optional: what a provider sends back when something is wrong varies, and
// a missing one is answered like a wrong one.
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
    /// The provider said no, in its words.
    error: Option<String>,
    /// The provider's issuer, when it sends one (RFC 9207).
    iss: Option<String>,
}

/// Where the provider sends the browser back to.
///
/// Not for clients. Always a redirect: signed in, to where the person was
/// going; otherwise to the page they started from, with `sso` saying why.
#[utoipa::path(
    get,
    path = "/api/auth/oidc/{provider}/callback",
    tag = "Auth",
    // Optional: a session is only looked at when connecting an account to it.
    security((), ("sessionCookie" = [])),
    params(
        ("provider" = String, Path, description = "An `id` from `/api/auth/providers`."),
        CallbackQuery,
    ),
    responses((status = 303, description = "Signed in (sets `td_session`), or back with a reason."))
)]
async fn oidc_callback(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    me: Option<AuthUser>,
    Path(provider): Path<String>,
    Query(q): Query<CallbackQuery>,
) -> Response {
    let sorry = |why: &str| Redirect::to(&with_query("/login", "sso", why)).into_response();
    let s = settings(&state);
    let Some(c) = s.oidc.as_ref().filter(|c| c.id == provider) else { return sorry("failed") };
    let (Some(csrf), Some(browser)) = (q.state.as_deref(), browser_of(&headers)) else {
        return sorry("expired");
    };
    let began = match state.db.take_oidc_state(csrf, &browser).await {
        Ok(Some(b)) => b,
        // Unknown, used, too old, or another browser's.
        Ok(None) => return sorry("expired"),
        Err(e) => {
            failed(e);
            return sorry("failed");
        }
    };
    // From here the state is ours, so its page is where to say what happened.
    let sorry = |why: &str| {
        let page = if began.link_user_id.is_some() { began.redirect_to.as_str() } else { "/login" };
        Redirect::to(&with_query(page, "sso", why)).into_response()
    };
    if q.iss.as_deref().is_some_and(|i| i != c.issuer) {
        tracing::warn!("🔑 A sign-in came back from another issuer than it was sent to");
        return sorry("failed");
    }
    let Some(code) = q.code.filter(|_| q.error.is_none()) else {
        tracing::info!(
            "🔑 The provider sent somebody back without signing them in: {}",
            q.error.as_deref().unwrap_or("no code").escape_debug()
        );
        return sorry("refused");
    };
    // Connecting is for whoever asked, and only while they're still signed in.
    if began.link_user_id.is_some() && began.link_user_id != me.as_ref().map(|u| u.user_id) {
        return sorry("expired");
    }
    let (person, id_token) = match c.finish(code, &began).await {
        Ok(p) => p,
        Err(e) => {
            tracing::warn!("🔑 {}: {e}", c.issuer);
            return sorry("failed");
        }
    };
    let user = match auth::admit(&state.db, &s, &c.groups, &person, began.link_user_id).await {
        Ok(u) => u,
        Err(e) => {
            if let Refused::Db(e) = e {
                failed(e);
                return sorry("failed");
            }
            tracing::info!("🔑 A sign-in through {} was refused: {}", c.issuer, e.code());
            return sorry(e.code());
        }
    };
    if began.link_user_id.is_some() {
        return Redirect::to(&with_query(&began.redirect_to, "sso", "connected")).into_response();
    }
    let keep = c.logout.then_some(id_token.as_str());
    let session = match state.db.create_web_session_with(user.user_id, keep).await {
        Ok(t) => t,
        Err(e) => {
            failed(e);
            return sorry("failed");
        }
    };
    let secure = cookie_is_secure(&headers, state.proxy);
    let mut r = Redirect::to(&began.redirect_to).into_response();
    r.headers_mut().append(header::SET_COOKIE, session_set_cookie(&session, secure));
    r.headers_mut().append(header::SET_COOKIE, cookie("", 0, secure));
    r
}

/// Where to send the browser next.
#[derive(Serialize, ToSchema)]
struct GoTo {
    url: String,
}

/// Connect an OpenID Connect account to yours.
///
/// Session-only. Answers with the provider's address to open in this browser;
/// it comes back to Settings with the account connected.
#[utoipa::path(
    post,
    path = "/api/auth/oidc/{provider}/link",
    tag = "Auth",
    params(("provider" = String, Path, description = "An `id` from `/api/auth/providers`.")),
    responses(
        (status = 200, description = "Open `url`.", body = GoTo),
        (status = 401, response = Unauthorized),
        (status = 404, response = NotFound),
        (status = 502, description = "The provider can't be reached.", body = ErrorResponse),
    )
)]
async fn link_oidc(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    user: AuthUser,
    Path(provider): Path<String>,
) -> Response {
    let back = "/settings#account".to_string();
    match leave(&state, &headers, &provider, back, Some(user.user_id)).await {
        Ok((url, cookie)) => ([(header::SET_COOKIE, cookie)], Json(GoTo { url })).into_response(),
        Err(r) => r,
    }
}

// ── Connected identities ─────────────────────────────────────────────────

/// An account elsewhere that signs in to this one.
#[derive(Serialize, ToSchema)]
struct Identity {
    id: i64,
    /// `oidc` or `ldap`.
    kind: String,
    /// What the sign-in button calls it, or where it was if it's gone.
    provider: String,
    username: Option<String>,
    email: Option<String>,
    /// Unix seconds.
    connected_at: i64,
    last_login_at: Option<i64>,
    /// The provider is still set up here, so it can be signed in with.
    usable: bool,
    /// Without it you could still sign in.
    can_disconnect: bool,
}

/// How you sign in.
#[derive(Serialize, ToSchema)]
struct Identities {
    /// You have a Tapedeck password.
    has_password: bool,
    /// And may sign in with it.
    password_usable: bool,
    identities: Vec<Identity>,
}

async fn identities_of(state: &AppState, user: &AuthUser) -> Result<Identities, sqlx::Error> {
    let s = settings(state);
    let has_password = state.db.has_password(user.user_id).await?;
    let password_usable = has_password && (user.is_admin || s.members_use_passwords());
    let rows = state.db.list_identities(user.user_id).await?;
    let usable = |r: &crate::db::identities::IdentityRow| s.knows(&r.provider_type, &r.provider_id);
    let ways = rows.iter().filter(|r| usable(r)).count() + usize::from(password_usable);
    let identities = rows
        .iter()
        .map(|r| {
            let on = usable(r);
            Identity {
                id: r.id,
                kind: r.provider_type.clone(),
                provider: match (r.provider_type.as_str(), &s.oidc) {
                    (oidc::KIND, Some(c)) if on => c.name.clone(),
                    (ldap::KIND, _) => "LDAP".into(),
                    _ => r.provider_id.clone(),
                },
                username: r.external_username.clone(),
                email: r.external_email.clone(),
                connected_at: r.created_at,
                last_login_at: r.last_login_at,
                usable: on,
                can_disconnect: ways > usize::from(on),
            }
        })
        .collect();
    Ok(Identities { has_password, password_usable, identities })
}

/// How you sign in.
///
/// Session-only: your password, and the accounts elsewhere connected to yours.
#[utoipa::path(
    get,
    path = "/api/auth/identities",
    tag = "Auth",
    responses(
        (status = 200, description = "OK.", body = Identities),
        (status = 401, response = Unauthorized),
    )
)]
async fn list_identities(State(state): State<Arc<AppState>>, user: AuthUser) -> Response {
    match identities_of(&state, &user).await {
        Ok(i) => Json(i).into_response(),
        Err(e) => failed(e),
    }
}

/// Disconnect an account elsewhere from yours.
///
/// Session-only. The last way you have to sign in can't go (**409**).
#[utoipa::path(
    delete,
    path = "/api/auth/identities/{id}",
    tag = "Auth",
    params(("id" = i64, Path, description = "From `GET /api/auth/identities`.")),
    responses(
        (status = 200, description = "Disconnected. `status` is `disconnected`.", body = OkResponse),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 404, response = NotFound),
        (status = 409, description = "It's the only way you have to sign in.", body = ErrorResponse),
    )
)]
async fn unlink_identity(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<i64>,
) -> Response {
    let mine = match identities_of(&state, &user).await {
        Ok(i) => i,
        Err(e) => return failed(e),
    };
    let Some(it) = mine.identities.iter().find(|i| i.id == id) else {
        return err(StatusCode::NOT_FOUND, "No such connected account");
    };
    if !it.can_disconnect {
        return err(
            StatusCode::CONFLICT,
            "This is the only way you have to sign in. Connect another first, or ask an admin to \
             give you a password.",
        );
    }
    match state.db.unlink_identity(user.user_id, id).await {
        Ok(true) => (StatusCode::OK, OkResponse::new("disconnected")).into_response(),
        Ok(false) => err(StatusCode::NOT_FOUND, "No such connected account"),
        Err(e) => failed(e),
    }
}

/// A directory's name and password.
#[derive(Deserialize, ToSchema)]
struct DirectoryLogin {
    #[schema(min_length = 1)]
    username: String,
    #[schema(min_length = 1)]
    password: String,
}

/// Connect a directory (LDAP) account to yours.
///
/// Session-only. Rate limited together with signing in.
#[utoipa::path(
    post,
    path = "/api/auth/ldap/link",
    tag = "Auth",
    request_body = DirectoryLogin,
    responses(
        (status = 200, description = "Connected. `status` is `connected`.", body = OkResponse),
        (status = 401, response = Unauthorized),
        (status = 403, description = "Not that directory's name and password, or not in a group \
            that may use this instance.", body = ErrorResponse),
        (status = 404, description = "No directory is set up here.", body = ErrorResponse),
        (status = 409, description = "Another account has it.", body = ErrorResponse),
        (status = 429, description = "Too many failed attempts.", body = ErrorResponse),
        (status = 502, description = "The directory can't be asked.", body = ErrorResponse),
    )
)]
async fn link_ldap(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    user: AuthUser,
    JsonObject(body): JsonObject<DirectoryLogin>,
) -> Response {
    let s = settings(&state);
    let Some(c) = &s.ldap else {
        return err(StatusCode::NOT_FOUND, "No directory is set up here");
    };
    let keys = super::users::login_keys(&headers, addr, state.proxy, &body.username);
    if let Some(wait) = keys.iter().filter_map(|k| state.login_limiter.blocked_for(k)).max() {
        let mut r = err(StatusCode::TOO_MANY_REQUESTS, format!("Try again in {wait}s."));
        r.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from(wait));
        return r;
    }
    let person = match c.sign_in(&body.username, &body.password).await {
        Ok(p) => p,
        Err(ldap::Fail::Credentials) => {
            keys.iter().for_each(|k| state.login_limiter.record_failure(k));
            return err(StatusCode::FORBIDDEN, "The directory doesn't know that name and password");
        }
        Err(ldap::Fail::Directory(e)) => {
            tracing::warn!("🔑 LDAP: {e}");
            return err(StatusCode::BAD_GATEWAY, "The directory can't be asked right now");
        }
    };
    match auth::admit(&state.db, &s, &c.groups, &person, Some(user.user_id)).await {
        Ok(_) => (StatusCode::OK, OkResponse::new("connected")).into_response(),
        Err(Refused::Db(e)) => failed(e),
        Err(e @ Refused::Taken) => err(StatusCode::CONFLICT, e.message()),
        Err(e) => err(StatusCode::FORBIDDEN, e.message()),
    }
}

// ── An admin's tests ─────────────────────────────────────────────────────

/// How a connection test went.
#[derive(Serialize, ToSchema)]
struct ProviderTest {
    ok: bool,
    message: String,
    /// OpenID Connect: the address to register at the provider.
    #[serde(skip_serializing_if = "Option::is_none")]
    redirect_uri: Option<String>,
}

fn admins_only(user: &AuthUser) -> Result<(), Response> {
    if user.is_admin {
        return Ok(());
    }
    Err(err(StatusCode::FORBIDDEN, "Admin privileges required to test a sign-in provider"))
}

/// Ask the OpenID Connect provider about itself.
///
/// Admin, session-only. Uses the saved settings. A test that failed is a
/// **200** with `ok` false and the reason.
#[utoipa::path(
    post,
    path = "/api/auth/oidc/test",
    tag = "Auth",
    responses(
        (status = 200, description = "The outcome.", body = ProviderTest),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
    )
)]
async fn test_oidc(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    user: AuthUser,
) -> Response {
    if let Err(r) = admins_only(&user) {
        return r;
    }
    let Some(c) = settings(&state).oidc else {
        let message = "Set the issuer and the client id first.".into();
        return Json(ProviderTest { ok: false, message, redirect_uri: None }).into_response();
    };
    let redirect_uri = Some(redirect_uri(&state, &headers, &c.id));
    let (ok, message) = match c.test().await {
        Ok(m) => (true, m),
        Err(e) => (false, e.to_string()),
    };
    Json(ProviderTest { ok, message, redirect_uri }).into_response()
}

/// Whom to look for in the test.
#[derive(Deserialize, ToSchema)]
struct LdapTestRequest {
    /// Somebody the directory should find. Left out, only the search account
    /// and the place to look are checked.
    username: Option<String>,
}

/// Ask the LDAP directory.
///
/// Admin, session-only. Connects, signs in as the search account and looks for
/// `username`, with the saved settings. No password of theirs is needed. A
/// test that failed is a **200** with `ok` false and the reason.
#[utoipa::path(
    post,
    path = "/api/auth/ldap/test",
    tag = "Auth",
    request_body = LdapTestRequest,
    responses(
        (status = 200, description = "The outcome.", body = ProviderTest),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
    )
)]
async fn test_ldap(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    JsonObject(body): JsonObject<LdapTestRequest>,
) -> Response {
    if let Err(r) = admins_only(&user) {
        return r;
    }
    let (ok, message) = match settings(&state).ldap {
        None => (false, "Set the directory's address and where people are first.".into()),
        Some(c) => match c.test(body.username.as_deref()).await {
            Ok(m) => (true, m),
            Err(ldap::Fail::Directory(m)) => (false, m),
            Err(ldap::Fail::Credentials) => (false, "The directory refused.".into()),
        },
    };
    Json(ProviderTest { ok, message, redirect_uri: None }).into_response()
}

#[derive(utoipa::OpenApi)]
#[openapi(paths(
    auth_providers,
    oidc_login,
    oidc_callback,
    link_oidc,
    test_oidc,
    link_ldap,
    test_ldap,
    list_identities,
    unlink_identity,
))]
pub struct Api;

pub fn create_sso_router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/auth/providers", get(auth_providers))
        .route("/api/auth/oidc/:provider/login", get(oidc_login))
        .route("/api/auth/oidc/:provider/callback", get(oidc_callback))
        .route("/api/auth/oidc/:provider/link", post(link_oidc))
        .route("/api/auth/oidc/test", post(test_oidc))
        .route("/api/auth/ldap/link", post(link_ldap))
        .route("/api/auth/ldap/test", post(test_ldap))
        .route("/api/auth/identities", get(list_identities))
        .route("/api/auth/identities/:id", delete(unlink_identity))
}
