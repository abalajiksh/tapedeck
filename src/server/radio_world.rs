//! The Radio page beyond the station list: the world directory, receivers, and
//! lines a receiver's bridge sends.
//!
//! The directory is asked by this server on a person's search. A receiver's
//! address is the listener's own, held to their egress rule like a media
//! server's. A bridge posts with an ordinary `submit` token: what it sends
//! becomes listens, which is all that scope allows.

use axum::{
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Json},
    routing::{get, post},
    Router,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Duration;

use super::auth::{IngestAuth, ReadAuth, WriteAuth};
use super::models::ErrorResponse;
use super::radio::{clean_text, err, normalise_dial, save_failed};
use super::AppState;
use crate::db::RadioPreset;
use crate::openapi::{BadRequest, Forbidden, Unauthorized};
use crate::radio::browser::{self, Country, FoundStation};
use crate::radio::receiver::{self, ReceivedService};
use crate::radio::station::{Broadcast, Said, StationRules, DELIVERIES};
use crate::radio::{self, Pushed, TunerStatus};
use crate::server::JsonObject;
use crate::sources::egress::Egress;

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct DirectoryQuery {
    /// Part of the station's name, at most 100 characters.
    pub q: Option<String>,
    /// Two letters, e.g. `FR`.
    #[param(pattern = "^([A-Za-z]{2})?$")]
    pub country: Option<String>,
    /// Part of the region's name, as the directory spells it.
    pub region: Option<String>,
    /// e.g. `french`.
    pub language: Option<String>,
    /// e.g. `jazz`.
    pub tag: Option<String>,
    /// e.g. `MP3`.
    pub codec: Option<String>,
    #[param(minimum = 1, maximum = 100, default = 30)]
    pub limit: Option<i64>,
    #[param(minimum = 0, maximum = 10000, default = 0)]
    pub offset: Option<i64>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct DirectoryPage {
    /// Most listened to first.
    pub stations: Vec<FoundStation>,
    /// There may be more after these.
    pub more: bool,
}

const OFF: &str = "Searching the station directory is switched off on this instance";

/// Search the world's internet radio stations.
///
/// Scope: `read`. Asks the Radio Browser directory, a list kept by its
/// community, and sends it only what is searched for. Save a result with
/// `POST /api/v1/radio/web-stations`. At least one filter is needed.
#[utoipa::path(
    get,
    path = "/api/v1/radio/directory",
    tag = "Radio",
    security(("apiToken" = ["read"]), ("sessionCookie" = [])),
    params(DirectoryQuery),
    responses(
        (status = 200, description = "OK.", body = DirectoryPage),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
        (status = 502, description = "The directory could not be asked.", body = ErrorResponse),
        (status = 503, description = "Switched off by the admin (`radio.directory`).", body = ErrorResponse),
    )
)]
async fn directory(
    ReadAuth { .. }: ReadAuth,
    Query(q): Query<DirectoryQuery>,
) -> impl IntoResponse {
    let limit = match super::bounded("limit", q.limit, 30, 1..=100) {
        Ok(n) => n as u32,
        Err(e) => return super::bad_input(e),
    };
    let offset = match super::bounded("offset", q.offset, 0, 0..=10_000) {
        Ok(n) => n as u32,
        Err(e) => return super::bad_input(e),
    };
    let country = clean_text(q.country.as_deref(), 100);
    if country.as_ref().is_some_and(|c| c.len() != 2 || !c.bytes().all(|b| b.is_ascii_alphabetic()))
    {
        return err(400, "A country is two letters, such as FR");
    }
    let search = browser::Search {
        name: clean_text(q.q.as_deref(), 100),
        country: country.map(|c| c.to_ascii_uppercase()),
        state: clean_text(q.region.as_deref(), 100),
        language: clean_text(q.language.as_deref(), 100),
        tag: clean_text(q.tag.as_deref(), 100),
        codec: clean_text(q.codec.as_deref(), 100),
        limit,
        offset,
    };
    let filters = [
        &search.name,
        &search.country,
        &search.state,
        &search.language,
        &search.tag,
        &search.codec,
    ];
    if filters.iter().all(|f| f.is_none()) {
        return err(400, "Say what to look for: a name, a country, a language or a tag");
    }
    if !browser::enabled() {
        return err(503, OFF);
    }
    match browser::search(&browser::home(), &search).await {
        Ok(stations) => {
            Json(DirectoryPage { more: stations.len() as u32 >= limit, stations }).into_response()
        }
        Err(e) => err(502, format!("The station directory could not be asked: {e}")),
    }
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct CountryList {
    /// Most stations first.
    pub countries: Vec<Country>,
}

/// Countries the station directory has stations for.
///
/// Scope: `read`.
#[utoipa::path(
    get,
    path = "/api/v1/radio/directory/countries",
    tag = "Radio",
    security(("apiToken" = ["read"]), ("sessionCookie" = [])),
    responses(
        (status = 200, description = "OK.", body = CountryList),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
        (status = 502, description = "The directory could not be asked.", body = ErrorResponse),
        (status = 503, description = "Switched off by the admin (`radio.directory`).", body = ErrorResponse),
    )
)]
async fn directory_countries(ReadAuth { .. }: ReadAuth) -> impl IntoResponse {
    if !browser::enabled() {
        return err(503, OFF);
    }
    match browser::countries(&browser::home()).await {
        Ok(countries) => Json(CountryList { countries }).into_response(),
        Err(e) => err(502, format!("The station directory could not be asked: {e}")),
    }
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct ReceiverBody {
    /// Where welle-cli's web interface answers, e.g. `http://192.168.1.20:7979`.
    #[schema(
        pattern = "^https?://[^/?#\\s]",
        max_length = 2048,
        example = "http://192.168.1.20:7979"
    )]
    pub url: String,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct ReceiverServices {
    /// The address, as it is kept on a preset.
    pub receiver_url: String,
    pub ensemble: Option<String>,
    pub services: Vec<ReceivedService>,
}

/// The receiver's list, or the status and words of why not: 400 for an address
/// that is not one or is not allowed, 502 for what is or is not there.
async fn ask_receiver(url: &str, is_admin: bool) -> Result<(String, receiver::Mux), (u16, String)> {
    let url = receiver::mux_url(url).map_err(|e| (400, e))?;
    let egress = Egress::for_owner(is_admin);
    egress.check_url_resolved(&url).await.map_err(|e| (400, e.to_string()))?;
    let client = egress.client(Duration::from_secs(8));
    let body = radio::fetch(&client, egress, &url, 4 * 1024 * 1024)
        .await
        .map_err(|e| (502, format!("The receiver could not be asked: {e}")))?;
    let mux = receiver::read_mux(&String::from_utf8_lossy(&body))
        .map_err(|e| (502, format!("Something answered there, but {e}")))?;
    Ok((url, mux))
}

/// List what a DAB receiver is receiving.
///
/// Scope: `write`. Asks a `welle-cli` (welle.io) started with its web
/// interface for the services in the multiplex it is tuned to. Save one with
/// `POST /api/v1/radio/receiver/stations`.
#[utoipa::path(
    post,
    path = "/api/v1/radio/receiver",
    tag = "Radio",
    security(("apiToken" = ["write"]), ("sessionCookie" = [])),
    request_body = ReceiverBody,
    responses(
        (status = 200, description = "OK.", body = ReceiverServices),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
        (status = 502, description = "Nothing answered there, or it is not a receiver.", body = ErrorResponse),
    )
)]
async fn receiver_services(
    WriteAuth { user }: WriteAuth,
    JsonObject(body): JsonObject<ReceiverBody>,
) -> impl IntoResponse {
    match ask_receiver(&body.url, user.is_admin).await {
        Ok((receiver_url, mux)) => Json(ReceiverServices {
            receiver_url,
            ensemble: mux.ensemble.clone(),
            services: mux.services,
        })
        .into_response(),
        Err((code, e)) => err(code, e),
    }
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct ReceiverStationBody {
    #[schema(
        pattern = "^https?://[^/?#\\s]",
        max_length = 2048,
        example = "http://192.168.1.20:7979"
    )]
    pub url: String,
    /// The service's id, from the receiver's list.
    #[schema(pattern = "^(0[xX])?[0-9A-Fa-f]{4,8}$", example = "d3c3")]
    pub sid: String,
    /// The block it is on, e.g. `11B`.
    #[schema(pattern = r"^\s*(([5-9]|1[0-2])[A-Da-d]|13[A-Fa-f])?\s*$", example = "11B")]
    pub dial: Option<String>,
}

/// Save a station as your receiver hears it.
///
/// Scope: `write`. A DAB preset whose text is read from the receiver rather
/// than from the station's internet stream. A station that is already a DAB
/// preset gains the receiver.
#[utoipa::path(
    post,
    path = "/api/v1/radio/receiver/stations",
    tag = "Radio",
    security(("apiToken" = ["write"]), ("sessionCookie" = [])),
    request_body = ReceiverStationBody,
    responses(
        (status = 201, description = "Saved.", body = RadioPreset),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
        (status = 404, description = "The receiver is not receiving that service.", body = ErrorResponse),
        (status = 502, description = "Nothing answered there, or it is not a receiver.", body = ErrorResponse),
    )
)]
async fn add_receiver_station(
    State(state): State<Arc<AppState>>,
    WriteAuth { user }: WriteAuth,
    JsonObject(body): JsonObject<ReceiverStationBody>,
) -> impl IntoResponse {
    let dial = match normalise_dial("dab", body.dial.as_deref().unwrap_or("")) {
        Ok(d) => d,
        Err(e) => return err(400, e),
    };
    let sid = receiver::hex_id(&body.sid);
    if !(4..=8).contains(&sid.len()) || !sid.bytes().all(|b| b.is_ascii_hexdigit()) {
        return err(400, "A service id is four to eight hex digits, such as d3c3");
    }
    let (url, mux) = match ask_receiver(&body.url, user.is_admin).await {
        Ok(x) => x,
        Err((code, e)) => return err(code, e),
    };
    let Some(service) = mux.services.iter().find(|s| s.sid == sid) else {
        return err(404, "The receiver is not receiving that service");
    };
    let station = station_of("dab", &sid, &state).await;
    let saved = async {
        let added = state
            .db
            .add_radio_preset(
                user.user_id,
                &station,
                &service.name,
                None,
                "dab",
                dial.as_deref(),
                None,
            )
            .await?;
        let id = match added {
            Some(p) => p.id,
            None => {
                let all = state.db.radio_presets(user.user_id).await?;
                let found = all.iter().find(|p| p.station_id == station && p.band == "dab");
                found.map(|p| p.id).ok_or(sqlx::Error::RowNotFound)?
            }
        };
        state.db.set_preset_rules(user.user_id, id, None, Some(Some(&url))).await?;
        state.db.radio_preset(user.user_id, id).await?.ok_or(sqlx::Error::RowNotFound)
    };
    match saved.await {
        Ok(p) => (StatusCode::CREATED, Json(p)).into_response(),
        Err(e) => save_failed(e),
    }
}

/// The station-list id a code on the air belongs to: `de0.d3c3` when the list
/// has it, since in German public radio both bands share the number, and
/// `air.<code>` otherwise.
async fn station_of(band: &str, code: &str, state: &AppState) -> String {
    let listed = state.radio.directory.find_by_code(band, code).await;
    listed.map_or_else(|| format!("air.{code}"), |s| s.id)
}

/// A line from a receiver.
#[derive(Deserialize, utoipa::ToSchema)]
pub struct PushBody {
    /// The station's name, at most 60 characters. Needed when there is no
    /// `service_id`.
    pub station: Option<String>,
    /// `fm` or `dab`.
    #[schema(pattern = "^(fm|dab)$")]
    pub band: String,
    /// The free text on the display: FM's RadioText, DAB's dynamic label. At
    /// most 300 characters. Empty: nothing is on.
    pub text: Option<String>,
    /// The artist, when the broadcast names it apart (RT+ or DL+).
    pub artist: Option<String>,
    /// The title, when the broadcast names it apart (RT+ or DL+).
    pub title: Option<String>,
    pub album: Option<String>,
    /// The station's PI code or DAB service id, in hex, e.g. `0xD3C2`.
    #[schema(pattern = "^((0[xX])?[0-9A-Fa-f]{4,8})?$")]
    pub service_id: Option<String>,
    /// How it is received. Only what is known; `delivery` follows from the
    /// band when absent.
    #[serde(default, deserialize_with = "crate::json_shape::object_or_null")]
    pub broadcast: Option<Broadcast>,
    /// The station has gone off, or the receiver has: turn the tuner off.
    #[serde(default)]
    pub off: bool,
}

/// Send what a radio receiver decoded.
///
/// Scope: `submit`. For receivers that have nothing to ask: redsea for FM's
/// RDS, Qt-DAB, SDR++ and the like, through a small script (see
/// `integrations/radio/`). The first line turns the tuner on, each one keeps it
/// on, and three minutes of silence turn it off, so send at least one a minute
/// even when nothing changes. The lines go through the same rules as any other
/// station's. Free text counts once it has stood unchanged for eight seconds.
/// Refused with 409 while you have the tuner on another station yourself.
#[utoipa::path(
    post,
    path = "/api/v1/radio/push",
    tag = "Radio",
    security(("apiToken" = []), ("sessionCookie" = [])),
    request_body = PushBody,
    responses(
        (status = 200, description = "Taken.", body = TunerStatus),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 409, description = "You are tuned to something else.", body = ErrorResponse),
    )
)]
async fn radio_push(
    State(state): State<Arc<AppState>>,
    IngestAuth { user, .. }: IngestAuth,
    JsonObject(body): JsonObject<PushBody>,
) -> impl IntoResponse {
    let band = body.band.trim().to_ascii_lowercase();
    if band != "fm" && band != "dab" {
        return err(400, "The band is fm or dab");
    }
    let name = clean_text(body.station.as_deref(), 60);
    let code = clean_text(body.service_id.as_deref(), 20).map(|c| receiver::hex_id(&c));
    if code
        .as_ref()
        .is_some_and(|c| !(4..=8).contains(&c.len()) || !c.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return err(400, "service_id is four to eight hex digits, such as 0xD3C2");
    }
    let mut broadcast = body.broadcast.unwrap_or_default();
    if broadcast.delivery.as_deref().is_some_and(|d| !DELIVERIES.contains(&d)) {
        return err(400, format!("delivery is one of {}", DELIVERIES.join(", ")));
    }
    // After the fields that can be wrong on their own, so that a misspelt one
    // is refused whether or not the station has gone off.
    if body.off {
        radio::stop_pushed(&state, user.user_id).await;
        return Json(state.radio.status(user.user_id)).into_response();
    }
    for t in [
        &mut broadcast.channel,
        &mut broadcast.ensemble,
        &mut broadcast.service_id,
        &mut broadcast.codec,
        &mut broadcast.receiver,
    ] {
        *t = clean_text(t.as_deref(), 60);
    }
    let dial = match band.as_str() {
        "fm" => broadcast.frequency_mhz.map(|f| format!("{f:.1}")),
        _ => broadcast.channel.clone(),
    };
    let dial = match normalise_dial(&band, dial.as_deref().unwrap_or("")) {
        Ok(d) => d,
        Err(e) => return err(400, e),
    };
    let station_id = match (&code, &name) {
        (Some(c), _) => station_of(&band, c, &state).await,
        // A name alone still tells one station from the next.
        (None, Some(n)) => format!("air.{}", crate::radio::listing::web_station_id(n)),
        (None, None) => return err(400, "Name the station, or give its service_id"),
    };
    if broadcast.service_id.is_none() {
        broadcast.service_id = code.clone();
    }
    let tagged = if band == "fm" { "RT+" } else { "DL+" };
    let loose = if band == "fm" { "RT" } else { "DL" };
    let artist = clean_text(body.artist.as_deref(), 300);
    let title = clean_text(body.title.as_deref(), 300);
    let said = match (artist, title, clean_text(body.text.as_deref(), 300)) {
        (Some(a), Some(t), _) => {
            let mut s = Said::named(a, t, tagged);
            s.album = clean_text(body.album.as_deref(), 300);
            Some(s)
        }
        (_, _, Some(text)) => Some(Said::text(text, loose)),
        _ => None,
    };
    let nothing = said.is_none() && body.text.is_some();
    let preset = RadioPreset {
        id: 0,
        name: name.or(code.map(|c| c.to_uppercase())).unwrap_or_default(),
        station_id,
        short_name: None,
        band,
        dial,
        city: None,
        position: 0,
        stream_url: None,
        homepage: None,
        logo: None,
        rules: StationRules::default(),
        receiver_url: None,
    };
    match radio::push(
        &state,
        user.user_id,
        user.is_admin,
        Pushed { preset, said, nothing, broadcast },
    )
    .await
    {
        Ok(status) => Json(status).into_response(),
        Err(radio::TuneError(code, msg)) => err(code, msg),
    }
}

#[derive(utoipa::OpenApi)]
#[openapi(paths(
    directory,
    directory_countries,
    receiver_services,
    add_receiver_station,
    radio_push
))]
pub struct Api;

pub fn create_radio_world_router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/v1/radio/directory", get(directory))
        .route("/api/v1/radio/directory/countries", get(directory_countries))
        .route("/api/v1/radio/receiver", post(receiver_services))
        .route("/api/v1/radio/receiver/stations", post(add_receiver_station))
        .route("/api/v1/radio/push", post(radio_push))
}
