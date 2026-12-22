//! Concerts: the shows, their setlists, and the listens a setlist becomes.
//!
//! A concert listen carries no signal chain, no format and no score: nothing
//! here played it. It stays on this instance unless its owner says otherwise
//! for that concert, and even then a song they don't have is not sent on.

use axum::{
    extract::{Multipart, Path, Query, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Json, Response},
    routing::{get, post},
    Router,
};
use chrono::{Days, NaiveDate, NaiveTime, TimeZone};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;

use super::auth::{ReadAuth, WriteAuth};
use super::models::ErrorResponse;
use super::radio::{clean_text, err, save_failed};
use super::{AppState, JsonObject};
use crate::db::concerts::{
    ActDraft, ActRow, ConcertDraft, ConcertRow, OwnSong, SongDraft, SongRow, Ticket, SOURCE,
};
use crate::db::Database;
use crate::matcher;
use crate::models::{ListenDisposition, Play};
use crate::openapi::{BadRequest, Forbidden, NotFound, Unauthorized};
use crate::tickets;

/// Applause, tuning, a word to the crowd: the pause put between two songs.
const GAP_SECS: i64 = 25;
/// A song whose length nobody knows.
const SONG_SECS: i64 = 210;
const MAX_ACTS: usize = 100;
const MAX_SONGS: usize = 500;
const MAX_TICKET_BYTES: usize = 10 * 1024 * 1024;

// ── When things happened ──

/// A local moment as unix seconds. A time the clocks skipped is taken as an
/// hour later; one that came twice, as the first.
fn local(tz: chrono_tz::Tz, day: NaiveDate, time: NaiveTime) -> i64 {
    let at = day.and_time(time);
    tz.from_local_datetime(&at)
        .earliest()
        .or_else(|| tz.from_local_datetime(&(at + chrono::Duration::hours(1))).earliest())
        .map(|t| t.timestamp())
        .unwrap_or_else(|| at.and_utc().timestamp())
}

fn clock(s: &str) -> Option<NaiveTime> {
    (s.len() == 5).then(|| NaiveTime::parse_from_str(s, "%H:%M").ok()).flatten()
}

fn eight() -> NaiveTime {
    NaiveTime::from_hms_opt(20, 0, 0).unwrap_or_default()
}

/// When an act went on: as given, else a guess from the doors. A set that
/// starts in the small hours belongs to the night before.
fn act_start(c: &ConcertRow, act: &ActRow) -> i64 {
    let tz = crate::analytics::parse_tz(&c.tz);
    let day = NaiveDate::parse_from_str(&c.date, "%Y-%m-%d").unwrap_or_default();
    let doors = c.doors.as_deref().and_then(clock);
    let Some(time) = act.starts.as_deref().and_then(clock) else {
        let after = if act.role == "headliner" { 105 } else { 30 + 45 * act.position };
        // With no doors either, 20:00 is when the music is taken to start.
        let after = if doors.is_none() && act.role == "headliner" { 0 } else { after };
        return c.starts_at + after * 60;
    };
    let late = time < NaiveTime::from_hms_opt(6, 0, 0).unwrap_or_default()
        && doors.is_none_or(|d| time < d);
    local(tz, if late { day + Days::new(1) } else { day }, time)
}

// ── What is in the library ──

/// One artist's songs, found by a name written slightly differently.
struct Library(HashMap<String, OwnSong>);

fn fold(title: &str) -> String {
    let (bare, _) = matcher::strip_decorations(title);
    let key = matcher::key(&bare);
    // A title that is all symbols folds to nothing, and is only itself.
    if key.is_empty() {
        title.trim().to_lowercase()
    } else {
        key
    }
}

impl Library {
    async fn of(db: &Database, user_id: i64, artist: &str) -> Result<Self, sqlx::Error> {
        let mut by = HashMap::new();
        // Most played first, so that one's album and length are the ones used.
        for s in db.own_songs(user_id, artist).await? {
            by.entry(fold(&s.title)).or_insert(s);
        }
        Ok(Self(by))
    }
    fn find(&self, title: &str) -> Option<&OwnSong> {
        self.0.get(&fold(title))
    }
}

async fn libraries(
    db: &Database,
    user_id: i64,
    acts: impl Iterator<Item = &str>,
) -> Result<Vec<Library>, sqlx::Error> {
    let mut out = Vec::new();
    for a in acts {
        out.push(Library::of(db, user_id, a).await?);
    }
    Ok(out)
}

// ── Reading ──

#[derive(Serialize, utoipa::ToSchema)]
pub struct ActName {
    pub name: String,
    /// `headliner`, `support` or, at a festival, `act`.
    pub role: String,
}

/// A concert as the list shows it.
#[derive(Serialize, utoipa::ToSchema)]
pub struct ConcertSummary {
    #[serde(flatten)]
    pub concert: ConcertRow,
    /// Who played, the headliner first.
    pub acts: Vec<ActName>,
    /// Songs on the setlist, tapes left out.
    pub songs: usize,
    /// How many of them are listens.
    pub listens: usize,
    pub seat: Option<String>,
    pub admit: Option<i64>,
    pub has_ticket: bool,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct ConcertStats {
    /// Shows you saw.
    pub seen: usize,
    /// Listens from them.
    pub listens: usize,
    pub artists: usize,
    pub venues: usize,
    pub cities: usize,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct ConcertList {
    /// Latest first, the ones still to come among them.
    pub concerts: Vec<ConcertSummary>,
    pub stats: ConcertStats,
    /// Whether a concert can be filled in from its setlist.fm page here.
    pub setlistfm: bool,
}

fn ticket_of(c: &ConcertRow) -> Option<Ticket> {
    c.ticket.as_deref().and_then(|t| serde_json::from_str(t).ok())
}

fn seen(c: &ConcertRow, now: i64) -> bool {
    c.starts_at <= now && c.plan == "going"
}

/// Your concerts, seen and still to come.
///
/// Scope: `read`.
#[utoipa::path(
    get,
    path = "/api/v1/concerts",
    tag = "Concerts",
    security(("sessionCookie" = []), ("apiToken" = ["read"])),
    responses(
        (status = 200, description = "OK.", body = ConcertList),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
    )
)]
async fn list_concerts(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
) -> Response {
    let (db, uid) = (&state.db, user.user_id);
    let (rows, acts, songs) = match tokio::try_join!(
        db.concerts(uid),
        db.concert_acts(uid, None),
        db.concert_songs(uid, None)
    ) {
        Ok(r) => r,
        Err(e) => return super::read_failed("your concerts", &e).into_response(),
    };
    let mut by_acts: HashMap<i64, Vec<ActRow>> = HashMap::new();
    for a in acts {
        by_acts.entry(a.concert_id).or_default().push(a);
    }
    let mut counts: HashMap<i64, (usize, usize)> = HashMap::new();
    for s in songs.iter().filter(|s| !s.tape) {
        let n = counts.entry(s.concert_id).or_default();
        n.0 += 1;
        n.1 += usize::from(s.played_at.is_some());
    }
    let now = Database::now_secs();
    let concerts: Vec<ConcertSummary> = rows
        .into_iter()
        .map(|c| {
            let ticket = ticket_of(&c);
            let (songs, listens) = counts.get(&c.id).copied().unwrap_or_default();
            ConcertSummary {
                acts: by_acts
                    .remove(&c.id)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|a| ActName { name: a.name, role: a.role })
                    .collect(),
                songs,
                listens,
                seat: ticket.as_ref().and_then(|t| t.seat.clone()),
                admit: ticket.as_ref().and_then(|t| t.admit),
                has_ticket: ticket.is_some() || c.ticket_file.is_some(),
                concert: c,
            }
        })
        .collect();
    let went: Vec<&ConcertSummary> = concerts.iter().filter(|c| seen(&c.concert, now)).collect();
    let distinct =
        |names: Vec<String>| names.into_iter().collect::<std::collections::HashSet<_>>().len();
    let place = |f: fn(&ConcertRow) -> Option<&String>| {
        distinct(went.iter().filter_map(|c| f(&c.concert)).map(|v| matcher::key(v)).collect())
    };
    let stats = ConcertStats {
        seen: went.len(),
        listens: went.iter().map(|c| c.listens).sum(),
        artists: distinct(
            went.iter().flat_map(|c| &c.acts).map(|a| Database::artist_key(&a.name)).collect(),
        ),
        venues: place(|c| c.venue.as_ref()),
        cities: place(|c| c.city.as_ref()),
    };
    Json(ConcertList { concerts, stats, setlistfm: crate::setlistfm::enabled() }).into_response()
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct SetlistSong {
    pub id: i64,
    pub title: String,
    /// Whose song it is, when it is a cover.
    pub cover_of: Option<String>,
    pub encore: bool,
    /// Played from tape, such as an intro. Never a listen.
    pub tape: bool,
    /// Whether you have played it from something you have.
    pub in_library: bool,
    pub album: Option<String>,
    /// Seconds.
    pub duration: Option<i64>,
    #[serde(skip)]
    #[schema(ignore)]
    pub mbid: Option<String>,
    /// When it was played: its listen's time, else where the setlist puts it.
    pub at: i64,
    /// The listen it became.
    pub listen_id: Option<i64>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct Act {
    pub name: String,
    /// `headliner`, `support` or `act`.
    pub role: String,
    /// When they went on, `HH:MM`, if you said.
    pub starts: Option<String>,
    pub songs: Vec<SetlistSong>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct AroundTheShow {
    /// Your plays of the first act week by week, concerts left out: six weeks
    /// before the show's, that week, and seven after.
    pub weeks: Vec<i64>,
    /// Which of them is the week of the show.
    pub show: usize,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct ConcertDetail {
    #[serde(flatten)]
    pub concert: ConcertRow,
    pub acts: Vec<Act>,
    pub ticket: Option<Ticket>,
    /// The stored ticket's type, when there is one.
    pub ticket_type: Option<&'static str>,
    pub around: AroundTheShow,
    /// It has started, so its setlist can become listens.
    pub past: bool,
}

const WEEK: i64 = 7 * 86_400;

async fn detail(state: &AppState, uid: i64, c: ConcertRow) -> Result<ConcertDetail, sqlx::Error> {
    let db = &state.db;
    let acts = db.concert_acts(uid, Some(c.id)).await?;
    let songs = db.concert_songs(uid, Some(c.id)).await?;
    let own = libraries(db, uid, acts.iter().map(|a| a.name.as_str())).await?;
    let from = c.starts_at - 6 * WEEK - WEEK / 2;
    let mut weeks = vec![0i64; 14];
    if let Some(a) = acts.first() {
        for t in db.plays_around(uid, &a.name, from, from + 14 * WEEK).await? {
            if let Some(w) = weeks.get_mut(((t - from) / WEEK) as usize) {
                *w += 1;
            }
        }
    }
    let kind = c.ticket_file.as_deref().and_then(|f| f.rsplit('.').next());
    let stored = match &c.ticket_file {
        Some(f) => tokio::fs::try_exists(state.uploads_dir.join(f)).await.unwrap_or(false),
        None => false,
    };
    Ok(ConcertDetail {
        acts: acts
            .iter()
            .zip(&own)
            .map(|(a, own)| Act {
                name: a.name.clone(),
                role: a.role.clone(),
                starts: a.starts.clone(),
                songs: laid_out(&c, a, &songs, own),
            })
            .collect(),
        ticket: ticket_of(&c),
        ticket_type: kind.filter(|_| stored).and_then(tickets::Kind::from_ext).map(|k| k.mime()),
        around: AroundTheShow { weeks, show: 6 },
        past: c.starts_at <= Database::now_secs(),
        concert: c,
    })
}

/// One act's songs with their times: from when they went on, each song's
/// length and a pause between.
fn laid_out(c: &ConcertRow, act: &ActRow, songs: &[SongRow], own: &Library) -> Vec<SetlistSong> {
    let mut t = act_start(c, act);
    songs
        .iter()
        .filter(|s| s.act == act.position)
        .map(|s| {
            let have = own.find(&s.title);
            let duration = have.and_then(|h| h.duration).filter(|d| (1..=3600).contains(d));
            let at = t;
            if !s.tape {
                t += duration.unwrap_or(SONG_SECS) + GAP_SECS;
            }
            SetlistSong {
                id: s.id,
                title: s.title.clone(),
                cover_of: s.cover_of.clone(),
                encore: s.encore,
                tape: s.tape,
                in_library: have.is_some(),
                album: have.and_then(|h| h.album.clone()),
                duration,
                mbid: have.and_then(|h| h.mbid_recording.clone()),
                at: s.played_at.unwrap_or(at),
                listen_id: s.scrobble_id.filter(|_| s.played_at.is_some()),
            }
        })
        .collect()
}

async fn answer(state: &AppState, uid: i64, id: i64, status: StatusCode) -> Response {
    let found = async {
        match state.db.concert(uid, id).await? {
            Some(c) => detail(state, uid, c).await.map(Some),
            None => Ok(None),
        }
    };
    match found.await {
        Ok(Some(d)) => (status, Json(d)).into_response(),
        Ok(None) => err(404, "No such concert"),
        Err(e) => super::read_failed("that concert", &e).into_response(),
    }
}

/// One concert, with its setlist and ticket.
///
/// Scope: `read`.
#[utoipa::path(
    get,
    path = "/api/v1/concerts/{id}",
    tag = "Concerts",
    security(("sessionCookie" = []), ("apiToken" = ["read"])),
    params(("id" = i64, Path)),
    responses(
        (status = 200, description = "OK.", body = ConcertDetail),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
        (status = 404, response = NotFound),
    )
)]
async fn get_concert(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
    Path(id): Path<i64>,
) -> Response {
    answer(&state, user.user_id, id, StatusCode::OK).await
}

// ── Writing ──

/// A whole concert. Saving one replaces everything in it, so send back what
/// should stay.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ConcertSave {
    /// `show` (the default) or `festival`.
    #[schema(pattern = "^(show|festival)$")]
    pub kind: Option<String>,
    /// The tour or the festival.
    pub title: Option<String>,
    /// The day at the venue, `YYYY-MM-DD`, from 1850 to 2199.
    #[schema(
        format = "date",
        pattern = "^(18[5-9][0-9]|19[0-9]{2}|2[01][0-9]{2})-((0[13578]|1[02])-(0[1-9]|[12][0-9]|3[01])|(0[469]|11)-(0[1-9]|[12][0-9]|30)|02-(0[1-9]|[12][0-9]))$",
        example = "2026-03-14"
    )]
    pub date: String,
    /// Local time, `HH:MM`.
    #[schema(pattern = "^([01][0-9]|2[0-3]):[0-5][0-9]$")]
    pub doors: Option<String>,
    /// The venue's IANA time zone. Yours, when not given.
    pub tz: Option<String>,
    pub venue: Option<String>,
    pub city: Option<String>,
    /// ISO 3166-1 alpha-2.
    #[schema(pattern = "^[A-Za-z]{2}$")]
    pub country: Option<String>,
    /// The setlist.fm page it was filled in from.
    #[schema(pattern = "^https://www\\.setlist\\.fm/")]
    pub setlistfm_url: Option<String>,
    /// A MusicBrainz event.
    #[schema(format = "uuid")]
    pub mbid_event: Option<String>,
    /// `going` (the default), `interested` or `missed`.
    #[schema(pattern = "^(going|interested|missed)$")]
    pub plan: Option<String>,
    pub notes: Option<String>,
    #[serde(default, deserialize_with = "crate::json_shape::object_or_null")]
    pub ticket: Option<Ticket>,
    /// Who played, the headliner first.
    #[schema(min_items = 1, max_items = 100, example = json!([{"name": "Aphex Twin"}]))]
    #[serde(deserialize_with = "crate::json_shape::objects")]
    pub acts: Vec<ActSave>,
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ActSave {
    /// Not blank.
    #[schema(pattern = "\\S", example = "Aphex Twin")]
    pub name: String,
    /// `headliner`, `support` or `act`. Left out, the first act of a show is
    /// its headliner and the rest support; at a festival everyone is an `act`.
    #[schema(pattern = "^(headliner|support|act)$")]
    pub role: Option<String>,
    /// When they went on, `HH:MM`.
    #[schema(pattern = "^([01][0-9]|2[0-3]):[0-5][0-9]$")]
    pub starts: Option<String>,
    #[serde(default, deserialize_with = "crate::json_shape::objects")]
    pub songs: Vec<SongSave>,
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SongSave {
    /// The song's id, to keep it and the listen it became.
    pub id: Option<i64>,
    /// Not blank.
    #[schema(pattern = "\\S", example = "Xtal")]
    pub title: String,
    pub cover_of: Option<String>,
    #[serde(default)]
    pub encore: bool,
    #[serde(default)]
    pub tape: bool,
}

/// What happens to listens that lose their song or their concert.
#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListensQuery {
    /// `keep` (the default) leaves them in your history; `delete` removes them.
    #[param(pattern = "^(keep|delete)$", default = "keep")]
    pub listens: Option<String>,
}

impl ListensQuery {
    fn delete(&self) -> Result<bool, &'static str> {
        match self.listens.as_deref() {
            None | Some("keep") => Ok(false),
            Some("delete") => Ok(true),
            Some(_) => Err("listens must be keep or delete"),
        }
    }
}

fn one_of(what: &str, v: Option<String>, known: &[&str]) -> Result<Option<String>, String> {
    match v {
        Some(v) if !known.contains(&v.as_str()) => {
            Err(format!("{what} must be {}", known.join(", ")))
        }
        v => Ok(v),
    }
}

fn time(what: &str, v: Option<String>) -> Result<Option<String>, String> {
    match v {
        Some(v) if clock(&v).is_none() => Err(format!("{what} must be a time such as 20:45")),
        v => Ok(v),
    }
}

fn day(what: &str, v: &str) -> Result<NaiveDate, String> {
    Some(v)
        .filter(|v| v.len() == 10)
        .and_then(|v| NaiveDate::parse_from_str(v, "%Y-%m-%d").ok())
        // Recorded music starts in the 1850s, and nobody has a ticket for 2200.
        .filter(|d| (1850..2200).contains(&chrono::Datelike::year(d)))
        .ok_or_else(|| format!("{what} must be a day from 1850 to 2199, such as 2026-03-14"))
}

fn checked(b: ConcertSave, home: chrono_tz::Tz) -> Result<ConcertDraft, String> {
    let text = |v: Option<String>, max| clean_text(v.as_deref(), max);
    let kind = one_of("kind", b.kind, &["show", "festival"])?.unwrap_or_else(|| "show".into());
    let date = day("date", &b.date)?;
    let doors = time("doors", b.doors)?;
    let tz: chrono_tz::Tz = match b.tz.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
        Some(t) => t.parse().map_err(|_| "tz must be a time zone such as Europe/Berlin")?,
        None => home,
    };
    let country = b.country.map(|c| c.to_ascii_uppercase());
    if country.as_ref().is_some_and(|c| c.len() != 2 || !c.bytes().all(|b| b.is_ascii_uppercase()))
    {
        return Err("country must be a two-letter code such as DE".into());
    }
    if b.setlistfm_url.as_ref().is_some_and(|u| !u.starts_with("https://www.setlist.fm/")) {
        return Err("setlistfm_url must be a page on www.setlist.fm".into());
    }
    if b.mbid_event.as_ref().is_some_and(|m| !crate::musicbrainz::is_mbid(m)) {
        return Err("mbid_event must be a MusicBrainz id".into());
    }
    if let Some(t) = &b.ticket {
        let amounts = [t.price_cents, t.fees_cents];
        if amounts.iter().flatten().any(|n| !(0..=100_000_000).contains(n)) {
            return Err("price_cents and fees_cents must each be 0 to 100000000".into());
        }
        if t.currency
            .as_ref()
            .is_some_and(|c| c.len() != 3 || !c.bytes().all(|b| b.is_ascii_uppercase()))
        {
            return Err("currency must be a code such as EUR".into());
        }
        if t.admit.is_some_and(|n| !(1..=99).contains(&n)) {
            return Err("admit must be 1 to 99".into());
        }
        if let Some(d) = &t.bought_on {
            day("bought_on", d)?;
        }
    }
    if b.acts.is_empty() {
        return Err("A concert needs somebody who played".into());
    }
    if b.acts.len() > MAX_ACTS || b.acts.iter().map(|a| a.songs.len()).sum::<usize>() > MAX_SONGS {
        return Err(format!("A concert holds at most {MAX_ACTS} acts and {MAX_SONGS} songs"));
    }
    let mut acts = Vec::new();
    for (i, a) in b.acts.into_iter().enumerate() {
        let usual = match (kind.as_str(), i) {
            ("festival", _) => "act",
            (_, 0) => "headliner",
            _ => "support",
        };
        let mut songs = Vec::new();
        for s in a.songs {
            songs.push(SongDraft {
                id: s.id,
                title: text(Some(s.title), 300).ok_or("Every song needs a title")?,
                cover_of: text(s.cover_of, 300),
                encore: s.encore,
                tape: s.tape,
            });
        }
        acts.push(ActDraft {
            name: text(Some(a.name), 300).ok_or("Every act needs a name")?,
            role: one_of("role", a.role, &["headliner", "support", "act"])?
                .unwrap_or_else(|| usual.into()),
            starts: time("starts", a.starts)?,
            songs,
        });
    }
    let short = |v: Option<String>| clean_text(v.as_deref(), 200);
    let ticket = b
        .ticket
        .map(|t| Ticket {
            vendor: short(t.vendor),
            order_ref: short(t.order_ref),
            seat: short(t.seat),
            ..t
        })
        .filter(|t| *t != Ticket::default());
    Ok(ConcertDraft {
        starts_at: local(tz, date, doors.as_deref().and_then(clock).unwrap_or_else(eight)),
        kind,
        title: text(b.title, 300),
        date: b.date,
        doors,
        tz: tz.name().to_string(),
        venue: text(b.venue, 300),
        city: text(b.city, 200),
        country,
        setlistfm_url: text(b.setlistfm_url, 500),
        mbid_event: b.mbid_event,
        plan: one_of("plan", b.plan, &["going", "interested", "missed"])?
            .unwrap_or_else(|| "going".into()),
        notes: text(b.notes, 20_000),
        ticket,
        acts,
    })
}

async fn drop_listens(state: &AppState, uid: i64, ids: &[i64]) -> Result<(), sqlx::Error> {
    for id in ids {
        state.db.delete_scrobble(uid, *id).await?;
    }
    Ok(())
}

async fn save(
    state: &AppState,
    uid: i64,
    id: Option<i64>,
    body: ConcertSave,
    delete: bool,
) -> Response {
    let home = super::scrobbles::user_tz_for(state, uid).await;
    let draft = match checked(body, home) {
        Ok(d) => d,
        Err(e) => return super::bad_input(e),
    };
    let status = if id.is_some() { StatusCode::OK } else { StatusCode::CREATED };
    match state.db.save_concert(uid, id, &draft).await {
        Ok(None) => err(404, "No such concert"),
        Err(e) => save_failed(e),
        Ok(Some((id, lost))) => {
            if delete {
                if let Err(e) = drop_listens(state, uid, &lost).await {
                    return save_failed(e);
                }
            }
            answer(state, uid, id, status).await
        }
    }
}

/// Log a concert.
///
/// Scope: `write`. Its setlist becomes listens only when you ask, with
/// `POST /api/v1/concerts/{id}/listens`.
#[utoipa::path(
    post,
    path = "/api/v1/concerts",
    tag = "Concerts",
    security(("sessionCookie" = []), ("apiToken" = ["write"])),
    request_body = ConcertSave,
    responses(
        (status = 201, description = "Saved.", body = ConcertDetail),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
    )
)]
async fn create_concert(
    State(state): State<Arc<AppState>>,
    WriteAuth { user }: WriteAuth,
    JsonObject(body): JsonObject<ConcertSave>,
) -> Response {
    save(&state, user.user_id, None, body, false).await
}

/// Replace a concert.
///
/// Scope: `write`. The whole of it: what is not sent is taken out. A song sent
/// with its `id` keeps its listen, and a listen is never rewritten by an edit.
#[utoipa::path(
    put,
    path = "/api/v1/concerts/{id}",
    tag = "Concerts",
    security(("sessionCookie" = []), ("apiToken" = ["write"])),
    params(("id" = i64, Path), ListensQuery),
    request_body = ConcertSave,
    responses(
        (status = 200, description = "Saved.", body = ConcertDetail),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
        (status = 404, response = NotFound),
    )
)]
async fn update_concert(
    State(state): State<Arc<AppState>>,
    WriteAuth { user }: WriteAuth,
    Path(id): Path<i64>,
    Query(q): Query<ListensQuery>,
    JsonObject(body): JsonObject<ConcertSave>,
) -> Response {
    match q.delete() {
        Ok(delete) => save(&state, user.user_id, Some(id), body, delete).await,
        Err(e) => super::bad_input(e),
    }
}

/// Delete a concert and its ticket.
///
/// Scope: `write`. Its listens stay in your history unless you say otherwise.
#[utoipa::path(
    delete,
    path = "/api/v1/concerts/{id}",
    tag = "Concerts",
    security(("sessionCookie" = []), ("apiToken" = ["write"])),
    params(("id" = i64, Path), ListensQuery),
    responses(
        (status = 204, description = "Deleted."),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
        (status = 404, response = NotFound),
    )
)]
async fn delete_concert(
    State(state): State<Arc<AppState>>,
    WriteAuth { user }: WriteAuth,
    Path(id): Path<i64>,
    Query(q): Query<ListensQuery>,
) -> Response {
    let delete = match q.delete() {
        Ok(d) => d,
        Err(e) => return super::bad_input(e),
    };
    match state.db.delete_concert(user.user_id, id).await {
        Ok(None) => err(404, "No such concert"),
        Err(e) => save_failed(e),
        Ok(Some((listens, file))) => {
            forget_file(&state, file).await;
            if delete {
                if let Err(e) = drop_listens(&state, user.user_id, &listens).await {
                    return save_failed(e);
                }
            }
            StatusCode::NO_CONTENT.into_response()
        }
    }
}

// ── The listens ──

#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct MakeListens {
    /// **Required.** Whether to send them to your connected services too.
    /// Songs that aren't in your library are never sent.
    #[schema(example = false)]
    pub forward: bool,
}

#[derive(Debug, Default, Serialize, utoipa::ToSchema)]
pub struct MadeListens {
    pub added: usize,
    /// Songs that were listens before.
    pub already: usize,
    /// Of those added, how many are waiting to be sent on.
    pub forwarding: usize,
}

/// Turn a setlist into listens.
///
/// Scope: `write`. Every song but the tapes, timed from when each act went on
/// by the songs' lengths, credited to whoever played it. They carry the medium
/// `live` and no signal chain, format or score. Asking again adds only what is
/// missing.
#[utoipa::path(
    post,
    path = "/api/v1/concerts/{id}/listens",
    tag = "Concerts",
    security(("sessionCookie" = []), ("apiToken" = ["write"])),
    params(("id" = i64, Path)),
    request_body = MakeListens,
    responses(
        (status = 200, description = "Done.", body = MadeListens),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
        (status = 404, response = NotFound),
        (status = 409, description = "It has no setlist, or isn't over.", body = ErrorResponse),
    )
)]
async fn make_listens(
    State(state): State<Arc<AppState>>,
    WriteAuth { user }: WriteAuth,
    Path(id): Path<i64>,
    JsonObject(body): JsonObject<MakeListens>,
) -> Response {
    let uid = user.user_id;
    let concert = match state.db.concert(uid, id).await {
        Ok(Some(c)) => detail(&state, uid, c).await,
        Ok(None) => return err(404, "No such concert"),
        Err(e) => Err(e),
    };
    let concert = match concert {
        Ok(c) => c,
        Err(e) => return super::read_failed("that concert", &e).into_response(),
    };
    if concert.concert.plan == "missed" {
        return err(409, "You missed this one");
    }
    let mut songs: Vec<(&Act, &SetlistSong)> = Vec::new();
    for act in &concert.acts {
        songs.extend(act.songs.iter().filter(|s| !s.tape).map(|s| (act, s)));
    }
    if songs.is_empty() {
        return err(409, "This concert has no setlist yet");
    }
    let now = Database::now_secs();
    if songs.iter().any(|(_, s)| s.listen_id.is_none() && s.at > now) {
        return err(409, "This concert isn't over yet");
    }
    let mut made = MadeListens::default();
    for (act, song) in songs {
        if song.listen_id.is_some() {
            made.already += 1;
            continue;
        }
        match make_listen(&state, uid, id, act, song, body.forward && song.in_library).await {
            Ok(Some(forwarding)) => {
                made.added += 1;
                made.forwarding += usize::from(forwarding);
            }
            Ok(None) => made.already += 1,
            Err(e) => return save_failed(e),
        }
    }
    Json(made).into_response()
}

/// `None` when the listen was there already, from another program say; the
/// song is tied to that one.
async fn make_listen(
    state: &AppState,
    uid: i64,
    concert_id: i64,
    act: &Act,
    song: &SetlistSong,
    forward: bool,
) -> Result<Option<bool>, sqlx::Error> {
    let db = &state.db;
    let mut play = Play::new(
        song.title.clone(),
        act.name.clone(),
        song.at as u64,
        format!("{SOURCE}-{concert_id}-{}", song.id),
        SOURCE.into(),
    );
    play.album = song.album.clone();
    play.mbid_recording = song.mbid.clone();
    play.duration = song.duration.map(|d| d as u64);
    let how = ListenDisposition { imported: !forward, ..ListenDisposition::LIVE };
    let added = db
        .save_scrobble(uid, &play, None, None, None, None, None, Some("Concert"), None, how)
        .await?;
    let listen = match db.existing_id(uid, &play.source_id, SOURCE).await? {
        None => db.fuzzy_existing_id(uid, &play, false).await?,
        found => found,
    };
    if let Some(listen) = listen {
        db.link_concert_song(concert_id, song.id, listen).await?;
    }
    Ok(added.then_some(forward))
}

// ── setlist.fm ──

#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SetlistAddress {
    /// A setlist's address on setlist.fm, or its id.
    #[schema(
        pattern = r"^\s*([^?#]*[/-])?[0-9A-Fa-f]{6,10}(\.html)?/*([?#][\s\S]*)?\s*$",
        example = "https://www.setlist.fm/setlist/the-beatles/1964/hollywood-bowl-hollywood-ca-63de4613.html"
    )]
    pub url: String,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct FoundSong {
    pub title: String,
    pub cover_of: Option<String>,
    pub encore: bool,
    pub tape: bool,
    pub in_library: bool,
}

/// What setlist.fm says about a concert. Nothing is saved.
#[derive(Serialize, utoipa::ToSchema)]
pub struct FoundSetlist {
    pub artist: String,
    #[schema(format = "date")]
    pub date: Option<String>,
    pub title: Option<String>,
    pub venue: Option<String>,
    pub city: Option<String>,
    pub country: Option<String>,
    pub setlistfm_url: Option<String>,
    pub songs: Vec<FoundSong>,
}

/// Read a setlist from setlist.fm.
///
/// Scope: `write`. Answers with what to fill in and saves nothing. Needs the
/// instance's setlist.fm key.
#[utoipa::path(
    post,
    path = "/api/v1/concerts/setlistfm",
    tag = "Concerts",
    security(("sessionCookie" = []), ("apiToken" = ["write"])),
    request_body = SetlistAddress,
    responses(
        (status = 200, description = "OK.", body = FoundSetlist),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
        (status = 502, description = "setlist.fm gave no setlist; `error` says why.", body = ErrorResponse),
        (status = 503, description = "This instance has no setlist.fm key.", body = ErrorResponse),
    )
)]
async fn read_setlistfm(
    State(state): State<Arc<AppState>>,
    WriteAuth { user }: WriteAuth,
    JsonObject(body): JsonObject<SetlistAddress>,
) -> Response {
    let Some(id) = crate::setlistfm::id_of(&body.url) else {
        return super::bad_input("That is not the address of a setlist on setlist.fm");
    };
    if !crate::setlistfm::enabled() {
        return err(503, "This instance has no setlist.fm key. An admin adds one in Settings");
    }
    let found = match crate::setlistfm::fetch(&id).await {
        Ok(f) => f,
        Err(e) => return err(502, e),
    };
    let own = match Library::of(&state.db, user.user_id, &found.artist).await {
        Ok(l) => l,
        Err(e) => return super::read_failed("your library", &e).into_response(),
    };
    Json(FoundSetlist {
        songs: found
            .songs
            .into_iter()
            .map(|s| FoundSong {
                in_library: own.find(&s.title).is_some(),
                title: s.title,
                cover_of: s.cover_of,
                encore: s.encore,
                tape: s.tape,
            })
            .collect(),
        artist: found.artist,
        date: found.date.map(|d| d.to_string()),
        title: found.tour,
        venue: found.venue,
        city: found.city,
        country: found.country,
        setlistfm_url: found.url,
    })
    .into_response()
}

// ── The ticket ──

/// Names are ours (`tickets/<user>/<random>.<ext>`), never the sender's.
async fn forget_file(state: &AppState, file: Option<String>) {
    let Some(file) = file else { return };
    if let Err(e) = tokio::fs::remove_file(state.uploads_dir.join(&file)).await {
        if e.kind() != std::io::ErrorKind::NotFound {
            tracing::warn!("could not remove a ticket: {e}");
        }
    }
}

/// A ticket's scan or PDF, as `multipart/form-data`.
#[derive(utoipa::ToSchema)]
#[allow(dead_code)]
pub struct TicketUpload {
    /// PNG, JPEG, WebP or PDF, at most 10 MB.
    #[schema(value_type = String, format = Binary, content_media_type = "application/octet-stream")]
    file: Vec<u8>,
}

/// Add or replace a concert's ticket.
///
/// Scope: `write`. PNG, JPEG, WebP or PDF, at most 10 MB. A picture's own
/// record of where and when it was taken is removed. Kept with your uploads,
/// which a database backup does not hold.
#[utoipa::path(
    post,
    path = "/api/v1/concerts/{id}/ticket",
    tag = "Concerts",
    security(("sessionCookie" = []), ("apiToken" = ["write"])),
    params(("id" = i64, Path)),
    request_body(content = TicketUpload, content_type = "multipart/form-data"),
    responses(
        (status = 200, description = "Stored.", body = ConcertDetail),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
        (status = 404, response = NotFound),
        (status = 413, description = "Larger than 10 MB.", body = ErrorResponse),
        (status = 415, description = "Not a picture or a PDF.", body = ErrorResponse),
    )
)]
async fn put_ticket(
    State(state): State<Arc<AppState>>,
    WriteAuth { user }: WriteAuth,
    Path(id): Path<i64>,
    mut form: Multipart,
) -> Response {
    let uid = user.user_id;
    let old = match state.db.concert(uid, id).await {
        Ok(Some(c)) => c.ticket_file,
        Ok(None) => return err(404, "No such concert"),
        Err(e) => return super::read_failed("that concert", &e).into_response(),
    };
    let mut bytes = Vec::new();
    loop {
        match form.next_field().await {
            Ok(Some(f)) if f.name() == Some("file") => match f.bytes().await {
                Ok(b) => bytes = b.to_vec(),
                Err(_) => return err(400, "The upload was cut short"),
            },
            Ok(Some(_)) => {}
            Ok(None) => break,
            Err(_) => return err(400, "The upload was cut short"),
        }
    }
    if bytes.is_empty() {
        return err(400, "There is no file in the request");
    }
    if bytes.len() > MAX_TICKET_BYTES {
        return err(413, "A ticket can be at most 10 MB");
    }
    let Some(kind) = tickets::Kind::of(&bytes) else {
        return err(415, "A ticket is a PNG, JPEG or WebP picture, or a PDF");
    };
    let Some(clean) = tickets::cleaned(kind, &bytes) else {
        return err(415, "That picture is damaged");
    };
    let file = format!("tickets/{uid}/{}.{}", super::physical::random_name(), kind.ext());
    let path = state.uploads_dir.join(&file);
    let written = async {
        if let Some(dir) = path.parent() {
            tokio::fs::create_dir_all(dir).await?;
        }
        tokio::fs::write(&path, &clean).await
    };
    if let Err(e) = written.await {
        tracing::warn!("could not store a ticket: {e}");
        return err(500, "Could not write to the uploads folder");
    }
    if let Err(e) = state.db.set_ticket_file(uid, id, Some(&file)).await {
        forget_file(&state, Some(file)).await;
        return save_failed(e);
    }
    forget_file(&state, old).await;
    answer(&state, uid, id, StatusCode::OK).await
}

/// A concert's ticket.
///
/// Scope: `read`. The file itself, only ever to its owner.
#[utoipa::path(
    get,
    path = "/api/v1/concerts/{id}/ticket",
    tag = "Concerts",
    security(("sessionCookie" = []), ("apiToken" = ["read"])),
    params(("id" = i64, Path)),
    responses(
        (status = 200, description = "The file.", content(
            (String = "image/png"), (String = "image/jpeg"), (String = "image/webp"), (String = "application/pdf"),
        )),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
        (status = 404, response = NotFound),
    )
)]
async fn get_ticket(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
    Path(id): Path<i64>,
) -> Response {
    let file = match state.db.concert(user.user_id, id).await {
        Ok(c) => c.and_then(|c| c.ticket_file),
        Err(e) => return super::read_failed("that concert", &e).into_response(),
    };
    let Some(file) = file else { return err(404, "No ticket here") };
    let kind = file.rsplit('.').next().and_then(tickets::Kind::from_ext);
    let (Some(kind), Ok(bytes)) = (kind, tokio::fs::read(state.uploads_dir.join(&file)).await)
    else {
        return err(404, "No ticket here");
    };
    let mut h = HeaderMap::new();
    let value = |v: String| v.parse().ok();
    for (k, v) in [
        (header::CONTENT_TYPE, value(kind.mime().into())),
        (header::CONTENT_DISPOSITION, value(format!("inline; filename=\"ticket.{}\"", kind.ext()))),
        (header::CACHE_CONTROL, value("private, no-store".into())),
        (header::X_CONTENT_TYPE_OPTIONS, value("nosniff".into())),
    ] {
        if let Some(v) = v {
            h.insert(k, v);
        }
    }
    (h, bytes).into_response()
}

/// Remove a concert's ticket file, keeping what you wrote about it.
///
/// Scope: `write`.
#[utoipa::path(
    delete,
    path = "/api/v1/concerts/{id}/ticket",
    tag = "Concerts",
    security(("sessionCookie" = []), ("apiToken" = ["write"])),
    params(("id" = i64, Path)),
    responses(
        (status = 204, description = "Removed, or there was none."),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
        (status = 404, response = NotFound),
    )
)]
async fn delete_ticket(
    State(state): State<Arc<AppState>>,
    WriteAuth { user }: WriteAuth,
    Path(id): Path<i64>,
) -> Response {
    let file = match state.db.concert(user.user_id, id).await {
        Ok(Some(c)) => c.ticket_file,
        Ok(None) => return err(404, "No such concert"),
        Err(e) => return super::read_failed("that concert", &e).into_response(),
    };
    if let Err(e) = state.db.set_ticket_file(user.user_id, id, None).await {
        return save_failed(e);
    }
    forget_file(&state, file).await;
    StatusCode::NO_CONTENT.into_response()
}

#[derive(utoipa::OpenApi)]
#[openapi(paths(
    list_concerts,
    get_concert,
    create_concert,
    update_concert,
    delete_concert,
    make_listens,
    read_setlistfm,
    put_ticket,
    get_ticket,
    delete_ticket
))]
pub struct Api;

pub fn create_concerts_router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/v1/concerts", get(list_concerts).post(create_concert))
        .route("/api/v1/concerts/setlistfm", post(read_setlistfm))
        .route("/api/v1/concerts/:id", get(get_concert).put(update_concert).delete(delete_concert))
        .route("/api/v1/concerts/:id/listens", post(make_listens))
        .route(
            "/api/v1/concerts/:id/ticket",
            post(put_ticket).get(get_ticket).delete(delete_ticket),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn concert(date: &str, doors: Option<&str>) -> ConcertRow {
        let body = serde_json::json!({ "date": date, "doors": doors, "tz": "Europe/Berlin",
                                       "acts": [{ "name": "A" }] });
        let d = checked(serde_json::from_value(body).unwrap(), chrono_tz::UTC).unwrap();
        ConcertRow {
            id: 1,
            uuid: String::new(),
            kind: d.kind,
            title: None,
            date: d.date,
            doors: d.doors,
            tz: d.tz,
            starts_at: d.starts_at,
            venue: None,
            city: None,
            country: None,
            setlistfm_url: None,
            mbid_event: None,
            plan: d.plan,
            notes: None,
            ticket: None,
            ticket_file: None,
            created_at: 0,
            updated_at: 0,
        }
    }

    fn act(role: &str, position: i64, starts: Option<&str>) -> ActRow {
        ActRow {
            concert_id: 1,
            position,
            name: "A".into(),
            role: role.into(),
            starts: starts.map(Into::into),
        }
    }

    #[test]
    fn an_act_goes_on_when_it_said_or_after_the_doors() {
        let c = concert("2026-07-04", Some("19:00"));
        let at = |a: &ActRow| {
            let t = chrono_tz::Europe::Berlin.timestamp_opt(act_start(&c, a), 0).unwrap();
            t.format("%d %H:%M").to_string()
        };
        assert_eq!(at(&act("headliner", 0, Some("20:52"))), "04 20:52");
        assert_eq!(at(&act("headliner", 0, None)), "04 20:45");
        assert_eq!(at(&act("support", 1, None)), "04 20:15");
        // Past midnight is still the same night.
        assert_eq!(at(&act("act", 3, Some("01:30"))), "05 01:30");
        let bare = concert("2026-07-04", None);
        assert_eq!(act_start(&bare, &act("headliner", 0, None)), bare.starts_at);
        // 02:30 did not happen on the night the clocks went forward.
        let spring = concert("2026-03-29", Some("02:30"));
        assert_eq!(spring.starts_at, concert("2026-03-29", Some("03:30")).starts_at);
    }

    #[test]
    fn a_setlist_is_timed_by_its_songs_and_a_tape_takes_none() {
        let c = concert("2026-07-04", Some("19:00"));
        let song = |id, title: &str, tape| SongRow {
            id,
            concert_id: 1,
            act: 0,
            title: title.into(),
            cover_of: None,
            encore: false,
            tape,
            scrobble_id: None,
            played_at: None,
        };
        let own = Library(HashMap::from([(
            fold("Beyoncé’s Song"),
            OwnSong {
                title: "Beyoncé’s Song".into(),
                album: Some("Record".into()),
                duration: Some(100),
                mbid_recording: None,
            },
        )]));
        let songs = [
            song(1, "Intro", true),
            song(2, "beyonces song (Live)", false),
            song(3, "New", false),
            song(4, "Last", false),
        ];
        let out = laid_out(&c, &act("headliner", 0, Some("21:00")), &songs, &own);
        let t = out[0].at;
        assert_eq!(out.iter().map(|s| s.at - t).collect::<Vec<_>>(), [0, 0, 125, 360]);
        assert_eq!((out[1].in_library, out[1].album.as_deref()), (true, Some("Record")));
        assert!(!out[2].in_library);
    }

    #[test]
    fn what_is_not_a_concert_is_refused() {
        let bad = |patch: serde_json::Value| {
            let mut b = serde_json::json!({ "date": "2026-03-14", "acts": [{ "name": "A" }] });
            b.as_object_mut().unwrap().extend(patch.as_object().unwrap().clone());
            serde_json::from_value(b)
                .map_err(|e: serde_json::Error| e.to_string())
                .and_then(|b| checked(b, chrono_tz::UTC))
                .is_err()
        };
        use serde_json::json;
        assert!(!bad(json!({ "country": "de", "doors": "19:00", "ticket": { "admit": 2 } })));
        for p in [
            json!({ "date": "14.03.2026" }),
            json!({ "date": "2026-02-30" }),
            json!({ "doors": "25:00" }),
            json!({ "doors": "9:00" }),
            json!({ "tz": "Mannheim" }),
            json!({ "country": "Germany" }),
            json!({ "country": "é" }),
            json!({ "acts": [] }),
            json!({ "acts": [{ "name": " " }] }),
            json!({ "acts": [{ "name": "A", "songs": [{ "title": "" }] }] }),
            json!({ "plan": "maybe" }),
            json!({ "ticket": { "price_cents": -1 } }),
            json!({ "ticket": { "currency": "€" } }),
            json!({ "setlistfm_url": "https://evil.example/" }),
            json!({ "note": "a misspelt field" }),
        ] {
            assert!(bad(p.clone()), "{p}");
        }
    }
}
