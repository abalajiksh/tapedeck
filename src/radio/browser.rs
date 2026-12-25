//! Radio Browser: the community's list of the world's internet stations.
//!
//! Asked by the server on a person's search, never on its own, and told only
//! what they typed. The service is a round-robin of volunteer mirrors behind
//! one name; it asks that a play is reported (`/json/url/<uuid>`), which
//! Tapedeck does not do, because that would tell a third party what somebody
//! listens to and when.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::RwLock;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::sources::egress::Egress;

const HOME: &str = "https://all.api.radio-browser.info";

/// The directory's address: the public one, or a mirror the admin runs.
pub fn home() -> String {
    URL.read().ok().and_then(|u| u.clone()).unwrap_or_else(|| HOME.into())
}

static ENABLED: AtomicBool = AtomicBool::new(true);

static URL: RwLock<Option<String>> = RwLock::new(None);

pub fn configure(on: bool, url: Option<&str>) {
    ENABLED.store(on, Ordering::Relaxed);
    if let Ok(mut u) = URL.write() {
        *u = url.map(|u| u.trim_end_matches('/').to_string()).filter(|u| !u.is_empty());
    }
}

pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

const WAIT: Duration = Duration::from_secs(12);
const MAX_BODY: usize = 4 * 1024 * 1024;

/// What to look for. Every part is optional, and all given must hold.
#[derive(Debug, Clone, Default)]
pub struct Search {
    pub name: Option<String>,
    /// ISO 3166-1 alpha-2.
    pub country: Option<String>,
    pub state: Option<String>,
    pub language: Option<String>,
    pub tag: Option<String>,
    pub codec: Option<String>,
    pub limit: u32,
    pub offset: u32,
}

/// A station the directory lists.
#[derive(Debug, Clone, PartialEq, Serialize, utoipa::ToSchema)]
pub struct FoundStation {
    pub name: String,
    /// The stream, with any redirect the directory followed already taken.
    pub stream_url: String,
    pub homepage: Option<String>,
    pub logo: Option<String>,
    /// ISO 3166-1 alpha-2.
    pub country: Option<String>,
    pub region: Option<String>,
    pub language: Option<String>,
    pub tags: Vec<String>,
    /// As the directory measured it, e.g. `MP3`, `AAC+`.
    pub codec: Option<String>,
    /// kbit/s, when known.
    pub bitrate: Option<u32>,
    pub hls: bool,
    /// The station's own track list is known (a station pack describes it),
    /// so songs are named even where the stream names none.
    pub named: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, utoipa::ToSchema)]
pub struct Country {
    pub code: String,
    pub name: String,
    pub stations: u32,
}

#[derive(Deserialize)]
struct Row {
    #[serde(default)]
    name: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    url_resolved: String,
    #[serde(default)]
    homepage: String,
    #[serde(default)]
    favicon: String,
    #[serde(default)]
    countrycode: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    language: String,
    #[serde(default)]
    tags: String,
    #[serde(default)]
    codec: String,
    #[serde(default)]
    bitrate: u32,
    #[serde(default)]
    hls: u8,
}

fn some(s: &str) -> Option<String> {
    let s = s.trim();
    (!s.is_empty()).then(|| s.chars().take(200).collect())
}

/// The directory's rows as stations. Anybody can edit the list, so an address
/// that is not a web address costs that station, or that link.
pub fn read(body: &str) -> Result<Vec<FoundStation>, String> {
    let rows: Vec<serde_json::Value> = serde_json::from_str(body)
        .map_err(|e| format!("the directory's answer made no sense: {e}"))?;
    let packs = super::packs::all();
    Ok(rows
        .into_iter()
        .filter_map(|r| serde_json::from_value::<Row>(r).ok())
        .filter_map(|r| {
            let stream_url = super::listing::clean_stream_url(&r.url_resolved)
                .or_else(|_| super::listing::clean_stream_url(&r.url))
                .ok()?;
            Some(FoundStation {
                name: some(&r.name)?,
                named: packs.find("", Some(&stream_url)).is_some_and(|s| s.now.is_some()),
                homepage: super::listing::clean_link(Some(&r.homepage)),
                logo: super::listing::clean_link(Some(&r.favicon)),
                country: some(&r.countrycode).map(|c| c.to_ascii_uppercase()),
                region: some(&r.state),
                language: some(&r.language),
                tags: r.tags.split(',').filter_map(some).take(8).collect(),
                codec: some(&r.codec).filter(|c| c != "UNKNOWN"),
                bitrate: Some(r.bitrate).filter(|b| *b > 0),
                hls: r.hls == 1,
                stream_url,
            })
        })
        .collect())
}

/// Why there was no answer, without the address: it carries the search, and
/// says nothing the person can act on.
fn unanswered(e: reqwest::Error) -> String {
    if e.is_timeout() {
        "it took too long".into()
    } else if e.is_connect() {
        "no connection could be made".into()
    } else {
        e.without_url().to_string()
    }
}

async fn get(base: &str, path: &str, query: &[(&str, String)]) -> Result<String, String> {
    let mut url = reqwest::Url::parse(base).map_err(|e| e.to_string())?;
    // A mirror may live under a path of its own.
    let path = format!("{}{path}", url.path().trim_end_matches('/'));
    url.set_path(&path);
    url.query_pairs_mut().extend_pairs(query);
    // `HOME` is ours, but its mirrors are named by DNS.
    let egress = if base == HOME { Egress::Member } else { Egress::for_owner(true) };
    egress.check_url(url.as_str()).map_err(|e| e.to_string())?;
    // Behind the instance's proxy the mirror's address is the proxy's to find,
    // so there is none here for the guard to judge.
    let client = if base == HOME && crate::outbound::described().is_some() {
        crate::outbound::builder().timeout(WAIT).build().map_err(unanswered)?
    } else {
        egress.client(WAIT)
    };
    let read = async {
        let mut resp = client.get(url).send().await.map_err(unanswered)?;
        if !resp.status().is_success() {
            return Err(format!("the directory answered {}", resp.status()));
        }
        let mut body = Vec::new();
        while let Some(c) = resp.chunk().await.map_err(unanswered)? {
            if body.len() + c.len() > MAX_BODY {
                return Err("the directory's answer is too large".into());
            }
            body.extend_from_slice(&c);
        }
        Ok(String::from_utf8_lossy(&body).into_owned())
    };
    tokio::time::timeout(WAIT, read).await.map_err(|_| "the directory took too long".to_string())?
}

/// Stations that match, most listened to first.
pub async fn search(base: &str, s: &Search) -> Result<Vec<FoundStation>, String> {
    let mut q = vec![
        ("hidebroken", "true".to_string()),
        ("order", "clickcount".into()),
        ("reverse", "true".into()),
        ("limit", s.limit.to_string()),
        ("offset", s.offset.to_string()),
    ];
    for (key, v) in [
        ("name", &s.name),
        ("countrycode", &s.country),
        ("state", &s.state),
        ("language", &s.language),
        ("tag", &s.tag),
        ("codec", &s.codec),
    ] {
        if let Some(v) = v {
            q.push((key, v.clone()));
        }
    }
    read(&get(base, "/json/stations/search", &q).await?)
}

/// Countries that have stations, most first.
pub async fn countries(base: &str) -> Result<Vec<Country>, String> {
    #[derive(Deserialize)]
    struct Row {
        name: String,
        iso_3166_1: String,
        stationcount: u32,
    }
    let q = [
        ("order", "stationcount".to_string()),
        ("reverse", "true".into()),
        ("hidebroken", "true".into()),
    ];
    let rows: Vec<Row> = serde_json::from_str(&get(base, "/json/countries", &q).await?)
        .map_err(|e| format!("the directory's answer made no sense: {e}"))?;
    Ok(rows
        .into_iter()
        .filter(|r| r.iso_3166_1.len() == 2 && r.stationcount > 0)
        .map(|r| Country { code: r.iso_3166_1, name: r.name, stations: r.stationcount })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Captured 2026-12-22.
    #[test]
    fn real_rows_become_stations_and_a_bad_one_is_left_out() {
        let mut rows: Vec<serde_json::Value> =
            serde_json::from_str(include_str!("fixtures/radio_browser.json")).unwrap();
        rows.push(serde_json::json!({"name": "x", "url": "javascript:alert(1)"}));
        rows.push(serde_json::json!({"name": 7}));
        let list = read(&serde_json::to_string(&rows).unwrap()).unwrap();
        assert_eq!(list.len(), 2);
        let fip = &list[0];
        assert_eq!((fip.name.as_str(), fip.country.as_deref()), ("FIP", Some("FR")));
        assert_eq!((fip.codec.as_deref(), fip.bitrate, fip.hls), (Some("AAC"), Some(107), true));
        assert!(fip.named, "the French pack knows it");
        assert!(read("<html>").is_err());
    }
}
