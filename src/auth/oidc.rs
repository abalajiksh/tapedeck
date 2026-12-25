//! OpenID Connect: the authorization code flow with PKCE, a state and a nonce.
//!
//! What the provider publishes about itself, its keys included, is read when
//! first needed and kept for an hour. A token signed with a key that isn't
//! among them has it read again once, so a provider may change its keys
//! without Tapedeck being restarted.
//!
//! Requests go through `outbound`: a provider at home is reached directly, one
//! on the internet through `network.proxy` if there is one. Only the operator
//! can name a provider, so it may be on the LAN. Redirects are not followed.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use openidconnect::core::{
    CoreAuthDisplay, CoreAuthPrompt, CoreAuthenticationFlow, CoreClientAuthMethod,
    CoreErrorResponseType, CoreGenderClaim, CoreJsonWebKey, CoreJweContentEncryptionAlgorithm,
    CoreJwsSigningAlgorithm, CoreRevocableToken, CoreRevocationErrorResponse,
    CoreTokenIntrospectionResponse, CoreTokenType,
};
use openidconnect::{
    AdditionalClaims, AuthType, AuthorizationCode, ClaimsVerificationError, Client, ClientId,
    ClientSecret, CsrfToken, EmptyExtraTokenFields, EndpointMaybeSet, EndpointNotSet, EndpointSet,
    IdTokenFields, IssuerUrl, LogoutRequest, Nonce, OAuth2TokenResponse, PkceCodeChallenge,
    PkceCodeVerifier, PostLogoutRedirectUrl, ProviderMetadataWithLogout, RedirectUrl, Scope,
    StandardErrorResponse, StandardTokenResponse, TokenResponse, UserInfoClaims,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::{Groups, Person};
use crate::db::identities::{ExternalId, OidcState};

pub const KIND: &str = "oidc";

const TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT: Duration = Duration::from_secs(5);
/// How long what a provider says about itself is believed.
const FRESH: Duration = Duration::from_secs(3600);
/// How far the provider's clock may be from ours.
const SKEW_SECS: i64 = 60;

#[derive(Debug, Clone, Default)]
pub struct Config {
    pub issuer: String,
    pub client_id: String,
    pub client_secret: Option<String>,
    /// In the addresses: `/api/auth/oidc/{id}/login`.
    pub id: String,
    pub name: String,
    pub scopes: Vec<String>,
    pub username_claim: String,
    pub display_name_claim: String,
    pub email_claim: String,
    pub groups_claim: String,
    pub groups: Groups,
    pub ca_file: Option<String>,
    pub logout: bool,
}

/// Why a sign-in didn't happen. The text is for the log and an admin's test,
/// never for whoever is signing in.
#[derive(Debug)]
pub enum Fail {
    /// The settings can't work as they are.
    Config(String),
    /// The provider can't be reached, or doesn't answer as one.
    Provider(String),
    /// It answered, and what it sent isn't to be believed.
    Untrusted(String),
}
impl std::fmt::Display for Fail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Fail::Config(s) | Fail::Provider(s) | Fail::Untrusted(s) => f.write_str(s),
        }
    }
}

/// Every claim the crate has no name for: groups, and whatever a provider
/// calls the rest.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Extra(Map<String, Value>);
impl AdditionalClaims for Extra {}

type Tokens = StandardTokenResponse<
    IdTokenFields<
        Extra,
        EmptyExtraTokenFields,
        CoreGenderClaim,
        CoreJweContentEncryptionAlgorithm,
        CoreJwsSigningAlgorithm,
    >,
    CoreTokenType,
>;
type Oidc = Client<
    Extra,
    CoreAuthDisplay,
    CoreGenderClaim,
    CoreJweContentEncryptionAlgorithm,
    CoreJsonWebKey,
    CoreAuthPrompt,
    StandardErrorResponse<CoreErrorResponseType>,
    Tokens,
    CoreTokenIntrospectionResponse,
    CoreRevocableToken,
    CoreRevocationErrorResponse,
    EndpointSet,
    EndpointNotSet,
    EndpointNotSet,
    EndpointNotSet,
    EndpointMaybeSet,
    EndpointMaybeSet,
>;

type Known = (Instant, Arc<ProviderMetadataWithLogout>);
static KNOWN: LazyLock<Mutex<HashMap<String, Known>>> = LazyLock::new(Default::default);

/// An error with what caused it, which is where the useful half is.
fn why(e: &dyn std::error::Error) -> String {
    let mut out = e.to_string();
    let mut next = e.source();
    while let Some(e) = next {
        let s = e.to_string();
        if !out.contains(&s) {
            out.push_str(": ");
            out.push_str(&s);
        }
        next = e.source();
    }
    out
}

impl Config {
    fn http(&self) -> Result<reqwest::Client, Fail> {
        let mut b = crate::outbound::builder()
            .timeout(TIMEOUT)
            .connect_timeout(CONNECT)
            .redirect(reqwest::redirect::Policy::none());
        if let Some(path) = &self.ca_file {
            for der in super::certificates(path).map_err(Fail::Config)? {
                let cert = reqwest::Certificate::from_der(&der)
                    .map_err(|e| Fail::Config(format!("{path}: {}", why(&e))))?;
                b = b.add_root_certificate(cert);
            }
        }
        b.build().map_err(|e| Fail::Config(why(&e)))
    }

    /// The issuer, refused when it would carry the client secret and everyone's
    /// tokens across the internet in the clear.
    fn issuer_url(&self) -> Result<IssuerUrl, Fail> {
        let url = IssuerUrl::new(self.issuer.clone())
            .map_err(|e| Fail::Config(format!("The issuer isn't an address: {e}")))?;
        let host = url.url().host_str().unwrap_or_default();
        match url.url().scheme() {
            "https" => Ok(url),
            "http" if crate::outbound::is_local(host.trim_matches(['[', ']'])) => Ok(url),
            _ => Err(Fail::Config(
                "The issuer must start with https://. http:// is taken only for an address on \
                 your own network."
                    .into(),
            )),
        }
    }

    async fn metadata(&self, again: bool) -> Result<Arc<ProviderMetadataWithLogout>, Fail> {
        let issuer = self.issuer_url()?;
        let lock = || KNOWN.lock().unwrap_or_else(|e| e.into_inner());
        if !again {
            if let Some((at, m)) = lock().get(&self.issuer) {
                if at.elapsed() < FRESH {
                    return Ok(m.clone());
                }
            }
        }
        let m = ProviderMetadataWithLogout::discover_async(issuer, &self.http()?)
            .await
            .map_err(|e| Fail::Provider(format!("The provider can't be asked: {}", why(&e))))?;
        let m = Arc::new(m);
        lock().insert(self.issuer.clone(), (Instant::now(), m.clone()));
        Ok(m)
    }

    fn client(&self, m: &ProviderMetadataWithLogout, redirect_uri: &str) -> Result<Oidc, Fail> {
        let redirect = RedirectUrl::new(redirect_uri.to_string())
            .map_err(|e| Fail::Config(format!("The redirect address isn't one: {e}")))?;
        // Basic is what the standard assumes, so it's used unless a provider
        // says it takes the secret only in the body.
        let methods = m.token_endpoint_auth_methods_supported();
        let body_only = methods.is_some_and(|l| {
            l.contains(&CoreClientAuthMethod::ClientSecretPost)
                && !l.contains(&CoreClientAuthMethod::ClientSecretBasic)
        });
        Ok(Client::from_provider_metadata(
            m.clone(),
            ClientId::new(self.client_id.clone()),
            self.client_secret.clone().map(ClientSecret::new),
        )
        .set_auth_type(if body_only { AuthType::RequestBody } else { AuthType::BasicAuth })
        .set_redirect_uri(redirect))
    }

    /// Begin: where to send the browser, the `state` it carries there, and
    /// what to remember until it comes back.
    pub async fn begin(
        &self,
        redirect_uri: String,
        redirect_to: String,
        link_user_id: Option<i64>,
    ) -> Result<(String, String, OidcState), Fail> {
        let m = self.metadata(false).await?;
        let client = self.client(&m, &redirect_uri)?;
        let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
        let mut ask = client
            .authorize_url(
                CoreAuthenticationFlow::AuthorizationCode,
                CsrfToken::new_random,
                Nonce::new_random,
            )
            .set_pkce_challenge(challenge);
        // `openid` is always sent by the crate.
        for s in self.scopes.iter().filter(|s| s.as_str() != "openid") {
            ask = ask.add_scope(Scope::new(s.clone()));
        }
        let (url, state, nonce) = ask.url();
        let keep = OidcState {
            nonce: nonce.secret().clone(),
            pkce_verifier: verifier.secret().clone(),
            redirect_uri,
            redirect_to,
            link_user_id,
        };
        Ok((url.to_string(), state.secret().clone(), keep))
    }

    /// The browser is back with a code: who is it? Also the raw ID token, for
    /// signing out there later.
    pub async fn finish(&self, code: String, s: &OidcState) -> Result<(Person, String), Fail> {
        let http = self.http()?;
        let mut m = self.metadata(false).await?;
        let mut client = self.client(&m, &s.redirect_uri)?;
        let tokens = client
            .exchange_code(AuthorizationCode::new(code))
            .map_err(|e| Fail::Provider(format!("The provider names no token address: {e}")))?
            .set_pkce_verifier(PkceCodeVerifier::new(s.pkce_verifier.clone()))
            .request_async(&http)
            .await
            .map_err(|e| Fail::Provider(format!("The code wasn't taken: {}", why(&e))))?;
        let id_token = tokens
            .id_token()
            .ok_or_else(|| Fail::Untrusted("The provider sent no ID token".into()))?;

        let nonce = Nonce::new(s.nonce.clone());
        let mut checked = id_token.claims(&verifier(&client), &nonce);
        if matches!(checked, Err(ClaimsVerificationError::SignatureVerification(_))) {
            // Perhaps signed with a key made since the keys were read. The
            // token came from the provider itself, so nobody else can cause
            // this.
            m = self.metadata(true).await?;
            client = self.client(&m, &s.redirect_uri)?;
            checked = id_token.claims(&verifier(&client), &nonce);
        }
        let claims = checked
            .map_err(|e| Fail::Untrusted(format!("The ID token is refused: {}", why(&e))))?;
        let mut said = as_map(claims)?;
        // The one time claim the crate leaves alone.
        let now = chrono::Utc::now().timestamp();
        if said.get("nbf").and_then(Value::as_f64).is_some_and(|t| t > (now + SKEW_SECS) as f64) {
            return Err(Fail::Untrusted("The ID token is refused: not valid yet".into()));
        }
        let subject = claims.subject().clone();

        // Many providers keep the ID token small and answer the rest here.
        let wanted =
            [&self.username_claim, &self.display_name_claim, &self.email_claim, &self.groups_claim];
        if wanted.iter().any(|k| !said.contains_key(k.as_str())) {
            if let Ok(ask) = client.user_info(tokens.access_token().clone(), Some(subject.clone()))
            {
                let more: Result<UserInfoClaims<Extra, CoreGenderClaim>, _> =
                    ask.request_async(&http).await;
                match more {
                    Ok(more) => {
                        for (k, v) in as_map(&more)? {
                            // The verified flag belongs to the address it came
                            // with.
                            if k == "email_verified" && said.contains_key("email") {
                                continue;
                            }
                            said.entry(k).or_insert(v);
                        }
                    }
                    Err(e) => tracing::warn!("🔑 The provider's user info: {}", why(&e)),
                }
            }
        }
        Ok((self.person(subject.to_string(), &said), id_token.to_string()))
    }

    fn person(&self, subject: String, said: &Map<String, Value>) -> Person {
        let text = |k: &str| {
            let v = said.get(k)?;
            let s = v.as_str().map(str::to_string).or_else(|| v.is_number().then(|| v.to_string()));
            s.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
        };
        let groups = said.get(&self.groups_claim).and_then(|v| match v {
            Value::Array(a) => {
                Some(a.iter().filter_map(|g| g.as_str().map(str::to_string)).collect())
            }
            Value::String(s) => Some(crate::config::layers::Val::One(s.clone()).list()),
            _ => None,
        });
        Person {
            id: ExternalId {
                provider_type: KIND,
                provider_id: self.issuer.clone(),
                subject,
                username: text(&self.username_claim),
                email: text(&self.email_claim),
                // Only the standard address has a standard "verified" beside it.
                email_verified: self.email_claim == "email"
                    && said.get("email_verified").and_then(Value::as_bool) == Some(true),
            },
            display_name: text(&self.display_name_claim),
            groups,
        }
    }

    /// Where to send a browser to end its session at the provider too.
    pub async fn logout_url(&self, id_token: Option<&str>, back_to: &str) -> Option<String> {
        if !self.logout {
            return None;
        }
        let m = self.metadata(false).await.ok()?;
        let end = m.additional_metadata().end_session_endpoint.clone()?;
        let mut ask = LogoutRequest::from(end).set_client_id(ClientId::new(self.client_id.clone()));
        if let Ok(back) = PostLogoutRedirectUrl::new(back_to.to_string()) {
            ask = ask.set_post_logout_redirect_uri(back);
        }
        // The hint goes in as it was issued; the crate would want it parsed.
        let mut url = ask.http_get_url();
        if let Some(t) = id_token {
            url.query_pairs_mut().append_pair("id_token_hint", t);
        }
        Some(url.to_string())
    }

    /// For an admin's test: ask the provider about itself, afresh.
    pub async fn test(&self) -> Result<String, Fail> {
        let m = self.metadata(true).await?;
        if m.token_endpoint().is_none() {
            return Err(Fail::Provider("The provider names no token address".into()));
        }
        let keys = m.jwks().keys().len();
        if keys == 0 {
            return Err(Fail::Provider("The provider publishes no signing keys".into()));
        }
        Ok(format!(
            "The provider answers, with {keys} signing key{}. The client id and secret are only \
             checked when somebody signs in.",
            if keys == 1 { "" } else { "s" }
        ))
    }
}

/// Signature by a key of the provider's own, this client the audience, this
/// provider the issuer, not run out. Never an HMAC: that key is the client
/// secret, which isn't only the provider's.
fn verifier(client: &Oidc) -> openidconnect::IdTokenVerifier<'_, CoreJsonWebKey> {
    use CoreJwsSigningAlgorithm::*;
    client
        .id_token_verifier()
        .set_allowed_algs([
            RsaSsaPkcs1V15Sha256,
            RsaSsaPkcs1V15Sha384,
            RsaSsaPkcs1V15Sha512,
            RsaSsaPssSha256,
            RsaSsaPssSha384,
            RsaSsaPssSha512,
            EcdsaP256Sha256,
            EcdsaP384Sha384,
            EdDsa,
        ])
        .set_time_fn(|| chrono::Utc::now() - chrono::Duration::seconds(SKEW_SECS))
}

fn as_map(claims: &impl Serialize) -> Result<Map<String, Value>, Fail> {
    match serde_json::to_value(claims) {
        Ok(Value::Object(m)) => Ok(m),
        Ok(_) => Ok(Map::new()),
        Err(e) => Err(Fail::Untrusted(format!("The claims can't be read: {e}"))),
    }
}
