//! The framework's own client errors, given the API's error shape.
//!
//! When axum cannot extract a request — a body without `Content-Type:
//! application/json` (415), JSON that does not parse (400) or does not fit the
//! type (422), a path id that is not a number (400), a query string that does
//! not deserialise (400), a body over the size limit (413) — it answers before
//! any handler runs, in plain text. Every other error here is
//! `{"code": …, "error": …}`, and a client that parses that on every 4xx
//! choked on these (#89).
//!
//! One layer over the whole router rewrites them, rather than a crate-local
//! `Json`/`Path`/`Query` at every extractor: the handlers and the MCP tools
//! that call them keep axum's types, and a handler added later cannot forget.
//! It only touches a **4xx whose body is `text/plain`**. Handlers never answer
//! an error in plain text, so in practice that is exactly the rejections; a
//! JSON error, an empty 405 and every success pass through untouched.
//!
//! The OAuth endpoints speak RFC 6749, not the API's shape: every error they
//! send themselves is `{"error", "error_description"}`, so their rejections
//! are given that shape instead (#116). [`speaks_oauth`] decides which, and
//! the spec documents the same split.
//!
//! Request *bodies* are the one place a crate-local extractor is needed:
//! [`JsonObject`] instead of axum's `Json`, because what serde accepts is
//! wider than what the spec publishes (#114). Responses keep axum's `Json`.

use axum::{
    body::{Body, Bytes},
    extract::{FromRequest, Request},
    http::{header, HeaderValue, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    Json,
};

use super::models::ErrorResponse;

/// The most of a rejection's text that is kept. axum's messages are one line;
/// a longer body was not written by axum, and is cut rather than buffered.
const MAX_MESSAGE: usize = 4 * 1024;

/// Whether a path's errors are OAuth's `{"error", "error_description"}`
/// rather than `{"code", "error"}`: the authorization server under `/oauth/`
/// and the consent screen's own calls under `/api/v1/oauth/`.
pub(crate) fn speaks_oauth(path: &str) -> bool {
    path.starts_with("/oauth/") || path.starts_with("/api/v1/oauth/")
}

pub(crate) async fn json_rejections(req: Request, next: Next) -> Response {
    let oauth = speaks_oauth(req.uri().path());
    let res = next.run(req).await;
    if !res.status().is_client_error() || !is_plain_text(res.headers().get(header::CONTENT_TYPE)) {
        return res;
    }
    let (mut parts, body) = res.into_parts();
    let status = parts.status;
    let text = match axum::body::to_bytes(body, MAX_MESSAGE).await {
        Ok(bytes) => String::from_utf8_lossy(&bytes).trim().to_string(),
        Err(_) => String::new(),
    };
    let error = if text.is_empty() {
        status.canonical_reason().unwrap_or("Bad request").to_string()
    } else {
        text
    };
    let rewritten = if oauth {
        // Every refusal before the handler is the request's fault, which
        // RFC 6749 names `invalid_request`.
        let body = serde_json::json!({ "error": "invalid_request", "error_description": error });
        (status, Json(body)).into_response()
    } else {
        (status, Json(ErrorResponse { code: status.as_u16(), error })).into_response()
    };
    // Keep whatever else the response carried (Retry-After, Allow, CORS);
    // only the body and what describes it change.
    let (new_parts, new_body) = rewritten.into_parts();
    parts.headers.remove(header::CONTENT_LENGTH);
    parts.headers.insert(
        header::CONTENT_TYPE,
        new_parts
            .headers
            .get(header::CONTENT_TYPE)
            .cloned()
            .unwrap_or(HeaderValue::from_static("application/json")),
    );
    Response::from_parts(parts, Body::new(new_body))
}

/// A JSON request body whose top level is an object, as every body in the
/// spec is.
///
/// axum's `Json<T>` hands the body to serde, and a derived struct also
/// deserialises from a JSON *array* of its fields in order. `[null, null]`
/// was therefore read as an object with its first two fields `null`: a
/// `PATCH /api/v1/rooms/{id}` with it cleared the room's icon, and ten other
/// operations answered 2xx to it (#114). Anything but an object is refused
/// here with a 422, after `Json` has had its say on the content type (415)
/// and the syntax (400), so those keep their status. The refusal is plain
/// text like axum's own, and [`json_rejections`] shapes it with the rest.
pub struct JsonObject<T>(pub T);

#[axum::async_trait]
impl<T, S> FromRequest<S> for JsonObject<T>
where
    T: serde::de::DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = Response;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        let (parts, body) = req.into_parts();
        let headers = parts.headers.clone();
        // Through `Bytes` so the router's body limit still applies.
        let bytes = Bytes::from_request(Request::from_parts(parts, body), state)
            .await
            .map_err(IntoResponse::into_response)?;
        let again = |bytes: Bytes| {
            let mut r = Request::new(Body::from(bytes));
            *r.headers_mut() = headers.clone();
            r
        };
        if bytes.trim_ascii_start().first() != Some(&b'{') {
            let _: Json<serde::de::IgnoredAny> = Json::from_request(again(bytes), state)
                .await
                .map_err(IntoResponse::into_response)?;
            return Err(not_an_object());
        }
        let Json(value) = Json::<T>::from_request(again(bytes), state)
            .await
            .map_err(IntoResponse::into_response)?;
        Ok(Self(value))
    }
}

fn not_an_object() -> Response {
    (StatusCode::UNPROCESSABLE_ENTITY, "The body must be a JSON object").into_response()
}

/// A JSON body that may be left out, but not sent broken.
///
/// `Option<Json<T>>` turns *every* rejection into `None`, so a body that did
/// not parse, or was sent as text, was silently treated as no body: approving
/// a pairing with `{"default_chain_id": "two"}` approved it with no chain
/// (#91). Here only an empty body or `null` is absent; anything else must be the JSON
/// [`JsonObject<T>`] would accept, and gets its 400, 415 or 422 when it is not.
pub struct OptionalJson<T>(pub Option<T>);

#[axum::async_trait]
impl<T, S> FromRequest<S> for OptionalJson<T>
where
    T: serde::de::DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = Response;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        let (parts, body) = req.into_parts();
        let headers = parts.headers.clone();
        // Through `Bytes` so the router's body limit still applies.
        let bytes = Bytes::from_request(Request::from_parts(parts, body), state)
            .await
            .map_err(IntoResponse::into_response)?;
        // No body, or JSON `null`: the published schema for an optional body
        // is the type or `null`, and both mean "nothing to say".
        let trimmed = bytes.trim_ascii();
        if trimmed.is_empty() || trimmed == b"null" {
            return Ok(Self(None));
        }
        let mut again = Request::new(Body::from(bytes));
        *again.headers_mut() = headers;
        let JsonObject(value) = JsonObject::<T>::from_request(again, state).await?;
        Ok(Self(Some(value)))
    }
}

fn is_plain_text(content_type: Option<&HeaderValue>) -> bool {
    content_type
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.trim_start().to_ascii_lowercase().starts_with("text/plain"))
}

#[cfg(test)]
mod tests {
    use axum::{
        body::Body,
        http::{header, Request, StatusCode},
        routing::{get, post},
        Router,
    };
    use serde::Deserialize;
    // `Service::call` rather than `oneshot`, as `report_mixdown` does: a
    // `Router` is always ready, and `ServiceExt` needs a tower feature.
    use tower::Service;

    #[derive(Deserialize)]
    #[allow(dead_code)]
    struct Body1 {
        n: i64,
    }

    fn app() -> Router {
        Router::new()
            .route(
                "/n/:id",
                get(|axum::extract::Path(_id): axum::extract::Path<i64>| async { "ok" }),
            )
            .route("/b", post(|axum::Json(_b): axum::Json<Body1>| async { "ok" }))
            .route(
                "/plain",
                get(|| async { (StatusCode::OK, [(header::CONTENT_TYPE, "text/plain")], "fine") }),
            )
            .layer(axum::middleware::from_fn(super::json_rejections))
    }

    async fn call(req: Request<Body>) -> (StatusCode, String, serde_json::Value) {
        let res = app().call(req).await.unwrap();
        let status = res.status();
        let ct = res
            .headers()
            .get(header::CONTENT_TYPE)
            .map(|v| v.to_str().unwrap().to_string())
            .unwrap_or_default();
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap();
        let json = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
        (status, ct, json)
    }

    fn post_b(content_type: Option<&str>, body: &str) -> Request<Body> {
        let mut r = Request::post("/b");
        if let Some(ct) = content_type {
            r = r.header(header::CONTENT_TYPE, ct);
        }
        r.body(Body::from(body.to_string())).unwrap()
    }

    #[tokio::test]
    async fn every_extractor_rejection_is_the_json_error() {
        let cases = [
            (Request::get("/n/abc").body(Body::empty()).unwrap(), StatusCode::BAD_REQUEST),
            (post_b(None, r#"{"n":1}"#), StatusCode::UNSUPPORTED_MEDIA_TYPE),
            (post_b(Some("application/json"), "{not json"), StatusCode::BAD_REQUEST),
            (post_b(Some("application/json"), r#"{"n":"one"}"#), StatusCode::UNPROCESSABLE_ENTITY),
        ];
        for (req, want) in cases {
            let what = format!("{} {}", req.method(), req.uri());
            let (status, ct, json) = call(req).await;
            assert_eq!(status, want, "{what}");
            assert!(ct.starts_with("application/json"), "{what}: {ct}");
            assert_eq!(json["code"], want.as_u16(), "{what}: {json}");
            assert!(json["error"].as_str().is_some_and(|e| !e.is_empty()), "{what}: {json}");
        }
    }

    #[derive(Deserialize)]
    struct Opt {
        chain: Option<i64>,
    }

    fn opt_app() -> Router {
        Router::new()
            .route(
                "/o",
                post(|super::OptionalJson(b): super::OptionalJson<Opt>| async move {
                    match b {
                        None => "none".to_string(),
                        Some(o) => format!("{:?}", o.chain),
                    }
                }),
            )
            .layer(axum::middleware::from_fn(super::json_rejections))
    }

    async fn opt(content_type: Option<&str>, body: &str) -> (StatusCode, String) {
        let mut r = Request::post("/o");
        if let Some(ct) = content_type {
            r = r.header(header::CONTENT_TYPE, ct);
        }
        let res = opt_app().call(r.body(Body::from(body.to_string())).unwrap()).await.unwrap();
        let status = res.status();
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap();
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    #[tokio::test]
    async fn an_optional_body_may_be_absent_but_not_broken() {
        assert_eq!(opt(None, "").await, (StatusCode::OK, "none".into()));
        assert_eq!(opt(Some("application/json"), " null ").await, (StatusCode::OK, "none".into()));
        assert_eq!(
            opt(Some("application/json"), r#"{"chain":7}"#).await,
            (StatusCode::OK, "Some(7)".into())
        );
        // These were all `None` under `Option<Json<T>>`: the request went
        // ahead as if nothing had been asked.
        for (ct, body, want) in [
            (Some("application/json"), "{not json", StatusCode::BAD_REQUEST),
            (Some("application/json"), r#"{"chain":"two"}"#, StatusCode::UNPROCESSABLE_ENTITY),
            (None, r#"{"chain":7}"#, StatusCode::UNSUPPORTED_MEDIA_TYPE),
        ] {
            let (status, text) = opt(ct, body).await;
            assert_eq!(status, want, "{body}");
            assert!(text.starts_with(r#"{"code":"#), "{body}: {text}");
        }
    }

    #[derive(Deserialize)]
    #[allow(dead_code)]
    struct Two {
        a: Option<i64>,
        b: Option<i64>,
    }

    async fn obj(content_type: Option<&str>, body: &str) -> (StatusCode, serde_json::Value) {
        let mut app = Router::new()
            .route("/j", post(|super::JsonObject(_b): super::JsonObject<Two>| async { "ok" }))
            .route(
                "/o",
                post(|super::OptionalJson(b): super::OptionalJson<Two>| async move {
                    if b.is_some() {
                        "some"
                    } else {
                        "none"
                    }
                }),
            )
            .layer(axum::middleware::from_fn(super::json_rejections));
        let mut r = Request::post(if body.starts_with('?') { "/o" } else { "/j" });
        if let Some(ct) = content_type {
            r = r.header(header::CONTENT_TYPE, ct);
        }
        let body = body.trim_start_matches('?').to_string();
        let res = app.call(r.body(Body::from(body)).unwrap()).await.unwrap();
        let status = res.status();
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null))
    }

    #[tokio::test]
    async fn a_body_must_be_an_object_not_its_fields_in_order() {
        const JSON: Option<&str> = Some("application/json");
        // serde reads a struct from an array of its fields, so these were a
        // `Two { a: None, b: None }` and the handler went ahead (#114).
        for body in ["[null, null]", "  [1, 2]", "[]", r#""a""#, "7", "true", "?[null]"] {
            let (status, json) = obj(JSON, body).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
            assert_eq!(json["code"], 422, "{body}: {json}");
            assert_eq!(json["error"], "The body must be a JSON object", "{body}");
        }
        // What `Json` reports first keeps its own status.
        assert_eq!(obj(None, "[null, null]").await.0, StatusCode::UNSUPPORTED_MEDIA_TYPE);
        assert_eq!(obj(JSON, "[null,").await.0, StatusCode::BAD_REQUEST);
        assert_eq!(obj(JSON, "").await.0, StatusCode::BAD_REQUEST);
        assert_eq!(obj(JSON, r#"{"a":"one"}"#).await.0, StatusCode::UNPROCESSABLE_ENTITY);
        // An object is read as before, leading whitespace and all.
        assert_eq!(obj(JSON, r#"{"a":1}"#).await.0, StatusCode::OK);
        assert_eq!(obj(JSON, "\n\t {}").await.0, StatusCode::OK);
        assert_eq!(obj(JSON, "? null").await.0, StatusCode::OK);
    }

    #[tokio::test]
    async fn oauth_routes_are_refused_in_oauth_shape() {
        let mut app = Router::new()
            .route(
                "/api/v1/oauth/info",
                get(|axum::extract::Query(_q): axum::extract::Query<Body1>| async { "ok" }),
            )
            .route(
                "/oauth/register",
                post(|super::JsonObject(_b): super::JsonObject<Body1>| async { "ok" }),
            )
            .layer(axum::middleware::from_fn(super::json_rejections));
        let cases = [
            (
                Request::get("/api/v1/oauth/info").body(Body::empty()).unwrap(),
                StatusCode::BAD_REQUEST,
            ),
            (
                Request::post("/oauth/register")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from("[1]"))
                    .unwrap(),
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
        ];
        for (req, want) in cases {
            let what = req.uri().to_string();
            let res = app.call(req).await.unwrap();
            assert_eq!(res.status(), want, "{what}");
            let bytes = axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap();
            let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(json["error"], "invalid_request", "{what}: {json}");
            assert!(
                json["error_description"].as_str().is_some_and(|d| !d.is_empty()),
                "{what}: {json}"
            );
            assert!(json.get("code").is_none(), "{what}: {json}");
        }
        assert!(
            super::speaks_oauth("/oauth/token") && super::speaks_oauth("/api/v1/oauth/approve")
        );
        assert!(
            !super::speaks_oauth("/api/v1/oauthx")
                && !super::speaks_oauth("/.well-known/oauth-authorization-server")
        );
    }

    #[tokio::test]
    async fn successes_and_json_errors_pass_through() {
        let (status, ct, _) = call(Request::get("/plain").body(Body::empty()).unwrap()).await;
        assert_eq!((status, ct.as_str()), (StatusCode::OK, "text/plain"));
        let (status, _, json) = call(post_b(Some("application/json"), r#"{"n":1}"#)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(json, serde_json::Value::Null, "the handler's own body is untouched");
    }
}
