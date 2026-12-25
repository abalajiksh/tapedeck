use crate::logging::OrWarn;
use crate::server::JsonObject;
use axum::{
    extract::{ConnectInfo, Multipart, Path, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Json},
    routing::{get, post},
    Router,
};
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use std::sync::Arc;
use tracing::warn;
use utoipa::ToSchema;

use super::auth::{AuthUser, ReadAuth};
use super::models::{ErrorResponse, OkResponse};
use super::AppState;
use crate::db::Database;
use crate::openapi::{BadRequest, Forbidden, NotFound, Unauthorized};

/// `AuthUser` proves *authentication* only. Anything that reads or mutates
/// other users' data must gate on this explicitly.
fn forbidden(action: &str) -> axum::response::Response {
    (
        StatusCode::FORBIDDEN,
        Json(ErrorResponse {
            code: 403,
            error: format!("Admin privileges required to {}", action),
        }),
    )
        .into_response()
}

// ═══════════════════════════════════════════════════════════
//  Cookie helpers
// ═══════════════════════════════════════════════════════════

/// Whether to mark the session cookie `Secure`.
///
/// The flag is enforced by the *browser*, so what matters is the scheme the
/// browser used — not the scheme we were reached on. Behind a TLS-terminating
/// proxy (Cloudflare Tunnel, nginx, Caddy) the origin sees plain HTTP while the
/// browser is on HTTPS, so we read `X-Forwarded-Proto`.
///
/// Only trusted when `trust_proxy` is set, and then only the entry the
/// declared proxies added (`server::forwarded`): otherwise anyone could send
/// the header directly. With it off we leave `Secure` unset, which keeps a
/// plain-HTTP LAN deployment working — setting it there would make the cookie
/// unusable and lock everyone out.
pub(super) fn cookie_is_secure(headers: &HeaderMap, proxy: super::forwarded::ProxyTrust) -> bool {
    proxy.scheme(headers).is_some_and(|s| s == "https")
}

pub(super) fn session_set_cookie(token: &str, secure: bool) -> HeaderValue {
    format!(
        "td_session={}; HttpOnly; SameSite=Lax; Path=/; Max-Age=604800{}",
        token,
        if secure { "; Secure" } else { "" }
    )
    .parse()
    .unwrap()
}

/// Must carry the same attributes as the cookie it clears, or the browser keeps
/// the original and logout silently does nothing.
fn session_clear_cookie(secure: bool) -> HeaderValue {
    format!(
        "td_session=; HttpOnly; SameSite=Lax; Path=/; Max-Age=0{}",
        if secure { "; Secure" } else { "" }
    )
    .parse()
    .unwrap()
}

// ═══════════════════════════════════════════════════════════
//  Auth endpoints (mostly unauthenticated)
// ═══════════════════════════════════════════════════════════

// GET /api/v1/auth/status — unauthenticated, returns setup + auth state
/// Whether anyone is signed in, and whether this instance needs setup.
///
/// The SPA's gate. The only unauthenticated read in the API.
#[utoipa::path(
    get,
    path = "/api/v1/auth/status",
    tag = "Auth",
    security(),
    responses((status = 200, description = "OK.", body = AuthStatus))
)]
async fn auth_status(State(state): State<Arc<AppState>>, headers: HeaderMap) -> impl IntoResponse {
    // **`unwrap_or(false)`, and this is the whole of a production incident.**
    //
    // It was `unwrap_or(true)`: when the database could not be asked, this
    // reported *"this instance has no users — create an admin account"*. That is
    // a failure to read being published as a fact about the data, and it is the
    // single most alarming thing this application can say. On 2026-08-23 a
    // connection-pool exhaustion made every query time out, and every member of
    // a live instance was shown a first-run setup screen with their years of
    // listening apparently gone. Nothing was gone; the app simply could not
    // count.
    //
    // Failing *closed* is the safe direction here, and it is the opposite of
    // what one assumes: an instance wrongly told "setup is done" shows a login
    // box, which is recoverable and true five seconds later. An instance
    // wrongly told "there are no users" tells its owner their data is gone.
    //
    // Same family as the fidelity cards — "we could not measure" rendered as a
    // measurement — except this one says it about the whole instance.
    let needs_setup =
        state.db.needs_setup().await.or_warn("auth_status: needs_setup").unwrap_or(false);

    let session_user = if let Some(session_token) =
        headers.get("cookie").and_then(|v| v.to_str().ok()).and_then(|c| {
            c.split(';').find_map(|s| s.trim().strip_prefix("td_session=").map(|v| v.to_string()))
        }) {
        state
            .db
            .validate_session(&session_token)
            .await
            .or_warn("auth_status: validate_session")
            .flatten()
    } else {
        None
    };

    Json(AuthStatus {
        needs_setup,
        authenticated: session_user.is_some(),
        is_admin: session_user.as_ref().map(|u| u.is_admin).unwrap_or(false),
    })
}

/// Whether anyone is signed in here, and whether the instance has been set up.
#[derive(Serialize, ToSchema)]
pub struct AuthStatus {
    /// True until the first admin exists. There is no self-registration.
    ///
    /// False when the database cannot be asked: "no users yet" is only ever
    /// reported when it is known to be true.
    pub needs_setup: bool,
    /// Whether the request carried a valid session cookie.
    pub authenticated: bool,
    pub is_admin: bool,
}

// POST /api/v1/auth/setup — first-run: set admin password, get token
#[derive(Deserialize, ToSchema)]
struct SetupRequest {
    username: String,
    /// At least 8 characters.
    #[schema(min_length = 8)]
    password: String,
    display_name: Option<String>,
}

/// The first admin, signed in, with a token.
#[derive(Serialize, ToSchema)]
struct SetupResponse {
    user_id: i64,
    username: String,
    /// An API token with `submit` and `read`. Shown once, never again.
    token: String,
    message: &'static str,
}

/// Create the first admin account.
///
/// First run only — refused once any user exists. Returns a session cookie
/// **and** an API token, the latter shown exactly once.
#[utoipa::path(
    post,
    path = "/api/v1/auth/setup",
    tag = "Auth",
    security(),
    request_body = SetupRequest,
    responses(
        (status = 200, description = "Created. Sets `td_session`.", body = SetupResponse),
        (status = 400, response = BadRequest),
        (status = 403, description = "Already set up.", body = ErrorResponse),
    )
)]
async fn setup(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    JsonObject(body): JsonObject<SetupRequest>,
) -> impl IntoResponse {
    // Guard: only works if no user has a real password yet
    match state.db.needs_setup().await {
        Ok(true) => {}
        Ok(false) => {
            return (
                StatusCode::FORBIDDEN,
                Json(ErrorResponse { code: 403, error: "Setup already completed".into() }),
            )
                .into_response()
        }
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { code: 500, error: e.to_string() }),
            )
                .into_response()
        }
    }

    if body.username.trim().is_empty() || body.password.len() < 8 {
        return (
            StatusCode::BAD_REQUEST,
            Json(ErrorResponse {
                code: 400,
                error: "Username required, password must be at least 8 characters".into(),
            }),
        )
            .into_response();
    }

    let password_hash = match Database::hash_password(&body.password).await {
        Ok(h) => h,
        Err(e) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(ErrorResponse { code: 500, error: e }))
                .into_response()
        }
    };

    let user_id = match state
        .db
        .setup_admin(body.username.trim(), body.display_name.as_deref(), &password_hash)
        .await
    {
        Ok(id) => id,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { code: 500, error: e.to_string() }),
            )
                .into_response()
        }
    };

    // Create a default API token
    let token =
        match state.db.create_token(user_id, "default", "submit,read,admin", None, false).await {
            Ok(t) => t,
            Err(e) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(ErrorResponse {
                        code: 500,
                        error: format!("Admin created but token failed: {}", e),
                    }),
                )
                    .into_response()
            }
        };

    // Log them in (create session)
    let session_token = match state.db.create_web_session(user_id).await {
        Ok(t) => t,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { code: 500, error: e.to_string() }),
            )
                .into_response()
        }
    };

    let mut resp_headers = HeaderMap::new();
    resp_headers.insert(
        header::SET_COOKIE,
        session_set_cookie(&session_token, cookie_is_secure(&headers, state.proxy)),
    );

    (
        StatusCode::OK,
        resp_headers,
        Json(SetupResponse {
            user_id,
            username: body.username.trim().to_string(),
            token,
            message: "Admin account created. Save the API token — it won't be shown again.",
        }),
    )
        .into_response()
}

// POST /api/v1/auth/login
#[derive(Deserialize, ToSchema)]
#[schema(example = json!({ "username": "alex", "password": "correct horse battery staple" }))]
struct LoginRequest {
    username: String,
    password: String,
}

/// The throttle's keys for a sign-in: the client's address, and the account.
///
/// The address is the socket's, or what the trusted proxies appended to
/// `X-Forwarded-For` (`server::forwarded`) — never the client's own left-most
/// entry, which made every guess a fresh key (#72). The account key stops a
/// guesser who does rotate addresses from working on one account forever.
pub(super) fn login_keys(
    headers: &HeaderMap,
    addr: SocketAddr,
    proxy: super::forwarded::ProxyTrust,
    username: &str,
) -> [String; 2] {
    [proxy.client_ip(headers, addr.ip()), format!("account:{}", username.trim().to_lowercase())]
}

/// Sign in.
///
/// Sets the `td_session` cookie. Rate limited on repeated failure. Where an
/// LDAP directory is set up, its names and passwords work here too.
///
/// **This is the mobile flow.** Post credentials once, then mint a named
/// token and store that — the cookie expires hard at 7 days with no sliding
/// renewal, and cannot be revoked per device.
#[utoipa::path(
    post,
    path = "/api/v1/auth/login",
    tag = "Auth",
    security(),
    request_body = LoginRequest,
    responses(
        (status = 200, description = "Signed in. Sets `td_session`.", body = SignedIn),
        (status = 401, description = "Bad credentials, or the account is disabled.",
            body = ErrorResponse),
        (status = 403, description = "The directory knows them, and they may not use this \
            instance.", body = ErrorResponse),
        (status = 429, description = "Too many failed attempts from this address, or \
            on this account. `Retry-After` says how long to wait.", body = ErrorResponse),
        (status = 503, description = "The directory can't be asked.", body = ErrorResponse),
    )
)]
async fn login(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    JsonObject(body): JsonObject<LoginRequest>,
) -> impl IntoResponse {
    let keys = login_keys(&headers, addr, state.proxy, &body.username);
    if let Some(retry_after) = keys.iter().filter_map(|k| state.login_limiter.blocked_for(k)).max()
    {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            [(header::RETRY_AFTER, retry_after.to_string())],
            Json(ErrorResponse {
                code: 429,
                error: format!("Too many failed logins. Try again in {}s.", retry_after),
            }),
        )
            .into_response();
    }

    let settings = super::sso::settings(&state);
    let user = match sign_in(&state, &settings, &body).await {
        Ok(u) => u,
        Err(no) => {
            // Each counts, a directory that is down included: this address has
            // not shown that it knows a password.
            for k in &keys {
                state.login_limiter.record_failure(k);
            }
            return no;
        }
    };
    for k in &keys {
        state.login_limiter.reset(k);
    }

    let session_token = match state.db.create_web_session(user.user_id).await {
        Ok(t) => t,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { code: 500, error: e.to_string() }),
            )
                .into_response()
        }
    };

    // Read the *request* headers for the proto before building the response set.
    let secure = cookie_is_secure(&headers, state.proxy);
    let mut resp_headers = HeaderMap::new();
    resp_headers.insert(header::SET_COOKIE, session_set_cookie(&session_token, secure));

    (
        StatusCode::OK,
        resp_headers,
        Json(SignedIn { user_id: user.user_id, username: user.username, is_admin: user.is_admin }),
    )
        .into_response()
}

/// Who a name and password belong to: an account here, or one in the directory.
///
/// The Tapedeck password first, so a directory that is down keeps nobody out
/// who has one. A directory account of the same name is somebody else until it
/// is connected (`auth::admit`).
async fn sign_in(
    state: &AppState,
    settings: &crate::auth::Settings,
    body: &LoginRequest,
) -> Result<AuthUser, axum::response::Response> {
    use crate::auth::{ldap::Fail, Refused};
    let no = |status: StatusCode, error: &str| {
        (status, Json(ErrorResponse { code: status.as_u16(), error: error.into() })).into_response()
    };
    let broken = |e: sqlx::Error| no(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string());
    let here = state.db.authenticate(&body.username, &body.password).await.map_err(broken)?;
    let members = settings.members_use_passwords();
    if let Some(u) = here.filter(|u| u.is_admin || members) {
        return Ok(u);
    }
    // The same words whether or not the password was right, so this doesn't
    // tell anybody that it was.
    let wrong = if members || settings.ldap.is_some() {
        "Invalid username or password"
    } else {
        "Invalid username or password. Members sign in through the provider here, not with a \
         Tapedeck password"
    };
    let Some(c) = &settings.ldap else { return Err(no(StatusCode::UNAUTHORIZED, wrong)) };
    let person = match c.sign_in(&body.username, &body.password).await {
        Ok(p) => p,
        Err(Fail::Credentials) => return Err(no(StatusCode::UNAUTHORIZED, wrong)),
        Err(Fail::Directory(e)) => {
            warn!("🔑 LDAP: {e}");
            return Err(no(
                StatusCode::SERVICE_UNAVAILABLE,
                "That isn't a Tapedeck password, and the directory can't be asked right now",
            ));
        }
    };
    match crate::auth::admit(&state.db, settings, &c.groups, &person, None).await {
        Ok(u) => Ok(u),
        Err(Refused::Db(e)) => Err(broken(e)),
        Err(e) => Err(no(StatusCode::FORBIDDEN, e.message())),
    }
}

/// Who is signed in.
#[derive(Serialize, ToSchema)]
pub struct SignedIn {
    pub user_id: i64,
    pub username: String,
    pub is_admin: bool,
}

/// Signed out here.
#[derive(Serialize, ToSchema)]
pub struct SignedOut {
    /// `logged out`.
    pub status: &'static str,
    /// Open this to end the session at the provider too. Only after a sign-in
    /// through one, and only when this instance is set up to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub redirect: Option<String>,
}

// POST /api/v1/auth/logout — reads cookie, no AuthUser required
/// Sign out.
///
/// Clears the session. The clear cookie carries identical attributes to the
/// one that was set — mismatched attributes make logout silently fail. Never
/// fails: with no session it only clears the cookie.
#[utoipa::path(
    post,
    path = "/api/v1/auth/logout",
    tag = "Auth",
    // Open: with no session it only clears the cookie (#92).
    security(),
    responses((status = 200, description = "Signed out.", body = SignedOut))
)]
async fn logout(State(state): State<Arc<AppState>>, headers: HeaderMap) -> impl IntoResponse {
    let mut redirect = None;
    // Try to delete the session from DB
    if let Some(session_token) = headers.get("cookie").and_then(|v| v.to_str().ok()).and_then(|c| {
        c.split(';').find_map(|s| s.trim().strip_prefix("td_session=").map(|v| v.to_string()))
    }) {
        // `Some` only for a session that began at a provider and is to end
        // there too.
        let id_token = state
            .db
            .delete_web_session(&session_token)
            .await
            .or_warn("Could not end a session on sign-out")
            .flatten();
        if let (Some(t), Some(c)) = (id_token, super::sso::settings(&state).oidc) {
            let back = format!("{}/login", super::mcp::public_origin(&state, &headers));
            redirect = c.logout_url(Some(&t), &back).await;
        }
    }

    let mut resp_headers = HeaderMap::new();
    resp_headers
        .insert(header::SET_COOKIE, session_clear_cookie(cookie_is_secure(&headers, state.proxy)));

    (StatusCode::OK, resp_headers, Json(SignedOut { status: "logged out", redirect }))
}

// GET /api/v1/auth/me — requires auth
/// The signed-in user.
#[utoipa::path(
    get,
    path = "/api/v1/auth/me",
    tag = "Auth",
    responses(
        (status = 200, description = "OK.", body = SignedIn),
        (status = 401, response = Unauthorized),
    )
)]
async fn me(user: AuthUser) -> impl IntoResponse {
    Json(SignedIn { user_id: user.user_id, username: user.username, is_admin: user.is_admin })
}

// ═══════════════════════════════════════════════════════════
//  User management (existing, requires auth)
// ═══════════════════════════════════════════════════════════

#[derive(Deserialize, ToSchema)]
pub struct CreateUserRequest {
    /// Not blank.
    #[schema(pattern = "\\S")]
    pub username: String,
    pub display_name: Option<String>,
    /// Optional. Without one the account cannot sign in until an admin sets a
    /// password with `PATCH /admin/users/{id}`, but its token works at once.
    pub password: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct CreateUserResponse {
    pub user_id: i64,
    pub username: String,
    /// A `submit` token for the new account. Shown once, never again.
    pub token: String,
    pub message: String,
}

/// Create a user.
///
/// Session-only, admin role. There is **no self-registration** — this
/// instance is invite-only by design. The account is created with the `user`
/// role; promote it with `PATCH /admin/users/{id}`.
#[utoipa::path(
    post,
    path = "/admin/users",
    tag = "Admin",
    request_body = CreateUserRequest,
    responses(
        (status = 201, description = "Created.", body = CreateUserResponse),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
        (status = 409, description = "That username is taken.", body = ErrorResponse),
    )
)]
async fn create_user(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    JsonObject(body): JsonObject<CreateUserRequest>,
) -> impl IntoResponse {
    if !user.is_admin {
        return forbidden("create users");
    }
    if body.username.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(ErrorResponse { code: 400, error: "Username cannot be empty".into() }),
        )
            .into_response();
    }

    let password_hash = if let Some(ref pw) = body.password {
        match Database::hash_password(pw).await {
            Ok(h) => h,
            Err(e) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(ErrorResponse { code: 500, error: e }),
                )
                    .into_response()
            }
        }
    } else {
        crate::db::identities::NO_PASSWORD.to_string()
    };

    let user_id = match state
        .db
        .create_user(body.username.trim(), body.display_name.as_deref(), &password_hash, "user")
        .await
    {
        Ok(id) => id,
        Err(e) => {
            let msg = e.to_string();
            // Asked of the error, not its text: "UNIQUE" is SQLite's wording,
            // and Postgres's duplicate username was a 500 (the #128 shape).
            let (status, error) = if crate::db::is_unique_violation(&e) {
                (StatusCode::CONFLICT, format!("Username '{}' already exists", body.username))
            } else {
                (StatusCode::INTERNAL_SERVER_ERROR, format!("Failed to create user: {}", msg))
            };
            return (status, Json(ErrorResponse { code: status.as_u16(), error })).into_response();
        }
    };

    let token = match state.db.create_token(user_id, "default", "submit", None, false).await {
        Ok(t) => t,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse {
                    code: 500,
                    error: format!("User created but token failed: {}", e),
                }),
            )
                .into_response()
        }
    };

    (
        StatusCode::CREATED,
        Json(CreateUserResponse {
            user_id,
            username: body.username.trim().to_string(),
            token,
            message: "User created. Save the token — it won't be shown again.".into(),
        }),
    )
        .into_response()
}

/// List users.
///
/// Session-only, admin role. Never reachable with a token.
#[utoipa::path(
    get,
    path = "/admin/users",
    tag = "Admin",
    responses(
        (status = 200, description = "OK.", body = UserList),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
    )
)]
async fn list_users(State(state): State<Arc<AppState>>, user: AuthUser) -> impl IntoResponse {
    if !user.is_admin {
        return forbidden("list users");
    }
    match state.db.list_users().await {
        Ok(users) => (StatusCode::OK, Json(UserList { users })).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { code: 500, error: format!("Failed to list users: {}", e) }),
        )
            .into_response(),
    }
}

/// Every account on the instance.
#[derive(Serialize, ToSchema)]
pub struct UserList {
    pub users: Vec<crate::db::UserRecord>,
}

// PATCH /admin/users/:id — change role and/or reset password (admin-only).
/// Absent fields are left alone.
#[derive(Deserialize, ToSchema)]
pub struct UpdateUserRequest {
    /// `admin` or `user`. The last active admin cannot be demoted.
    #[schema(pattern = "^(admin|user)$")]
    pub role: Option<String>,
    /// Reset the password to this, no current password needed. At least 8
    /// characters.
    #[schema(min_length = 8)]
    pub password: Option<String>,
    /// Block or allow sign-in without deleting anything. You cannot disable
    /// yourself, or the last active admin.
    pub disabled: Option<bool>,
    /// Let them use a scoring script of their own, or stop them. It decides
    /// where the instance leaves it to an admin (`scoring.scripts "chosen"`).
    pub scripting_allowed: Option<bool>,
}

/// Change a user's role, reset their password, or disable them.
///
/// Session-only, admin role. The last active admin can be neither demoted nor
/// disabled. Everything is checked before anything is written, so a 400
/// changes nothing.
#[utoipa::path(
    patch,
    path = "/admin/users/{id}",
    tag = "Admin",
    params(("id" = i64, Path, description = "The user.")),
    request_body = UpdateUserRequest,
    responses(
        (status = 200, description = "Updated. `status` is `updated`.", body = OkResponse),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
        (status = 404, response = NotFound),
    )
)]
async fn update_user(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<i64>,
    JsonObject(body): JsonObject<UpdateUserRequest>,
) -> impl IntoResponse {
    if !user.is_admin {
        return forbidden("modify users");
    }

    let bad = |error: &str| {
        (StatusCode::BAD_REQUEST, Json(ErrorResponse { code: 400, error: error.into() }))
            .into_response()
    };
    let failed = |error: String| {
        (StatusCode::INTERNAL_SERVER_ERROR, Json(ErrorResponse { code: 500, error }))
            .into_response()
    };

    // Whether this action would strip the last admin who can still log in.
    //
    // An unknown id is a 404. It used to default to an ordinary active user
    // and answer "updated" for an account that does not exist.
    let (target_role, target_disabled) = match state.db.get_user_role_disabled(id).await {
        Ok(Some(t)) => t,
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                Json(ErrorResponse { code: 404, error: "No such user".into() }),
            )
                .into_response()
        }
        Err(e) => return failed(e.to_string()),
    };
    let target_is_active_admin = target_role == "admin" && !target_disabled;
    // Counted only when it matters, and a count that failed is not "one": it
    // used to refuse with "the last admin" when nobody knew.
    let is_last_admin = target_is_active_admin
        && match state.db.count_active_admins().await {
            Ok(n) => n <= 1,
            Err(e) => return super::read_failed("the admin count", &e).into_response(),
        };

    // **Every check before any write.** The writes below are three separate
    // statements, and a refusal after the first of them used to leave it in
    // place — `{"role": "user", "password": "short"}` demoted the account and
    // then answered 400, so the caller was told nothing happened when half of
    // it had.
    if let Some(ref role) = body.role {
        if role != "admin" && role != "user" {
            return bad("role must be 'admin' or 'user'");
        }
        if role == "user" && is_last_admin {
            return bad("Cannot demote the last admin");
        }
    }
    if let Some(disabled) = body.disabled {
        if disabled && id == user.user_id {
            return bad("You cannot disable your own account");
        }
        if disabled && is_last_admin {
            return bad("Cannot disable the last admin");
        }
    }
    let hash = match body.password.as_deref() {
        Some(pw) if pw.len() < 8 => return bad("Password must be at least 8 characters"),
        Some(pw) => match Database::hash_password(pw).await {
            Ok(h) => Some(h),
            Err(e) => return failed(e),
        },
        None => None,
    };

    if let Some(ref role) = body.role {
        if let Err(e) = state.db.update_user_role(id, role).await {
            return failed(e.to_string());
        }
    }
    if let Some(disabled) = body.disabled {
        if let Err(e) = state.db.set_user_disabled(id, disabled).await {
            return failed(e.to_string());
        }
    }
    if let Some(on) = body.scripting_allowed {
        if let Err(e) = state.db.set_scripting_allowed(id, on).await {
            return failed(e.to_string());
        }
        crate::luau::worker::wake();
    }
    if let Some(hash) = hash {
        if let Err(e) = state.db.update_user_password(id, &hash).await {
            return failed(e.to_string());
        }
    }

    (StatusCode::OK, OkResponse::new("updated")).into_response()
}

// DELETE /admin/users/:id — remove a user and all their data (admin-only).
/// Delete a user and everything they own.
///
/// Session-only, admin role. You cannot delete yourself, or the last active
/// admin.
#[utoipa::path(
    delete,
    path = "/admin/users/{id}",
    tag = "Admin",
    params(("id" = i64, Path, description = "The user.")),
    responses(
        (status = 204, description = "Deleted."),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
        (status = 404, response = NotFound),
    )
)]
async fn delete_user(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<i64>,
) -> impl IntoResponse {
    if !user.is_admin {
        return forbidden("delete users");
    }
    if id == user.user_id {
        return (
            StatusCode::BAD_REQUEST,
            Json(ErrorResponse { code: 400, error: "You cannot delete your own account".into() }),
        )
            .into_response();
    }
    // Guard against removing the last admin who can still log in.
    // A role that could not be read is not an ordinary user's: defaulting to
    // one let a failed read wave the last admin through.
    let (role, disabled) = match state.db.get_user_role_disabled(id).await {
        Ok(found) => found.unwrap_or_else(|| ("user".into(), false)),
        Err(e) => return super::read_failed("that account", &e).into_response(),
    };
    let last_admin = role == "admin"
        && !disabled
        && match state.db.count_active_admins().await {
            Ok(n) => n <= 1,
            Err(e) => return super::read_failed("the admin count", &e).into_response(),
        };
    if last_admin {
        return (
            StatusCode::BAD_REQUEST,
            Json(ErrorResponse { code: 400, error: "Cannot delete the last admin".into() }),
        )
            .into_response();
    }
    match state.db.delete_user(id).await {
        Ok(true) => {
            // Their library's words go with them; the lyrics store is its own
            // table set, kept beside the database rather than in it (#137).
            if let Some(lyrics) = state.lyrics.as_ref() {
                if let Err(e) = lyrics.forget_listener(id).await {
                    tracing::warn!("Deleted user {id}, but not their lyrics: {e}");
                }
            }
            // Their tickets carry a name and an order, and nothing points at
            // them any more.
            let tickets = state.uploads_dir.join("tickets").join(id.to_string());
            if let Err(e) = tokio::fs::remove_dir_all(tickets).await {
                if e.kind() != std::io::ErrorKind::NotFound {
                    tracing::warn!("Deleted user {id}, but not their tickets: {e}");
                }
            }
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(false) => (
            StatusCode::NOT_FOUND,
            Json(ErrorResponse { code: 404, error: "User not found".into() }),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { code: 500, error: e.to_string() }),
        )
            .into_response(),
    }
}

// ═══════════════════════════════════════════════════════════
//  Token management
// ═══════════════════════════════════════════════════════════

#[derive(Deserialize, ToSchema)]
pub struct CreateTokenRequest {
    /// Whose token. Defaults to the caller; anyone else's is admin-only, since
    /// minting a token for another account is taking it over.
    pub user_id: Option<i64>,
    /// Name it per device — that is what makes revocation meaningful when a
    /// phone is lost.
    #[schema(pattern = "\\S")]
    pub name: String,
    /// Space- or comma-separated: `submit`, `read`, `write`, or `all`. None
    /// implies another.
    #[serde(default = "default_scopes")]
    #[schema(default = "submit")]
    pub scopes: String,
    /// The chain every listen submitted with this token is attributed to,
    /// unless the listen carries better evidence — rung 3 of the chain ladder.
    /// One token per app makes attribution zero-configuration on the client
    /// side. Must be one of the owner's chains.
    pub default_chain_id: Option<i64>,
    /// Whether this client's `listen_type: "import"` submissions are live
    /// listens rather than a backfill. Some players (fooyin) label every
    /// scrobble `import`; without this their listens are stored but never
    /// forwarded to Last.fm / ListenBrainz. Even when set, only listens from
    /// the last 24h are forwarded, so a genuine history import from the same
    /// client stays local.
    #[serde(default)]
    pub imports_are_live: bool,
}

fn default_scopes() -> String {
    "submit".into()
}

#[derive(Serialize, ToSchema)]
pub struct CreateTokenResponse {
    /// The secret. **In this response and nowhere else.**
    pub token: String,
    pub name: String,
    pub user_id: i64,
    pub message: String,
}

/// Mint a token.
///
/// Session-only. **The secret is in this response and nowhere else.**
///
/// Name it per device — that is what makes revocation meaningful when a
/// phone is lost. `default_chain_id` is rung 3 of the chain ladder: one
/// token per app makes attribution zero-configuration on the client side.
#[utoipa::path(
    post,
    path = "/admin/tokens",
    tag = "Admin",
    request_body = CreateTokenRequest,
    responses(
        (status = 201, description = "Created.", body = CreateTokenResponse),
        (status = 400, description = "An empty name.", body = ErrorResponse),
        (status = 401, response = Unauthorized),
        (status = 403, description = "A token for another user, and the caller is not an admin.",
            body = ErrorResponse),
        (status = 404, description = "No user has that `user_id`, or the default chain is not theirs.", body = ErrorResponse),
    )
)]
async fn create_token(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    JsonObject(body): JsonObject<CreateTokenRequest>,
) -> impl IntoResponse {
    // Minting a token *for someone else* is an account takeover, so it is
    // admin-only. Without this, any user can hand themselves an admin token.
    let target_user_id = body.user_id.unwrap_or(user.user_id);
    if target_user_id != user.user_id && !user.is_admin {
        return forbidden("issue tokens for another user");
    }
    // An admin can name anyone, including someone who is not there: that is a
    // 404, not the foreign key's 500.
    if target_user_id != user.user_id {
        match state.db.get_user_role_disabled(target_user_id).await {
            Ok(Some(_)) => {}
            Ok(None) => {
                return (
                    StatusCode::NOT_FOUND,
                    Json(ErrorResponse { code: 404, error: "No such user".into() }),
                )
                    .into_response()
            }
            Err(e) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(ErrorResponse {
                        code: 500,
                        error: format!("Failed to create token: {}", e),
                    }),
                )
                    .into_response()
            }
        }
    }
    if body.name.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(ErrorResponse { code: 400, error: "Token name cannot be empty".into() }),
        )
            .into_response();
    }
    // A chain id from the request body is user input: check it belongs to the
    // token's owner, or a token could be pointed at someone else's chain.
    if let Some(cid) = body.default_chain_id {
        match state.db.get_chain(target_user_id, cid).await {
            Ok(Some(_)) => {}
            _ => return chain_not_found(),
        }
    }

    match state
        .db
        .create_token(
            target_user_id,
            body.name.trim(),
            &body.scopes,
            body.default_chain_id,
            body.imports_are_live,
        )
        .await
    {
        // A live secret, shown once: nothing between here and the browser
        // may keep a copy. The same header the OAuth token endpoint sends.
        Ok(token) => (
            StatusCode::CREATED,
            [("cache-control", "no-store")],
            Json(CreateTokenResponse {
                token,
                name: body.name.trim().to_string(),
                user_id: target_user_id,
                message: "Token created. Save it — it won't be shown again.".into(),
            }),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { code: 500, error: format!("Failed to create token: {}", e) }),
        )
            .into_response(),
    }
}

fn chain_not_found() -> axum::response::Response {
    (StatusCode::NOT_FOUND, Json(ErrorResponse { code: 404, error: "Unknown signal chain".into() }))
        .into_response()
}

/// Absent fields are left alone.
#[derive(Deserialize, ToSchema)]
pub struct UpdateTokenRequest {
    pub name: Option<String>,
    /// Present-and-null clears the chain; absent leaves it alone. Checked
    /// against the owner's own chains.
    // Serde can't tell those apart on a plain `Option`, so this is a nested one.
    #[serde(default, deserialize_with = "double_option")]
    #[schema(value_type = Option<i64>)]
    pub default_chain_id: Option<Option<i64>>,
    /// See `POST /admin/tokens` for what it does.
    // A plain `Option` is right here — unlike `default_chain_id`, a bool has
    // no third "explicitly cleared" state to distinguish from absent, so
    // `None` can only mean "not mentioned".
    #[serde(default)]
    pub imports_are_live: Option<bool>,
}

fn double_option<'de, D>(de: D) -> Result<Option<Option<i64>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<i64>::deserialize(de).map(Some)
}

// Rename a token or repoint its chain, without re-issuing it — so fixing the
// chain doesn't mean editing config in the client you already set up.
/// Rename a token or repoint its default chain, without re-issuing it.
///
/// Session-only. Fixing the chain never means re-pasting a token into a
/// client. `default_chain_id` is nullable-and-optional: present-and-null
/// clears it, absent leaves it alone. Any chain id is checked against the
/// owner's own chains.
#[utoipa::path(
    patch,
    path = "/admin/tokens/{id}",
    tag = "Admin",
    params(("id" = i64, Path, description = "The token's id, not its secret.")),
    request_body = UpdateTokenRequest,
    responses(
        (status = 200, description = "Updated. `status` is `updated`.", body = OkResponse),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 404, response = NotFound),
    )
)]
async fn update_token(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(token_id): Path<i64>,
    JsonObject(body): JsonObject<UpdateTokenRequest>,
) -> impl IntoResponse {
    let existing = match state.db.list_tokens(user.user_id).await {
        Ok(tokens) => tokens.into_iter().find(|t| t.id == token_id),
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { code: 500, error: e.to_string() }),
            )
                .into_response()
        }
    };
    let Some(existing) = existing else {
        return (
            StatusCode::NOT_FOUND,
            Json(ErrorResponse { code: 404, error: "Token not found".into() }),
        )
            .into_response();
    };

    let name = match body.name.as_deref().map(str::trim) {
        Some("") => {
            return (
                StatusCode::BAD_REQUEST,
                Json(ErrorResponse { code: 400, error: "Token name cannot be empty".into() }),
            )
                .into_response()
        }
        Some(n) => n.to_string(),
        None => existing.name.clone(),
    };
    let chain_id = body.default_chain_id.unwrap_or(existing.default_chain_id);
    let imports_are_live = body.imports_are_live.unwrap_or(existing.imports_are_live);

    if let Some(cid) = chain_id {
        match state.db.get_chain(user.user_id, cid).await {
            Ok(Some(_)) => {}
            _ => return chain_not_found(),
        }
    }

    match state.db.update_token(user.user_id, token_id, &name, chain_id, imports_are_live).await {
        Ok(true) => (StatusCode::OK, OkResponse::new("updated")).into_response(),
        Ok(false) => (
            StatusCode::NOT_FOUND,
            Json(ErrorResponse { code: 404, error: "Token not found".into() }),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { code: 500, error: e.to_string() }),
        )
            .into_response(),
    }
}

/// The caller's API tokens.
///
/// Session-only. Token secrets are never returned after issue.
#[utoipa::path(
    get,
    path = "/admin/tokens",
    tag = "Admin",
    responses(
        (status = 200, description = "OK.", body = TokenList),
        (status = 401, response = Unauthorized),
    )
)]
async fn list_tokens(State(state): State<Arc<AppState>>, user: AuthUser) -> impl IntoResponse {
    match state.db.list_tokens(user.user_id).await {
        Ok(tokens) => (StatusCode::OK, Json(TokenList { tokens })).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { code: 500, error: format!("Failed to list tokens: {}", e) }),
        )
            .into_response(),
    }
}

/// The caller's tokens. Secrets are never returned after issue.
#[derive(Serialize, ToSchema)]
pub struct TokenList {
    pub tokens: Vec<crate::db::TokenRecord>,
}

/// A re-issued token.
#[derive(Serialize, ToSchema)]
pub struct RotatedToken {
    /// The new secret, returned once. The old one stops working now.
    pub token: String,
    pub message: &'static str,
}

// Re-issue a token you no longer have a copy of. Scoped to the caller's own
// tokens by the query, same as revoke.
/// Re-issue a token in place.
///
/// Session-only. Same id, name, scopes and chain; new secret, returned once.
#[utoipa::path(
    post,
    path = "/admin/tokens/{id}/rotate",
    tag = "Admin",
    params(("id" = i64, Path, description = "The token's id, not its secret.")),
    responses(
        (status = 200, description = "Rotated.", body = RotatedToken),
        (status = 401, response = Unauthorized),
        (status = 404, response = NotFound),
    )
)]
async fn rotate_token(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(token_id): Path<i64>,
) -> impl IntoResponse {
    match state.db.rotate_token(user.user_id, token_id).await {
        Ok(Some(token)) => (
            StatusCode::OK,
            [("cache-control", "no-store")],
            Json(RotatedToken {
                token,
                message: "Token re-issued. Copy it now — it won't be shown again.",
            }),
        )
            .into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(ErrorResponse { code: 404, error: "Token not found".into() }),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { code: 500, error: e.to_string() }),
        )
            .into_response(),
    }
}

/// Revoke a token.
///
/// Session-only. This is the mitigation for a lost device.
#[utoipa::path(
    delete,
    path = "/admin/tokens/{id}",
    tag = "Admin",
    params(("id" = i64, Path, description = "The token's id, not its secret.")),
    responses(
        (status = 200, description = "Revoked. `status` is `revoked`.", body = OkResponse),
        (status = 401, response = Unauthorized),
        (status = 404, response = NotFound),
    )
)]
async fn revoke_token(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(token_id): Path<i64>,
) -> impl IntoResponse {
    match state.db.delete_token(user.user_id, token_id).await {
        Ok(true) => (StatusCode::OK, OkResponse::new("revoked")).into_response(),
        Ok(false) => (
            StatusCode::NOT_FOUND,
            Json(ErrorResponse { code: 404, error: "Token not found".into() }),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { code: 500, error: e.to_string() }),
        )
            .into_response(),
    }
}

// ═══════════════════════════════════════════════════════════
//  Runtime log level (admin-only)
// ═══════════════════════════════════════════════════════════

#[derive(Deserialize, ToSchema)]
struct LogLevelRequest {
    /// A level for everything (`trace`, `debug`, `info`, `warn` or `error`,
    /// in any case) or an `EnvFilter` directive with per-target levels, such
    /// as `tapedeck::lyrics=debug,info`. A directive that does not parse is a
    /// 400 carrying the parser's message.
    #[schema(example = "tapedeck::lyrics=debug,info")]
    level: String,
}

/// The live tracing filter.
#[derive(Serialize, ToSchema)]
struct LogLevel {
    current_level: String,
}

/// Current tracing filter.
///
/// Session-only, admin role.
#[utoipa::path(
    get,
    path = "/log-level",
    tag = "Ops",
    responses(
        (status = 200, description = "OK.", body = LogLevel),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
    )
)]
async fn get_log_level(State(state): State<Arc<AppState>>, user: AuthUser) -> impl IntoResponse {
    if !user.is_admin {
        return forbidden("view the log level");
    }
    (StatusCode::OK, Json(LogLevel { current_level: state.log_handle.get_level() })).into_response()
}

/// Change the tracing filter at runtime.
///
/// Swaps the live `EnvFilter`. No restart, no config edit. Session-only,
/// admin role.
#[utoipa::path(
    post,
    path = "/log-level",
    tag = "Ops",
    request_body = LogLevelRequest,
    responses(
        (status = 200, description = "Applied. `current_level` is the filter now in force: a bare level upper-cased, a directive as the filter prints it.",
            body = LogLevel),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
    )
)]
async fn set_log_level(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    JsonObject(body): JsonObject<LogLevelRequest>,
) -> impl IntoResponse {
    if !user.is_admin {
        return forbidden("set the log level");
    }
    match state.log_handle.set_level(&body.level) {
        Ok(_) => {
            let now = state.log_handle.get_level();
            let current_level =
                if now.contains('=') || now.contains(',') { now } else { now.to_uppercase() };
            (StatusCode::OK, Json(LogLevel { current_level })).into_response()
        }
        Err(e) => {
            (StatusCode::BAD_REQUEST, Json(ErrorResponse { code: 400, error: e })).into_response()
        }
    }
}

// ═══════════════════════════════════════════════════════════
//  Your own account
// ═══════════════════════════════════════════════════════════
//
//  Everything here is scoped to `user.user_id` and takes no id in the path.
//  That is the whole point: until this existed, an account created for someone
//  else could only ever be changed *by the admin who created it* — the owner
//  could not set their own password, which is a security gap rather than a
//  missing nicety. These are session-only (`AuthUser`, not `WriteAuth`): a
//  scrobble client has no business changing the credential it authenticates
//  with.

/// The biggest avatar we will store. Far smaller than a booklet scan
/// (`MAX_SCAN_BYTES`, 24 MB) because this is one small square shown at 40px,
/// and the limit is the only thing standing between the uploads directory and
/// someone's 40-megapixel camera roll.
const MAX_AVATAR_BYTES: usize = 4 * 1024 * 1024;

/// Turn the stored `avatar_url` into something the browser can actually load.
///
/// An avatar is either an external URL the user pasted or a file this server
/// holds, and the browser must not learn which path on disk the second one is
/// — same rule the shelf's `file_path` follows. So a stored relative path
/// becomes the endpoint that serves it and the raw value never leaves.
fn avatar_src(stored: Option<&str>) -> Option<String> {
    let v = stored?.trim();
    if v.is_empty() {
        return None;
    }
    if v.starts_with("http://") || v.starts_with("https://") {
        Some(v.to_string())
    } else {
        Some("/api/v1/profile/avatar".to_string())
    }
}

// GET /api/v1/profile — your own account.
/// The caller's own account.
///
/// Scope: `read` *(since v0.120)*. Takes no id — it is always the caller's own account, which
/// is the point: an account created for someone else was previously only
/// changeable by the admin who created it.
#[utoipa::path(
    get,
    path = "/api/v1/profile",
    tag = "Account",
    security(("apiToken" = ["read"]), ("sessionCookie" = [])),
    responses(
        (status = 200, description = "OK.", body = Profile),
        (status = 401, response = Unauthorized),
    )
)]
async fn get_profile(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
) -> impl IntoResponse {
    match state.db.get_profile(user.user_id).await {
        Ok(Some(p)) => {
            // The path on disk is replaced, not accompanied.
            let avatar = avatar_src(p.avatar_url.as_deref());
            let body = Profile {
                id: p.id,
                username: p.username,
                display_name: p.display_name,
                role: p.role,
                created_at: p.created_at,
                bio: p.bio,
                avatar,
                disabled: p.disabled,
            };
            (StatusCode::OK, Json(body)).into_response()
        }
        Ok(None) => {
            (StatusCode::NOT_FOUND, Json(ErrorResponse { code: 404, error: "No such user".into() }))
                .into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { code: 500, error: e.to_string() }),
        )
            .into_response(),
    }
}

/// Your own account, as the profile screen shows it.
#[derive(Serialize, ToSchema)]
pub struct Profile {
    pub id: i64,
    pub username: String,
    pub display_name: Option<String>,
    /// `admin` or `user`.
    pub role: String,
    /// Unix seconds.
    pub created_at: i64,
    pub bio: Option<String>,
    /// A URL the browser can load: the external URL you set, or
    /// `/api/v1/profile/avatar` when a file was uploaded. The path on disk is
    /// never returned.
    pub avatar: Option<String>,
    pub disabled: bool,
}

/// Each field distinguishes absent ("leave alone") from an explicit `null`
/// ("clear"), so a misspelled key cannot silently blank a field it failed to
/// name. A value that is only whitespace clears too.
#[derive(Deserialize, ToSchema)]
pub struct UpdateProfileRequest {
    /// At most 80 characters.
    #[serde(default, deserialize_with = "double_option_str")]
    #[schema(value_type = Option<String>, max_length = 80)]
    pub display_name: Option<Option<String>>,
    /// At most 500 characters.
    #[serde(default, deserialize_with = "double_option_str")]
    #[schema(value_type = Option<String>, max_length = 500)]
    pub bio: Option<Option<String>>,
    /// Must be an `http(s)` URL, or blank to clear it. A relative value is
    /// refused with 400 — only the upload endpoint may write a path this
    /// server serves.
    // Blank clears, as it always has; the pattern now says so (Schemathesis,
    // v0.140.0).
    #[serde(default, deserialize_with = "double_option_str")]
    #[schema(value_type = Option<String>, pattern = "^(https?://|\\s*$)")]
    pub avatar_url: Option<Option<String>>,
}

fn double_option_str<'de, D>(de: D) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<String>::deserialize(de).map(Some)
}

/// How long a bio may be.
///
/// A bound rather than a free-for-all because this is the one piece of user
/// text that Phase 6 will show to *other people*, and an unbounded column that
/// has already been filled is far harder to put a limit on later.
const MAX_BIO_LEN: usize = 500;
const MAX_DISPLAY_NAME_LEN: usize = 80;

// PATCH /api/v1/profile — change your display name, bio or avatar.
/// Change your display name, bio or avatar URL.
///
/// Session-only. Role, disabled state, username and password are deliberately
/// not here.
#[utoipa::path(
    patch,
    path = "/api/v1/profile",
    tag = "Account",
    request_body = UpdateProfileRequest,
    responses(
        (status = 200, description = "Updated. `status` is `updated`.", body = OkResponse),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
    )
)]
async fn patch_profile(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    JsonObject(body): JsonObject<UpdateProfileRequest>,
) -> impl IntoResponse {
    let too_long = |what: &str, max: usize| {
        (
            StatusCode::BAD_REQUEST,
            Json(ErrorResponse {
                code: 400,
                error: format!("{} must be {} characters or fewer", what, max),
            }),
        )
            .into_response()
    };

    // Trim, and treat an all-whitespace value as a clear rather than storing a
    // blank that renders as an empty line nobody can see to delete.
    let clean = |v: Option<Option<String>>| -> Option<Option<String>> {
        v.map(|inner| inner.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()))
    };
    let display_name = clean(body.display_name);
    let bio = clean(body.bio);
    let avatar_url = clean(body.avatar_url);

    if let Some(Some(ref s)) = display_name {
        if s.chars().count() > MAX_DISPLAY_NAME_LEN {
            return too_long("Display name", MAX_DISPLAY_NAME_LEN);
        }
    }
    if let Some(Some(ref s)) = bio {
        if s.chars().count() > MAX_BIO_LEN {
            return too_long("Bio", MAX_BIO_LEN);
        }
    }
    // The column holds either an external URL or a path this server wrote, and
    // only the upload handler may produce the second kind. Without this, a
    // client could set `avatar_url` to any relative path and have
    // `serve_avatar` read it back out of the uploads directory — including
    // another user's scans, which are laid out under a predictable
    // `shelf/<user>/<release>/` and are meant to be scoped by user id.
    if let Some(Some(ref s)) = avatar_url {
        if !(s.starts_with("http://") || s.starts_with("https://")) {
            return (
                StatusCode::BAD_REQUEST,
                Json(ErrorResponse {
                    code: 400,
                    error: "avatar_url must be an http(s) URL — upload a file to \
                            /api/v1/profile/avatar instead"
                        .into(),
                }),
            )
                .into_response();
        }
    }

    match state.db.update_profile(user.user_id, display_name, bio, avatar_url).await {
        Ok(_) => (StatusCode::OK, OkResponse::new("updated")).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { code: 500, error: e.to_string() }),
        )
            .into_response(),
    }
}

#[derive(Deserialize, ToSchema)]
pub struct ChangePasswordRequest {
    pub current_password: String,
    /// At least 8 characters.
    #[schema(min_length = 8)]
    pub new_password: String,
}

// POST /api/v1/profile/password — change your own password.
//
// The current password is **required**, which is what separates this from the
// admin reset on `PATCH /admin/users/:id`. The caller already holds a valid
// session, so without that check an unlocked browser is enough to lock the
// real owner out of their own account.
//
// Every other session is dropped on success. A password change is usually a
// response to "someone else may have this", and leaving the other sessions
// alive would defeat the reason for making it.
/// Change your own password.
///
/// Session-only. `current_password` is required — the caller already holds
/// a session, so without it an unlocked browser would be enough to lock the
/// real owner out. This is what separates it from the admin reset on
/// `PATCH /admin/users/{id}`.
///
/// On success every existing session for the user is dropped and a new
/// cookie is issued to the caller, so other browsers are logged out but the
/// tab making the request is not.
#[utoipa::path(
    post,
    path = "/api/v1/profile/password",
    tag = "Account",
    request_body = ChangePasswordRequest,
    responses(
        (status = 200, description = "Updated; a fresh session cookie is set. `status` is \
            `updated`.", body = OkResponse),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 403, description = "The current password is wrong.", body = ErrorResponse),
        (status = 409, description = "The account has no password: it signs in through a \
            provider or directory.", body = ErrorResponse),
    )
)]
async fn change_password(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    user: AuthUser,
    JsonObject(body): JsonObject<ChangePasswordRequest>,
) -> impl IntoResponse {
    if body.new_password.chars().count() < 8 {
        return (
            StatusCode::BAD_REQUEST,
            Json(ErrorResponse {
                code: 400,
                error: "Password must be at least 8 characters".into(),
            }),
        )
            .into_response();
    }

    // An account from a provider or directory has none to change. Setting a
    // first one takes an admin: a borrowed browser would otherwise be enough to
    // keep a way in.
    match state.db.has_password(user.user_id).await {
        Ok(true) => {}
        Ok(false) => {
            return (
                StatusCode::CONFLICT,
                Json(ErrorResponse {
                    code: 409,
                    error: "This account has no Tapedeck password. An admin can set one".into(),
                }),
            )
                .into_response()
        }
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { code: 500, error: e.to_string() }),
            )
                .into_response()
        }
    }

    if !state.db.check_user_password(user.user_id, &body.current_password).await {
        return (
            StatusCode::FORBIDDEN,
            Json(ErrorResponse { code: 403, error: "Current password is incorrect".into() }),
        )
            .into_response();
    }

    let hash = match Database::hash_password(&body.new_password).await {
        Ok(h) => h,
        Err(e) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(ErrorResponse { code: 500, error: e }))
                .into_response()
        }
    };
    if let Err(e) = state.db.update_user_password(user.user_id, &hash).await {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { code: 500, error: e.to_string() }),
        )
            .into_response();
    }

    // Every existing session goes, including the one making this request — so
    // a fresh one is issued straight back, or the user would be logged out of
    // the very tab they changed their password in.
    if let Err(e) = state.db.clear_user_sessions(user.user_id).await {
        warn!("Could not clear sessions after a password change: {}", e);
    }

    let secure = cookie_is_secure(&headers, state.proxy);
    match state.db.create_web_session(user.user_id).await {
        Ok(token) => {
            let mut out = (StatusCode::OK, OkResponse::new("updated")).into_response();
            out.headers_mut().insert(header::SET_COOKIE, session_set_cookie(&token, secure));
            out
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { code: 500, error: e.to_string() }),
        )
            .into_response(),
    }
}

// POST /api/v1/profile/avatar — upload a profile picture.
//
// The path written into `avatar_url` is produced here and never accepted from
// a request, which is what `patch_profile` refuses a relative value for.
/// Upload a profile picture.
///
/// Session-only, `multipart/form-data`, 4 MB maximum. The extension comes
/// from the declared content type, never from the client's filename. The
/// picture it replaces is deleted.
#[utoipa::path(
    post,
    path = "/api/v1/profile/avatar",
    tag = "Account",
    request_body(content = crate::openapi::FileUpload, content_type = "multipart/form-data"),
    responses(
        (status = 200, description = "Stored.", body = AvatarStored),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 413, description = "Larger than 4 MB.", body = ErrorResponse),
        (status = 415, description = "Not an image type we store.", body = ErrorResponse),
    )
)]
async fn upload_avatar(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    mut multipart: Multipart,
) -> impl IntoResponse {
    let bad = |code: StatusCode, msg: &str| {
        (code, Json(ErrorResponse { code: code.as_u16(), error: msg.into() })).into_response()
    };

    let mut file: Option<(Vec<u8>, String)> = None;
    while let Ok(Some(field)) = multipart.next_field().await {
        // The declared content type decides the extension; a filename from the
        // client never reaches the path we write.
        let declared = field.content_type().unwrap_or("").to_string();
        let named = field.file_name().unwrap_or("").to_string();
        let mime = if super::physical::image_ext(&declared).is_some() {
            declared
        } else {
            mime_guess::from_path(&named).first_raw().unwrap_or("").to_string()
        };
        if let Ok(b) = field.bytes().await {
            file = Some((b.to_vec(), mime));
            break;
        }
    }

    let Some((bytes, mime)) = file else {
        return bad(StatusCode::BAD_REQUEST, "No image in the request");
    };
    if bytes.len() > MAX_AVATAR_BYTES {
        return bad(StatusCode::PAYLOAD_TOO_LARGE, "That picture is larger than 4 MB");
    }
    let Some(ext) = super::physical::image_ext(&mime) else {
        return bad(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Only JPEG, PNG, WebP, GIF, AVIF and TIFF images can be uploaded",
        );
    };

    let dir = state.uploads_dir.join("avatars").join(user.user_id.to_string());
    if let Err(e) = tokio::fs::create_dir_all(&dir).await {
        warn!("avatar: could not create {}: {}", dir.display(), e);
        return bad(StatusCode::INTERNAL_SERVER_ERROR, "Could not write to the uploads directory");
    }

    // A fresh random name each time rather than a fixed one, so the immutable
    // cache header on `serve_avatar` stays honest — a replaced picture is a new
    // URL, not the same URL with different bytes behind it.
    let name = format!("{}.{}", super::physical::random_name(), ext);
    let rel = format!("avatars/{}/{}", user.user_id, name);
    if let Err(e) = tokio::fs::write(dir.join(&name), &bytes).await {
        warn!("avatar: could not save: {}", e);
        return bad(StatusCode::INTERNAL_SERVER_ERROR, "Could not save the picture");
    }

    // The one it replaces, so a user swapping their picture ten times leaves
    // one file rather than ten.
    let previous = state
        .db
        .get_profile(user.user_id)
        .await
        .or_warn("upload_avatar: get_profile")
        .flatten()
        .and_then(|p| p.avatar_url);

    if let Err(e) = state.db.update_profile(user.user_id, None, None, Some(Some(rel))).await {
        return bad(StatusCode::INTERNAL_SERVER_ERROR, &format!("Could not save: {e}"));
    }
    if let Some(old) = previous {
        if !old.starts_with("http") {
            let _ = tokio::fs::remove_file(state.uploads_dir.join(&old)).await;
        }
    }

    (StatusCode::OK, Json(AvatarStored { avatar: "/api/v1/profile/avatar" })).into_response()
}

/// Where the stored picture is served from.
#[derive(Serialize, ToSchema)]
pub struct AvatarStored {
    /// Always `/api/v1/profile/avatar`.
    pub avatar: &'static str,
}

// GET /api/v1/profile/avatar — the caller's own uploaded picture.
//
// Scoped to the session like the artwork proxy, and cached `private`: a shared
// cache holding one would hand it to the next person through the proxy.
/// The caller's uploaded profile picture.
///
/// Scope: `read` *(since v0.120)*, and scoped to the caller, like the artwork proxy. Cached
/// `private` — a shared cache holding one would serve it to the next person
/// through the proxy. 404 when the avatar is an external URL rather than an
/// uploaded file.
#[utoipa::path(
    get,
    path = "/api/v1/profile/avatar",
    tag = "Account",
    security(("apiToken" = ["read"]), ("sessionCookie" = [])),
    responses(
        (status = 200, description = "The image bytes.", body = crate::openapi::Bytes,
            content_type = "image/*"),
        (status = 401, response = Unauthorized),
        (status = 404, response = NotFound),
    )
)]
async fn serve_avatar(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
) -> impl IntoResponse {
    let stored = match state.db.get_profile(user.user_id).await {
        Ok(p) => p.and_then(|p| p.avatar_url),
        Err(e) => return super::read_failed("your profile", &e).into_response(),
    };
    let Some(rel) = stored.filter(|s| !s.starts_with("http")) else {
        return (
            StatusCode::NOT_FOUND,
            Json(ErrorResponse { code: 404, error: "No picture".into() }),
        )
            .into_response();
    };
    match tokio::fs::read(state.uploads_dir.join(&rel)).await {
        Ok(bytes) => (
            StatusCode::OK,
            [
                (
                    header::CONTENT_TYPE,
                    mime_guess::from_path(&rel).first_raw().unwrap_or("application/octet-stream"),
                ),
                (header::CACHE_CONTROL, "private, max-age=31536000, immutable"),
            ],
            axum::body::Body::from(bytes),
        )
            .into_response(),
        Err(_) => (
            StatusCode::NOT_FOUND,
            Json(ErrorResponse { code: 404, error: "The file is gone".into() }),
        )
            .into_response(),
    }
}

// DELETE /api/v1/profile/avatar — go back to the lettered tile.
/// Remove your profile picture.
///
/// Session-only. Falls back to the lettered tile.
#[utoipa::path(
    delete,
    path = "/api/v1/profile/avatar",
    tag = "Account",
    responses(
        (status = 200, description = "Removed. `status` is `removed`.", body = OkResponse),
        (status = 401, response = Unauthorized),
    )
)]
async fn delete_avatar(State(state): State<Arc<AppState>>, user: AuthUser) -> impl IntoResponse {
    let previous = state
        .db
        .get_profile(user.user_id)
        .await
        .or_warn("delete_avatar: get_profile")
        .flatten()
        .and_then(|p| p.avatar_url);
    if let Err(e) = state.db.update_profile(user.user_id, None, None, Some(None)).await {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { code: 500, error: e.to_string() }),
        )
            .into_response();
    }
    if let Some(old) = previous {
        if !old.starts_with("http") {
            let _ = tokio::fs::remove_file(state.uploads_dir.join(&old)).await;
        }
    }
    (StatusCode::OK, OkResponse::new("removed")).into_response()
}

// ═══════════════════════════════════════════════════════════
//  Routers
// ═══════════════════════════════════════════════════════════

#[derive(utoipa::OpenApi)]
#[openapi(paths(
    get_log_level,
    set_log_level,
    auth_status,
    setup,
    login,
    logout,
    me,
    list_users,
    create_user,
    update_user,
    delete_user,
    list_tokens,
    create_token,
    update_token,
    revoke_token,
    rotate_token,
    get_profile,
    patch_profile,
    change_password,
    serve_avatar,
    upload_avatar,
    delete_avatar,
))]
pub struct Api;

/// Auth routes — unauthenticated (except /me).
pub fn create_auth_router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/v1/auth/status", get(auth_status))
        .route("/api/v1/auth/setup", post(setup))
        .route("/api/v1/auth/login", post(login))
        .route("/api/v1/auth/logout", post(logout))
        .route("/api/v1/auth/me", get(me))
}

/// User + token management (authenticated).
pub fn create_user_management_router() -> Router<Arc<AppState>> {
    use axum::routing::patch;
    Router::new()
        .route("/admin/users", post(create_user).get(list_users))
        .route("/admin/users/:id", patch(update_user).delete(delete_user))
        .route("/admin/tokens", post(create_token).get(list_tokens))
        .route("/admin/tokens/:id", patch(update_token).delete(revoke_token))
        .route("/admin/tokens/:id/rotate", post(rotate_token))
        // Your own account. No id in the path — these are always the caller's.
        .route("/api/v1/profile", get(get_profile).patch(patch_profile))
        .route("/api/v1/profile/password", post(change_password))
        .route(
            "/api/v1/profile/avatar",
            get(serve_avatar).post(upload_avatar).delete(delete_avatar),
        )
        .route("/log-level", get(get_log_level).post(set_log_level))
}
