//! The MCP endpoint and the screens that manage it.
//!
//! `POST /mcp` is the whole protocol surface. Everything under
//! `/api/v1/mcp/…` is the user's own view of it: which connections exist, what
//! each was granted, what they have been doing, and how to revoke one.

use crate::server::JsonObject;
use std::sync::Arc;

use axum::{
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Json, Response},
    routing::{get, post},
    Router,
};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};
use utoipa::ToSchema;

use super::auth::AuthUser;
use super::models::ErrorResponse;
use super::AppState;
use crate::db::{McpAuditRow, McpConnectionRecord};
use crate::mcp::{dispatch, protocol, scopes};
use crate::openapi::Unauthorized;

/// A JSON-RPC 2.0 request. One message per POST; a batch is refused.
#[derive(ToSchema)]
#[allow(dead_code)] // describes a body parsed by `protocol::parse`
pub struct JsonRpcRequest {
    /// `2.0`, exactly. Anything else is `400` with `-32600`.
    #[schema(example = "2.0", pattern = "^2\\.0$")]
    pub jsonrpc: String,
    /// A string or an integer. Absent for a notification, which is answered
    /// `202`. Any other JSON (an array, an object, a fraction) is `400` with
    /// `-32600`.
    #[schema(value_type = Option<JsonRpcId>)]
    pub id: Option<serde_json::Value>,
    #[schema(example = "tools/call")]
    pub method: String,
    pub params: Option<serde_json::Map<String, serde_json::Value>>,
}

/// A JSON-RPC id: a string or an integer. MCP rules out `null` on a request,
/// and an id of any other JSON type is refused rather than echoed back.
//
// Documented as its own schema so both the request and the response point at
// one definition. Until 2026-12-09 it was `Object`, which is the one thing an
// id can never be, and Schemathesis sent `[null, null]` and got it echoed.
#[derive(Serialize, ToSchema)]
#[serde(untagged)]
#[allow(dead_code)] // describes ids `protocol::parse` checks
pub enum JsonRpcId {
    Text(String),
    Number(i64),
}

/// A JSON-RPC 2.0 response: `result` or `error`, never both.
#[derive(ToSchema)]
#[allow(dead_code)] // built as JSON by `protocol`
pub struct JsonRpcResponse {
    pub jsonrpc: String,
    /// The request's own id; `null` when the request could not be read far
    /// enough to have one.
    #[schema(value_type = Option<JsonRpcId>)]
    pub id: Option<serde_json::Value>,
    pub result: Option<serde_json::Map<String, serde_json::Value>>,
    pub error: Option<JsonRpcError>,
}

#[derive(ToSchema)]
#[allow(dead_code)]
pub struct JsonRpcError {
    pub code: i64,
    pub message: String,
    #[schema(value_type = Option<Object>)]
    pub data: Option<serde_json::Value>,
}

/// Your assistant connections, and what one can be granted.
#[derive(Serialize, ToSchema)]
pub struct McpConnections {
    pub connections: Vec<McpConnectionRecord>,
    /// The address to paste into a client.
    #[schema(format = "uri")]
    pub endpoint: String,
    pub scopes: Vec<McpScope>,
}

#[derive(Serialize, ToSchema)]
pub struct McpScope {
    pub scope: &'static str,
    pub description: &'static str,
}

/// A new connection and its credential.
#[derive(Serialize, ToSchema)]
pub struct McpConnectionCreated {
    pub id: i64,
    pub name: String,
    /// What was actually granted, unrecognised grants dropped.
    pub scopes: String,
    /// Shown once and never again — it is stored only as a hash.
    pub token: String,
}

#[derive(Serialize, ToSchema)]
pub struct McpRevoked {
    pub revoked: bool,
}

#[derive(Serialize, ToSchema)]
pub struct McpAudit {
    /// Newest first.
    pub calls: Vec<McpAuditRow>,
}

/// Calls one connection may make per hour.
///
/// Not a security boundary — the credential is already the user's own — but a
/// blast radius. An agent in a retry loop on a Raspberry Pi is the realistic
/// failure, and 600 is far above anything a conversation does and far below
/// anything that hurts.
const CALLS_PER_HOUR: i64 = 600;

fn err(code: u16, msg: impl Into<String>) -> Response {
    let status = StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (status, Json(ErrorResponse { code, error: msg.into() })).into_response()
}

// ════════════════════════════════════════════════════════════
//  The MCP endpoint
// ════════════════════════════════════════════════════════════

/// Where a client discovers how to authorise itself.
///
/// The URL has to be built from the request for the reason `pairing`'s
/// verification URI does: behind a tunnel or a reverse proxy the server does
/// not know its own public address, and the name the client used to reach us is
/// the name that will work for it next time.
pub fn resource_metadata_url(state: &AppState, headers: &HeaderMap) -> String {
    format!("{}/.well-known/oauth-protected-resource", public_origin(state, headers))
}

/// The address this instance is reached at from outside.
///
/// **This is published as the OAuth issuer and as every endpoint URL, so
/// getting the scheme wrong breaks the whole flow rather than looking untidy.**
/// An authorization server advertising `http://` is one a conformant client
/// refuses — and the refusal lands during discovery, which presents to the user
/// as a connector that authenticated and then had no tools.
///
/// Three sources, in order:
///
/// 1. **`PUBLIC_URL`, if the operator set it.** The only one that is not a
///    guess. Behind a tunnel the origin is handed plain HTTP on an internal
///    name and cannot possibly derive the public address; this is where they
///    say it.
/// 2. **The forwarded headers, when `trust_proxy` says there is a proxy to
///    believe.** Same rule `cookie_is_secure` follows.
/// 3. **The `Host` header, with the scheme inferred from it.** This is the
///    fallback that used to assume `http` unconditionally, and on a
///    Cloudflare-tunnelled instance with `trust_proxy` unset that made every
///    published URL plaintext. A *public* hostname reached in 2026 is behind
///    TLS essentially without exception, so it is assumed to be — while a
///    loopback or LAN host stays `http`, because a plain-HTTP LAN deployment is
///    a real and supported thing.
///
/// The inference in (3) is a default, not a claim. An operator whose public
/// instance really is plain HTTP, or whose internal name looks public, sets
/// `PUBLIC_URL` and the guessing stops.
pub fn public_origin(state: &AppState, headers: &HeaderMap) -> String {
    if !state.public_url.is_empty() {
        return state.public_url.clone();
    }

    // The forwarded host and scheme are believed only as far as the declared
    // proxies vouch for them (`server::forwarded`, #72).
    let host = state
        .proxy
        .host(headers)
        .or_else(|| headers.get("host").and_then(|v| v.to_str().ok()).map(str::to_string))
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| "localhost".into());

    let scheme = state.proxy.scheme(headers).unwrap_or_else(|| {
        if is_private_host(&host) {
            "http".into()
        } else {
            "https".into()
        }
    });

    format!("{scheme}://{host}")
}

/// `WWW-Authenticate`, which is how a client learns where to go and what to ask
/// for. Without it a 401 is a dead end and the OAuth flow can never start.
fn challenge(state: &AppState, headers: &HeaderMap, extra: Option<(&str, &str)>) -> String {
    let meta = resource_metadata_url(state, headers);
    let mut parts = vec![format!("resource_metadata=\"{meta}\"")];
    match extra {
        Some((error, scope)) => {
            parts.push(format!("error=\"{error}\""));
            parts.push(format!("scope=\"{scope}\""));
        }
        None => {
            // The minimum useful grant, per the spec's scope-selection
            // guidance: ask for the least, step up later.
            parts.push(format!("scope=\"{}\"", scopes::DEFAULT));
        }
    }
    format!("Bearer {}", parts.join(", "))
}

fn unauthorized(state: &AppState, headers: &HeaderMap, msg: &str) -> Response {
    let mut resp = err(401, msg);
    if let Ok(v) = challenge(state, headers, None).parse() {
        resp.headers_mut().insert("www-authenticate", v);
    }
    resp
}

/// The DNS-rebinding guard the transport spec requires — narrowed to the case
/// it actually protects.
///
/// The attack is specific: a page at `evil.example` resolves a hostname it
/// controls to a **private address**, so the victim's own browser reaches an MCP
/// server on their LAN that the attacker cannot route to. A cross-origin
/// `Origin` header is what gives that away.
///
/// The first version of this refused *any* cross-origin request, and that was
/// wrong in a way that cost a working connector: a hosted assistant whose HTTP
/// stack sets `Origin: https://claude.ai` was refused `403` before it ever
/// authenticated — which reads to the user as "this connector has no tools",
/// because the refusal lands on `tools/list` rather than on the sign-in.
///
/// Two things make the narrower rule safe. **Every request here needs a bearer
/// credential**, and a page in someone's browser cannot obtain one — it is not
/// in a cookie, so the browser never attaches it. And **no CORS headers are ever
/// sent**, so a cross-origin page could not read a response even if one came
/// back. The credential is the real defence; this is belt-and-braces over the
/// one shape where a request could reach a host the attacker otherwise cannot.
///
/// So: same origin is fine, a `null` origin is refused, and a cross-origin
/// request is refused **only when it is addressed to a private or loopback
/// host** — which is DNS rebinding and nothing else.
fn origin_is_acceptable(headers: &HeaderMap) -> bool {
    let Some(origin) = headers.get("origin").and_then(|v| v.to_str().ok()) else {
        // No Origin at all: every non-browser MCP client, i.e. almost all.
        return true;
    };
    // A sandboxed or opaque context. Nothing legitimate here sends this.
    if origin == "null" {
        return false;
    }

    let host = headers.get("host").and_then(|v| v.to_str().ok()).unwrap_or("");
    let origin_host = origin.split("://").nth(1).unwrap_or("");
    if origin_host.eq_ignore_ascii_case(host) {
        return true;
    }

    // Cross-origin. Only a private target has the rebinding shape.
    !is_private_host(host)
}

/// Whether a `Host` names something only reachable from inside the network.
///
/// Deliberately a string test rather than a parsed address: `Host` is a name as
/// often as an address, and `.local` or a bare hostname is exactly what a
/// rebinding attack would target. Anything not recognisably private is treated
/// as public, which is the safe direction — a public host is one the attacker
/// could reach directly anyway, so rebinding buys them nothing there.
pub(crate) fn is_private_host(host: &str) -> bool {
    let host = host.split(':').next().unwrap_or("").trim().to_ascii_lowercase();
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if host.is_empty() {
        return true;
    }
    if host == "localhost"
        || host == "::1"
        || host.ends_with(".local")
        || host.ends_with(".localhost")
    {
        return true;
    }
    if host.starts_with("127.") || host.starts_with("10.") || host.starts_with("192.168.") {
        return true;
    }
    // Link-local. **169.254.169.254 is the cloud metadata endpoint**, which is
    // the single most valuable target of a server-side request forgery — and it
    // was missing here until the Patch inbox needed this same helper to decide
    // what a stranger's `keyId` may point at. It was only ever blocked by that
    // caller's separate insistence on `https`, which is a second line of
    // defence and not a guard.
    if host.starts_with("169.254.") {
        return true;
    }
    // 172.16.0.0/12 — the range that gets written wrong, so it is spelled out.
    if let Some(rest) = host.strip_prefix("172.") {
        if let Some(second) = rest.split('.').next().and_then(|o| o.parse::<u8>().ok()) {
            if (16..=31).contains(&second) {
                return true;
            }
        }
    }
    // 100.64.0.0/10 — carrier-grade NAT, and what Tailscale hands out, so on a
    // self-hosted box this is very often the LAN.
    if let Some(rest) = host.strip_prefix("100.") {
        if let Some(second) = rest.split('.').next().and_then(|o| o.parse::<u8>().ok()) {
            if (64..=127).contains(&second) {
                return true;
            }
        }
    }
    // A bare hostname with no dot in it is a LAN name.
    !host.contains('.')
}

// `POST /mcp`
/// The MCP endpoint (JSON-RPC over Streamable HTTP).
///
/// One endpoint carrying the whole protocol. **Not a REST resource** — the
/// body is a JSON-RPC 2.0 request and the method decides what happens, so
/// this entry documents the transport rather than a payload.
///
/// **Authentication is `Authorization: Bearer <credential>`**, where the
/// credential comes from Settings → AI Connections or from the OAuth flow.
/// A 401 carries `WWW-Authenticate` with a `resource_metadata` pointer, and
/// that pointer is how a client discovers the authorization server.
///
/// **Dual-era.** A request carrying
/// `params._meta["io.modelcontextprotocol/protocolVersion"]` of
/// `2026-07-28` is served statelessly and **must** mirror `Mcp-Method`,
/// `Mcp-Name` and `MCP-Protocol-Version` into headers matching the body —
/// a mismatch is `400` with JSON-RPC `-32020`. A request opening with
/// `initialize` selects legacy semantics (`2025-11-25` and earlier) and is
/// not subject to header validation. No session id is ever minted: this
/// server is stateless on both eras.
///
/// Methods: `initialize`, `server/discover`, `ping`, `tools/list`,
/// `tools/call`, `resources/list`, `resources/templates/list`,
/// `resources/read`, `prompts/list`, `prompts/get`, `logging/setLevel`,
/// and any `notifications/*` (accepted, `202`, no body).
///
/// Unknown method is `404` **and** JSON-RPC `-32601` together — the body is
/// what distinguishes this from the `404` a legacy HTTP+SSE server returns
/// for a path it does not host.
///
/// Rate limited to 600 calls an hour per connection. Every call is written
/// to the audit log.
#[utoipa::path(
    post,
    path = "/mcp",
    tag = "MCP",
    security(("mcpBearer" = [])),
    request_body = JsonRpcRequest,
    responses(
        (status = 200, description = "A JSON-RPC response.", body = JsonRpcResponse),
        (status = 202, description = "A notification was accepted. No body."),
        (status = 400, description = "Malformed, header/body mismatch (-32020), or unsupported protocol version (-32022).", body = JsonRpcResponse),
        (status = 401, description = "Missing or invalid credential. Carries `WWW-Authenticate`.", body = ErrorResponse),
        (status = 403, description = "Cross-origin request, or a tool the connection was not granted. Carries `WWW-Authenticate` with `error=\"insufficient_scope\"`.", body = JsonRpcResponse),
        (status = 404, description = "Unknown method (-32601) or unknown tool.", body = JsonRpcResponse),
        (status = 429, description = "The connection's hourly call budget is spent.", body = ErrorResponse),
    )
)]
pub async fn endpoint(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !origin_is_acceptable(&headers) {
        warn!("🤖 MCP request refused: cross-origin request from a browser context");
        return err(403, "Origin not allowed");
    }

    // Authenticate before parsing. A body from an unauthenticated caller is not
    // worth deserialising, and answering a protocol error first would let
    // anyone probe which revisions this server speaks.
    let Some(token) = bearer(&headers) else {
        return unauthorized(&state, &headers, "Authorization required");
    };
    let auth = match state.db.validate_mcp_token(&token).await {
        Ok(Some(a)) => a,
        Ok(None) => {
            return unauthorized(&state, &headers, "That credential is not valid or has expired")
        }
        Err(e) => {
            tracing::error!("MCP token validation failed: {e}");
            return err(500, "Internal server error");
        }
    };

    let since = crate::db::Database::now_secs() - 3600;
    if state.db.mcp_calls_since(auth.connection_id, since).await >= CALLS_PER_HOUR {
        warn!("🤖 MCP connection {} hit its hourly call budget", auth.connection_id);
        return err(429, format!("This connection is limited to {CALLS_PER_HOUR} calls an hour"));
    }

    let started = std::time::Instant::now();
    let lookup = |name: &str| headers.get(name).and_then(|v| v.to_str().ok()).map(str::to_string);

    let req = match protocol::parse(&body, lookup) {
        Ok(r) => r,
        Err(e) => {
            state
                .db
                .log_mcp_call(
                    Some(auth.connection_id),
                    auth.user.user_id,
                    "<malformed>",
                    None,
                    None,
                    false,
                    None,
                    started.elapsed().as_millis() as i64,
                )
                .await;
            return rpc_error(e, None);
        }
    };

    let (outcome, trace) = dispatch::handle(&state, &auth, &req).await;

    state
        .db
        .log_mcp_call(
            Some(auth.connection_id),
            auth.user.user_id,
            &req.method,
            trace.tool.as_deref(),
            trace.args.as_deref(),
            trace.ok,
            trace.rows,
            started.elapsed().as_millis() as i64,
        )
        .await;

    match outcome {
        dispatch::Outcome::Accepted => StatusCode::ACCEPTED.into_response(),
        dispatch::Outcome::Reply(v) => (StatusCode::OK, Json(v)).into_response(),
        dispatch::Outcome::Failed(e) => {
            let mut resp = rpc_error(e, req.id.clone());
            // A scope failure carries the grant it needs, so the client can
            // step up rather than only reporting a refusal.
            if resp.status() == StatusCode::FORBIDDEN {
                if let Some(scope) = missing_scope(&req) {
                    if let Ok(v) =
                        challenge(&state, &headers, Some(("insufficient_scope", scope))).parse()
                    {
                        resp.headers_mut().insert("www-authenticate", v);
                    }
                }
            }
            resp
        }
    }
}

/// Which grant a denied call needed. Read back off the tool catalogue rather
/// than threaded through the dispatcher — there is one list of tools and it
/// already knows.
fn missing_scope(req: &protocol::RpcRequest) -> Option<&'static str> {
    let name = req.param_str("name")?;
    crate::mcp::tools::catalogue().into_iter().find(|t| t.name == name).map(|t| t.scope)
}

fn rpc_error(e: protocol::RpcError, id: Option<serde_json::Value>) -> Response {
    let status = StatusCode::from_u16(e.http).unwrap_or(StatusCode::BAD_REQUEST);
    (status, Json(e.body(id))).into_response()
}

fn bearer(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get("authorization")?.to_str().ok()?;
    let token = raw
        .strip_prefix("Bearer ")
        .or_else(|| raw.strip_prefix("bearer "))
        // Accepted as a convenience for anyone who has already met Tapedeck's
        // own header spelling. The credential is checked against
        // `mcp_connections` either way, so this widens what may be *typed*, not
        // what may be used.
        .or_else(|| raw.strip_prefix("Token "))?
        .trim();
    (!token.is_empty()).then(|| token.to_string())
}

// GET and DELETE on the MCP endpoint.
//
// Both belonged to the 2025 revisions — a standalone SSE stream and session
// termination — and neither is part of this one. `405` is what the spec tells
// a modern-only transport to answer, and it is also what a dual-era client
// reads as "no legacy stream here, use POST".
/// Not allowed.
///
/// The standalone SSE stream belonged to the 2025 revisions and is not part
/// of this one. `405` is what the spec tells a modern transport to answer,
/// and it is what a dual-era client reads as "use POST".
#[utoipa::path(
    get,
    path = "/mcp",
    tag = "MCP",
    security(),
    responses(
        (status = 405, description = "Method not allowed.", body = JsonRpcResponse),
    )
)]
pub async fn get_not_allowed() -> Response {
    refuse()
}

/// Not allowed.
///
/// Session termination belonged to the 2025 revisions; there is no session to
/// delete.
#[utoipa::path(
    delete,
    path = "/mcp",
    tag = "MCP",
    security(),
    responses(
        (status = 405, description = "Method not allowed.", body = JsonRpcResponse),
    )
)]
pub async fn delete_not_allowed() -> Response {
    refuse()
}

fn refuse() -> Response {
    (StatusCode::METHOD_NOT_ALLOWED, Json(serde_json::json!({
        "jsonrpc": "2.0",
        "id": null,
        "error": {
            "code": protocol::METHOD_NOT_FOUND,
            "message": "This MCP endpoint accepts POST only; there is no GET stream and no session to delete",
        }
    }))).into_response()
}

// ════════════════════════════════════════════════════════════
//  Managing connections — session-only, always
// ════════════════════════════════════════════════════════════
//
// These are on `AuthUser`, which is session-only by construction. A connection
// that could mint another connection would make revocation meaningless, and one
// that could read the audit log could check whether anyone was watching it.

/// Your AI connections.
///
/// Session-only. Also returns this instance's MCP endpoint address, derived
/// from the request the way the pairing verification URI is, and the full
/// grant catalogue with the sentence shown for each on the consent screen.
#[utoipa::path(
    operation_id = "mcp_list_connections",
    get,
    path = "/api/v1/mcp/connections",
    tag = "MCP",
    responses(
        (status = 200, description = "The connections.", body = McpConnections),
        (status = 401, response = Unauthorized),
    )
)]
async fn list_connections(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    user: AuthUser,
) -> Response {
    match state.db.list_mcp_connections(user.user_id).await {
        Ok(rows) => (
            StatusCode::OK,
            Json(McpConnections {
                connections: rows,
                // The address to paste into a client, worked out the same way
                // the pairing screen works out its verification URI.
                endpoint: format!("{}/mcp", public_origin(&state, &headers)),
                scopes: scopes::ALL
                    .iter()
                    .map(|&(scope, description)| McpScope { scope, description })
                    .collect(),
            }),
        )
            .into_response(),
        Err(e) => err(500, e.to_string()),
    }
}

#[derive(Deserialize, ToSchema)]
#[schema(as = NewMcpConnection)]
struct NewConnection {
    /// Up to 60 characters. Defaults to "AI assistant".
    #[schema(example = "Claude Desktop")]
    name: Option<String>,
    /// Space- or comma-separated grants. Anything unrecognised is dropped
    /// rather than stored, and at least one must be left. Omitted means the
    /// default read grants.
    //
    // The pattern is the grants written out, since it must be a literal;
    // `the_scopes_pattern_names_every_grant` keeps it in step with `scopes::ALL`.
    #[schema(
        example = "listening:read library:read",
        pattern = "(^|[\\s,])(listening:read|library:read|playlists:write|playlists:push|loves:write|notes:write|crate:write|gear:write)($|[\\s,])"
    )]
    scopes: Option<String>,
}

// POST /api/v1/mcp/connections — mint one by hand, for a local client.
/// Mint a connection by hand, for a local client.
///
/// Session-only. **The credential is in this response and nowhere else,
/// ever again** — only its hash is stored.
///
/// A connection created here does not expire: it is something the user
/// pasted into a client themselves, there is nothing for it to refresh
/// against, and expiring it would break their setup for no gain they asked
/// for. An OAuth grant is the one that expires.
///
/// Unrecognised grants are dropped rather than stored, so a client cannot
/// invent one by asking for it. There is no wildcard.
#[utoipa::path(
    post,
    path = "/api/v1/mcp/connections",
    tag = "MCP",
    request_body = NewConnection,
    responses(
        (status = 200, description = "Created.", body = McpConnectionCreated),
        (status = 400, description = "No recognised grant was requested.", body = ErrorResponse),
        (status = 401, response = Unauthorized),
    )
)]
async fn create_connection(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    JsonObject(body): JsonObject<NewConnection>,
) -> Response {
    let name = body
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("AI assistant")
        .chars()
        .take(60)
        .collect::<String>();
    let granted = scopes::sanitise(body.scopes.as_deref().unwrap_or(scopes::DEFAULT));
    if granted.is_empty() {
        return err(400, "A connection needs at least one grant");
    }

    // `ttl_secs: None` — a credential the user pastes into a client themselves
    // does not expire. There is nothing for it to refresh against, and expiring
    // it would break their setup on a random Tuesday for no gain they asked
    // for. An OAuth grant is the one that expires, because a client can renew
    // it without anybody being present.
    match state.db.create_mcp_connection(user.user_id, &name, &granted, None, None).await {
        Ok(cred) => (
            StatusCode::OK,
            Json(McpConnectionCreated {
                id: cred.id,
                name,
                scopes: granted,
                // Shown once and never again — it is stored only as a hash.
                token: cred.token,
            }),
        )
            .into_response(),
        Err(e) => err(500, e.to_string()),
    }
}

/// Revoke a connection.
///
/// Session-only. Revoked rather than deleted, so the audit rows keep
/// pointing at something with a name — "which assistant read my history in
/// March" outlives the connection.
#[utoipa::path(
    delete,
    path = "/api/v1/mcp/connections/{id}",
    tag = "MCP",
    params(("id" = i64, Path)),
    responses(
        (status = 200, description = "Revoked.", body = McpRevoked),
        (status = 401, response = Unauthorized),
        (status = 404, description = "No such connection.", body = ErrorResponse),
    )
)]
async fn revoke_connection(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<i64>,
) -> Response {
    match state.db.revoke_mcp_connection(user.user_id, id).await {
        Ok(true) => {
            info!("🤖 MCP connection {} revoked by {}", id, user.username);
            (StatusCode::OK, Json(McpRevoked { revoked: true })).into_response()
        }
        Ok(false) => err(404, "No such connection"),
        Err(e) => err(500, e.to_string()),
    }
}

// GET /api/v1/mcp/audit — what the connections have actually been doing.
/// What the assistants have been doing.
///
/// Session-only. Every call: which connection, which tool, with what
/// arguments (truncated), whether it worked, **how many rows came back**,
/// and how long it took. The row count is the interesting one — a tool that
/// answered with 12 rows and one that answered with 20,000 are different
/// events however identical the call looks.
#[utoipa::path(
    get,
    path = "/api/v1/mcp/audit",
    tag = "MCP",
    responses(
        (status = 200, description = "The most recent 200 calls.", body = McpAudit),
        (status = 401, response = Unauthorized),
    )
)]
async fn audit(State(state): State<Arc<AppState>>, user: AuthUser) -> Response {
    match state.db.list_mcp_audit(user.user_id, 200).await {
        Ok(calls) => (StatusCode::OK, Json(McpAudit { calls })).into_response(),
        Err(e) => err(500, e.to_string()),
    }
}

#[derive(utoipa::OpenApi)]
#[openapi(paths(
    endpoint,
    get_not_allowed,
    delete_not_allowed,
    list_connections,
    create_connection,
    revoke_connection,
    audit
))]
pub struct Api;

pub fn create_mcp_router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/mcp", post(endpoint).get(get_not_allowed).delete(delete_not_allowed))
        .route("/api/v1/mcp/connections", get(list_connections).post(create_connection))
        .route("/api/v1/mcp/connections/:id", axum::routing::delete(revoke_connection))
        .route("/api/v1/mcp/audit", get(audit))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A grant added to `scopes::ALL` but not to the published pattern would
    /// be refused by every validating client.
    #[test]
    fn the_scopes_pattern_names_every_grant() {
        let schema =
            serde_json::to_value(<NewConnection as utoipa::PartialSchema>::schema()).unwrap();
        let pattern = schema["properties"]["scopes"]["pattern"].as_str().unwrap();
        let (_, rest) = pattern.split_once(")(").unwrap();
        let (names, _) = rest.split_once(")(").unwrap();
        let mut published: Vec<&str> = names.split('|').collect();
        let mut known: Vec<&str> = scopes::ALL.iter().map(|(g, _)| *g).collect();
        published.sort_unstable();
        known.sort_unstable();
        assert_eq!(published, known);
    }

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.insert(axum::http::HeaderName::from_bytes(k.as_bytes()).unwrap(), v.parse().unwrap());
        }
        h
    }

    #[test]
    fn a_client_with_no_origin_header_is_allowed() {
        // Which is every non-browser MCP client, i.e. essentially all of them.
        assert!(origin_is_acceptable(&headers(&[("host", "tapedeck.local:8080")])));
    }

    #[test]
    fn a_page_on_another_site_cannot_reach_a_lan_instance() {
        // The DNS-rebinding attack the transport spec requires guarding
        // against: a page at evil.example resolving a name to a private host.
        for host in ["tapedeck.local:8080", "192.168.1.40:8080", "127.0.0.1:8080", "pi:8080"] {
            assert!(
                !origin_is_acceptable(&headers(&[
                    ("host", host),
                    ("origin", "https://evil.example")
                ])),
                "cross-origin request to private host {host} should be refused"
            );
        }
        // A sandboxed context sends a literal null and is never legitimate.
        assert!(!origin_is_acceptable(&headers(&[
            ("host", "tapedeck.local:8080"),
            ("origin", "null"),
        ])));
    }

    #[test]
    fn a_hosted_assistant_reaching_a_public_instance_is_allowed() {
        // What the first version got wrong, and it cost a working connector: a
        // hosted client whose HTTP stack sets an Origin was refused 403 before
        // it ever authenticated, which reads as "this connector has no tools".
        // Rebinding cannot reach a public host that the caller could simply
        // fetch directly, and every request needs a bearer credential a browser
        // page cannot hold.
        assert!(origin_is_acceptable(&headers(&[
            ("host", "tapedeck.example.com"),
            ("origin", "https://claude.ai"),
        ])));
    }

    #[test]
    fn a_public_host_is_assumed_to_be_behind_tls() {
        // The bug this pins was live on a real instance: behind Cloudflare with
        // trust_proxy unset, every published OAuth URL came out `http://` — the
        // issuer, the authorization endpoint, the token endpoint. A conformant
        // client refuses a plaintext authorization server, and the refusal lands
        // during discovery, which the user sees as a connector with no tools.
        assert_eq!(scheme_for("tapedeck.example.com"), "https");
        assert_eq!(scheme_for("tapedeck.insightsintoinfinite.com"), "https");
    }

    #[test]
    fn a_lan_deployment_stays_on_plain_http() {
        // A plain-HTTP LAN instance is real and supported; assuming TLS there
        // would break it exactly as assuming plaintext broke the tunnelled one.
        for host in ["localhost:8080", "192.168.1.40:8080", "127.0.0.1:8099", "pi", "nas.local"] {
            assert_eq!(scheme_for(host), "http", "{host} should stay on http");
        }
    }

    /// What `public_origin` would choose for a `Host`, with no `PUBLIC_URL` set
    /// and no proxy trusted — the fallback branch, which is the one that was
    /// wrong.
    fn scheme_for(host: &str) -> &'static str {
        if is_private_host(host) {
            "http"
        } else {
            "https"
        }
    }

    #[test]
    fn the_private_ranges_are_the_ones_people_write_wrong() {
        assert!(is_private_host("172.16.0.5"));
        assert!(is_private_host("172.31.255.1"));
        // Just outside 172.16.0.0/12 — public, and a naive `starts_with("172.")`
        // would have called both of these private.
        assert!(!is_private_host("172.15.0.1"));
        assert!(!is_private_host("172.32.0.1"));
        assert!(is_private_host("[::1]:8080"));
        assert!(!is_private_host("tapedeck.example.com"));

        // Link-local, and the cloud metadata endpoint in particular. This is
        // the highest-value target of a server-side request forgery, and the
        // Patch inbox reaches this helper with a host a *stranger* chose.
        assert!(is_private_host("169.254.169.254"));
        assert!(is_private_host("169.254.0.1"));
        assert!(!is_private_host("169.255.0.1"), "only 169.254/16 is link-local");

        // Carrier-grade NAT — what Tailscale hands out, so often the real LAN.
        assert!(is_private_host("100.64.0.1"));
        assert!(is_private_host("100.127.255.254"));
        assert!(!is_private_host("100.63.0.1"));
        assert!(!is_private_host("100.128.0.1"));
    }

    #[test]
    fn the_apps_own_page_is_still_allowed() {
        assert!(origin_is_acceptable(&headers(&[
            ("host", "tapedeck.local:8080"),
            ("origin", "http://tapedeck.local:8080"),
        ])));
    }

    #[test]
    fn a_bearer_token_is_read_in_the_spellings_clients_actually_send() {
        assert_eq!(bearer(&headers(&[("authorization", "Bearer abc")])), Some("abc".into()));
        assert_eq!(bearer(&headers(&[("authorization", "Token abc")])), Some("abc".into()));
        assert_eq!(bearer(&headers(&[("authorization", "Bearer ")])), None);
        assert_eq!(bearer(&headers(&[("authorization", "Basic abc")])), None);
    }
}
