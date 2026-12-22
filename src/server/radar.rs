//! `/api/v1/radar`: new records and concerts by the artists you play (#189).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Json, Response},
    routing::{get, post, put},
    Router,
};
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use super::auth::{ReadAuth, WriteAuth};
use super::models::ErrorResponse;
use super::radio::{err, save_failed};
use super::{AppState, JsonObject};
use crate::db::radar::listed;
use crate::openapi::{BadRequest, Forbidden, NotFound, Unauthorized};
use crate::radar::{key, span, Event, Named, Release, Settings, When};

#[derive(utoipa::OpenApi)]
#[openapi(paths(
    get_radar,
    save_radar_settings,
    list_radar_artists,
    set_radar_artist,
    refresh_radar_artist,
    set_radar_item
))]
pub struct Api;

#[derive(Debug, Clone, Serialize, ToSchema, Hash)]
pub struct RadarRelease {
    /// The MusicBrainz release group.
    #[schema(format = "uuid")]
    pub mbid: String,
    pub title: String,
    /// The credit as printed.
    pub artist: String,
    /// Which of your watched artists are on it.
    pub because: Vec<String>,
    /// `album`, `ep` or `single`.
    pub kind: String,
    /// `live`, `compilation`, `remix`, `soundtrack` and the like.
    pub secondary: Vec<String>,
    /// `YYYY`, `YYYY-MM` or `YYYY-MM-DD`: as much as is known.
    pub date: String,
    /// Not out yet.
    pub upcoming: bool,
    /// Already in your Crate.
    pub in_crate: bool,
    /// `open`, `snoozed` or `dismissed`.
    pub state: String,
    /// The day a snoozed one comes back.
    #[schema(format = "date")]
    pub until: Option<String>,
    /// When this instance first saw it, Unix seconds.
    pub found_at: i64,
}

#[derive(Debug, Clone, Serialize, ToSchema, Hash)]
pub struct RadarConcert {
    /// The MusicBrainz event.
    #[schema(format = "uuid")]
    pub mbid: String,
    pub name: String,
    pub festival: bool,
    /// Which of your watched artists are playing.
    pub because: Vec<String>,
    /// Everyone playing, as far as MusicBrainz knows, main acts first.
    pub acts: Vec<String>,
    /// `YYYY`, `YYYY-MM` or `YYYY-MM-DD`.
    pub date: String,
    /// The last day, when there is more than one.
    pub end: Option<String>,
    /// Local time, `HH:MM`.
    pub time: Option<String>,
    pub venue: Option<String>,
    /// The town or region.
    pub area: Option<String>,
    pub cancelled: bool,
    /// Your own concert made from it.
    pub concert_id: Option<i64>,
    /// `open`, `snoozed` or `dismissed`.
    pub state: String,
    #[schema(format = "date")]
    pub until: Option<String>,
    pub found_at: i64,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct Radar {
    pub settings: Settings,
    /// `ok`; `no_contact`, when this instance has no contact address for
    /// MusicBrainz and so may not ask it; or `replica`, when it is a copy that
    /// asks nobody.
    pub lookups: &'static str,
    /// Artists watched, and how many of them have been asked about yet.
    pub artists: i64,
    pub checked: i64,
    /// What is coming, soonest first, then what is out, newest first. What
    /// you have listened to or have on your shelf is left out.
    pub releases: Vec<RadarRelease>,
    /// Soonest first.
    pub concerts: Vec<RadarConcert>,
    /// Concerts left out because they are in none of your places.
    pub elsewhere: i64,
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct RadarQuery {
    /// `open` (the default), or `away` for what you dismissed or snoozed.
    #[param(pattern = "^(open|away)$", default = "open")]
    pub show: Option<String>,
}

/// What a person has already, to be left off.
struct Had {
    groups: HashSet<String>,
    albums: HashSet<(String, String)>,
    songs: HashSet<(String, String)>,
    crated: HashSet<(String, String)>,
}

impl Had {
    async fn read(state: &AppState, uid: i64, since: i64) -> Result<Had, sqlx::Error> {
        let mut had = Had {
            groups: HashSet::new(),
            albums: HashSet::new(),
            songs: HashSet::new(),
            crated: HashSet::new(),
        };
        for (artist, album, title, group) in state.db.heard_since(uid, since).await? {
            let artist = key(&artist);
            had.groups.extend(group.map(|g| g.to_lowercase()));
            if let Some(album) = album {
                had.albums.insert((artist.clone(), key(&album)));
            }
            had.songs.insert((artist, key(&title)));
        }
        for (artist, title) in state.db.shelf_titles(uid).await? {
            had.albums.insert((key(&artist), key(&title)));
        }
        for c in state.db.list_crate(uid).await? {
            if let (true, Some(name)) = (c.rec.status != "dismissed", &c.rec.name) {
                had.crated.insert((key(&c.rec.artist), key(name)));
            }
        }
        Ok(had)
    }

    /// The names a record may be filed under here.
    fn names(r: &RadarRelease) -> impl Iterator<Item = String> + '_ {
        r.because.iter().chain(std::iter::once(&r.artist)).map(|a| key(a))
    }

    fn holds(&self, r: &RadarRelease) -> bool {
        let title = key(&r.title);
        self.groups.contains(&r.mbid)
            || Self::names(r).any(|a| {
                let what = (a, title.clone());
                // A single is heard as a song, on whatever record.
                self.albums.contains(&what) || (r.kind == "single" && self.songs.contains(&what))
            })
    }

    fn crated(&self, r: &RadarRelease) -> bool {
        let title = key(&r.title);
        Self::names(r).any(|a| self.crated.contains(&(a, title.clone())))
    }
}

/// Everything on somebody's radar, the put-away included.
pub async fn on_radar(state: &AppState, uid: i64) -> Result<Radar, sqlx::Error> {
    let prefs = state.db.radar_prefs(uid).await?;
    let settings = prefs.settings;
    let lookups = state.mb_client.refuses().unwrap_or("ok");
    let rows = state.db.radar_artists(uid).await?;
    let mut out = Radar {
        lookups,
        artists: rows.len() as i64,
        checked: rows.iter().filter(|r| r.checked_at.is_some()).count() as i64,
        releases: Vec::new(),
        concerts: Vec::new(),
        elsewhere: 0,
        settings,
    };
    if !out.settings.enabled {
        return Ok(out);
    }
    let today = chrono::Utc::now()
        .with_timezone(&super::scrobbles::user_tz_for(state, uid).await)
        .date_naive();
    let mut away: HashMap<String, (String, Option<String>)> = state
        .db
        .radar_items(uid)
        .await?
        .into_iter()
        .map(|i| (i.mbid, (i.state, i.until)))
        .collect();
    let mut state_of = |mbid: &str| match away.remove(mbid) {
        // Its day has come.
        Some((s, Some(until))) if s == "snoozed" && until.as_str() <= &*today.to_string() => {
            ("open".to_string(), None)
        }
        Some(s) => s,
        None => ("open".to_string(), None),
    };
    // One entry per record or concert, however many of your artists are on it.
    let mut releases: HashMap<String, (Release, Vec<String>)> = HashMap::new();
    let mut events: HashMap<String, (Event, Vec<String>)> = HashMap::new();
    for row in rows {
        for r in listed::<Release>(row.releases.as_deref()) {
            releases.entry(r.mbid.clone()).or_insert((r, Vec::new())).1.push(row.name.clone());
        }
        if out.settings.concerts {
            for e in listed::<Event>(row.events.as_deref()) {
                events.entry(e.mbid.clone()).or_insert((e, Vec::new())).1.push(row.name.clone());
            }
        }
    }

    // A day more than the longest look back: a listener's day is not UTC's.
    let since = today - chrono::Days::new(out.settings.days as u64 + 367);
    let since = since.and_time(chrono::NaiveTime::MIN).and_utc().timestamp();
    let had = Had::read(state, uid, since).await?;
    for (r, because) in releases.into_values() {
        let Some(when) = out.settings.when(&r.date, today).filter(|_| out.settings.wants(&r))
        else {
            continue;
        };
        let mut item = RadarRelease {
            artist: r.credit.unwrap_or_else(|| because[0].clone()),
            because,
            title: r.title,
            kind: r.kind,
            secondary: r.secondary,
            date: r.date,
            upcoming: when == When::Upcoming,
            in_crate: false,
            state: String::new(),
            until: None,
            found_at: r.found_at,
            mbid: r.mbid,
        };
        if had.holds(&item) {
            continue;
        }
        item.in_crate = had.crated(&item);
        (item.state, item.until) = state_of(&item.mbid);
        out.releases.push(item);
    }
    let first = |d: &str| span(d).map(|(f, _)| f);
    out.releases.sort_by(|a, b| {
        b.upcoming.cmp(&a.upcoming).then_with(|| {
            let by_day = first(&a.date).cmp(&first(&b.date));
            let by_day = if a.upcoming { by_day } else { by_day.reverse() };
            by_day.then_with(|| a.title.cmp(&b.title)).then_with(|| a.mbid.cmp(&b.mbid))
        })
    });

    let saved: HashMap<String, i64> = state
        .db
        .concerts(uid)
        .await?
        .into_iter()
        .filter_map(|c| Some((c.mbid_event?.to_lowercase(), c.id)))
        .collect();
    for (e, because) in events.into_values() {
        let last = span(e.end.as_deref().unwrap_or(&e.date)).map(|(_, l)| l);
        if last.is_none_or(|l| l < today) {
            continue;
        }
        let concert_id = saved.get(&e.mbid).copied();
        if concert_id.is_none() {
            if e.cancelled {
                continue;
            }
            if !out.settings.near(&e) {
                out.elsewhere += 1;
                continue;
            }
        }
        let (state, until) = state_of(&e.mbid);
        out.concerts.push(RadarConcert {
            mbid: e.mbid,
            name: e.name,
            festival: e.festival,
            acts: if e.acts.is_empty() { because.clone() } else { e.acts },
            because,
            date: e.date,
            end: e.end,
            time: e.time,
            venue: e.venue,
            area: e.area,
            cancelled: e.cancelled,
            concert_id,
            state,
            until,
            found_at: e.found_at,
        });
    }
    out.concerts.sort_by(|a, b| {
        first(&a.date)
            .cmp(&first(&b.date))
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.mbid.cmp(&b.mbid))
    });
    Ok(out)
}

/// New records and concerts by the artists you play.
///
/// Scope: `read`. From MusicBrainz, which each watched artist is asked about
/// once a week, or once a day if you follow them by hand. Nothing here is
/// presented as yours: a record leaves once you have heard it or have it on
/// your shelf.
#[utoipa::path(
    get,
    path = "/api/v1/radar",
    tag = "Radar",
    security(("sessionCookie" = []), ("apiToken" = ["read"])),
    params(RadarQuery),
    responses(
        (status = 200, description = "OK.", body = Radar),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
    )
)]
pub async fn get_radar(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
    Query(q): Query<RadarQuery>,
) -> Response {
    let open = match q.show.as_deref() {
        None | Some("open") => true,
        Some("away") => false,
        Some(_) => return super::bad_input("show must be open or away"),
    };
    match on_radar(&state, user.user_id).await {
        Ok(mut r) => {
            r.releases.retain(|x| (x.state == "open") == open);
            r.concerts.retain(|x| (x.state == "open") == open);
            Json(r).into_response()
        }
        Err(e) => super::read_failed("your radar", &e).into_response(),
    }
}

/// Set what the radar watches and shows.
///
/// Scope: `write`. The whole of it: a setting left out goes back to its
/// default. The places you name are compared here and sent nowhere.
#[utoipa::path(
    put,
    path = "/api/v1/radar/settings",
    tag = "Radar",
    security(("sessionCookie" = []), ("apiToken" = ["write"])),
    request_body(content = Settings, example = json!({"enabled": true, "top": 50, "places": [{"name": "Mannheim"}]})),
    responses(
        (status = 200, description = "Saved: the radar as it now is.", body = Radar),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
    )
)]
pub async fn save_radar_settings(
    State(state): State<Arc<AppState>>,
    WriteAuth { user }: WriteAuth,
    JsonObject(body): JsonObject<Settings>,
) -> Response {
    let settings = match body.checked() {
        Ok(s) => s,
        Err(e) => return super::bad_input(e),
    };
    let saved = async {
        let mut prefs = state.db.radar_prefs(user.user_id).await?;
        prefs.settings = settings;
        state.db.set_radar_prefs(user.user_id, &prefs).await?;
        crate::radar::track(&state.db, user.user_id).await?;
        crate::radar::wake();
        on_radar(&state, user.user_id).await
    };
    match saved.await {
        Ok(mut r) => {
            r.releases.retain(|x| x.state == "open");
            r.concerts.retain(|x| x.state == "open");
            Json(r).into_response()
        }
        Err(e) => save_failed(e),
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct RadarArtist {
    #[schema(format = "uuid")]
    pub mbid: String,
    pub name: String,
    /// `followed`, `loved`, `played` or `shelf`: why they are watched. `muted`
    /// ones are not.
    pub why: String,
    /// When MusicBrainz was last asked about them, Unix seconds.
    pub checked_at: Option<i64>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct RadarArtists {
    pub artists: Vec<RadarArtist>,
}

async fn artists_of(state: &AppState, uid: i64) -> Result<RadarArtists, sqlx::Error> {
    let mut artists: Vec<RadarArtist> = state
        .db
        .radar_artists(uid)
        .await?
        .into_iter()
        .map(|r| RadarArtist { mbid: r.mbid, name: r.name, why: r.why, checked_at: r.checked_at })
        .collect();
    let muted = state.db.radar_prefs(uid).await?.muted;
    artists.extend(muted.into_iter().map(|m| RadarArtist {
        mbid: m.mbid,
        name: m.name,
        why: "muted".into(),
        checked_at: None,
    }));
    Ok(RadarArtists { artists })
}

/// The artists the radar watches, and those you muted.
///
/// Scope: `read`.
#[utoipa::path(
    get,
    path = "/api/v1/radar/artists",
    tag = "Radar",
    security(("sessionCookie" = []), ("apiToken" = ["read"])),
    responses(
        (status = 200, description = "OK.", body = RadarArtists),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
    )
)]
pub async fn list_radar_artists(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
) -> Response {
    match artists_of(&state, user.user_id).await {
        Ok(a) => Json(a).into_response(),
        Err(e) => super::read_failed("your radar", &e).into_response(),
    }
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RadarArtistSet {
    /// An artist in your history, by name; or anyone, by their MusicBrainz
    /// artist id or the address of their page there.
    #[schema(pattern = "\\S", example = "Low Water")]
    pub artist: String,
    /// `follow`, to watch them and ask daily; `mute`, never to; or `auto`, to
    /// leave it to the settings.
    #[schema(pattern = "^(follow|mute|auto)$", example = "follow")]
    pub mode: String,
}

/// Follow or mute an artist.
///
/// Scope: `write`.
#[utoipa::path(
    post,
    path = "/api/v1/radar/artists",
    tag = "Radar",
    security(("sessionCookie" = []), ("apiToken" = ["write"])),
    request_body = RadarArtistSet,
    responses(
        (status = 200, description = "The artists as they now are.", body = RadarArtists),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
        (status = 404, description = "Nobody by that name in your history has a MusicBrainz id yet, or MusicBrainz knows no such artist.", body = ErrorResponse),
        (status = 502, description = "MusicBrainz could not be asked who that id is.", body = ErrorResponse),
    )
)]
pub async fn set_radar_artist(
    State(state): State<Arc<AppState>>,
    WriteAuth { user }: WriteAuth,
    JsonObject(body): JsonObject<RadarArtistSet>,
) -> Response {
    let uid = user.user_id;
    if !matches!(body.mode.as_str(), "follow" | "mute" | "auto") {
        return super::bad_input("mode must be follow, mute or auto");
    }
    let given = body.artist.trim();
    if given.is_empty() {
        return super::bad_input("artist must not be blank");
    }
    let mut prefs = match state.db.radar_prefs(uid).await {
        Ok(p) => p,
        Err(e) => return super::read_failed("your radar", &e).into_response(),
    };
    let named = match crate::matcher::mbid_from_input(given, "artist") {
        Ok(mbid) => {
            let known = match state.db.radar_artists(uid).await {
                Ok(rows) => rows.into_iter().find(|r| r.mbid == mbid).map(|r| r.name),
                Err(e) => return super::read_failed("your radar", &e).into_response(),
            };
            let known = known.or_else(|| {
                let mut listed = prefs.followed.iter().chain(&prefs.muted);
                listed.find(|n| n.mbid == mbid).map(|n| n.name.clone())
            });
            let name = match known {
                Some(n) => n,
                None => match state.mb_client.fetch_artist(&mbid).await {
                    Ok(a) if !a.name.is_empty() => a.name,
                    Ok(_) => return err(404, "MusicBrainz knows no such artist"),
                    Err(e) => {
                        tracing::warn!("📡 Radar: could not ask who {mbid} is: {e}");
                        return err(502, "MusicBrainz could not be asked who that is. Try later.");
                    }
                },
            };
            Named { mbid, name }
        }
        // A link to something else says so; anything else is a name.
        Err(e) if given.contains("musicbrainz.org/") => return super::bad_input(e),
        Err(_) => match state.db.artist_mbid_for(uid, given).await {
            Ok(Some(mbid)) => Named { mbid: mbid.to_lowercase(), name: given.to_string() },
            Ok(None) => {
                return err(
                    404,
                    "No listen of theirs has a MusicBrainz id yet. Paste the address of their MusicBrainz page instead.",
                )
            }
            Err(e) => return super::read_failed("your history", &e).into_response(),
        },
    };
    prefs.followed.retain(|n| n.mbid != named.mbid);
    prefs.muted.retain(|n| n.mbid != named.mbid);
    match body.mode.as_str() {
        "follow" => prefs.followed.push(named),
        "mute" => prefs.muted.push(named),
        _ => {}
    }
    if prefs.followed.len() > crate::radar::MAX_TRACKED || prefs.muted.len() > 5000 {
        return super::bad_input("That is as many as the radar holds");
    }
    let saved = async {
        state.db.set_radar_prefs(uid, &prefs).await?;
        crate::radar::track(&state.db, uid).await?;
        crate::radar::wake();
        artists_of(&state, uid).await
    };
    match saved.await {
        Ok(a) => Json(a).into_response(),
        Err(e) => save_failed(e),
    }
}

/// Ask MusicBrainz about an artist again.
///
/// Scope: `write`. Puts them at the head of the queue, which the server works
/// through in the background; usually under a minute.
#[utoipa::path(
    post,
    path = "/api/v1/radar/artists/{mbid}/refresh",
    tag = "Radar",
    security(("sessionCookie" = []), ("apiToken" = ["write"])),
    params(("mbid" = String, Path, description = "One of your watched artists.", format = "uuid")),
    responses(
        (status = 204, description = "In the queue."),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
        (status = 404, response = NotFound),
        (status = 409, description = "This instance may not ask MusicBrainz.", body = ErrorResponse),
    )
)]
pub async fn refresh_radar_artist(
    State(state): State<Arc<AppState>>,
    WriteAuth { user }: WriteAuth,
    Path(mbid): Path<String>,
) -> Response {
    let mbid = mbid.to_lowercase();
    if !crate::musicbrainz::is_mbid(&mbid) {
        return super::bad_input("That is not a MusicBrainz id");
    }
    match state.db.radar_artists(user.user_id).await {
        Ok(rows) if rows.iter().any(|r| r.mbid == mbid) => {}
        Ok(_) => return err(404, "The radar does not watch that artist"),
        Err(e) => return super::read_failed("your radar", &e).into_response(),
    }
    if state.mb_client.refuses().is_some() {
        return err(409, "This instance may not ask MusicBrainz");
    }
    match state.db.radar_due(&mbid).await {
        Ok(()) => {
            crate::radar::wake();
            StatusCode::NO_CONTENT.into_response()
        }
        Err(e) => save_failed(e),
    }
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RadarItemSet {
    /// `dismissed`, `snoozed`, or `open` to bring it back.
    #[schema(pattern = "^(dismissed|snoozed|open)$", example = "dismissed")]
    pub state: String,
    /// The day a snoozed one comes back. Left out, the day it is released or
    /// takes place.
    #[schema(format = "date", example = "2027-01-15")]
    pub until: Option<String>,
}

/// Put a record or a concert away, or bring it back.
///
/// Scope: `write`.
#[utoipa::path(
    put,
    path = "/api/v1/radar/items/{mbid}",
    tag = "Radar",
    security(("sessionCookie" = []), ("apiToken" = ["write"])),
    params(("mbid" = String, Path, description = "Of the release group or event.", format = "uuid")),
    request_body = RadarItemSet,
    responses(
        (status = 204, description = "Done."),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
        (status = 404, response = NotFound),
    )
)]
pub async fn set_radar_item(
    State(state): State<Arc<AppState>>,
    WriteAuth { user }: WriteAuth,
    Path(mbid): Path<String>,
    JsonObject(body): JsonObject<RadarItemSet>,
) -> Response {
    let uid = user.user_id;
    let mbid = mbid.to_lowercase();
    if !crate::musicbrainz::is_mbid(&mbid) {
        return super::bad_input("That is not a MusicBrainz id");
    }
    let until = match body.until.as_deref().map(|d| (d.len() == 10).then(|| d.parse())) {
        None => None,
        Some(Some(Ok(d))) => Some::<NaiveDate>(d),
        Some(_) => return super::bad_input("until must be a day such as 2027-01-15"),
    };
    let radar = match on_radar(&state, uid).await {
        Ok(r) => r,
        Err(e) => return super::read_failed("your radar", &e).into_response(),
    };
    let date = radar.releases.iter().find(|r| r.mbid == mbid).map(|r| &r.date);
    let date = date.or_else(|| radar.concerts.iter().find(|c| c.mbid == mbid).map(|c| &c.date));
    let Some(date) = date else { return err(404, "That is not on your radar") };
    let day;
    let set = match body.state.as_str() {
        "open" => None,
        "dismissed" => Some(("dismissed", None)),
        "snoozed" => {
            let today = chrono::Utc::now()
                .with_timezone(&super::scrobbles::user_tz_for(&state, uid).await)
                .date_naive();
            let until = until.or_else(|| span(date).map(|(first, _)| first));
            let Some(until) = until.filter(|d| *d > today) else {
                return super::bad_input("until must be a day still to come");
            };
            day = until.to_string();
            Some(("snoozed", Some(day.as_str())))
        }
        _ => return super::bad_input("state must be dismissed, snoozed or open"),
    };
    match state.db.set_radar_item(uid, &mbid, set).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => save_failed(e),
    }
}

pub fn create_radar_router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/v1/radar", get(get_radar))
        .route("/api/v1/radar/settings", put(save_radar_settings))
        .route("/api/v1/radar/artists", get(list_radar_artists).post(set_radar_artist))
        .route("/api/v1/radar/artists/:mbid/refresh", post(refresh_radar_artist))
        .route("/api/v1/radar/items/:mbid", put(set_radar_item))
}
