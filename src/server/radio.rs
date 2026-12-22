//! The Radio page: the station list, presets, the tuner, today's schedule and
//! the air log with its review queue.
//!
//! Reads take a session or a token with `read`; anything that changes a
//! preset, the settings or the tuner takes `write`. Tuning in opens a stream
//! from this server for as long as it runs, which is why it is a write and
//! not a read.
//!
//! The model is `crate::radio`; read its module docs before changing what
//! becomes a listen.

use crate::server::JsonObject;
use axum::{
    extract::{Path, Query, State},
    http::{header, StatusCode},
    response::{IntoResponse, Json},
    routing::{get, post},
    Router,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tracing::{error, info};

use super::auth::{ReadAuth, WriteAuth};
use super::models::ErrorResponse;
use super::AppState;
use crate::db::{AirLogEntry, NewWebStation, RadioPreset, RadioSession, WebStationChange};
use crate::openapi::{BadRequest, Forbidden, NotFound, Unauthorized};
use crate::radio::listing::{self, ExportStation};
use crate::radio::station::{clean_rules, StationRules, MAX_DWELL};
use crate::radio::{self, RadioSettings, ScheduleOut, TunerStatus};
use crate::radiodns::directory::DirectoryStation;
use crate::radiodns::{self as rdns, Bearer, StationLookup};
use crate::sources::egress::Egress;
use crate::sources::NavidromeSource;

pub(super) fn err(code: u16, msg: impl Into<String>) -> axum::response::Response {
    let status = StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (status, Json(ErrorResponse { code, error: msg.into() })).into_response()
}

/// Today in the listener's own zone — a broadcaster's day is local, and so is
/// "what is on tonight".
async fn today(state: &AppState, user_id: i64) -> chrono::NaiveDate {
    let tz = crate::server::scrobbles::user_tz_for(state, user_id).await;
    chrono::Utc::now().with_timezone(&tz).date_naive()
}

/// A dial position as typed, normalised for its band: `95,8` → `95.8`,
/// `5c` → `5C`. Empty clears.
pub(super) fn normalise_dial(band: &str, dial: &str) -> Result<Option<String>, String> {
    let dial = dial.trim();
    if dial.is_empty() {
        return Ok(None);
    }
    match band {
        "fm" => rdns::fm_code(dial)
            .map(|code| {
                let khz10: u32 = code.parse().unwrap_or(0);
                Some(format!("{:.1}", f64::from(khz10) / 100.0))
            })
            .ok_or_else(|| "An FM frequency is in MHz between 87.5 and 108, e.g. 95.8".into()),
        _ => rdns::dab_channel(dial)
            .map(Some)
            .ok_or_else(|| "A DAB channel is a block from 5A to 13F, e.g. 5C".into()),
    }
}

pub(super) fn clean_text(s: Option<&str>, max: usize) -> Option<String> {
    s.map(str::trim).filter(|s| !s.is_empty()).map(|s| s.chars().take(max).collect())
}

// ═══════════════════════════════════════════════════════════
//  Stations
// ═══════════════════════════════════════════════════════════

#[derive(Serialize, utoipa::ToSchema)]
pub struct StationList {
    pub stations: Vec<DirectoryStation>,
    /// Every broadcaster area present, for the Browse chips.
    pub regions: Vec<String>,
    /// Every genre label present, most common first.
    pub genres: Vec<String>,
    pub note: &'static str,
}

// GET /api/v1/radio/stations — every station that can be picked.
/// Every station that can be picked.
///
/// Scope: `read`. German public radio for now: every service the nine ARD
/// broadcasters list in their RadioDNS service information, fetched by the
/// server and kept for a day. FM frequency, DAB channel and city are not in
/// that data, which is why a preset asks for them.
#[utoipa::path(
    get,
    path = "/api/v1/radio/stations",
    tag = "Radio",
    security(("apiToken" = ["read"]), ("sessionCookie" = [])),
    responses(
        (status = 200, description = "OK. Empty when no broadcaster could be reached.", body = StationList),
        (status = 401, response = Unauthorized),
    )
)]
async fn stations(
    State(state): State<Arc<AppState>>,
    ReadAuth { .. }: ReadAuth,
) -> impl IntoResponse {
    let list = state.radio.directory.stations().await;
    let mut regions: Vec<String> = Vec::new();
    // Keyed case-folded: broadcasters spell one label two ways ("Easy
    // Listening", "Easy listening"), and the first spelling seen is shown.
    let mut genres: std::collections::HashMap<String, (String, usize)> = Default::default();
    for s in list.iter() {
        if !regions.contains(&s.region) {
            regions.push(s.region.clone());
        }
        for g in &s.genres {
            genres.entry(g.to_lowercase()).or_insert_with(|| (g.clone(), 0)).1 += 1;
        }
    }
    regions.sort();
    let mut genres: Vec<(String, usize)> = genres.into_values().collect();
    genres.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    Json(StationList {
        stations: list.to_vec(),
        regions,
        genres: genres.into_iter().map(|(g, _)| g).collect(),
        note: "German public radio (ARD), as its broadcasters list it. Stations from \
               anywhere else are under Internet stations.",
    })
    .into_response()
}

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct LookupQuery {
    /// `fm:<gcc>.<pi>.<freq>` or `dab:<gcc>.<eid>.<sid>.<scids>`, e.g.
    /// `fm:de0.d3c3.09440`.
    #[param(
        example = "fm:de0.d3c3.09440",
        pattern = "^\\s*([fF][mM]:[0-9a-fA-F]{3}\\.[0-9a-fA-F]{4}\\.[0-9]{5}|[dD][aA][bB]:[0-9a-fA-F]{3}\\.[0-9a-fA-F]{4}\\.([0-9a-fA-F]{4}|[0-9a-fA-F]{8})\\.[0-9a-fA-F])\\s*$"
    )]
    pub bearer: String,
    /// `YYYY-MM-DD`; today in your timezone when absent.
    #[param(pattern = "^\\s*([0-9]{4}-(0?[1-9]|1[0-2])-(0?[1-9]|[12][0-9]|3[01]))?\\s*$")]
    pub date: Option<String>,
}

// GET /api/v1/radio/lookup — any station by its broadcast identifiers.
/// Any station by its broadcast identifiers.
///
/// Scope: `read`. Resolves a bearer through RadioDNS to its broadcaster and
/// returns that broadcaster's description of the service and one day's
/// schedule. Works for stations outside the station list — any broadcaster
/// that runs RadioDNS — and is how one is identified from what a radio
/// shows (PI code and frequency, or ensemble and service ID).
#[utoipa::path(
    get,
    path = "/api/v1/radio/lookup",
    operation_id = "radio_lookup",
    tag = "Radio",
    security(("apiToken" = ["read"]), ("sessionCookie" = [])),
    params(LookupQuery),
    responses(
        (status = 200, description = "Found.", body = StationLookup),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 404, description = "Not in RadioDNS, or the broadcaster publishes no service information.", body = ErrorResponse),
        (status = 502, description = "DNS or the broadcaster's server failed.", body = ErrorResponse),
    )
)]
async fn lookup(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
    Query(q): Query<LookupQuery>,
) -> impl IntoResponse {
    let bearer = match Bearer::parse(&q.bearer) {
        Ok(b) => b,
        Err(e) => return err(400, e),
    };
    let date = match q.date.as_deref().map(str::trim).filter(|d| !d.is_empty()) {
        Some(d) => match chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d") {
            Ok(d) => d,
            Err(_) => return err(400, "The date is YYYY-MM-DD"),
        },
        None => today(&state, user.user_id).await,
    };
    match rdns::lookup(&bearer, date, Egress::for_owner(user.is_admin)).await {
        Ok(found) => Json(found).into_response(),
        Err(e @ (rdns::LookupError::NotInRadioDns(_) | rdns::LookupError::NoSpi { .. })) => {
            err(404, e.to_string())
        }
        Err(e) => err(502, e.to_string()),
    }
}

// ═══════════════════════════════════════════════════════════
//  Presets
// ═══════════════════════════════════════════════════════════

#[derive(Serialize, utoipa::ToSchema)]
pub struct PresetList {
    pub presets: Vec<RadioPreset>,
}

// GET /api/v1/radio/presets — your presets, in order.
/// Your presets, in order.
///
/// Scope: `read`.
#[utoipa::path(
    get,
    path = "/api/v1/radio/presets",
    tag = "Radio",
    security(("apiToken" = ["read"]), ("sessionCookie" = [])),
    responses(
        (status = 200, description = "OK.", body = PresetList),
        (status = 401, response = Unauthorized),
    )
)]
async fn list_presets(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
) -> impl IntoResponse {
    match state.db.radio_presets(user.user_id).await {
        Ok(presets) => Json(PresetList { presets }).into_response(),
        Err(e) => err(500, e.to_string()),
    }
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct NewPreset {
    /// A station list id, e.g. `de0.d3c3`.
    pub station_id: String,
    /// `fm` or `dab` — which you listen to it on.
    #[schema(pattern = "^(fm|dab)$")]
    pub band: String,
    /// MHz for FM (`95.8`), the channel block for DAB (`5C`).
    pub dial: Option<String>,
    /// At most 60 characters.
    pub city: Option<String>,
}

// POST /api/v1/radio/presets — save a station.
/// Save a station as a preset.
///
/// Scope: `write`. One preset per station and band.
#[utoipa::path(
    post,
    path = "/api/v1/radio/presets",
    tag = "Radio",
    security(("apiToken" = ["write"]), ("sessionCookie" = [])),
    request_body = NewPreset,
    responses(
        (status = 201, description = "Saved.", body = RadioPreset),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 404, description = "Not in the station list.", body = ErrorResponse),
        (status = 409, description = "Already a preset on that band.", body = ErrorResponse),
        (status = 503, description = "No station list: no broadcaster could be reached. Try again in a minute.", body = ErrorResponse),
    )
)]
async fn add_preset(
    State(state): State<Arc<AppState>>,
    WriteAuth { user }: WriteAuth,
    JsonObject(body): JsonObject<NewPreset>,
) -> impl IntoResponse {
    let band = body.band.trim().to_ascii_lowercase();
    if band == "web" {
        return err(400, "A web station is added by its address: POST /api/v1/radio/web-stations");
    }
    if band != "fm" && band != "dab" {
        return err(400, "The band is fm or dab");
    }
    // An empty list is "could not ask", not "no such station" (#125): with no
    // broadcaster reachable every id would otherwise be a 404.
    let list = state.radio.directory.stations().await;
    if list.is_empty() {
        return err(503, "The station list could not be fetched just now — try again in a minute");
    }
    let Some(station) = list.iter().find(|s| s.id == body.station_id.trim()).cloned() else {
        return err(404, "That station is not in the station list");
    };
    if !station.has_band(&band) {
        return err(400, format!("{} is not broadcast on {}", station.name, band.to_uppercase()));
    }
    let dial = match normalise_dial(&band, body.dial.as_deref().unwrap_or("")) {
        Ok(d) => d,
        Err(e) => return err(400, e),
    };
    let city = clean_text(body.city.as_deref(), 60);
    match state
        .db
        .add_radio_preset(
            user.user_id,
            &station.id,
            &station.name,
            station.short_name.as_deref(),
            &band,
            dial.as_deref(),
            city.as_deref(),
        )
        .await
    {
        Ok(Some(p)) => (StatusCode::CREATED, Json(p)).into_response(),
        Ok(None) => {
            err(409, format!("{} on {} is already a preset", station.name, band.to_uppercase()))
        }
        Err(e) => err(500, e.to_string()),
    }
}

/// Each field distinguishes absent ("leave alone") from `null` ("clear").
#[derive(Deserialize, utoipa::ToSchema)]
pub struct PresetUpdate {
    /// FM and DAB only.
    #[serde(default, deserialize_with = "double_option_str")]
    #[schema(value_type = Option<String>)]
    pub dial: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option_str")]
    #[schema(value_type = Option<String>)]
    pub city: Option<Option<String>>,
    /// Order on the preset row, from 1.
    pub position: Option<i64>,
    /// A web station's name, at most 120 characters. An FM or DAB station is
    /// named by the station list.
    pub name: Option<String>,
    /// A web station's homepage, `http(s)`.
    #[serde(default, deserialize_with = "double_option_str")]
    #[schema(value_type = Option<String>)]
    pub homepage: Option<Option<String>>,
    /// A web station's logo, `http(s)`.
    #[serde(default, deserialize_with = "double_option_str")]
    #[schema(value_type = Option<String>)]
    pub logo: Option<Option<String>>,
    /// This station's own rules; the whole object.
    #[serde(default, deserialize_with = "crate::json_shape::object_or_null")]
    pub rules: Option<StationRules>,
    /// DAB only: the welle-cli receiver to read its text from, or `null` to go
    /// back to its internet stream.
    #[serde(default, deserialize_with = "double_option_str")]
    #[schema(value_type = Option<String>)]
    pub receiver_url: Option<Option<String>>,
}

/// A homepage or logo as sent: absent leaves it, `null` or empty clears it,
/// anything else has to be an `http(s)` address.
fn web_link(field: &str, v: Option<Option<String>>) -> Result<Option<Option<String>>, String> {
    match v {
        None => Ok(None),
        Some(None) => Ok(Some(None)),
        Some(Some(s)) if s.trim().is_empty() => Ok(Some(None)),
        Some(Some(s)) => listing::clean_link(Some(&s))
            .map(|l| Some(Some(l)))
            .ok_or_else(|| format!("The {field} is an http:// or https:// address")),
    }
}

fn double_option_str<'de, D>(de: D) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<String>::deserialize(de).map(Some)
}

// PATCH /api/v1/radio/presets/:id — where a preset sits.
/// Change a preset: where it sits, its order, its own rules, or its receiver.
///
/// Scope: `write`.
#[utoipa::path(
    patch,
    path = "/api/v1/radio/presets/{id}",
    tag = "Radio",
    security(("apiToken" = ["write"]), ("sessionCookie" = [])),
    params(("id" = i64, Path, description = "Preset id")),
    request_body = PresetUpdate,
    responses(
        (status = 200, description = "Changed.", body = RadioPreset),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 404, response = NotFound),
    )
)]
async fn update_preset(
    State(state): State<Arc<AppState>>,
    WriteAuth { user }: WriteAuth,
    Path(id): Path<i64>,
    JsonObject(body): JsonObject<PresetUpdate>,
) -> impl IntoResponse {
    let Ok(Some(current)) = state.db.radio_preset(user.user_id, id).await else {
        return err(404, "No such preset");
    };
    let rules = match body.rules {
        None => None,
        Some(r) => {
            if r.dwell_secs.is_some_and(|d| d > MAX_DWELL) {
                return err(400, format!("dwell_secs is at most {MAX_DWELL}"));
            }
            match clean_rules(&r.ignore) {
                Ok(ignore) => Some(StationRules { ignore, ..r }),
                Err(e) => return err(400, e),
            }
        }
    };
    let receiver_url = match body.receiver_url {
        None => None,
        Some(None) => Some(None),
        Some(Some(u)) if u.trim().is_empty() => Some(None),
        Some(Some(u)) => {
            if current.band != "dab" {
                return err(400, "Only a DAB station can be read from a receiver");
            }
            let url = match radio::receiver::mux_url(&u) {
                Ok(u) => u,
                Err(e) => return err(400, e),
            };
            if let Err(e) = Egress::for_owner(user.is_admin).check_url_resolved(&url).await {
                return err(400, e.to_string());
            }
            Some(Some(url))
        }
    };
    let names_web = body.name.is_some() || body.homepage.is_some() || body.logo.is_some();
    if current.is_web() {
        if matches!(&body.dial, Some(Some(d)) if !d.trim().is_empty()) {
            return err(400, "A web station has no dial position");
        }
        let name = match body.name.as_deref().map(str::trim) {
            Some("") => return err(400, "A station needs a name"),
            Some(n) => Some(n.chars().take(120).collect::<String>()),
            None => None,
        };
        let homepage = match web_link("homepage", body.homepage) {
            Ok(h) => h,
            Err(e) => return err(400, e),
        };
        let logo = match web_link("logo", body.logo) {
            Ok(l) => l,
            Err(e) => return err(400, e),
        };
        if names_web {
            let change = WebStationChange {
                name: name.as_deref(),
                homepage: homepage.as_ref().map(|h| h.as_deref()),
                logo: logo.as_ref().map(|l| l.as_deref()),
            };
            if let Err(e) = state.db.update_web_preset(user.user_id, id, &change).await {
                return err(500, e.to_string());
            }
        }
    } else if names_web {
        return err(
            400,
            "Only a web station's name, homepage and logo can be changed; the station list names this one",
        );
    }
    let dial = match body.dial.filter(|_| !current.is_web()) {
        None => None,
        Some(d) => match normalise_dial(&current.band, d.as_deref().unwrap_or("")) {
            Ok(d) => Some(d),
            Err(e) => return err(400, e),
        },
    };
    let city = body.city.map(|c| clean_text(c.as_deref(), 60));
    let position = body.position.map(|p| p.clamp(1, 999));
    if rules.is_some() || receiver_url.is_some() {
        let receiver = receiver_url.as_ref().map(|u| u.as_deref());
        if let Err(e) = state.db.set_preset_rules(user.user_id, id, rules.as_ref(), receiver).await
        {
            return save_failed(e);
        }
        if let Some(r) = &rules {
            state.radio.apply_rules(user.user_id, id, r);
        }
    }
    match state
        .db
        .update_radio_preset(
            user.user_id,
            id,
            dial.as_ref().map(|d| d.as_deref()),
            city.as_ref().map(|c| c.as_deref()),
            position,
        )
        .await
    {
        Ok(true) => match state.db.radio_preset(user.user_id, id).await {
            Ok(Some(p)) => Json(p).into_response(),
            _ => err(404, "No such preset"),
        },
        Ok(false) => err(404, "No such preset"),
        Err(e) => err(500, e.to_string()),
    }
}

// DELETE /api/v1/radio/presets/:id
/// Remove a preset.
///
/// Scope: `write`. The air log and any listens it produced stay.
#[utoipa::path(
    delete,
    path = "/api/v1/radio/presets/{id}",
    tag = "Radio",
    security(("apiToken" = ["write"]), ("sessionCookie" = [])),
    params(("id" = i64, Path, description = "Preset id")),
    responses(
        (status = 204, description = "Removed."),
        (status = 401, response = Unauthorized),
        (status = 404, response = NotFound),
    )
)]
async fn delete_preset(
    State(state): State<Arc<AppState>>,
    WriteAuth { user }: WriteAuth,
    Path(id): Path<i64>,
) -> impl IntoResponse {
    match state.db.delete_radio_preset(user.user_id, id).await {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => err(404, "No such preset"),
        Err(e) => err(500, e.to_string()),
    }
}

// ═══════════════════════════════════════════════════════════
//  Web stations
// ═══════════════════════════════════════════════════════════
//
// Internet-only stations, added by their stream address rather than picked
// from the station list. They are presets with band `web`: tuned, logged and
// scrobbled exactly like FM and DAB, with no dial position and no schedule.

/// A web station, checked: a name, its stream, and the optional links.
struct WebDraft {
    station_id: String,
    name: String,
    stream_url: String,
    homepage: Option<String>,
    logo: Option<String>,
}

/// Check a station before it is saved. The address has to be `http(s)`, and
/// one this user's sources may reach — a member's tuner is held to the same
/// egress rule as their media servers. `resolve` also looks the host up, for a
/// station added by hand, where an early and exact refusal is worth a DNS
/// query; an import of a few hundred skips that, and the tuner checks again
/// when it opens the stream.
async fn web_draft(
    egress: Egress,
    name: Option<&str>,
    stream_url: &str,
    homepage: Option<&str>,
    logo: Option<&str>,
    resolve: bool,
) -> Result<WebDraft, String> {
    let stream_url = listing::clean_stream_url(stream_url)?;
    let reachable = if resolve {
        egress.check_url_resolved(&stream_url).await
    } else {
        egress.check_url(&stream_url)
    };
    reachable.map_err(|e| e.to_string())?;
    let name = match name.map(str::trim).filter(|n| !n.is_empty()) {
        Some(n) => n.chars().take(120).collect(),
        None => listing::name_from_url(&stream_url),
    };
    Ok(WebDraft {
        station_id: listing::web_station_id(&stream_url),
        name,
        homepage: listing::clean_link(homepage),
        logo: listing::clean_link(logo),
        stream_url,
    })
}

fn is_unavailable(e: &sqlx::Error) -> bool {
    matches!(e, sqlx::Error::Protocol(m) if m == crate::db::WEB_PRESETS_UNAVAILABLE)
}

/// A web station that could not be saved: 503 with the reason when the
/// database can't hold one yet (#65), 500 otherwise.
pub(super) fn save_failed(e: sqlx::Error) -> axum::response::Response {
    if is_unavailable(&e) {
        return err(503, crate::db::WEB_PRESETS_UNAVAILABLE);
    }
    err(500, e.to_string())
}

async fn save_web(
    state: &AppState,
    user_id: i64,
    d: &WebDraft,
) -> Result<Option<RadioPreset>, sqlx::Error> {
    state
        .db
        .add_web_preset(
            user_id,
            &NewWebStation {
                station_id: &d.station_id,
                name: &d.name,
                stream_url: &d.stream_url,
                homepage: d.homepage.as_deref(),
                logo: d.logo.as_deref(),
            },
        )
        .await
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct NewWebStationBody {
    /// At most 120 characters. The stream's host when absent.
    pub name: Option<String>,
    /// `http://` or `https://`: the stream itself, or a `.pls` or `.m3u`
    /// that names it — the tuner follows one. At most 2048 characters.
    #[schema(
        example = "https://stream.example.org/live.mp3",
        pattern = "^https?://[^/?#\\s]",
        max_length = 2048
    )]
    pub stream_url: String,
    /// `http(s)`, optional.
    pub homepage: Option<String>,
    /// `http(s)`, optional. Shown on the faceplate.
    pub logo: Option<String>,
}

// POST /api/v1/radio/web-stations — add a station by its address.
/// Add an internet station by its stream address.
///
/// Scope: `write`. Saved to the end of the preset row with band `web`. The
/// tuner reads its ICY titles like any other station's; a stream that sends
/// none is said so when you tune in. One preset per stream address.
#[utoipa::path(
    post,
    path = "/api/v1/radio/web-stations",
    tag = "Radio",
    security(("apiToken" = ["write"]), ("sessionCookie" = [])),
    request_body = NewWebStationBody,
    responses(
        (status = 201, description = "Saved.", body = RadioPreset),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
        (status = 409, description = "That stream is already a preset.", body = ErrorResponse),
        (status = 503, description = "This database's upgrade to web stations did not \
            complete; FM and DAB presets work.", body = ErrorResponse),
    )
)]
async fn add_web_station(
    State(state): State<Arc<AppState>>,
    WriteAuth { user }: WriteAuth,
    JsonObject(body): JsonObject<NewWebStationBody>,
) -> impl IntoResponse {
    let draft = match web_draft(
        Egress::for_owner(user.is_admin),
        body.name.as_deref(),
        &body.stream_url,
        body.homepage.as_deref(),
        body.logo.as_deref(),
        true,
    )
    .await
    {
        Ok(d) => d,
        Err(e) => return err(400, e),
    };
    match save_web(&state, user.user_id, &draft).await {
        Ok(Some(p)) => (StatusCode::CREATED, Json(p)).into_response(),
        Ok(None) => err(409, "That stream is already one of your presets"),
        Err(e) => save_failed(e),
    }
}

/// The most stations one import takes. A station list from another player is
/// tens; a few hundred is somebody's whole collection.
const IMPORT_MAX: usize = 300;

#[derive(Deserialize, utoipa::ToSchema)]
pub struct ImportStationsBody {
    /// The file's text: an `.m3u`, `.m3u8` or `.pls`, at most 256 KB.
    pub text: String,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct ImportedStations {
    /// Saved, in the order the file lists them.
    pub added: Vec<RadioPreset>,
    /// Streams that were already presets.
    pub already: usize,
    /// Stations that could not be added, and why.
    pub refused: Vec<RefusedStation>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct RefusedStation {
    pub name: String,
    pub reason: String,
}

// POST /api/v1/radio/web-stations/import — a station list from another player.
/// Import web stations from an `.m3u` or `.pls` file.
///
/// Scope: `write`. Every `http(s)` stream the file names becomes a web preset,
/// named by its `#EXTINF` or `TitleN` and with its `tvg-logo` when it has one.
/// A stream that is already a preset is counted, not added twice. At most 300
/// stations per file.
#[utoipa::path(
    post,
    path = "/api/v1/radio/web-stations/import",
    tag = "Radio",
    security(("apiToken" = ["write"]), ("sessionCookie" = [])),
    request_body = ImportStationsBody,
    responses(
        (status = 200, description = "Imported.", body = ImportedStations),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
        (status = 503, description = "This database's upgrade to web stations did not \
            complete; FM and DAB presets work.", body = ErrorResponse),
    )
)]
async fn import_web_stations(
    State(state): State<Arc<AppState>>,
    WriteAuth { user }: WriteAuth,
    JsonObject(body): JsonObject<ImportStationsBody>,
) -> impl IntoResponse {
    if body.text.len() > listing::LISTING_LIMIT {
        return err(400, "That file is larger than a station list should be (256 KB)");
    }
    if listing::is_hls(&body.text) {
        return err(400, "That is an HLS playlist — one stream's segments, not a list of stations");
    }
    let drafts = listing::read_list(&body.text);
    if drafts.is_empty() {
        return err(400, "That file names no http:// or https:// streams");
    }
    if drafts.len() > IMPORT_MAX {
        return err(
            400,
            format!("That file names {} streams; at most {IMPORT_MAX} at a time", drafts.len()),
        );
    }
    let egress = Egress::for_owner(user.is_admin);
    let mut out = ImportedStations { added: Vec::new(), already: 0, refused: Vec::new() };
    for d in drafts {
        let draft = match web_draft(
            egress,
            Some(&d.name),
            &d.stream_url,
            d.homepage.as_deref(),
            d.logo.as_deref(),
            false,
        )
        .await
        {
            Ok(draft) => draft,
            Err(reason) => {
                out.refused.push(RefusedStation { name: d.name, reason });
                continue;
            }
        };
        match save_web(&state, user.user_id, &draft).await {
            Ok(Some(p)) => out.added.push(p),
            Ok(None) => out.already += 1,
            Err(e) if is_unavailable(&e) => return save_failed(e),
            Err(e) => {
                error!("📻 Import: could not save a station: {e}");
                return err(500, "Could not save the stations");
            }
        }
    }
    info!(
        "📻 Imported {} web station(s) for user {} ({} already, {} refused)",
        out.added.len(),
        user.user_id,
        out.already,
        out.refused.len()
    );
    Json(out).into_response()
}

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ExportQuery {
    /// `m3u` (the default, also `m3u8`) or `pls`.
    #[param(pattern = "^(m3u|m3u8|pls)?$", default = "m3u")]
    pub format: Option<String>,
}

// GET /api/v1/radio/export — your presets as a station list.
/// Your presets as a station list for another player.
///
/// Scope: `read`. Every preset with a stream, in preset order: web stations
/// with the stream and logo you gave, FM and DAB stations with the stream and
/// logo the station list names. An extended `.m3u` (`audio/x-mpegurl`) by
/// default, or a `.pls` (`audio/x-scpls`) with `format=pls`. A station with no
/// stream is left out.
#[utoipa::path(
    get,
    path = "/api/v1/radio/export",
    tag = "Radio",
    security(("apiToken" = ["read"]), ("sessionCookie" = [])),
    params(ExportQuery),
    responses(
        (status = 200, description = "The list, as an attachment: `audio/x-mpegurl`, or `audio/x-scpls` for `format=pls`.",
            content((String = "audio/x-mpegurl"), (String = "audio/x-scpls"))),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
    )
)]
async fn export_presets(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
    Query(q): Query<ExportQuery>,
) -> impl IntoResponse {
    let pls = match q.format.as_deref().map(str::trim).unwrap_or("m3u") {
        "m3u" | "m3u8" | "" => false,
        "pls" => true,
        _ => return err(400, "The format is m3u or pls"),
    };
    let presets = match state.db.radio_presets(user.user_id).await {
        Ok(p) => p,
        Err(e) => return err(500, e.to_string()),
    };
    // (name, stream, logo), owned, since the directory hands out copies.
    let mut rows: Vec<(String, String, Option<String>)> = Vec::new();
    for p in &presets {
        let Some(station) = radio::station_for(&state.radio, p).await else { continue };
        let Some(stream) = station.stream else { continue };
        rows.push((p.name.clone(), stream.url, p.logo.clone().or(station.logo)));
    }
    let list: Vec<ExportStation<'_>> = rows
        .iter()
        .map(|(name, url, logo)| ExportStation { name, stream_url: url, logo: logo.as_deref() })
        .collect();
    let (text, content_type, file) = if pls {
        (listing::write_pls(&list), "audio/x-scpls", "tapedeck-radio.pls")
    } else {
        (listing::write_m3u(&list), "audio/x-mpegurl", "tapedeck-radio.m3u")
    };
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, content_type.to_string()),
            (header::CONTENT_DISPOSITION, format!("attachment; filename=\"{file}\"")),
        ],
        text,
    )
        .into_response()
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct ServerStations {
    /// One entry per enabled Navidrome source you have. A disabled source is
    /// left alone: switching it off stops Tapedeck signing in with it.
    pub sources: Vec<ServerStationList>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct ServerStationList {
    pub source_id: i64,
    /// The source's label, or `Navidrome` when it has none.
    pub label: String,
    pub stations: Vec<ServerStation>,
    /// Why this server's list could not be read, when it could not.
    pub error: Option<String>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct ServerStation {
    pub name: String,
    pub stream_url: String,
    pub homepage: Option<String>,
    /// Already one of your presets.
    pub saved: bool,
}

// GET /api/v1/radio/server-stations — the stations your Navidrome keeps.
/// The internet radio stations your Navidrome servers keep.
///
/// Scope: `read`. Read from each of your Navidrome sources with
/// `getInternetRadioStations`, through that source's own network rules, for
/// adding as web stations. Nothing is changed on the server.
#[utoipa::path(
    get,
    path = "/api/v1/radio/server-stations",
    tag = "Radio",
    security(("apiToken" = ["read"]), ("sessionCookie" = [])),
    responses(
        (status = 200, description = "OK. Empty when you have no Navidrome source.", body = ServerStations),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
    )
)]
async fn server_stations(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
) -> impl IntoResponse {
    let sources = match state.db.list_sources_for_user(user.user_id).await {
        Ok(s) => s,
        Err(e) => return err(500, e.to_string()),
    };
    let saved: Vec<String> = state
        .db
        .radio_presets(user.user_id)
        .await
        .map(|ps| ps.into_iter().filter(|p| p.is_web()).map(|p| p.station_id).collect())
        .unwrap_or_default();
    let mut out = ServerStations { sources: Vec::new() };
    // Enabled only: a source switched off is not signed into from here (#62).
    for source in sources.iter().filter(|s| s.kind == "navidrome" && s.enabled) {
        let label =
            if source.label.trim().is_empty() { "Navidrome".into() } else { source.label.clone() };
        let mut entry =
            ServerStationList { source_id: source.id, label, stations: Vec::new(), error: None };
        let egress = source.egress();
        let read = async {
            egress.check_url(&source.url).map_err(|e| e.to_string())?;
            let (Some(u), Some(p)) = (source.credential("username"), source.credential("password"))
            else {
                return Err("Navidrome credentials are missing".to_string());
            };
            NavidromeSource::new(source.url.clone(), u, p, egress)
                .internet_radio_stations()
                .await
                .map_err(|e| e.to_string())
        };
        match read.await {
            Ok(stations) => {
                entry.stations = stations
                    .into_iter()
                    .filter_map(|s| {
                        let stream_url = listing::clean_stream_url(&s.stream_url).ok()?;
                        let id = listing::web_station_id(&stream_url);
                        Some(ServerStation {
                            name: s.name,
                            homepage: listing::clean_link(s.home_page_url.as_deref()),
                            saved: saved.contains(&id),
                            stream_url,
                        })
                    })
                    .collect();
            }
            Err(e) => entry.error = Some(e),
        }
        out.sources.push(entry);
    }
    Json(out).into_response()
}

// ═══════════════════════════════════════════════════════════
//  Tuner
// ═══════════════════════════════════════════════════════════

// GET /api/v1/radio/tuner — what the tuner is doing.
/// What the tuner is doing.
///
/// Scope: `read`. `tuned: false` when it is off.
#[utoipa::path(
    get,
    path = "/api/v1/radio/tuner",
    tag = "Radio",
    security(("apiToken" = ["read"]), ("sessionCookie" = [])),
    responses(
        (status = 200, description = "OK.", body = TunerStatus),
        (status = 401, response = Unauthorized),
    )
)]
async fn tuner(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
) -> impl IntoResponse {
    Json(state.radio.status(user.user_id)).into_response()
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct TuneRequest {
    pub preset_id: i64,
}

// POST /api/v1/radio/tuner — tune in.
/// Tune in to a preset.
///
/// Scope: `write`. From now until you turn it off, tune elsewhere or the
/// auto-stop runs out, the server reads the station's stream for track names
/// and logs them under your rules. Replaces whatever you were tuned to.
#[utoipa::path(
    post,
    path = "/api/v1/radio/tuner",
    tag = "Radio",
    security(("apiToken" = ["write"]), ("sessionCookie" = [])),
    request_body = TuneRequest,
    responses(
        (status = 200, description = "Tuned in.", body = TunerStatus),
        (status = 401, response = Unauthorized),
        (status = 404, response = NotFound),
        (status = 409, description = "The station is not in the list, or publishes no stream.", body = ErrorResponse),
    )
)]
async fn tune(
    State(state): State<Arc<AppState>>,
    WriteAuth { user }: WriteAuth,
    JsonObject(body): JsonObject<TuneRequest>,
) -> impl IntoResponse {
    let Ok(Some(preset)) = state.db.radio_preset(user.user_id, body.preset_id).await else {
        return err(404, "No such preset");
    };
    match radio::tune_in(&state, user.user_id, user.is_admin, preset).await {
        Ok(status) => Json(status).into_response(),
        Err(radio::TuneError(code, msg)) => err(code, msg),
    }
}

// DELETE /api/v1/radio/tuner — off.
/// Turn the tuner off.
///
/// Scope: `write`. Whatever was playing is judged as cut short.
#[utoipa::path(
    delete,
    path = "/api/v1/radio/tuner",
    tag = "Radio",
    security(("apiToken" = ["write"]), ("sessionCookie" = [])),
    responses(
        (status = 200, description = "Off.", body = TunerStatus),
        (status = 401, response = Unauthorized),
    )
)]
async fn tune_off(
    State(state): State<Arc<AppState>>,
    WriteAuth { user }: WriteAuth,
) -> impl IntoResponse {
    radio::stop(&state, user.user_id, "off").await;
    Json(state.radio.status(user.user_id)).into_response()
}

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ScheduleQuery {
    pub preset_id: i64,
}

// GET /api/v1/radio/schedule — today on a preset's station.
/// Today's programmes on a preset's station.
///
/// Scope: `read`. From RadioDNS; `status` says when the broadcaster publishes
/// none. Cached for half an hour.
#[utoipa::path(
    get,
    path = "/api/v1/radio/schedule",
    tag = "Radio",
    security(("apiToken" = ["read"]), ("sessionCookie" = [])),
    params(ScheduleQuery),
    responses(
        (status = 200, description = "OK.", body = ScheduleOut),
        (status = 401, response = Unauthorized),
        (status = 404, response = NotFound),
        (status = 409, description = "The station is not in the list right now, or is a web station, which has no schedule.", body = ErrorResponse),
    )
)]
async fn schedule(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
    Query(q): Query<ScheduleQuery>,
) -> impl IntoResponse {
    let Ok(Some(preset)) = state.db.radio_preset(user.user_id, q.preset_id).await else {
        return err(404, "No such preset");
    };
    if preset.is_web() {
        return err(409, "A web station publishes no schedule");
    }
    let date = today(&state, user.user_id).await;
    match state.radio.schedule(&preset, date).await {
        Some(s) => Json(s).into_response(),
        None => err(409, "That station is not in the station list right now"),
    }
}

// ═══════════════════════════════════════════════════════════
//  Air log, review queue, recently tuned
// ═══════════════════════════════════════════════════════════

#[derive(Serialize, utoipa::ToSchema)]
pub struct AirLog {
    /// Newest first.
    pub entries: Vec<AirLogEntry>,
    /// Lines waiting for Keep or Drop, oldest first, however far back.
    pub review: Vec<AirLogEntry>,
}

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct LogQuery {
    #[param(minimum = 1, maximum = 200, default = 50)]
    pub limit: Option<i64>,
}

// GET /api/v1/radio/log — what the stations said.
/// The air log and the review queue.
///
/// Scope: `read`. Every line a station sent while you were tuned in —
/// tracks, guesses, breaks — and what became of it. Only `scrobbled` and
/// `kept` lines are listens.
#[utoipa::path(
    get,
    path = "/api/v1/radio/log",
    tag = "Radio",
    security(("apiToken" = ["read"]), ("sessionCookie" = [])),
    params(LogQuery),
    responses(
        (status = 200, description = "OK.", body = AirLog),
        (status = 401, response = Unauthorized),
    )
)]
async fn air_log(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
    Query(q): Query<LogQuery>,
) -> impl IntoResponse {
    let limit = match super::bounded("limit", q.limit, 50, 1..=200) {
        Ok(n) => n,
        Err(e) => return super::bad_input(e),
    };
    let entries = state.db.air_log(user.user_id, limit).await;
    let review = state.db.air_review_queue(user.user_id).await;
    match (entries, review) {
        (Ok(entries), Ok(review)) => Json(AirLog { entries, review }).into_response(),
        (Err(e), _) | (_, Err(e)) => {
            error!("📻 Air log: {e}");
            err(500, "Could not read the air log")
        }
    }
}

// POST /api/v1/radio/log/:id/keep — a guess is right.
/// Keep a line from the review queue: write it as a listen.
///
/// Scope: `write`. It is forwarded like any other listen.
#[utoipa::path(
    post,
    path = "/api/v1/radio/log/{id}/keep",
    tag = "Radio",
    security(("apiToken" = ["write"]), ("sessionCookie" = [])),
    params(("id" = i64, Path, description = "Air log line id")),
    responses(
        (status = 200, description = "Kept.", body = AirLogEntry),
        (status = 401, response = Unauthorized),
        (status = 404, response = NotFound),
        (status = 409, description = "Already settled, or already in your history.", body = ErrorResponse),
    )
)]
async fn keep_line(
    State(state): State<Arc<AppState>>,
    WriteAuth { user }: WriteAuth,
    Path(id): Path<i64>,
) -> impl IntoResponse {
    match radio::keep(&state, user.user_id, id).await {
        Ok(line) => Json(line).into_response(),
        Err(radio::TuneError(code, msg)) => err(code, msg),
    }
}

// POST /api/v1/radio/log/:id/drop — a guess is wrong.
/// Drop a line from the review queue.
///
/// Scope: `write`. It stays in the air log, marked dropped, and never becomes
/// a listen.
#[utoipa::path(
    post,
    path = "/api/v1/radio/log/{id}/drop",
    tag = "Radio",
    security(("apiToken" = ["write"]), ("sessionCookie" = [])),
    params(("id" = i64, Path, description = "Air log line id")),
    responses(
        (status = 200, description = "Dropped.", body = AirLogEntry),
        (status = 401, response = Unauthorized),
        (status = 404, response = NotFound),
        (status = 409, description = "Already settled.", body = ErrorResponse),
    )
)]
async fn drop_line(
    State(state): State<Arc<AppState>>,
    WriteAuth { user }: WriteAuth,
    Path(id): Path<i64>,
) -> impl IntoResponse {
    match radio::drop_line(&state, user.user_id, id).await {
        Ok(line) => Json(line).into_response(),
        Err(radio::TuneError(code, msg)) => err(code, msg),
    }
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct RecentTuned {
    /// Newest first, one per station and band.
    pub recent: Vec<RadioSession>,
}

// GET /api/v1/radio/recent — recently tuned.
/// Stations you tuned to recently.
///
/// Scope: `read`.
#[utoipa::path(
    get,
    path = "/api/v1/radio/recent",
    tag = "Radio",
    security(("apiToken" = ["read"]), ("sessionCookie" = [])),
    responses(
        (status = 200, description = "OK.", body = RecentTuned),
        (status = 401, response = Unauthorized),
    )
)]
async fn recent(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
) -> impl IntoResponse {
    match state.db.recent_radio(user.user_id, 5).await {
        Ok(recent) => Json(RecentTuned { recent }).into_response(),
        Err(e) => err(500, e.to_string()),
    }
}

// ═══════════════════════════════════════════════════════════
//  Settings
// ═══════════════════════════════════════════════════════════

// GET /api/v1/radio/settings — the scrobble rules.
/// Your radio scrobble rules.
///
/// Scope: `read`.
#[utoipa::path(
    get,
    path = "/api/v1/radio/settings",
    operation_id = "radio_get_settings",
    tag = "Radio",
    security(("apiToken" = ["read"]), ("sessionCookie" = [])),
    responses(
        (status = 200, description = "OK.", body = RadioSettings),
        (status = 401, response = Unauthorized),
    )
)]
async fn get_settings(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
) -> impl IntoResponse {
    // The settings are the answer: unread, the defaults would be shown as yours.
    let prefs = match state.db.get_preferences(user.user_id).await {
        Ok(v) => v,
        Err(e) => return super::read_failed("your radio settings", &e).into_response(),
    };
    Json(RadioSettings::from_prefs(&prefs)).into_response()
}

// PUT /api/v1/radio/settings — replace the rules.
/// Replace your radio scrobble rules.
///
/// Scope: `write`. The whole object; a missing field takes its default. A
/// running tuner picks up the change at once — the auto-stop moves, and the
/// next track is judged by the new rules — except the chain, which a session
/// keeps from when it started.
#[utoipa::path(
    put,
    path = "/api/v1/radio/settings",
    operation_id = "radio_put_settings",
    tag = "Radio",
    security(("apiToken" = ["write"]), ("sessionCookie" = [])),
    request_body = RadioSettings,
    responses(
        (status = 200, description = "Saved.", body = RadioSettings),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 404, description = "The chain is not yours.", body = ErrorResponse),
    )
)]
async fn put_settings(
    State(state): State<Arc<AppState>>,
    WriteAuth { user }: WriteAuth,
    JsonObject(mut body): JsonObject<RadioSettings>,
) -> impl IntoResponse {
    body.ignore = match clean_rules(&body.ignore) {
        Ok(list) => list,
        Err(e) => return err(400, e),
    };
    if !(1..=12).contains(&body.auto_stop_hours) {
        return err(400, "auto_stop_hours must be between 1 and 12");
    }
    if let Some(cid) = body.chain_id {
        if !matches!(state.db.get_chain(user.user_id, cid).await, Ok(Some(_))) {
            return err(404, "No such signal chain");
        }
    }
    let patch = serde_json::json!({ "radio": body });
    if let Err(e) = state.db.merge_preferences(user.user_id, &patch).await {
        return err(500, e.to_string());
    }
    state.radio.apply_settings(user.user_id, &body);
    Json(body).into_response()
}

#[derive(utoipa::OpenApi)]
#[openapi(paths(
    stations,
    lookup,
    list_presets,
    add_preset,
    update_preset,
    delete_preset,
    add_web_station,
    import_web_stations,
    export_presets,
    server_stations,
    tuner,
    tune,
    tune_off,
    schedule,
    air_log,
    keep_line,
    drop_line,
    recent,
    get_settings,
    put_settings
))]
pub struct Api;

pub fn create_radio_router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/v1/radio/stations", get(stations))
        .route("/api/v1/radio/lookup", get(lookup))
        .route("/api/v1/radio/presets", get(list_presets).post(add_preset))
        .route(
            "/api/v1/radio/presets/:id",
            axum::routing::patch(update_preset).delete(delete_preset),
        )
        .route("/api/v1/radio/web-stations", post(add_web_station))
        .route("/api/v1/radio/web-stations/import", post(import_web_stations))
        .route("/api/v1/radio/export", get(export_presets))
        .route("/api/v1/radio/server-stations", get(server_stations))
        .route("/api/v1/radio/tuner", get(tuner).post(tune).delete(tune_off))
        .route("/api/v1/radio/schedule", get(schedule))
        .route("/api/v1/radio/log", get(air_log))
        .route("/api/v1/radio/log/:id/keep", post(keep_line))
        .route("/api/v1/radio/log/:id/drop", post(drop_line))
        .route("/api/v1/radio/recent", get(recent))
        .route("/api/v1/radio/settings", get(get_settings).put(put_settings))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dial_positions_are_normalised_per_band() {
        assert_eq!(normalise_dial("fm", "95,8").unwrap().as_deref(), Some("95.8"));
        assert_eq!(normalise_dial("fm", "100.60").unwrap().as_deref(), Some("100.6"));
        assert_eq!(normalise_dial("dab", "5c").unwrap().as_deref(), Some("5C"));
        assert_eq!(normalise_dial("fm", "  ").unwrap(), None);
        assert!(normalise_dial("fm", "5C").is_err());
        assert!(normalise_dial("dab", "95.8").is_err());
    }

    #[test]
    fn an_absent_field_is_not_a_null_one() {
        let u: PresetUpdate = serde_json::from_str(r#"{"city": null}"#).unwrap();
        assert!(u.dial.is_none(), "absent leaves alone");
        assert_eq!(u.city, Some(None), "null clears");
    }
}
