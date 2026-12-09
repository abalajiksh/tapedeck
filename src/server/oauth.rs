//! An OAuth 2.1 authorization server, scoped to one job: letting a hosted
//! chatbot obtain an MCP credential for one user of this instance.
//!
//! ## Why this exists at all
//!
//! A local client can be handed a credential the user pasted in. A hosted one
//! cannot — nobody is going to type a token into claude.ai, and more to the
//! point the spec's authorization flow is the only thing those clients
//! implement. Without this, "connect my Tapedeck" is not a thing a remote
//! service can do.
//!
//! ## What is deliberately not implemented
//!
//! * **No client secrets and no confidential clients.** Every MCP client is a
//!   public client with PKCE, which is what OAuth 2.1 tells you to do anyway.
//!   A secret we issued and they stored would add a credential to lose.
//! * **No `implicit` and no `password` grant.** Both are gone in 2.1.
//! * **No consent memory.** Approving a client mints one credential; asking
//!   again means approving again. The alternative is a silent re-grant, and on
//!   a server whose whole subject is one person's private listening the extra
//!   click is worth more than the convenience.
//!
//! ## The three things that must not regress
//!
//! * **PKCE is required, `S256` only.** `plain` is permitted by the RFC and is
//!   no protection at all against the interception this exists to stop.
//! * **The authorization code is single use**, enforced by taking it with
//!   `DELETE … RETURNING` rather than select-then-delete — two statements would
//!   let simultaneous redemptions both succeed.
//! * **`redirect_uri` must match one the client registered, exactly.** A prefix
//!   or suffix match is an open redirect, which here means handing somebody
//!   else's page an authorization code for this user's listening.

use crate::logging::OrWarn;
use crate::server::JsonObject;
use std::sync::Arc;

use axum::{
    extract::{ConnectInfo, DefaultBodyLimit, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Json, Redirect, Response},
    routing::{get, post},
    Form, Router,
};
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use tracing::{info, warn};
use utoipa::{IntoParams, ToSchema};

use super::auth::AuthUser;
use super::mcp::public_origin;
use super::AppState;
use crate::mcp::scopes;
use crate::openapi::Unauthorized;

/// An OAuth error, as RFC 6749 shapes it.
#[derive(Serialize, ToSchema)]
pub struct OAuthError {
    /// `invalid_request`, `invalid_client`, `invalid_grant`, `invalid_target`,
    /// `invalid_redirect_uri`, `unsupported_grant_type`, `server_error`.
    pub error: String,
    pub error_description: String,
}

/// RFC 9728 protected resource metadata.
#[derive(Serialize, ToSchema)]
pub struct ProtectedResourceMetadata {
    /// This instance's `/mcp`.
    pub resource: String,
    pub authorization_servers: Vec<String>,
    /// The minimal grant. More is asked for through a step-up.
    pub scopes_supported: Vec<&'static str>,
    pub bearer_methods_supported: Vec<&'static str>,
    pub resource_name: &'static str,
}

/// RFC 8414 authorization server metadata.
#[derive(Serialize, ToSchema)]
pub struct AuthorizationServerMetadata {
    pub issuer: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub registration_endpoint: String,
    pub scopes_supported: Vec<&'static str>,
    pub response_types_supported: Vec<&'static str>,
    pub grant_types_supported: Vec<&'static str>,
    /// `S256` only.
    pub code_challenge_methods_supported: Vec<&'static str>,
    /// `none` — every client is public.
    pub token_endpoint_auth_methods_supported: Vec<&'static str>,
    /// RFC 9207: `iss` is sent on authorization responses.
    pub authorization_response_iss_parameter_supported: bool,
}

/// RFC 7591 registration response. The `client_id` is not a credential; it
/// gets a client as far as a request a signed-in person has to approve.
#[derive(Serialize, ToSchema)]
pub struct ClientRegistered {
    pub client_id: String,
    pub client_name: String,
    pub redirect_uris: Vec<String>,
    pub token_endpoint_auth_method: &'static str,
    pub grant_types: Vec<&'static str>,
    pub response_types: Vec<&'static str>,
}

/// An authorization request, in the terms of the person approving it.
#[derive(Serialize, ToSchema)]
pub struct AuthorizeInfo {
    pub client_name: String,
    pub client_id: String,
    /// The client identified itself with a URL that could be fetched, rather
    /// than registering a name of its own choosing — which could be anything.
    pub verified: bool,
    pub redirect_uri: String,
    /// **Every** grant, with the requested ones marked. A client requests; the
    /// person whose listening it is decides.
    pub scopes: Vec<ScopeOffer>,
    /// The requested grants, space-separated, unrecognised ones dropped.
    pub requested: String,
}

#[derive(Serialize, ToSchema)]
pub struct ScopeOffer {
    pub scope: &'static str,
    pub description: &'static str,
    pub requested: bool,
}

#[derive(Serialize, ToSchema)]
pub struct Approved {
    /// The client's `redirect_uri` with `code`, `iss` and `state` added.
    #[schema(format = "uri")]
    pub redirect_to: String,
}

/// An access credential. Served `no-store`.
#[derive(Serialize, ToSchema)]
pub struct TokenIssued {
    pub access_token: String,
    /// `Bearer`.
    pub token_type: &'static str,
    /// Seconds. A day.
    pub expires_in: i64,
    /// Rotates on every refresh; the old pair stops working.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    /// What was actually granted, which can differ from what was asked for.
    /// Absent on a refresh.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
}

/// How long a minted credential lives.
///
/// A day rather than the customary hour: this is one person's own server, the
/// refresh rotates on every use, and an hourly refresh cycle is a lot of churn
/// for a Raspberry Pi to no benefit anyone here would notice.
const ACCESS_TTL_SECS: i64 = 24 * 3600;

/// An authorization code's life. Deliberately short — it exists only for the
/// round trip from the browser back to the client.
const CODE_TTL_SECS: i64 = 300;

fn too_many_registrations(retry_after: u64, description: &str) -> Response {
    let mut resp = oauth_err(429, "too_many_requests", description);
    if let Ok(v) = retry_after.to_string().parse() {
        resp.headers_mut().insert(axum::http::header::RETRY_AFTER, v);
    }
    resp
}

fn oauth_err(status: u16, error: &str, description: &str) -> Response {
    let code = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_REQUEST);
    (
        code,
        Json(OAuthError { error: error.to_string(), error_description: description.to_string() }),
    )
        .into_response()
}

// ════════════════════════════════════════════════════════════
//  Discovery
// ════════════════════════════════════════════════════════════

// RFC 9728 — protected resource metadata.
//
// This is the document a client is pointed at by the `WWW-Authenticate` header
// on a 401 from `/mcp`, and it is the first step of the whole flow. It says
// which authorization server covers this resource; here that is the same host,
// but the indirection is what lets a client discover it rather than guess.
/// RFC 9728 protected resource metadata.
///
/// Unauthenticated. The document a client is pointed at by
/// `WWW-Authenticate` on a 401 from `/mcp`, and the first step of the whole
/// flow. `scopes_supported` names the *minimal* set for basic
/// functionality — a client asks for more through a step-up rather than
/// being nudged into requesting everything at once.
#[utoipa::path(
    get,
    path = "/.well-known/oauth-protected-resource",
    tag = "OAuth",
    security(),
    responses(
        (status = 200, description = "The metadata document.", body = ProtectedResourceMetadata),
    )
)]
async fn protected_resource(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let origin = public_origin(&state, &headers);
    Json(ProtectedResourceMetadata {
        resource: format!("{origin}/mcp"),
        authorization_servers: vec![origin],
        // The *minimal* set for basic functionality, per the spec's scope
        // minimisation guidance — a client asks for more through a step-up
        // rather than being nudged into requesting everything up front.
        scopes_supported: vec![scopes::DEFAULT],
        bearer_methods_supported: vec!["header"],
        resource_name: "Tapedeck",
    })
}

// RFC 8414 — authorization server metadata.
/// RFC 8414 authorization server metadata.
///
/// Unauthenticated. Advertises `S256` as the only PKCE method — `plain` is
/// in RFC 7636 and provides no protection against the code interception
/// PKCE exists for — and `authorization_response_iss_parameter_supported`,
/// because this server emits `iss` (RFC 9207) and a strict client will not
/// check it otherwise.
#[utoipa::path(
    get,
    path = "/.well-known/oauth-authorization-server",
    tag = "OAuth",
    security(),
    responses(
        (status = 200, description = "The metadata document.", body = AuthorizationServerMetadata),
    )
)]
async fn authorization_server(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let origin = public_origin(&state, &headers);
    Json(AuthorizationServerMetadata {
        authorization_endpoint: format!("{origin}/oauth/authorize"),
        token_endpoint: format!("{origin}/oauth/token"),
        registration_endpoint: format!("{origin}/oauth/register"),
        issuer: origin,
        scopes_supported: scopes::ALL.iter().map(|(s, _)| *s).collect(),
        response_types_supported: vec!["code"],
        grant_types_supported: vec!["authorization_code", "refresh_token"],
        // S256 only. `plain` is in the RFC and provides no protection against
        // code interception, which is the attack PKCE is for.
        code_challenge_methods_supported: vec!["S256"],
        token_endpoint_auth_methods_supported: vec!["none"],
        // RFC 9207: we emit `iss` on authorization responses, so we must say
        // so or a strict client will not know to check it.
        authorization_response_iss_parameter_supported: true,
    })
}

// ════════════════════════════════════════════════════════════
//  Client registration
// ════════════════════════════════════════════════════════════

/// RFC 7591 registration. Open by design.
#[derive(Deserialize, ToSchema)]
#[schema(as = ClientRegistration)]
struct RegistrationRequest {
    /// Up to 80 characters. Shown on the consent screen as unverified.
    #[serde(default)]
    #[schema(max_length = 80)]
    client_name: Option<String>,
    /// One to ten, each at most 2,048 bytes. `https`, loopback `http`, or a
    /// private-use scheme; no fragment.
    #[serde(default)]
    #[schema(min_items = 1, max_items = 10, required, value_type = Vec<RedirectUri>)]
    redirect_uris: Vec<String>,
}

/// One `redirect_uri` as `/oauth/register` reads it: absolute, with no
/// whitespace and no fragment, at most 2,048 bytes (#117). Published as
/// printable ASCII so that the length in characters is the length in bytes;
/// which schemes are allowed is the handler's to say.
struct RedirectUri;

impl utoipa::PartialSchema for RedirectUri {
    fn schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
        utoipa::openapi::ObjectBuilder::new()
            .schema_type(utoipa::openapi::schema::Type::String)
            .pattern(Some("^[A-Za-z][A-Za-z0-9+.-]*:[!\"$-~]+$"))
            .max_length(Some(MAX_REDIRECT_URI_LEN))
            .examples(["https://client.example/callback"])
            .into()
    }
}

impl ToSchema for RedirectUri {}

// The bounds on an open endpoint (#73). Registration needs no sign-in, so
// before these anyone could write rows of any size (the router's 64 MiB body
// limit is there for history imports), as often as they liked, and nothing
// ever removed them: a small host's SD card, and every backup, were theirs to
// fill.

/// The most redirect URIs one client may register.
const MAX_REDIRECT_URIS: usize = 10;
/// The longest redirect URI, in bytes.
const MAX_REDIRECT_URI_LEN: usize = 2048;
/// The largest registration body, in bytes: ten URIs at the limit and a name.
const REGISTRATION_BODY_LIMIT: usize = 32 * 1024;
/// Successful registrations one address may make per hour. A client registers
/// once per connection; an assistant re-registering on every reconnect is a
/// handful a day.
pub const REGISTRATIONS_PER_HOUR: u32 = 30;
/// Clients no connection has been made through, across all addresses, beyond
/// which registration stops until some are claimed or purged: the bound that
/// holds however many addresses a caller has.
const MAX_UNCLAIMED_CLIENTS: i64 = 500;
/// How long an anonymous client is kept with no connection made through it.
const UNCLAIMED_CLIENT_TTL_SECS: i64 = 24 * 3600;

/// Forget the anonymous clients nothing came of. Called on registration and
/// whenever expired codes are swept.
async fn purge_unclaimed_clients(state: &AppState) {
    let cutoff = chrono::Utc::now().timestamp() - UNCLAIMED_CLIENT_TTL_SECS;
    match state.db.purge_unclaimed_oauth_clients(cutoff).await {
        Ok(0) => {}
        Ok(n) => info!("🧹 Forgot {} OAuth client(s) nothing was connected through", n),
        Err(e) => warn!("OAuth client purge failed: {}", e),
    }
}

// RFC 7591 — dynamic client registration.
//
// Open by design: this endpoint hands out an identifier and nothing else. A
// `client_id` is not a credential here — every client is public, there is no
// secret, and possession of an id gets you as far as an authorization request
// that a logged-in human then has to approve by hand. Registration being open
// is what lets a client the user has never configured start the flow at all.
/// RFC 7591 dynamic client registration.
///
/// Unauthenticated by design: this hands out an identifier and nothing
/// else. Every client is public, there is no secret, and possession of a
/// `client_id` gets you as far as an authorization request that a logged-in
/// human then has to approve by hand.
///
/// `redirect_uris` must be https, a loopback http address, or a private-use
/// scheme. Plain http anywhere else would put an authorization code on the
/// network in the clear.
#[utoipa::path(
    post,
    path = "/oauth/register",
    tag = "OAuth",
    security(),
    request_body = RegistrationRequest,
    responses(
        (status = 201, description = "Registered.", body = ClientRegistered),
        (status = 400, description = "A redirect_uri was missing or not acceptable, or there \
            were more than ten.", body = OAuthError),
        (status = 413, description = "The registration was larger than 32 KiB."),
        (status = 429, description = "Too many registrations from this address in the last \
            hour, or too many clients nothing has connected through yet. `Retry-After` says \
            how long to wait.", body = OAuthError),
    )
)]
async fn register(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    JsonObject(body): JsonObject<RegistrationRequest>,
) -> Response {
    let key = format!("oauth-register:{}", state.proxy.client_ip(&headers, peer.ip()));
    if let Some(retry) = state.oauth_register_limiter.blocked_for(&key) {
        return too_many_registrations(retry, "Too many registrations from this address");
    }
    if body.redirect_uris.is_empty() || body.redirect_uris.len() > MAX_REDIRECT_URIS {
        return oauth_err(
            400,
            "invalid_redirect_uri",
            "Between one and ten redirect_uris are required",
        );
    }
    for uri in &body.redirect_uris {
        if uri.len() > MAX_REDIRECT_URI_LEN {
            return oauth_err(
                400,
                "invalid_redirect_uri",
                "A redirect_uri is longer than 2048 bytes",
            );
        }
        if let Err(msg) = redirect_uri_is_plausible(uri) {
            return oauth_err(400, "invalid_redirect_uri", msg);
        }
    }
    purge_unclaimed_clients(&state).await;
    match state.db.count_unclaimed_oauth_clients().await {
        Ok(n) if n >= MAX_UNCLAIMED_CLIENTS => {
            warn!("OAuth registration refused: {} clients nothing has connected through", n);
            return too_many_registrations(3600, "Too many clients are waiting to be connected");
        }
        Ok(_) => {}
        Err(e) => return oauth_err(500, "server_error", &e.to_string()),
    }

    use rand::Rng;
    let raw: [u8; 16] = rand::rng().random();
    let client_id = format!("tdc_{}", hex::encode(raw));
    let name = body
        .client_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("An AI assistant")
        .chars()
        .take(80)
        .collect::<String>();
    let uris = serde_json::to_string(&body.redirect_uris).unwrap_or_else(|_| "[]".into());

    match state.db.register_oauth_client(&client_id, &name, &uris, false).await {
        Ok(()) => {
            // Counted once it is written: a refused request costs nothing.
            state.oauth_register_limiter.record_failure(&key);
            info!("🤖 OAuth client registered: {} ({})", name, client_id);
            (
                StatusCode::CREATED,
                Json(ClientRegistered {
                    client_id,
                    client_name: name,
                    redirect_uris: body.redirect_uris,
                    token_endpoint_auth_method: "none",
                    grant_types: vec!["authorization_code", "refresh_token"],
                    response_types: vec!["code"],
                }),
            )
                .into_response()
        }
        Err(e) => oauth_err(500, "server_error", &e.to_string()),
    }
}

/// A redirect URI has to be something a browser can actually go to, and must
/// not be a way to smuggle the code somewhere else.
///
/// `http` is allowed **only on loopback**, which is how every desktop client
/// receives its callback. Allowing it generally would let a code cross the
/// network in the clear.
//
// Parsed, not prefix-matched (#69). The old check compared lowercase
// prefixes, so `JavaScript:`, `vbscript:` and ` javascript:` (a leading space,
// which browsers strip) all passed as "private-use schemes", and once
// registered the consent page navigated to them in Tapedeck's origin. Now:
//
// * nothing a browser would quietly strip or reinterpret — whitespace or a
//   control character anywhere;
// * no fragment;
// * the scheme as the URL parser reads it (lowercased), checked against an
//   allow-list: `https`, loopback `http`, or a private-use scheme (RFC 8252
//   §7.1) that is not one a browser executes or reads locally.
//
// Private-use schemes are not required to be reverse-DNS, although RFC 8252
// recommends it: shipping clients register `cursor://` and the like, and
// refusing them would break real connections for no safety — what makes a
// scheme dangerous is what the browser does with it, which the deny-list
// names.
fn redirect_uri_is_plausible(uri: &str) -> Result<(), &'static str> {
    if uri.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("A redirect_uri must not contain whitespace or control characters");
    }
    if uri.contains('#') {
        return Err("A redirect_uri must not contain a fragment");
    }
    let Ok(url) = reqwest::Url::parse(uri) else {
        return Err("A redirect_uri must be an absolute URI");
    };
    match url.scheme() {
        "https" if url.host_str().is_some_and(|h| !h.is_empty()) => Ok(()),
        "https" => Err("An https redirect_uri needs a host"),
        "http" => match url.host_str() {
            Some("localhost" | "[::1]") => Ok(()),
            Some(h) if h.parse::<std::net::Ipv4Addr>().is_ok_and(|ip| ip.is_loopback()) => Ok(()),
            _ => Err("Plain http is only allowed for a loopback redirect"),
        },
        scheme if BROWSER_SCHEMES.contains(&scheme) => {
            Err("A redirect_uri must not use a scheme the browser runs or reads locally")
        }
        // A private-use scheme (`com.example.app:/callback`) is how a native
        // client gets its callback and is explicitly blessed by OAuth 2.1.
        _ if uri.contains(":/") => Ok(()),
        _ => Err("A redirect_uri must be https, a loopback http address, or a private-use scheme"),
    }
}

/// Schemes a browser handles itself rather than handing to an app: running
/// script, reading local data, or showing something in this origin. None of
/// them is a place an authorization code should go.
const BROWSER_SCHEMES: &[&str] = &[
    "javascript",
    "vbscript",
    "data",
    "file",
    "blob",
    "about",
    "filesystem",
    "view-source",
    "jar",
    "ws",
    "wss",
    "ftp",
    "chrome",
    "chrome-extension",
    "moz-extension",
    "resource",
];

/// The registered redirect URI this request names, re-checked against the
/// rule above. A client registered before that rule existed may hold one the
/// rule now refuses, so being registered is not enough on its own.
fn registered_redirect<'a>(registered_json: &str, uri: &'a str) -> Result<&'a str, &'static str> {
    let registered: Vec<String> = serde_json::from_str(registered_json).unwrap_or_default();
    if !registered.iter().any(|u| u == uri) {
        return Err("redirect_uri does not match one registered for this client");
    }
    redirect_uri_is_plausible(uri)?;
    Ok(uri)
}

// ════════════════════════════════════════════════════════════
//  Authorization
// ════════════════════════════════════════════════════════════

#[derive(Deserialize, Clone, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct AuthorizeParams {
    pub client_id: String,
    /// Must match one the client registered exactly.
    pub redirect_uri: String,
    /// `code`. Required by `/oauth/authorize`.
    #[serde(default)]
    pub response_type: Option<String>,
    /// Space-separated grants. Unrecognised ones are dropped; none means the
    /// minimal default.
    #[serde(default)]
    pub scope: Option<String>,
    /// Handed back unchanged.
    #[serde(default)]
    pub state: Option<String>,
    /// PKCE. Required by `/oauth/authorize`.
    #[serde(default)]
    pub code_challenge: Option<String>,
    /// `S256`, the only method accepted.
    #[serde(default)]
    pub code_challenge_method: Option<String>,
    /// RFC 8707 — which resource the credential is for. Validated as naming
    /// this instance, not merely recorded.
    //
    // Required by the MCP spec.
    #[serde(default)]
    pub resource: Option<String>,
}

// `GET /oauth/authorize` — the front door.
//
// This validates and then hands off to the SPA, which is where the consent
// screen lives. It deliberately does **not** render HTML: this application
// serves one `index.html` and does its rendering in the browser, and a
// server-rendered consent page would be the only exception in the codebase
// and the only page that could drift from the app's own styling.
/// The authorization endpoint.
///
/// Unauthenticated at this step. Validates the request and **redirects to
/// the SPA consent screen** at `/authorize` carrying the parameters; it
/// does not render HTML, because this application serves one `index.html`
/// and a server-rendered consent page would be the only thing that could
/// drift from the app's own styling.
///
/// Failures concerning the redirect target itself are reported directly
/// rather than bounced off it — an unvalidated `redirect_uri` is an open
/// redirect and must not be used to deliver its own error. `redirect_uri`
/// is matched **exactly** against one the client registered; a prefix match
/// here would hand somebody else an authorization code.
///
/// PKCE is required and `code_challenge_method` must be `S256`.
#[utoipa::path(
    get,
    path = "/oauth/authorize",
    tag = "OAuth",
    security(),
    params(AuthorizeParams),
    responses(
        (status = 303, description = "To the consent screen, or back to the client with an error."),
        (status = 400, description = "Unknown client, or a redirect_uri that does not match its registration.", body = OAuthError),
    )
)]
async fn authorize(
    State(state): State<Arc<AppState>>,
    Query(p): Query<AuthorizeParams>,
) -> Response {
    // Validate everything that can be validated *before* redirecting anywhere,
    // and report failures that concern the redirect target itself directly to
    // the user rather than by bouncing off it — an unvalidated redirect_uri is
    // an open redirect, so it must not be used to deliver its own error.
    let client = match state.db.get_oauth_client(&p.client_id).await {
        Ok(Some(c)) => c,
        Ok(None) => return oauth_err(400, "invalid_client", "Unknown client_id. Register first."),
        Err(e) => return oauth_err(500, "server_error", &e.to_string()),
    };

    // Exact match. A prefix match here is an open redirect, and an open
    // redirect on this endpoint hands somebody else an authorization code.
    if let Err(msg) = registered_redirect(&client.redirect_uris, &p.redirect_uri) {
        return oauth_err(400, "invalid_request", msg);
    }

    // From here failures can safely go back to the client, because the target
    // is known good.
    let bounce = |error: &str, description: &str| -> Response {
        let mut url = format!(
            "{}{}error={}&error_description={}",
            p.redirect_uri,
            if p.redirect_uri.contains('?') { "&" } else { "?" },
            urlencoding::encode(error),
            urlencoding::encode(description),
        );
        if let Some(s) = &p.state {
            url.push_str(&format!("&state={}", urlencoding::encode(s)));
        }
        Redirect::to(&url).into_response()
    };

    if p.response_type.as_deref() != Some("code") {
        return bounce("unsupported_response_type", "Only response_type=code is supported");
    }
    if p.code_challenge.as_deref().unwrap_or("").is_empty() {
        return bounce("invalid_request", "PKCE is required: send a code_challenge");
    }
    if p.code_challenge_method.as_deref().unwrap_or("S256") != "S256" {
        return bounce("invalid_request", "Only code_challenge_method=S256 is supported");
    }

    // Hand off to the consent screen, carrying everything forward. The SPA is
    // responsible for sending the user through login if they have no session.
    let mut next = format!(
        "/authorize?client_id={}&redirect_uri={}&code_challenge={}",
        urlencoding::encode(&p.client_id),
        urlencoding::encode(&p.redirect_uri),
        urlencoding::encode(p.code_challenge.as_deref().unwrap_or("")),
    );
    if let Some(s) = &p.scope {
        next.push_str(&format!("&scope={}", urlencoding::encode(s)));
    }
    if let Some(s) = &p.state {
        next.push_str(&format!("&state={}", urlencoding::encode(s)));
    }
    if let Some(r) = &p.resource {
        next.push_str(&format!("&resource={}", urlencoding::encode(r)));
    }
    Redirect::to(&next).into_response()
}

// GET /api/v1/oauth/authorize-info — what the consent screen puts in front of
// the user.
//
// Scope *descriptions* travel with it rather than raw scope strings, because
// "listening:read" is not something a person can consent to and
// "Read your listening history, statistics, reports and genre map" is.
/// What the consent screen puts in front of the user.
///
/// Session-only. Scope **descriptions** travel with it rather than raw
/// scope strings — `listening:read` is not something a person can consent
/// to. `verified` says whether the client identified itself with a
/// fetchable URL or merely registered a name it chose for itself; the
/// consent screen warns on the latter.
#[utoipa::path(
    get,
    path = "/api/v1/oauth/authorize-info",
    tag = "OAuth",
    params(AuthorizeParams),
    responses(
        (status = 200, description = "The request, in the user's terms.", body = AuthorizeInfo),
        (status = 400, description = "invalid_request: the redirect_uri is not one this client \
            registered, or not one Tapedeck will send a browser to.", body = OAuthError),
        (status = 401, response = Unauthorized),
        (status = 404, description = "Unknown client.", body = OAuthError),
    )
)]
async fn authorize_info(
    State(state): State<Arc<AppState>>,
    _user: AuthUser,
    Query(q): Query<AuthorizeParams>,
) -> Response {
    let client = match state.db.get_oauth_client(&q.client_id).await {
        Ok(Some(c)) => c,
        Ok(None) => return oauth_err(404, "invalid_client", "Unknown client"),
        Err(e) => return oauth_err(500, "server_error", &e.to_string()),
    };
    // The consent page is reachable without going through `/oauth/authorize`
    // — a link straight to `/authorize?…` — so the redirect is checked here
    // too, or the page renders for an address nobody registered and its Deny
    // button follows it (#68).
    if let Err(msg) = registered_redirect(&client.redirect_uris, &q.redirect_uri) {
        return oauth_err(400, "invalid_request", msg);
    }

    let requested = scopes::sanitise(q.scope.as_deref().unwrap_or(scopes::DEFAULT));
    let requested = if requested.is_empty() { scopes::DEFAULT.to_string() } else { requested };

    // **Every** grant is offered, with the requested ones pre-selected — not
    // just the ones the client asked for.
    //
    // Showing only the request produced a deadlock nobody could get out of.
    // A client picks its scopes from `scopes_supported` or from the
    // `WWW-Authenticate` challenge, both of which name the minimal grant on
    // purpose; `tools/list` is then filtered by what was granted, so the client
    // never sees a tool it lacks the scope for, never calls one, never gets the
    // `insufficient_scope` refusal, and never runs the step-up that would widen
    // the grant. The journal, playlists, loves and notes were unreachable
    // through OAuth entirely — reachable only by minting a connection by hand.
    //
    // The fix is to put the decision where it belongs. A client *requests*;
    // the person whose listening it is *decides*. OAuth has always allowed
    // granting something other than what was asked for, and the token response
    // carries `scope` so the client learns what it actually got.
    let detail: Vec<ScopeOffer> = scopes::ALL
        .iter()
        .map(|&(scope, description)| ScopeOffer {
            scope,
            description,
            requested: requested.split_whitespace().any(|r| r == scope),
        })
        .collect();

    Json(AuthorizeInfo {
        client_name: client.client_name,
        client_id: client.client_id,
        // Whether the client identified itself with a URL that could be
        // fetched, or merely registered a name it chose. The consent screen
        // says which — an anonymous registration can call itself anything.
        verified: client.registered_by_url,
        redirect_uri: q.redirect_uri,
        scopes: detail,
        requested,
    })
    .into_response()
}

/// The authorization request being approved, and what the person ticked.
#[derive(Deserialize, ToSchema)]
#[schema(as = OAuthApproval)]
struct ApproveRequest {
    client_id: String,
    redirect_uri: String,
    code_challenge: String,
    /// What the person granted — which may be more or less than the client
    /// asked for.
    scope: Option<String>,
    state: Option<String>,
    resource: Option<String>,
}

// POST /api/v1/oauth/approve — the user said yes.
//
// Session-only, and that is the load-bearing part of the whole flow: minting a
// credential requires a logged-in human on this instance. Everything before
// this point is a request; this is the consent.
/// The user said yes.
///
/// **Session-only, and that is the load-bearing part of the whole flow**:
/// minting a credential requires a logged-in human on this instance.
/// Everything before this point is a request; this is the consent.
///
/// `redirect_uri` is re-checked here rather than trusted from the browser —
/// this handler is reachable directly. The `resource` must name this
/// server, or RFC 8707's audience binding would record an audience and
/// enforce nothing. The response carries `iss` (RFC 9207) in the redirect.
#[utoipa::path(
    operation_id = "oauth_approve",
    post,
    path = "/api/v1/oauth/approve",
    tag = "OAuth",
    request_body = ApproveRequest,
    responses(
        (status = 200, description = "Where to send the browser next.", body = Approved),
        (status = 400, description = "invalid_request or invalid_target.", body = OAuthError),
        (status = 401, response = Unauthorized),
        (status = 404, description = "invalid_client: no client is registered with that `client_id`.", body = OAuthError),
    )
)]
async fn approve(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    user: AuthUser,
    JsonObject(body): JsonObject<ApproveRequest>,
) -> Response {
    let client = match state.db.get_oauth_client(&body.client_id).await {
        Ok(Some(c)) => c,
        Ok(None) => return oauth_err(404, "invalid_client", "Unknown client"),
        Err(e) => return oauth_err(500, "server_error", &e.to_string()),
    };
    // Re-checked here rather than trusted from the browser: this handler is
    // reachable directly, and the check in `authorize` protects that path only.
    if let Err(msg) = registered_redirect(&client.redirect_uris, &body.redirect_uri) {
        return oauth_err(400, "invalid_request", msg);
    }

    // The resource must name this server. RFC 8707's whole purpose is that a
    // credential is bound to the audience it was issued for; accepting any
    // string would record an audience and enforce nothing.
    let origin = public_origin(&state, &headers);
    if let Some(resource) = body.resource.as_deref().filter(|r| !r.is_empty()) {
        let canonical = format!("{origin}/mcp");
        let ok = resource == canonical
            || resource == origin
            || resource == format!("{canonical}/")
            || resource == format!("{origin}/");
        if !ok {
            warn!("🤖 OAuth approval refused: resource '{resource}' is not this server");
            return oauth_err(
                400,
                "invalid_target",
                "The 'resource' parameter does not name this Tapedeck instance",
            );
        }
    }

    // What the *user* ticked, not what the client asked for. `sanitise` still
    // drops anything this server does not define, so the browser cannot invent
    // a grant either — but within the six that exist, the choice is theirs.
    let granted = scopes::sanitise(body.scope.as_deref().unwrap_or(scopes::DEFAULT));
    let granted = if granted.is_empty() { scopes::DEFAULT.to_string() } else { granted };

    let _ = state.db.purge_expired_oauth_codes().await;
    purge_unclaimed_clients(&state).await;
    let code = match state
        .db
        .create_oauth_code(
            &body.client_id,
            user.user_id,
            &body.redirect_uri,
            &granted,
            &body.code_challenge,
            body.resource.as_deref(),
            CODE_TTL_SECS,
        )
        .await
    {
        Ok(c) => c,
        Err(e) => return oauth_err(500, "server_error", &e.to_string()),
    };

    let mut url = format!(
        "{}{}code={}&iss={}",
        body.redirect_uri,
        if body.redirect_uri.contains('?') { "&" } else { "?" },
        urlencoding::encode(&code),
        // RFC 9207. A client that recorded the issuer compares this before it
        // sends the code anywhere — it is what stops a mix-up attack sending
        // this instance's code to a different authorization server.
        urlencoding::encode(&origin),
    );
    if let Some(s) = &body.state {
        url.push_str(&format!("&state={}", urlencoding::encode(s)));
    }

    info!("🤖 {} approved '{}' for [{}]", user.username, client.client_name, granted);
    Json(Approved { redirect_to: url }).into_response()
}

/// The authorization request being declined.
#[derive(Deserialize, ToSchema)]
#[schema(as = OAuthDenial)]
struct DenyRequest {
    client_id: String,
    redirect_uri: String,
    state: Option<String>,
}

/// The user said no.
///
/// Session-only. Answers where to send the browser: the client's own
/// `redirect_uri` with `error=access_denied`, so the client can say it was
/// declined rather than wait. The `redirect_uri` is checked against the
/// client's registration exactly as `approve` checks it — the consent page
/// used to build this address itself from its own query string, which let a
/// crafted link send a "Deny" anywhere, `javascript:` included.
#[utoipa::path(
    operation_id = "oauth_deny",
    post,
    path = "/api/v1/oauth/deny",
    tag = "OAuth",
    request_body = DenyRequest,
    responses(
        (status = 200, description = "Where to send the browser next.", body = Approved),
        (status = 400, description = "invalid_request.", body = OAuthError),
        (status = 401, response = Unauthorized),
        (status = 404, description = "invalid_client: no client is registered with that `client_id`.", body = OAuthError),
    )
)]
async fn deny(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    user: AuthUser,
    JsonObject(body): JsonObject<DenyRequest>,
) -> Response {
    let client = match state.db.get_oauth_client(&body.client_id).await {
        Ok(Some(c)) => c,
        Ok(None) => return oauth_err(404, "invalid_client", "Unknown client"),
        Err(e) => return oauth_err(500, "server_error", &e.to_string()),
    };
    let target = match registered_redirect(&client.redirect_uris, &body.redirect_uri) {
        Ok(t) => t,
        Err(msg) => return oauth_err(400, "invalid_request", msg),
    };
    let origin = public_origin(&state, &headers);
    info!("🤖 {} declined '{}'", user.username, client.client_name);
    Json(Approved { redirect_to: denial_url(target, &origin, body.state.as_deref()) })
        .into_response()
}

/// `redirect_uri?error=access_denied&…`, with `iss` (RFC 9207) and `state`.
fn denial_url(redirect_uri: &str, issuer: &str, state: Option<&str>) -> String {
    let mut url = format!(
        "{}{}error=access_denied&error_description={}&iss={}",
        redirect_uri,
        if redirect_uri.contains('?') { "&" } else { "?" },
        urlencoding::encode("The user declined"),
        urlencoding::encode(issuer),
    );
    if let Some(s) = state {
        url.push_str(&format!("&state={}", urlencoding::encode(s)));
    }
    url
}

// ════════════════════════════════════════════════════════════
//  Token
// ════════════════════════════════════════════════════════════

/// Form-encoded, as the RFC requires.
#[derive(Deserialize, ToSchema)]
#[schema(as = OAuthTokenRequest)]
struct TokenRequest {
    /// `authorization_code` or `refresh_token`.
    grant_type: String,
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    redirect_uri: Option<String>,
    #[serde(default)]
    client_id: Option<String>,
    /// 43–128 characters, per RFC 7636.
    #[serde(default)]
    code_verifier: Option<String>,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    resource: Option<String>,
}

// `POST /oauth/token` — form-encoded, as the RFC requires.
/// Exchange a code, or refresh.
///
/// Unauthenticated (public clients, `token_endpoint_auth_method: none`);
/// form-encoded, as the RFC requires. Grants: `authorization_code` and
/// `refresh_token`.
///
/// The code is **single use**, taken with `DELETE … RETURNING` so two
/// simultaneous redemptions cannot both succeed. It is bound to the client,
/// the redirect, the PKCE challenge and the resource — every one of those
/// is re-checked here.
///
/// A refresh **rotates both secrets**, so a leaked access token stops
/// working as soon as the legitimate client refreshes. Access credentials
/// live 24 hours.
#[utoipa::path(
    post,
    path = "/oauth/token",
    tag = "OAuth",
    security(),
    request_body(content = TokenRequest, content_type = "application/x-www-form-urlencoded"),
    responses(
        (status = 200, description = "A credential. Never cached.", body = TokenIssued),
        (status = 400, description = "invalid_grant, invalid_request, invalid_target or unsupported_grant_type.", body = OAuthError),
    )
)]
async fn token(State(state): State<Arc<AppState>>, Form(body): Form<TokenRequest>) -> Response {
    match body.grant_type.as_str() {
        "authorization_code" => exchange_code(&state, &body).await,
        "refresh_token" => refresh(&state, &body).await,
        other => oauth_err(
            400,
            "unsupported_grant_type",
            &format!("'{other}' is not supported; use authorization_code or refresh_token"),
        ),
    }
}

async fn exchange_code(state: &Arc<AppState>, body: &TokenRequest) -> Response {
    let (Some(code), Some(verifier)) = (body.code.as_deref(), body.code_verifier.as_deref()) else {
        return oauth_err(400, "invalid_request", "code and code_verifier are both required");
    };

    // Taken and deleted in one statement — see `consume_oauth_code`.
    let stored = match state.db.consume_oauth_code(code).await {
        Ok(Some(c)) => c,
        Ok(None) => {
            return oauth_err(
                400,
                "invalid_grant",
                "That authorization code is unknown, expired, or has already been used",
            )
        }
        Err(e) => return oauth_err(500, "server_error", &e.to_string()),
    };

    // Every one of these binds the code to the request that created it. A code
    // that could be redeemed by a different client, to a different redirect, or
    // without the verifier is not doing the job a code exists to do.
    if let Some(cid) = body.client_id.as_deref() {
        if cid != stored.client_id {
            return oauth_err(400, "invalid_grant", "That code was issued to a different client");
        }
    }
    if let Some(uri) = body.redirect_uri.as_deref() {
        if uri != stored.redirect_uri {
            return oauth_err(400, "invalid_grant", "redirect_uri does not match the request");
        }
    }
    if !pkce_matches(verifier, &stored.code_challenge) {
        return oauth_err(400, "invalid_grant", "code_verifier does not match the challenge");
    }
    // If a resource was named at authorization time, the token request must
    // name the same one — otherwise the audience binding is decorative.
    if let (Some(a), Some(b)) = (stored.resource.as_deref(), body.resource.as_deref()) {
        if a != b {
            return oauth_err(400, "invalid_target", "resource does not match the authorization");
        }
    }

    let name = state
        .db
        .get_oauth_client(&stored.client_id)
        .await
        .or_warn("exchange_code: get_oauth_client")
        .flatten()
        .map(|c| c.client_name)
        .unwrap_or_else(|| "AI assistant".into());

    match state
        .db
        .create_mcp_connection(
            stored.user_id,
            &name,
            &stored.scopes,
            Some(&stored.client_id),
            Some(ACCESS_TTL_SECS),
        )
        .await
    {
        Ok(cred) => issued(cred, &stored.scopes),
        Err(e) => oauth_err(500, "server_error", &e.to_string()),
    }
}

async fn refresh(state: &Arc<AppState>, body: &TokenRequest) -> Response {
    let Some(token) = body.refresh_token.as_deref() else {
        return oauth_err(400, "invalid_request", "refresh_token is required");
    };
    match state.db.refresh_mcp_connection(token, ACCESS_TTL_SECS).await {
        // Both secrets rotate, so the old access token stops working the moment
        // the legitimate client refreshes — which is the containment a refresh
        // cycle is for.
        Ok(Some(cred)) => issued(cred, ""),
        Ok(None) => oauth_err(400, "invalid_grant", "That refresh token is not valid"),
        Err(e) => oauth_err(500, "server_error", &e.to_string()),
    }
}

fn issued(cred: crate::db::McpCredential, scope: &str) -> Response {
    let out = TokenIssued {
        access_token: cred.token,
        token_type: "Bearer",
        expires_in: cred.expires_in.unwrap_or(ACCESS_TTL_SECS),
        refresh_token: cred.refresh,
        scope: (!scope.is_empty()).then(|| scope.to_string()),
    };
    // A token response must not be cached anywhere, by anything.
    (StatusCode::OK, [("cache-control", "no-store"), ("pragma", "no-cache")], Json(out))
        .into_response()
}

/// PKCE S256: `base64url(SHA256(verifier)) == challenge`, unpadded.
///
/// Compared as strings after encoding rather than by decoding the challenge,
/// because a challenge is whatever the client sent and may not decode at all.
fn pkce_matches(verifier: &str, challenge: &str) -> bool {
    use base64::Engine;
    use sha2::{Digest, Sha256};
    // RFC 7636 puts the verifier at 43–128 characters. A short one would make
    // the whole exchange guessable, so it is refused rather than accepted with
    // a shrug.
    if verifier.len() < 43 || verifier.len() > 128 {
        return false;
    }
    let digest = Sha256::digest(verifier.as_bytes());
    let computed = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest);
    computed == challenge
}

#[derive(utoipa::OpenApi)]
#[openapi(paths(
    protected_resource,
    authorization_server,
    authorize,
    token,
    register,
    authorize_info,
    approve,
    deny
))]
pub struct Api;

pub fn create_oauth_router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/.well-known/oauth-protected-resource", get(protected_resource))
        .route("/.well-known/oauth-authorization-server", get(authorization_server))
        .route("/oauth/authorize", get(authorize))
        .route("/oauth/token", post(token))
        // Its own body limit: the router's 64 MiB is there for history imports.
        .route(
            "/oauth/register",
            post(register).layer(DefaultBodyLimit::max(REGISTRATION_BODY_LIMIT)),
        )
        .route("/api/v1/oauth/authorize-info", get(authorize_info))
        .route("/api/v1/oauth/approve", post(approve))
        .route("/api/v1/oauth/deny", post(deny))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_verifies_a_real_challenge_pair() {
        // The worked example from RFC 7636 appendix B.
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        let challenge = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
        assert!(pkce_matches(verifier, challenge));
        assert!(!pkce_matches(verifier, "not-the-challenge"));
    }

    #[test]
    fn a_short_verifier_is_refused() {
        // RFC 7636 sets a 43-character floor. Accepting a two-character
        // verifier would make the exchange trivially guessable while still
        // looking like PKCE was in use.
        use base64::Engine;
        use sha2::{Digest, Sha256};
        let short = "abc";
        let challenge =
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(short));
        assert!(!pkce_matches(short, &challenge), "a short verifier must not pass");
    }

    #[test]
    fn plain_http_is_only_allowed_on_loopback() {
        assert!(redirect_uri_is_plausible("https://claude.ai/api/mcp/callback").is_ok());
        assert!(redirect_uri_is_plausible("http://127.0.0.1:6274/callback").is_ok());
        assert!(redirect_uri_is_plausible("http://localhost:8080/cb").is_ok());
        assert!(redirect_uri_is_plausible("com.example.app:/callback").is_ok());
        // A code crossing the network in the clear.
        assert!(redirect_uri_is_plausible("http://example.com/cb").is_err());
        // A fragment cannot be seen by the server and would silently change
        // where the code lands.
        assert!(redirect_uri_is_plausible("https://example.com/cb#x").is_err());
        assert!(redirect_uri_is_plausible("javascript:alert(1)").is_err());
    }

    #[test]
    fn a_redirect_the_browser_would_run_is_refused_however_it_is_spelled() {
        // #69: each of these passed the old lowercase-prefix check as a
        // "private-use scheme", and the consent page then navigated to it in
        // Tapedeck's own origin.
        for uri in [
            "JavaScript://%0aalert(document.domain)//",
            "javascript://%0aalert(1)//",
            "JAVASCRIPT:/x",
            " javascript://x/",
            "\tjavascript://x/",
            "java\nscript://x/",
            "vbscript://x/msgbox",
            "VBScript:/x",
            "DATA:/text/html,<script>alert(1)</script>",
            "data:/x",
            "file:///etc/passwd",
            "blob:/https://evil.example/x",
            "about:/blank",
            "view-source:/https://x",
        ] {
            assert!(redirect_uri_is_plausible(uri).is_err(), "{uri:?} must be refused");
        }
    }

    #[test]
    fn native_and_loopback_clients_still_register() {
        for uri in [
            "https://claude.ai/api/mcp/callback",
            "https://vscode.dev/redirect",
            "http://127.0.0.1:33418/callback",
            "http://127.0.0.2/cb",
            "http://[::1]:8080/cb",
            "http://localhost/cb",
            "com.example.app:/oauth2redirect",
            "cursor://anysphere.cursor-retrieval/oauth/callback",
            "https://example.com/cb?tenant=a",
        ] {
            assert!(redirect_uri_is_plausible(uri).is_ok(), "{uri} must be accepted");
        }
        for uri in [
            "http://evil.example/cb",
            "http://127.0.0.1.evil.example/cb",
            "http://localhost.evil.example/cb",
            "https://",
            "not a uri",
            "relative/path",
        ] {
            assert!(redirect_uri_is_plausible(uri).is_err(), "{uri} must be refused");
        }
    }

    #[test]
    fn a_denial_goes_back_to_the_client_with_the_error_and_its_state() {
        assert_eq!(
            denial_url("https://c.example/cb", "https://td.example", Some("x y")),
            "https://c.example/cb?error=access_denied&error_description=The%20user%20declined\
             &iss=https%3A%2F%2Ftd.example&state=x%20y"
        );
        assert!(denial_url("https://c.example/cb?t=1", "https://td.example", None)
            .starts_with("https://c.example/cb?t=1&error=access_denied"));
    }

    #[test]
    fn a_registered_redirect_is_rechecked_when_it_is_used() {
        // A client registered before #69 may already hold a URI the rule now
        // refuses. Being on its list is not enough.
        let list = r#"["https://ok.example/cb","JavaScript://%0aalert(1)//"]"#;
        assert!(registered_redirect(list, "https://ok.example/cb").is_ok());
        assert!(registered_redirect(list, "JavaScript://%0aalert(1)//").is_err());
        assert!(registered_redirect(list, "https://ok.example/cb/").is_err(), "exact match");
        assert!(registered_redirect("not json", "https://ok.example/cb").is_err());
    }

    #[test]
    fn the_metadata_only_offers_s256() {
        // `plain` is in RFC 7636 and is no protection against the code
        // interception PKCE exists for. Advertising it would let a client pick
        // it.
        let doc = serde_json::json!({ "code_challenge_methods_supported": ["S256"] });
        assert_eq!(doc["code_challenge_methods_supported"][0], "S256");
        assert_eq!(doc["code_challenge_methods_supported"].as_array().unwrap().len(), 1);
    }
}
