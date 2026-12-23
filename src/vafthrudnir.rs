//! Vafthrudnir — the library's own pure-DSP analysis, read back.
//!
//! Vafthrudnir decodes the files in a music library and stores, per file (or
//! per track of an SACD image or a cue-sheet album image): Crête's loudness
//! and dynamic range, Essentia's rhythm, key and timbre descriptors, an
//! AcoustID fingerprint, and time series (waveform, loudness curve, beats).
//! No machine learning: every figure is a measurement.
//!
//! ## The same shape as [`crate::amai`], on purpose
//!
//! This is the **talking layer only**, a pull client: Tapedeck asks,
//! Vafthrudnir answers, and nothing is pushed, leased or proxied. Like amai,
//! `/api/health` answers without a credential, so *reachable* and
//! *credentialled* are separately answerable, and a miss is an answer kept
//! apart from could-not-ask by [`Lookup`].
//!
//! ## The join key is the file path, not a provider id
//!
//! amai indexes the media server itself, so it can be asked by ratingKey.
//! Vafthrudnir never talks to a media server: it knows files. So the join is
//! two steps: ask the media server for the item's file ([`item_path`]: Plex
//! `Media.Part.file`, Jellyfin/Emby `Path`, Navidrome's `getSong` path), then
//! ask Vafthrudnir for that path, naming the server ([`server_name`]: the
//! source's label). Vafthrudnir's own per-server path maps turn the media
//! server's view of the path into its own, so a Plex container that mounts
//! the music at `/data/music` and a NAS that sees `/volume1/music` agree.
//!
//! Navidrome reports a path made up from the tags unless *Report Real Path*
//! is switched on for the player Tapedeck logs in as; a relative path is
//! reported as that, rather than sent and missed.
//!
//! ## Both projects are AGPL-3.0-only
//!
//! Nothing is vendored either way.

use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::time::Duration;

use crate::db::UserSource;

/// The breaker key and the label Settings → Operations shows.
pub const SERVICE: &str = "Vafthrudnir";

/// `app_settings` keys. Server-wide and admin-set, like amai's.
pub const URL_KEY: &str = "vafthrudnir_url";
pub const TOKEN_KEY: &str = "vafthrudnir_token";

/// Outside Vafthrudnir's token barrier, as amai's is outside theirs.
const HEALTH_PATH: &str = "/api/health";

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// Indexed reads on a LAN box; a stored analysis is a few hundred KB.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// One metadata read on the user's own media server.
const MEDIA_SERVER_TIMEOUT: Duration = Duration::from_secs(15);

/// Whether Vafthrudnir has an answer, kept apart from whether it could be
/// asked: `Err` is *could not ask*, `NotAnalysed` is *asked, and no*.
///
/// The reason is Vafthrudnir's own (`no_such_file`, `queued`,
/// `analysis_failed`, `tracks`, ...): each is "not analysed" but for a
/// different, fixable cause, and `no_such_file` usually means a path map.
#[derive(Debug, Clone, PartialEq)]
pub enum Lookup<T> {
    Found(T),
    NotAnalysed { reason: String, message: String },
}

/// `/api/v1/external/summary`.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct Summary {
    pub version: String,
    pub analysis_signature: String,
    pub files: i64,
    pub checked: i64,
    pub analyses: SummaryAnalyses,
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct SummaryAnalyses {
    pub done: i64,
    pub queued: i64,
    pub failed: i64,
}

/// One stored analysis. `analysis` is Vafthrudnir's document
/// (`vafthrudnir.analysis/1`) carried verbatim: no feature reads it yet, and
/// the first one decides what to make of it rather than this module guessing.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Analysis {
    pub root: String,
    pub path: String,
    pub track: i64,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub analysed_at: Option<i64>,
    pub analysis_signature: String,
    pub analysis: serde_json::Value,
}

#[derive(Debug, Clone)]
pub struct Vafthrudnir {
    base: String,
    token: Option<String>,
    http: reqwest::Client,
}

impl Vafthrudnir {
    pub fn new(url: &str, token: Option<String>) -> Result<Self> {
        let base = url.trim().trim_end_matches('/').to_string();
        if base.is_empty() {
            return Err(anyhow!("Vafthrudnir has no address configured"));
        }
        if !base.starts_with("http://") && !base.starts_with("https://") {
            return Err(anyhow!(
                "Vafthrudnir's address must start with http:// or https:// — got {base}"
            ));
        }
        let http = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT)
            .build()?;
        Ok(Self { base, token: token.filter(|t| !t.trim().is_empty()), http })
    }

    pub fn base_url(&self) -> &str {
        &self.base
    }

    pub fn has_token(&self) -> bool {
        self.token.is_some()
    }

    /// The one door: breaker, bearer header and cause chain stated once.
    async fn get(&self, path: &str, query: &[(&str, &str)]) -> Result<reqwest::Response> {
        if let Some(left) = crate::sinks::health().skip_for(SERVICE) {
            return Err(anyhow!("{SERVICE} is being skipped for another {}s", left.as_secs()));
        }
        let mut req = self.http.get(format!("{}{path}", self.base));
        if !query.is_empty() {
            req = req.query(query);
        }
        if let Some(t) = &self.token {
            req = req.bearer_auth(t);
        }
        match req.send().await {
            Ok(resp) => {
                crate::sinks::health().record_ok(SERVICE);
                Ok(resp)
            }
            Err(e) => {
                let detail = crate::logging::error_chain(&e);
                crate::sinks::health().record_failure(SERVICE, &detail);
                Err(anyhow!("{detail}"))
            }
        }
    }

    /// Is anything there at all? Unauthenticated on purpose.
    pub async fn reachable(&self) -> Result<()> {
        let resp = self.get(HEALTH_PATH, &[]).await?;
        let status = resp.status();
        if !status.is_success() {
            return Err(anyhow!("Vafthrudnir answered {status} at {HEALTH_PATH}"));
        }
        Ok(())
    }

    /// Counts, and the credential check.
    pub async fn summary(&self) -> Result<Summary> {
        let resp = self.get("/api/v1/external/summary", &[]).await?;
        self.decode(resp, "/api/v1/external/summary").await
    }

    /// The analysis of one file as `server` sees it; `track` for an SACD or
    /// cue-sheet image, `None` for a plain file.
    pub async fn analysis(
        &self,
        server: &str,
        path: &str,
        track: Option<u32>,
    ) -> Result<Lookup<Analysis>> {
        let track_s = track.map(|t| t.to_string());
        let mut query = vec![("server", server), ("path", path)];
        if let Some(t) = &track_s {
            query.push(("track", t));
        }
        let resp = self.get("/api/v1/external/analysis", &query).await?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            // An answer, with Vafthrudnir's reason for it.
            #[derive(Deserialize)]
            struct Miss {
                #[serde(default)]
                reason: String,
                #[serde(default)]
                error: String,
            }
            let miss: Miss = resp
                .json()
                .await
                .map_err(|e| anyhow!("Vafthrudnir sent an unreadable 404: {e}"))?;
            return Ok(Lookup::NotAnalysed { reason: miss.reason, message: miss.error });
        }
        self.decode(resp, "/api/v1/external/analysis").await.map(Lookup::Found)
    }

    async fn decode<T: serde::de::DeserializeOwned>(
        &self,
        resp: reqwest::Response,
        path: &str,
    ) -> Result<T> {
        let status = resp.status();
        if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
            return Err(anyhow!(
                "Vafthrudnir rejected the token ({status}). Make a new one in Vafthrudnir's Settings → Tapedeck."
            ));
        }
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(anyhow!(
                "Vafthrudnir answered {status} at {path}: {}",
                body.chars().take(200).collect::<String>()
            ));
        }
        resp.json::<T>()
            .await
            .map_err(|e| anyhow!("Vafthrudnir sent something unreadable at {path}: {e}"))
    }
}

/// The name Vafthrudnir's path maps know this media server by: the source's
/// label, which is what tells two servers of one kind apart here too.
pub fn server_name(source: &UserSource) -> String {
    if source.label.trim().is_empty() {
        source.kind.clone()
    } else {
        source.label.trim().to_string()
    }
}

/// Where the media server keeps an item: the file Vafthrudnir will know.
///
/// `Ok(None)` is the server answering that it has no file for the item (or
/// only a made-up one); `Err` is not being able to ask. Uses the source's own
/// egress rule, as every other request to it does.
///
/// Every error drops its URL: a Subsonic query carries `t` and `s`, which
/// together are as good as the password, and errors reach logs and responses.
pub async fn item_path(source: &UserSource, item_id: &str) -> Result<Option<String>> {
    let egress = source.egress();
    egress.check_url(&source.url).map_err(|e| anyhow!("{e}"))?;
    let http = egress.client(MEDIA_SERVER_TIMEOUT);
    let base = source.url.trim_end_matches('/');
    match source.kind.as_str() {
        "plex" => {
            let token =
                source.credential("token").ok_or_else(|| anyhow!("Plex token is missing"))?;
            let v: serde_json::Value = http
                .get(format!("{base}/library/metadata/{}", urlencoding::encode(item_id)))
                .header("X-Plex-Token", token)
                .header("Accept", "application/json")
                .send()
                .await
                .map_err(reqwest::Error::without_url)?
                .error_for_status()
                .map_err(reqwest::Error::without_url)?
                .json()
                .await
                .map_err(reqwest::Error::without_url)?;
            Ok(plex_file(&v))
        }
        "jellyfin" | "emby" => {
            use crate::sources::mediabrowser::{Flavour, MediaBrowserAuth};
            let key = source.credential("api_key").ok_or_else(|| anyhow!("API key is missing"))?;
            let flavour = if source.kind == "emby" { Flavour::Emby } else { Flavour::Jellyfin };
            let v: serde_json::Value = http
                .get(format!("{base}/Items"))
                .query(&[("Ids", item_id), ("Fields", "Path")])
                .mb_auth(flavour, &key)
                .send()
                .await
                .map_err(reqwest::Error::without_url)?
                .error_for_status()
                .map_err(reqwest::Error::without_url)?
                .json()
                .await
                .map_err(reqwest::Error::without_url)?;
            Ok(v["Items"][0]["Path"].as_str().filter(|p| !p.is_empty()).map(str::to_string))
        }
        "navidrome" => {
            let (Some(user), Some(password)) =
                (source.credential("username"), source.credential("password"))
            else {
                return Err(anyhow!("Navidrome credentials are missing"));
            };
            use rand::Rng;
            let salt: String =
                (0..12).map(|_| rand::rng().sample(rand::distr::Alphanumeric) as char).collect();
            let token = format!("{:x}", md5::compute(format!("{password}{salt}")));
            let v: serde_json::Value = http
                .get(format!("{base}/rest/getSong"))
                .query(&[
                    ("id", item_id),
                    ("u", user.as_str()),
                    ("t", token.as_str()),
                    ("s", salt.as_str()),
                    ("v", "1.16.1"),
                    ("c", env!("CARGO_PKG_NAME")),
                    ("f", "json"),
                ])
                .send()
                .await
                .map_err(reqwest::Error::without_url)?
                .error_for_status()
                .map_err(reqwest::Error::without_url)?
                .json()
                .await
                .map_err(reqwest::Error::without_url)?;
            navidrome_path(&v)
        }
        other => Err(anyhow!("a {other} source has no files to look up")),
    }
}

/// `MediaContainer.Metadata[0].Media[0].Part[0].file`.
fn plex_file(v: &serde_json::Value) -> Option<String> {
    v["MediaContainer"]["Metadata"][0]["Media"][0]["Part"][0]["file"]
        .as_str()
        .filter(|f| !f.is_empty())
        .map(str::to_string)
}

/// A Subsonic `song.path`, refused when it is the relative, tag-built one.
fn navidrome_path(v: &serde_json::Value) -> Result<Option<String>> {
    let Some(p) = v["subsonic-response"]["song"]["path"].as_str().filter(|p| !p.is_empty()) else {
        return Ok(None);
    };
    if !p.starts_with('/') && !p.as_bytes().get(1).is_some_and(|c| *c == b':') {
        return Err(anyhow!(
            "Navidrome reported a path made up from the tags ({p}); switch on Report Real Path \
             for the player Tapedeck uses"
        ));
    }
    Ok(Some(p.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_address_without_a_scheme_is_refused_rather_than_guessed_at() {
        assert!(Vafthrudnir::new("192.168.178.20:8780", None).is_err());
        assert!(Vafthrudnir::new("", None).is_err());
        assert_eq!(
            Vafthrudnir::new("http://box:8780/", None).unwrap().base_url(),
            "http://box:8780"
        );
    }

    #[test]
    fn a_blank_token_is_no_token() {
        assert!(!Vafthrudnir::new("http://box:8780", Some("  ".into())).unwrap().has_token());
    }

    #[test]
    fn the_plex_file_is_the_first_part_of_the_first_media() {
        let v = json!({"MediaContainer": {"Metadata": [{"Media": [{"Part": [{"file": "/data/music/A/01.flac"}]}]}]}});
        assert_eq!(plex_file(&v).as_deref(), Some("/data/music/A/01.flac"));
        assert_eq!(plex_file(&json!({"MediaContainer": {"Metadata": []}})), None);
    }

    #[test]
    fn a_made_up_navidrome_path_is_said_to_be_one_not_sent() {
        let real = json!({"subsonic-response": {"song": {"path": "/music/A/01.flac"}}});
        assert_eq!(navidrome_path(&real).unwrap().as_deref(), Some("/music/A/01.flac"));
        let made_up =
            json!({"subsonic-response": {"song": {"path": "Artist/Album/01 - Title.flac"}}});
        assert!(navidrome_path(&made_up).is_err());
        let windows = json!({"subsonic-response": {"song": {"path": "D:\\Music\\01.flac"}}});
        assert!(navidrome_path(&windows).unwrap().is_some());
    }

    #[test]
    fn not_analysed_is_an_answer_and_not_a_failure() {
        let miss: Lookup<Analysis> =
            Lookup::NotAnalysed { reason: "queued".into(), message: String::new() };
        assert!(!matches!(miss, Lookup::Found(_)));
    }
}
