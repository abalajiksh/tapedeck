//! Signing in through a provider or a directory (#96), over HTTP and against
//! ones made for the purpose: a provider that signs whatever it is told to,
//! good or forged, and a directory that answers LDAP. Real ones are tried in
//! the Playwright suite.

// SQLite only, for the reason given in `app_builds.rs`.
#![cfg(not(feature = "postgres"))]

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::extract::{Form, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::prelude::{Engine, BASE64_STANDARD, BASE64_URL_SAFE_NO_PAD as B64};
use openidconnect::core::{CoreEdDsaPrivateSigningKey, CoreHmacKey, CoreJwsSigningAlgorithm};
use openidconnect::{JsonWebKeyId, PrivateSigningKey};
use reqwest::header::{COOKIE, LOCATION, SET_COOKIE};
use serde_json::{json, Value};
use tapedeck::{Config, LogLevelHandle};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const SECRET: &str = "the client's own secret";

// ── A provider ───────────────────────────────────────────────────────────

#[derive(Default)]
struct Told {
    /// Which key signs, and which are published.
    signs: u8,
    published: Vec<u8>,
    /// `EdDSA`, `HS256` (keyed with the client secret) or `none`.
    alg: &'static str,
    /// Claims over the good ones; `null` leaves one out.
    claims: Value,
    /// From the last address the browser was sent to.
    nonce: String,
    challenge: String,
    /// Answered at the user info address.
    userinfo: Value,
}
type Idp = Arc<Mutex<Told>>;

fn key(n: u8) -> CoreEdDsaPrivateSigningKey {
    // PKCS#8 around a seed, so no key is kept in the repository.
    let mut der = hex::decode("302e020100300506032b657004220420").unwrap();
    der.extend([n; 32]);
    let pem = format!(
        "-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n",
        BASE64_STANDARD.encode(der)
    );
    CoreEdDsaPrivateSigningKey::from_ed25519_pem(&pem, Some(JsonWebKeyId::new(format!("k{n}"))))
        .unwrap()
}

async fn provider() -> (String, Idp) {
    let idp: Idp = Arc::new(Mutex::new(Told {
        signs: 1,
        published: vec![1],
        alg: "EdDSA",
        claims: json!({}),
        userinfo: json!({}),
        ..Default::default()
    }));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let about = json!({
        "issuer": base,
        "authorization_endpoint": format!("{base}/authorize"),
        "token_endpoint": format!("{base}/token"),
        "userinfo_endpoint": format!("{base}/userinfo"),
        "jwks_uri": format!("{base}/jwks"),
        "end_session_endpoint": format!("{base}/logout"),
        "response_types_supported": ["code"],
        "subject_types_supported": ["public"],
        "id_token_signing_alg_values_supported": ["EdDSA"],
    });
    let issuer = base.clone();
    let app = Router::new()
        .route("/.well-known/openid-configuration", get(move || async move { Json(about) }))
        .route(
            "/jwks",
            get(|State(s): State<Idp>| async move {
                let keys: Vec<_> = s
                    .lock()
                    .unwrap()
                    .published
                    .iter()
                    .map(|n| key(*n).as_verification_key())
                    .collect();
                Json(json!({ "keys": keys }))
            }),
        )
        .route(
            "/userinfo",
            get(|State(s): State<Idp>| async move {
                let s = s.lock().unwrap();
                let mut v =
                    json!({ "sub": s.claims.get("sub").cloned().unwrap_or("alice-1".into()) });
                merge(&mut v, &s.userinfo);
                Json(v)
            }),
        )
        .route(
            "/token",
            post(move |State(s): State<Idp>, Form(f): Form<HashMap<String, String>>| async move {
                use sha2::Digest;
                let s = s.lock().unwrap();
                // PKCE, as a provider checks it.
                let hashed = B64.encode(sha2::Sha256::digest(f["code_verifier"].as_bytes()));
                assert_eq!(hashed, s.challenge, "the verifier answers the challenge");
                Json(json!({
                    "access_token": "an access token", "token_type": "Bearer", "expires_in": 60,
                    "id_token": id_token(&s, &issuer),
                }))
            }),
        )
        .with_state(idp.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (base, idp)
}

fn merge(into: &mut Value, over: &Value) {
    for (k, v) in over.as_object().unwrap() {
        if v.is_null() {
            into.as_object_mut().unwrap().remove(k);
        } else {
            into[k] = v.clone();
        }
    }
}

fn id_token(s: &Told, issuer: &str) -> String {
    let now = chrono::Utc::now().timestamp();
    let mut claims = json!({
        "iss": issuer, "aud": "tapedeck", "sub": "alice-1", "iat": now, "exp": now + 300,
        "nonce": s.nonce, "preferred_username": "Alice", "name": "Alice A.",
        "email": "alice@example.com", "email_verified": true, "groups": ["listeners"],
    });
    merge(&mut claims, &s.claims);
    let head = json!({ "alg": s.alg, "typ": "JWT", "kid": format!("k{}", s.signs) });
    let body = format!("{}.{}", B64.encode(head.to_string()), B64.encode(claims.to_string()));
    let signature = match s.alg {
        "EdDSA" => key(s.signs).sign(&CoreJwsSigningAlgorithm::EdDsa, body.as_bytes()).unwrap(),
        "HS256" => CoreHmacKey::new(SECRET)
            .sign(&CoreJwsSigningAlgorithm::HmacSha256, body.as_bytes())
            .unwrap(),
        _ => vec![],
    };
    format!("{body}.{}", B64.encode(signature))
}

// ── A directory ──────────────────────────────────────────────────────────

/// (uid, password, groups)
const PEOPLE: &[(&str, &str, &[&str])] = &[
    ("bob", "bob's password", &["cn=listeners,ou=groups,dc=example,dc=com"]),
    ("carol", "carol's password", &["cn=Admins,ou=groups,dc=example,dc=com"]),
    ("twin", "x", &[]),
    ("twin", "y", &[]),
];

fn ber(tag: u8, body: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    match body.len() {
        n @ 0..=127 => out.push(n as u8),
        n => out.extend([0x82, (n >> 8) as u8, n as u8]),
    }
    out.extend(body);
    out
}

/// The first element of `b`: tag, body, and what follows it.
fn unber(b: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, rest) = b.split_first()?;
    let (&n, rest) = rest.split_first()?;
    let (len, rest) = if n < 128 {
        (n as usize, rest)
    } else {
        let k = (n & 127) as usize;
        let len = rest.get(..k)?.iter().fold(0, |a, b| (a << 8) | *b as usize);
        (len, &rest[k..])
    };
    Some((tag, rest.get(..len)?, &rest[len..]))
}

fn answer(op: &[u8]) -> Vec<Vec<u8>> {
    let done = |tag, rc: u8| ber(tag, &[ber(0x0a, &[rc]), ber(4, b""), ber(4, b"")].concat());
    let (tag, body, _) = unber(op).unwrap();
    match tag {
        // Bind: a real directory lets an empty password in, as nobody.
        0x60 => {
            let (_, _, rest) = unber(body).unwrap();
            let (_, dn, rest) = unber(rest).unwrap();
            let (_, password, _) = unber(rest).unwrap();
            let ok = password.is_empty()
                || (dn == b"cn=search" && password == b"search password")
                || PEOPLE.iter().enumerate().any(|(i, (u, p, _))| {
                    dn == format!("uid={u}+n={i},dc=example").as_bytes() && password == p.as_bytes()
                });
            vec![done(0x61, if ok { 0 } else { 49 })]
        }
        0x63 => {
            // Six fields before the filter. Only "uid is exactly" and "has a
            // uid" are understood; the second is what `*` turns into.
            let mut rest = body;
            for _ in 0..6 {
                rest = unber(rest).unwrap().2;
            }
            let (_, filter, _) = unber(rest).unwrap();
            let has = |needle: &[u8]| filter.windows(needle.len()).any(|w| w == needle);
            let mut out: Vec<Vec<u8>> = PEOPLE
                .iter()
                .enumerate()
                .filter(|(_, (u, ..))| {
                    has(&[ber(4, b"uid"), ber(4, u.as_bytes())].concat()) || has(&ber(0x87, b"uid"))
                })
                .map(|(i, (u, _, groups))| {
                    let attribute = |k: &str, v: Vec<&str>| {
                        let v: Vec<u8> = v.iter().flat_map(|v| ber(4, v.as_bytes())).collect();
                        ber(0x30, &[ber(4, k.as_bytes()), ber(0x31, &v)].concat())
                    };
                    let uuid = format!("0000-{i}");
                    let attributes = [
                        attribute("uid", vec![u]),
                        attribute("cn", vec![u]),
                        attribute("mail", vec!["alice@example.com"]),
                        attribute("entryUUID", vec![&uuid]),
                        attribute("memberOf", groups.to_vec()),
                    ];
                    let dn = format!("uid={u}+n={i},dc=example");
                    ber(0x64, &[ber(4, dn.as_bytes()), ber(0x30, &attributes.concat())].concat())
                })
                .collect();
            out.push(done(0x65, 0));
            out
        }
        _ => vec![],
    }
}

async fn directory() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut c, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut have = Vec::new();
                loop {
                    let mut buf = [0u8; 4096];
                    match c.read(&mut buf).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => have.extend(&buf[..n]),
                    }
                    while let Some((_, message, rest)) = unber(&have) {
                        let (_, id, op) = unber(message).unwrap();
                        let id = ber(2, id);
                        for a in answer(op) {
                            c.write_all(&ber(0x30, &[id.clone(), a].concat())).await.unwrap();
                        }
                        have = rest.to_vec();
                    }
                }
            });
        }
    });
    at
}

// ── Tapedeck ─────────────────────────────────────────────────────────────

struct Deck {
    dir: PathBuf,
    url: String,
    http: reqwest::Client,
}
impl Drop for Deck {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// One browser: its cookies.
#[derive(Clone, Default)]
struct Browser(HashMap<String, String>);

struct Got {
    status: u16,
    to: String,
    body: Value,
}

impl Deck {
    async fn new(settings: &str) -> Self {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("tapedeck-sign-in-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("tapedeck.kdl"), settings).unwrap();
        let log = LogLevelHandle::detached("warn").unwrap();
        let app = tapedeck::build(&Config::in_dir(&dir), log).await.unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let service = app.router().into_make_service_with_connect_info::<SocketAddr>();
        tokio::spawn(async move { axum::serve(listener, service).await.unwrap() });
        let http =
            reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
        Deck { dir, url, http }
    }

    fn set(&self, settings: &str) {
        std::fs::write(self.dir.join("tapedeck.kdl"), settings).unwrap();
    }

    async fn ask(&self, who: &mut Browser, method: &str, path: &str, body: Value) -> Got {
        let url = if path.starts_with('/') { format!("{}{path}", self.url) } else { path.into() };
        let mut r = self.http.request(method.parse().unwrap(), url);
        if !who.0.is_empty() {
            let all: Vec<_> = who.0.iter().map(|(k, v)| format!("{k}={v}")).collect();
            r = r.header(COOKIE, all.join("; "));
        }
        if !body.is_null() {
            r = r.json(&body);
        }
        let r = r.send().await.unwrap();
        for c in r.headers().get_all(SET_COOKIE) {
            let (k, v) = c.to_str().unwrap().split(';').next().unwrap().split_once('=').unwrap();
            if v.is_empty() {
                who.0.remove(k);
            } else {
                who.0.insert(k.into(), v.into());
            }
        }
        let to = r.headers().get(LOCATION).map(|v| v.to_str().unwrap().into()).unwrap_or_default();
        let status = r.status().as_u16();
        let body = serde_json::from_slice(&r.bytes().await.unwrap()).unwrap_or(Value::Null);
        Got { status, to, body }
    }

    /// The first admin, signed in.
    async fn admin(&self) -> Browser {
        let mut b = Browser::default();
        let who = json!({ "username": "admin", "password": "admin password" });
        let r = self.ask(&mut b, "POST", "/api/v1/auth/setup", who).await;
        assert!(r.status < 300, "{}", r.body);
        b
    }

    /// Leave for the provider. The address the browser would come back to.
    async fn leave(&self, idp: &Idp, b: &mut Browser, path: &str) -> String {
        let r = self.ask(b, "GET", path, Value::Null).await;
        assert_eq!(r.status, 303, "{}", r.body);
        self.sent(idp, &r.to)
    }
    fn sent(&self, idp: &Idp, to: &str) -> String {
        let to = reqwest::Url::parse(to).expect("the provider's address");
        let q: HashMap<_, _> = to.query_pairs().into_owned().collect();
        assert_eq!(q["code_challenge_method"], "S256");
        assert_eq!(q["redirect_uri"], format!("{}/api/auth/oidc/sso/callback", self.url));
        let mut s = idp.lock().unwrap();
        s.nonce = q["nonce"].clone();
        s.challenge = q["code_challenge"].clone();
        format!("/api/auth/oidc/sso/callback?code=abc&state={}", q["state"])
    }

    /// The whole trip in a new browser: where it ended, and the browser.
    async fn trip(&self, idp: &Idp) -> (String, Browser) {
        let mut b = Browser::default();
        let back = self.leave(idp, &mut b, "/api/auth/oidc/sso/login").await;
        let r = self.ask(&mut b, "GET", &back, Value::Null).await;
        assert_eq!(r.status, 303);
        (r.to, b)
    }

    async fn me(&self, b: &mut Browser) -> Value {
        self.ask(b, "GET", "/api/v1/auth/status", Value::Null).await.body
    }
    async fn password(&self, name: &str, password: &str) -> (u16, Browser) {
        let mut b = Browser::default();
        let who = json!({ "username": name, "password": password });
        (self.ask(&mut b, "POST", "/api/v1/auth/login", who).await.status, b)
    }
    async fn users(&self, admin: &mut Browser) -> HashMap<String, String> {
        let r = self.ask(admin, "GET", "/admin/users", Value::Null).await.body;
        let list = r.as_array().or_else(|| r["users"].as_array()).expect("a list of users").clone();
        let text = |u: &Value, k: &str| u[k].as_str().unwrap_or_default().to_string();
        list.iter().map(|u| (text(u, "username"), text(u, "role"))).collect()
    }
}

fn oidc(base: &str, auth: &str, more: &str) -> String {
    format!(
        "auth {{\n{auth}\n}}\noidc {{\nissuer \"{base}\"\nclient-id \"tapedeck\"\n\
         client-secret \"{SECRET}\"\nname \"Test\"\n{more}\n}}\n"
    )
}
fn ldap(at: SocketAddr, auth: &str, more: &str) -> String {
    format!(
        "auth {{\n{auth}\n}}\nldap {{\nurl \"ldap://{at}\"\nallow-insecure-plaintext #true\n\
         bind-dn \"cn=search\"\nbind-password \"search password\"\nbase-dn \"dc=example\"\n\
         user-filter \"(uid={{username}})\"\n{more}\n}}\n"
    )
}

const SIGNUP: &str = "allow-signup #true";

// ── OpenID Connect ───────────────────────────────────────────────────────

#[tokio::test]
async fn a_stranger_gets_an_account_only_where_that_is_on_and_keeps_it() {
    let (base, idp) = provider().await;
    let deck = Deck::new(&oidc(&base, "", "")).await;

    // Before setup a provider makes nobody the first admin.
    assert_eq!(deck.trip(&idp).await.0, "/login?sso=not_set_up");
    let mut admin = deck.admin().await;

    let (to, mut b) = deck.trip(&idp).await;
    assert_eq!(to, "/login?sso=no_account");
    assert_eq!(deck.me(&mut b).await["authenticated"], false);

    deck.set(&oidc(&base, SIGNUP, ""));
    let (to, mut b) = deck.trip(&idp).await;
    assert_eq!(to, "/");
    assert_eq!(deck.me(&mut b).await["authenticated"], true);
    assert_eq!(deck.users(&mut admin).await.get("alice").map(String::as_str), Some("user"));

    // The same subject under a new name is the same account.
    idp.lock().unwrap().claims = json!({ "preferred_username": "renamed" });
    assert_eq!(deck.trip(&idp).await.0, "/");
    // Another subject with a name that's taken is not.
    idp.lock().unwrap().claims = json!({ "sub": "alice-2", "preferred_username": "ALICE" });
    assert_eq!(deck.trip(&idp).await.0, "/");
    // Nor does calling yourself admin make you the admin.
    idp.lock().unwrap().claims = json!({ "sub": "eve", "preferred_username": "admin" });
    assert_eq!(deck.trip(&idp).await.0, "/");
    let users = deck.users(&mut admin).await;
    assert_eq!(users.len(), 4, "{users:?}");
    assert_eq!(users["alice-2"], "user");
    assert_eq!(users["admin-2"], "user");
}

#[tokio::test]
async fn a_sign_in_counts_once_and_only_in_the_browser_it_began_in() {
    let (base, idp) = provider().await;
    let deck = Deck::new(&oidc(&base, SIGNUP, "")).await;
    deck.admin().await;

    let mut b = Browser::default();
    let back = deck.leave(&idp, &mut b, "/api/auth/oidc/sso/login?redirect_to=/history?p=2").await;
    // Somebody else's browser, with and without a sign-in of its own.
    let mut other = Browser::default();
    assert_eq!(deck.ask(&mut other, "GET", &back, Value::Null).await.to, "/login?sso=expired");
    let r = deck.ask(&mut b.clone(), "GET", &back, Value::Null).await;
    assert_eq!(r.to, "/history?p=2");
    // Again, in the right one.
    assert_eq!(deck.ask(&mut b, "GET", &back, Value::Null).await.to, "/login?sso=expired");

    // Another browser that has the cookie of a sign-in, though not this one.
    let back = deck.leave(&idp, &mut b, "/api/auth/oidc/sso/login").await;
    deck.leave(&idp, &mut other, "/api/auth/oidc/sso/login").await;
    assert_eq!(deck.ask(&mut other, "GET", &back, Value::Null).await.to, "/login?sso=expired");

    // Only a path on this site is a place to land.
    for bad in ["https://evil.example", "//evil.example", "/%5Cevil.example", "/%09/evil.example"] {
        let mut b = Browser::default();
        let start = format!("/api/auth/oidc/sso/login?redirect_to={bad}");
        let back = deck.leave(&idp, &mut b, &start).await;
        assert_eq!(deck.ask(&mut b, "GET", &back, Value::Null).await.to, "/", "{bad}");
    }
}

#[tokio::test]
async fn a_token_that_is_not_the_providers_for_us_now_signs_nobody_in() {
    let (base, idp) = provider().await;
    let deck = Deck::new(&oidc(&base, SIGNUP, "")).await;
    let mut admin = deck.admin().await;
    let now = chrono::Utc::now().timestamp();
    let bad = [
        ("nonce", "EdDSA", 1, json!({ "nonce": "another" })),
        ("no nonce", "EdDSA", 1, json!({ "nonce": null })),
        ("audience", "EdDSA", 1, json!({ "aud": "another app" })),
        ("issuer", "EdDSA", 1, json!({ "iss": "https://evil.example" })),
        ("expired", "EdDSA", 1, json!({ "exp": now - 120 })),
        ("not yet", "EdDSA", 1, json!({ "nbf": now + 600 })),
        ("unknown key", "EdDSA", 9, json!({})),
        ("client secret as key", "HS256", 1, json!({})),
        ("unsigned", "none", 1, json!({})),
    ];
    for (what, alg, signs, claims) in bad {
        {
            let mut s = idp.lock().unwrap();
            (s.alg, s.signs, s.claims) = (alg, signs, claims);
        }
        let (to, mut b) = deck.trip(&idp).await;
        assert_eq!(to, "/login?sso=failed", "{what}");
        assert_eq!(deck.me(&mut b).await["authenticated"], false, "{what}");
    }
    assert_eq!(deck.users(&mut admin).await.len(), 1);

    // The provider changes its key: no restart, no hour's wait.
    {
        let mut s = idp.lock().unwrap();
        (s.alg, s.signs, s.claims, s.published) = ("EdDSA", 2, json!({}), vec![2]);
    }
    assert_eq!(deck.trip(&idp).await.0, "/");
    // A clock a little behind ours is nobody's fault.
    idp.lock().unwrap().claims = json!({ "exp": now - 20 });
    assert_eq!(deck.trip(&idp).await.0, "/");
}

#[tokio::test]
async fn groups_decide_who_gets_in_and_who_is_an_admin() {
    let (base, idp) = provider().await;
    let more = "allowed-groups \"listeners\" \"staff\"\nadmin-groups \"staff\"";
    let deck = Deck::new(&oidc(&base, SIGNUP, more)).await;
    let mut admin = deck.admin().await;
    let says = |v: Value| idp.lock().unwrap().claims = json!({ "groups": v });

    says(json!(["strangers"]));
    assert_eq!(deck.trip(&idp).await.0, "/login?sso=group");
    says(Value::Null);
    assert_eq!(deck.trip(&idp).await.0, "/login?sso=group", "no groups is not every group");

    says(json!(["listeners"]));
    assert_eq!(deck.trip(&idp).await.0, "/");
    assert_eq!(deck.users(&mut admin).await["alice"], "user");
    says(json!(["Staff"]));
    assert_eq!(deck.trip(&idp).await.0, "/");
    assert_eq!(deck.users(&mut admin).await["alice"], "admin");
    says(json!(["listeners"]));
    assert_eq!(deck.trip(&idp).await.0, "/");
    assert_eq!(deck.users(&mut admin).await["alice"], "user");

    // Only in the user info: asked for there.
    says(Value::Null);
    idp.lock().unwrap().userinfo = json!({ "groups": ["staff"] });
    assert_eq!(deck.trip(&idp).await.0, "/");
    assert_eq!(deck.users(&mut admin).await["alice"], "admin");

    // A provider that stops sending groups takes nobody's rights away.
    idp.lock().unwrap().userinfo = json!({});
    deck.set(&oidc(&base, SIGNUP, "admin-groups \"staff\""));
    assert_eq!(deck.trip(&idp).await.0, "/");
    assert_eq!(deck.users(&mut admin).await["alice"], "admin");
}

#[tokio::test]
async fn a_person_connects_their_own_account_and_cannot_lock_themselves_out() {
    let (base, idp) = provider().await;
    let deck = Deck::new(&oidc(&base, "", "")).await;
    let mut admin = deck.admin().await;

    let link = "/api/auth/oidc/sso/link";
    assert_eq!(
        deck.ask(&mut Browser::default(), "POST", link, Value::Null).await.status,
        401,
        "connecting takes being signed in"
    );
    let r = deck.ask(&mut admin, "POST", link, Value::Null).await;
    let back = deck.sent(&idp, r.body["url"].as_str().unwrap());
    // Signed out in between: nobody is connected to anything.
    let mut out = admin.clone();
    out.0.remove("td_session");
    let to = deck.ask(&mut out, "GET", &back, Value::Null).await.to;
    assert_eq!(to, "/settings?sso=expired#account");

    let r = deck.ask(&mut admin, "POST", link, Value::Null).await;
    let back = deck.sent(&idp, r.body["url"].as_str().unwrap());
    let to = deck.ask(&mut admin, "GET", &back, Value::Null).await.to;
    assert_eq!(to, "/settings?sso=connected#account");
    // It signs in to that account now, without accounts being made.
    let (to, mut b) = deck.trip(&idp).await;
    assert_eq!(to, "/");
    let mine = deck.ask(&mut b, "GET", "/api/auth/identities", Value::Null).await.body;
    assert_eq!(mine["has_password"], true);
    assert_eq!(mine["identities"][0]["provider"], "Test");
    assert_eq!(mine["identities"][0]["can_disconnect"], true);

    // Another account can't take it over.
    let new = json!({ "username": "dave", "password": "dave's password" });
    let r = deck.ask(&mut admin, "POST", "/admin/users", new).await;
    assert!(r.status < 300, "{}", r.body);
    let (_, mut dave) = deck.password("dave", "dave's password").await;
    let r = deck.ask(&mut dave, "POST", link, Value::Null).await;
    let back = deck.sent(&idp, r.body["url"].as_str().unwrap());
    let to = deck.ask(&mut dave, "GET", &back, Value::Null).await.to;
    assert_eq!(to, "/settings?sso=taken#account");

    // Nor see or remove somebody else's.
    let id = mine["identities"][0]["id"].as_i64().unwrap();
    let path = format!("/api/auth/identities/{id}");
    assert_eq!(deck.ask(&mut dave, "DELETE", &path, Value::Null).await.status, 404);

    // Dave's only way in is the provider once members have no passwords.
    idp.lock().unwrap().claims = json!({ "sub": "dave-1" });
    let r = deck.ask(&mut dave, "POST", link, Value::Null).await;
    let back = deck.sent(&idp, r.body["url"].as_str().unwrap());
    deck.ask(&mut dave, "GET", &back, Value::Null).await;
    deck.set(&oidc(&base, "disable-password-login #true", ""));
    let his = deck.ask(&mut dave, "GET", "/api/auth/identities", Value::Null).await.body;
    assert_eq!(his["password_usable"], false);
    let his = format!("/api/auth/identities/{}", his["identities"][0]["id"]);
    assert_eq!(deck.ask(&mut dave, "DELETE", &his, Value::Null).await.status, 409);
    assert_eq!(deck.password("dave", "dave's password").await.0, 401);
    // An admin always has theirs.
    assert_eq!(deck.password("admin", "admin password").await.0, 200);
    assert_eq!(deck.ask(&mut admin, "DELETE", &path, Value::Null).await.status, 200);

    // With no provider left the switch would lock everybody out: ignored.
    deck.set("auth {\ndisable-password-login #true\n}\n");
    assert_eq!(deck.password("dave", "dave's password").await.0, 200);
}

#[tokio::test]
async fn an_address_connects_accounts_only_when_asked_to_and_verified() {
    let (base, idp) = provider().await;
    let on = "auto-link-by-verified-email #true";
    let deck = Deck::new(&oidc(&base, "", "")).await;
    let mut admin = deck.admin().await;
    let new = json!({ "username": "alice@example.com", "password": "alice's password" });
    assert!(deck.ask(&mut admin, "POST", "/admin/users", new).await.status < 300);

    assert_eq!(deck.trip(&idp).await.0, "/login?sso=no_account", "off by default");
    deck.set(&oidc(&base, on, ""));
    idp.lock().unwrap().claims = json!({ "email_verified": false });
    assert_eq!(deck.trip(&idp).await.0, "/login?sso=no_account");
    // The word "true" is not a promise about an address from elsewhere.
    idp.lock().unwrap().claims = json!({ "email_verified": null });
    idp.lock().unwrap().userinfo = json!({ "email": "x@example.com", "email_verified": true });
    deck.set(&oidc(&base, on, "groups-claim \"nowhere\""));
    assert_eq!(deck.trip(&idp).await.0, "/login?sso=no_account");
    idp.lock().unwrap().claims = json!({});
    assert_eq!(deck.trip(&idp).await.0, "/");
    assert_eq!(deck.users(&mut admin).await.len(), 2, "no new account");
}

#[tokio::test]
async fn signing_out_ends_the_providers_session_where_set_to() {
    let (base, idp) = provider().await;
    let deck = Deck::new(&oidc(&base, SIGNUP, "")).await;
    let mut admin = deck.admin().await;
    let (_, mut b) = deck.trip(&idp).await;
    let r = deck.ask(&mut b, "POST", "/api/v1/auth/logout", Value::Null).await;
    assert_eq!(r.body, json!({ "status": "logged out" }));

    deck.set(&oidc(&base, SIGNUP, "logout #true"));
    let (_, mut b) = deck.trip(&idp).await;
    let r = deck.ask(&mut b, "POST", "/api/v1/auth/logout", Value::Null).await;
    let to = r.body["redirect"].as_str().unwrap();
    assert!(to.starts_with(&format!("{base}/logout?")) && to.contains("id_token_hint="), "{to}");
    assert_eq!(deck.me(&mut b).await["authenticated"], false);
    // A session begun with a password has nothing to end there.
    let r = deck.ask(&mut admin, "POST", "/api/v1/auth/logout", Value::Null).await;
    assert_eq!(r.body, json!({ "status": "logged out" }));
}

#[tokio::test]
async fn a_provider_that_is_down_is_said_plainly_and_only_to_an_admin_in_detail() {
    let gone = TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap();
    let deck = Deck::new(&oidc(&format!("http://{gone}"), "", "")).await;
    let mut admin = deck.admin().await;
    let mut b = Browser::default();
    let r = deck.ask(&mut b, "GET", "/api/auth/oidc/sso/login", Value::Null).await;
    assert_eq!(r.to, "/login?sso=unreachable");
    assert_eq!(deck.ask(&mut b, "GET", "/api/auth/oidc/x/login", Value::Null).await.status, 404);
    let r = deck.ask(&mut admin, "POST", "/api/auth/oidc/test", Value::Null).await;
    assert_eq!((r.status, &r.body["ok"]), (200, &json!(false)));
    assert_eq!(deck.ask(&mut b, "POST", "/api/auth/oidc/test", Value::Null).await.status, 401);

    // The client secret goes nowhere in the clear.
    deck.set(&oidc("http://sso.example.com", "", ""));
    let r = deck.ask(&mut admin, "POST", "/api/auth/oidc/test", Value::Null).await;
    assert!(r.body["message"].as_str().unwrap().contains("https://"), "{}", r.body);

    // And what a stranger is told names no address.
    let r = deck.ask(&mut b, "GET", "/api/auth/providers", Value::Null).await;
    let want =
        json!({ "password": true, "ldap": false, "oidc": [{ "id": "sso", "name": "Test" }] });
    assert_eq!(r.body, want);
}

// ── LDAP ─────────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_directory_password_signs_in_and_nothing_typed_gets_round_it() {
    let at = directory().await;
    let deck = Deck::new(&ldap(at, "", "")).await;
    let mut admin = deck.admin().await;
    assert_eq!(deck.password("bob", "bob's password").await.0, 403, "accounts aren't made");

    deck.set(&ldap(at, SIGNUP, ""));
    // An empty password is a success to a directory. `*` is everybody.
    for (name, password) in [
        ("bob", ""),
        ("bob", "wrong"),
        ("*", "bob's password"),
        ("bo*", "bob's password"),
        ("bob)(uid=*", "bob's password"),
        ("twin", "x"),
        ("nobody", "bob's password"),
    ] {
        let (status, mut b) = deck.password(name, password).await;
        assert!(matches!(status, 400 | 401), "{name:?} {password:?}: {status}");
        assert_eq!(deck.me(&mut b).await["authenticated"], false);
        // Not this test's subject, and it would soon answer for the rest.
        deck.password("admin", "admin password").await;
    }
    assert_eq!(deck.users(&mut admin).await.len(), 1);

    let (status, mut b) = deck.password("bob", "bob's password").await;
    assert_eq!(status, 200);
    assert_eq!(deck.password("bob", "bob's password").await.0, 200);
    assert_eq!(deck.users(&mut admin).await.len(), 2);
    // No Tapedeck password to change, and none to be had this way.
    let change = json!({ "current_password": "x", "new_password": "a new password" });
    let r = deck.ask(&mut b, "POST", "/api/v1/profile/password", change).await;
    assert_eq!(r.status, 409, "{}", r.body);

    // Disabled here is disabled, whatever the directory says.
    let list = deck.ask(&mut admin, "GET", "/admin/users", Value::Null).await.body;
    let list = list.as_array().or_else(|| list["users"].as_array()).unwrap().clone();
    let bob = list.iter().find(|u| u["username"] == "bob").unwrap();
    let path = format!("/admin/users/{}", bob["id"]);
    let r = deck.ask(&mut admin, "PATCH", &path, json!({ "disabled": true })).await;
    assert!(r.status < 300, "{}", r.body);
    assert_eq!(deck.password("bob", "bob's password").await.0, 403);
}

#[tokio::test]
async fn directory_groups_work_and_a_directory_that_is_down_is_not_a_wrong_password() {
    let at = directory().await;
    let more = "allowed-groups \"admins\"\nadmin-groups \"admins\"";
    let deck = Deck::new(&ldap(at, SIGNUP, more)).await;
    let mut admin = deck.admin().await;
    assert_eq!(deck.password("bob", "bob's password").await.0, 403);
    assert_eq!(deck.password("carol", "carol's password").await.0, 200);
    assert_eq!(deck.users(&mut admin).await["carol"], "admin");

    let test = json!({ "username": "carol" });
    let r = deck.ask(&mut admin, "POST", "/api/auth/ldap/test", test).await;
    assert_eq!(r.body["ok"], true, "{}", r.body);
    assert!(r.body["message"].as_str().unwrap().contains("Admins"), "{}", r.body);

    let gone = TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap();
    deck.set(&ldap(gone, SIGNUP, ""));
    assert_eq!(deck.password("carol", "carol's password").await.0, 503);
    assert_eq!(deck.password("admin", "admin password").await.0, 200);

    // Without TLS and without saying so, nothing is sent at all.
    let strict = ldap(at, SIGNUP, "").replace("allow-insecure-plaintext #true\n", "");
    deck.set(&strict);
    assert_eq!(deck.password("carol", "carol's password").await.0, 503);
}
