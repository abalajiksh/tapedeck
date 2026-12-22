//! The radar (#189): new records and concerts by the artists somebody plays.
//!
//! MusicBrainz is asked about an artist, never about a person. What it says is
//! kept once per artist for everyone here who follows them, and what each
//! person sees — kinds of record, places, what they already have — is decided
//! on this instance. A town typed in the settings is sent nowhere.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tracing::{debug, info, warn};

use crate::db::Database;
use crate::musicbrainz::MusicBrainzClient;

/// Rung when somebody changes whom to watch, so they need not wait for a tick.
static WAKE: tokio::sync::Notify = tokio::sync::Notify::const_new();

pub fn wake() {
    WAKE.notify_one();
}

/// How long an answer about an artist stands; a day for one followed by hand.
const WEEK: i64 = 7 * 86_400;
const DAY: i64 = 86_400;
/// After a lookup that failed.
const RETRY: i64 = 3_600;
const TICK: Duration = Duration::from_secs(20);
/// Artists asked about in one tick. MusicBrainz's one request a second is
/// shared with enrichment, which has the rest of the twenty.
const PER_TICK: usize = 2;
const PAGE: i64 = 100;
/// MusicBrainz lists by date, oldest first, so a long list is read from its
/// end: its first page and its last nine.
const MAX_PAGES: i64 = 10;
/// How far back a record is kept, past the longest look back on offer.
const KEEP_DAYS: i64 = 400;
/// The most artists one person can have watched.
pub const MAX_TRACKED: usize = 500;

/// Not artists: "Various Artists", "[unknown]" and "[no artist]".
const NOBODY: [&str; 3] = [
    "89ad4ac3-39f7-470e-963a-56509c546377",
    "125ec42a-7229-4250-afc5-e057484327fe",
    "eec63d3c-3b81-4ad4-b1e4-7c147d4d2b61",
];

// ── What MusicBrainz said ──

/// A release group: one record, whatever its pressings.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Release {
    pub mbid: String,
    pub title: String,
    /// `album`, `ep` or `single`.
    pub kind: String,
    /// `live`, `compilation`, `remix` and so on.
    #[serde(default)]
    pub secondary: Vec<String>,
    /// `YYYY`, `YYYY-MM` or `YYYY-MM-DD`.
    pub date: String,
    /// The credit as printed.
    #[serde(default)]
    pub credit: Option<String>,
    /// When this instance first saw it.
    #[serde(default)]
    pub found_at: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub mbid: String,
    pub name: String,
    pub festival: bool,
    pub date: String,
    #[serde(default)]
    pub end: Option<String>,
    /// `HH:MM`, local.
    #[serde(default)]
    pub time: Option<String>,
    pub cancelled: bool,
    #[serde(default)]
    pub venue: Option<String>,
    #[serde(default)]
    pub address: Option<String>,
    #[serde(default)]
    pub area: Option<String>,
    #[serde(default)]
    pub at: Option<(f64, f64)>,
    /// Who plays, main performers first.
    #[serde(default)]
    pub acts: Vec<String>,
    #[serde(default)]
    pub found_at: i64,
}

fn text(v: &Value) -> Option<String> {
    v.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

/// The first and last day a partial date can mean.
pub fn span(date: &str) -> Option<(NaiveDate, NaiveDate)> {
    let mut parts = date.split('-').map(|p| p.parse::<u32>().ok());
    let year = i32::try_from(parts.next()??).ok()?;
    let (month, day) = (parts.next(), parts.next());
    match (month, day) {
        (None, _) => {
            Some((NaiveDate::from_ymd_opt(year, 1, 1)?, NaiveDate::from_ymd_opt(year, 12, 31)?))
        }
        (Some(m), None) => {
            let m = m?;
            let first = NaiveDate::from_ymd_opt(year, m, 1)?;
            Some((first, first + chrono::Months::new(1) - chrono::Days::new(1)))
        }
        (Some(m), Some(d)) => {
            let on = NaiveDate::from_ymd_opt(year, m?, d?)?;
            Some((on, on))
        }
    }
}

fn credit(v: &Value) -> Option<String> {
    let joined: String = v["artist-credit"]
        .as_array()?
        .iter()
        .map(|c| {
            let name = c["name"].as_str().or_else(|| c["artist"]["name"].as_str()).unwrap_or("");
            format!("{name}{}", c["joinphrase"].as_str().unwrap_or(""))
        })
        .collect();
    Some(joined).filter(|c| !c.trim().is_empty())
}

/// A page of `/ws/2/release-group?artist=…`: how many there are in all, and
/// those with a date and a kind the radar knows.
fn parse_releases(v: &Value) -> (i64, Vec<Release>) {
    let total = v["release-group-count"].as_i64().unwrap_or(0);
    let found = v["release-groups"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|g| {
            let kind = g["primary-type"].as_str()?.to_lowercase();
            let date = text(&g["first-release-date"])?;
            span(&date)?;
            matches!(kind.as_str(), "album" | "ep" | "single").then_some(())?;
            Some(Release {
                mbid: text(&g["id"])?,
                title: text(&g["title"])?,
                kind,
                secondary: g["secondary-types"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|s| s.as_str().map(str::to_lowercase))
                    .collect(),
                date,
                credit: credit(g),
                found_at: 0,
            })
        })
        .collect();
    (total, found)
}

/// A page of `/ws/2/event?artist=…&inc=place-rels+area-rels+artist-rels`.
fn parse_events(v: &Value) -> (i64, Vec<Event>) {
    let total = v["event-count"].as_i64().unwrap_or(0);
    let found = v["events"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| {
            let date = text(&e["life-span"]["begin"])?;
            span(&date)?;
            let mut out = Event {
                mbid: text(&e["id"])?,
                name: text(&e["name"])?,
                festival: e["type"].as_str() == Some("Festival"),
                end: text(&e["life-span"]["end"]).filter(|d| *d != date && span(d).is_some()),
                date,
                time: text(&e["time"]).filter(|t| {
                    t.len() == 5 && chrono::NaiveTime::parse_from_str(t, "%H:%M").is_ok()
                }),
                cancelled: e["cancelled"].as_bool().unwrap_or(false),
                ..Event::default()
            };
            let mut guests = Vec::new();
            for r in e["relations"].as_array().into_iter().flatten() {
                let place = &r["place"];
                if let Some(name) = text(&place["name"]) {
                    out.venue.get_or_insert(name);
                    out.address = out.address.or_else(|| text(&place["address"]));
                    out.area = text(&place["area"]["name"]).or(out.area);
                    // Numbers, but a decimal string in some answers.
                    let deg = |k: &str| {
                        let c = &place["coordinates"][k];
                        c.as_f64().or_else(|| c.as_str()?.parse().ok())
                    };
                    out.at = out.at.or_else(|| deg("latitude").zip(deg("longitude")));
                } else if let Some(name) = text(&r["area"]["name"]) {
                    out.area.get_or_insert(name);
                } else if let Some(name) = text(&r["artist"]["name"]) {
                    let role = r["type"].as_str().unwrap_or("");
                    if role == "main performer" {
                        out.acts.push(name);
                    } else if matches!(role, "support act" | "guest performer" | "performer") {
                        guests.push(name);
                    }
                }
            }
            out.acts.append(&mut guests);
            let mut seen = HashSet::new();
            out.acts.retain(|a| seen.insert(a.clone()));
            Some(out)
        })
        .collect();
    (total, found)
}

// ── What a person asked for ──

/// Somewhere a person would go to a concert.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Place {
    /// A town, region or country, matched against where MusicBrainz says the
    /// venue is. Not blank.
    #[schema(pattern = "\\S", example = "Mannheim", max_length = 100)]
    pub name: String,
    /// With `longitude` and `km`: any venue within that distance also counts.
    #[serde(default)]
    #[schema(minimum = -90, maximum = 90)]
    pub latitude: Option<f64>,
    #[serde(default)]
    #[schema(minimum = -180, maximum = 180)]
    pub longitude: Option<f64>,
    #[serde(default)]
    #[schema(minimum = 1, maximum = 2000)]
    pub km: Option<f64>,
}

/// What the radar watches, and what of it is shown.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    /// Off until you turn it on. On, MusicBrainz is asked about the artists
    /// below, by their ids.
    pub enabled: bool,
    /// How many of your most played artists to watch. 0 for none.
    #[schema(minimum = 0, maximum = 200)]
    pub top: i64,
    /// Most played over how many days. 0 is all time.
    #[schema(minimum = 0, maximum = 3650)]
    pub top_days: i64,
    /// Fewer plays than this and an artist is not one of them.
    #[schema(minimum = 1, maximum = 10000)]
    pub min_plays: i64,
    /// Watch the artists you love.
    pub loved: bool,
    /// Watch the artists on your shelf.
    pub shelf: bool,
    pub albums: bool,
    pub eps: bool,
    pub singles: bool,
    pub live: bool,
    pub compilations: bool,
    pub remixes: bool,
    /// How many days a record stays on the radar once it is out.
    #[schema(minimum = 1, maximum = 365)]
    pub days: i64,
    pub concerts: bool,
    /// Where you would go. Empty shows every concert there is.
    #[schema(max_items = 20)]
    #[serde(deserialize_with = "crate::json_shape::objects")]
    pub places: Vec<Place>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            enabled: false,
            top: 50,
            top_days: 365,
            min_plays: 10,
            loved: true,
            shelf: true,
            albums: true,
            eps: true,
            singles: false,
            live: false,
            compilations: false,
            remixes: false,
            days: 90,
            concerts: true,
            places: Vec::new(),
        }
    }
}

impl Settings {
    /// Trimmed and in range, or what is wrong with it.
    pub fn checked(mut self) -> Result<Settings, String> {
        for (name, n, lo, hi) in [
            ("top", self.top, 0, 200),
            ("top_days", self.top_days, 0, 3650),
            ("min_plays", self.min_plays, 1, 10_000),
            ("days", self.days, 1, 365),
        ] {
            if !(lo..=hi).contains(&n) {
                return Err(format!("{name} must be {lo} to {hi}"));
            }
        }
        if self.places.len() > 20 {
            return Err("At most 20 places".into());
        }
        for p in &mut self.places {
            p.name = p.name.trim().to_string();
            if p.name.is_empty() || p.name.chars().count() > 100 {
                return Err("A place needs a name of at most 100 characters".into());
            }
            let ok = match (p.latitude, p.longitude, p.km) {
                (None, None, None) => true,
                (Some(la), Some(lo), Some(km)) => {
                    la.abs() <= 90.0 && lo.abs() <= 180.0 && (1.0..=2000.0).contains(&km)
                }
                _ => false,
            };
            if !ok {
                return Err("A distance needs latitude, longitude and km (1 to 2000)".into());
            }
        }
        Ok(self)
    }

    /// Is this a kind of record they asked for?
    pub fn wants(&self, r: &Release) -> bool {
        let kind = match r.kind.as_str() {
            "album" => self.albums,
            "ep" => self.eps,
            _ => self.singles,
        };
        kind && r.secondary.iter().all(|s| match s.as_str() {
            "live" => self.live,
            "compilation" => self.compilations,
            "remix" | "dj-mix" => self.remixes,
            // Not music.
            "spokenword" | "interview" | "audiobook" | "audio drama" | "field recording" => false,
            _ => true,
        })
    }

    /// Is the record still ahead, or out recently enough?
    pub fn when(&self, date: &str, today: NaiveDate) -> Option<When> {
        let (first, last) = span(date)?;
        if first > today {
            Some(When::Upcoming)
        } else if last >= today - chrono::Days::new(self.days as u64) {
            Some(When::Recent)
        } else {
            None
        }
    }

    /// Would they go there?
    pub fn near(&self, e: &Event) -> bool {
        self.places.is_empty() || self.places.iter().any(|p| p.holds(e))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum When {
    Upcoming,
    Recent,
}

impl Place {
    fn holds(&self, e: &Event) -> bool {
        let words = |s: &str| {
            crate::rack::fold(s)
                .split(|c: char| !c.is_alphanumeric())
                .filter(|w| !w.is_empty())
                .collect::<Vec<_>>()
                .join(" ")
        };
        let want = words(&self.name);
        // Whole words: Essen is not in Hessen.
        let named = [&e.area, &e.address]
            .into_iter()
            .flatten()
            .any(|s| !want.is_empty() && format!(" {} ", words(s)).contains(&format!(" {want} ")));
        let close = match (self.latitude, self.longitude, self.km, e.at) {
            (Some(la), Some(lo), Some(km), Some(at)) => distance_km((la, lo), at) <= km,
            _ => false,
        };
        named || close
    }
}

/// Great-circle distance.
fn distance_km(a: (f64, f64), b: (f64, f64)) -> f64 {
    let (la, lb) = (a.0.to_radians(), b.0.to_radians());
    let (dla, dlo) = ((b.0 - a.0).to_radians(), (b.1 - a.1).to_radians());
    let h = (dla / 2.0).sin().powi(2) + la.cos() * lb.cos() * (dlo / 2.0).sin().powi(2);
    2.0 * 6371.0 * h.sqrt().min(1.0).asin()
}

/// A title or name as it is compared: letters and digits, no accents.
pub fn key(s: &str) -> String {
    crate::rack::fold(s).chars().filter(|c| c.is_alphanumeric()).collect()
}

// ── Asking ──

/// Every page of one list. `parse` answers the total and the page's entries.
async fn read<T>(
    mb: &MusicBrainzClient,
    path: &str,
    parse: fn(&Value) -> (i64, Vec<T>),
) -> anyhow::Result<Vec<T>> {
    let (total, mut out) = mb.browse(&format!("{path}&limit={PAGE}&offset=0"), parse).await?;
    let pages = (total + PAGE - 1) / PAGE;
    let from = (pages - (MAX_PAGES - 1)).max(1);
    if from > 1 {
        debug!("📡 Radar: {path} has {total} entries, reading the first and the last {}", PAGE * 9);
    }
    for p in from..pages {
        let (_, more) =
            mb.browse(&format!("{path}&limit={PAGE}&offset={}", p * PAGE), parse).await?;
        out.extend(more);
    }
    Ok(out)
}

/// Ask MusicBrainz about one artist and keep what is recent or ahead.
pub async fn refresh(
    db: &Database,
    mb: &MusicBrainzClient,
    mbid: &str,
    name: &str,
) -> anyhow::Result<()> {
    let now = chrono::Utc::now().timestamp();
    let today = chrono::Utc::now().date_naive();
    db.radar_tried(mbid, name, now).await?;
    let mut releases = read(
        mb,
        &format!(
            "release-group?artist={mbid}&type=album%7Cep%7Csingle\
             &release-group-status=website-default&inc=artist-credits&fmt=json"
        ),
        parse_releases,
    )
    .await?;
    let mut events = read(
        mb,
        &format!("event?artist={mbid}&inc=place-rels%2Barea-rels%2Bartist-rels&fmt=json"),
        parse_events,
    )
    .await?;
    let oldest = today - chrono::Days::new(KEEP_DAYS as u64);
    releases.retain(|r| span(&r.date).is_some_and(|(_, last)| last >= oldest));
    // A day's grace: it is still today somewhere.
    let gone = today - chrono::Days::new(1);
    events.retain(|e| {
        span(e.end.as_deref().unwrap_or(&e.date)).is_some_and(|(_, last)| last >= gone)
    });
    // Paging can hand one over twice when the list changes between pages.
    let mut seen = HashSet::new();
    releases.retain(|r| seen.insert(r.mbid.clone()));
    events.retain(|e| seen.insert(e.mbid.clone()));

    let known = db.radar_known(mbid).await?;
    let (was_r, was_e) = known.unwrap_or_default();
    for r in &mut releases {
        r.found_at = was_r.iter().find(|o| o.mbid == r.mbid).map_or(now, |o| o.found_at);
    }
    for e in &mut events {
        e.found_at = was_e.iter().find(|o| o.mbid == e.mbid).map_or(now, |o| o.found_at);
    }
    db.radar_keep(mbid, &releases, &events, now).await?;
    Ok(())
}

/// Work out afresh whom somebody's radar watches.
pub async fn track(db: &Database, uid: i64) -> Result<usize, sqlx::Error> {
    let prefs = db.radar_prefs(uid).await?;
    let mut out: Vec<Tracked> = Vec::new();
    let mut seen: HashSet<String> = prefs.muted.iter().map(|m| m.mbid.clone()).collect();
    seen.extend(NOBODY.iter().map(|m| m.to_string()));
    let mut add = |mbid: String, name: String, why: &'static str| {
        if out.len() < MAX_TRACKED && seen.insert(mbid.clone()) {
            out.push(Tracked { mbid, name, why: why.into() });
        }
    };
    if prefs.settings.enabled {
        for f in &prefs.followed {
            add(f.mbid.clone(), f.name.clone(), "followed");
        }
        let s = &prefs.settings;
        let mut names: Vec<(String, &'static str)> = Vec::new();
        if s.loved {
            names.extend(db.loved_artist_names(uid).await?.into_iter().map(|n| (n, "loved")));
        }
        if s.top > 0 {
            let since = match s.top_days {
                0 => 0,
                d => chrono::Utc::now().timestamp() - d * DAY,
            };
            let top = db.most_played_artists(uid, since, s.min_plays, s.top).await?;
            names.extend(top.into_iter().map(|n| (n, "played")));
        }
        if s.shelf {
            names.extend(db.shelf_artist_names(uid).await?.into_iter().map(|n| (n, "shelf")));
        }
        let mut asked = HashSet::new();
        for (name, why) in names {
            if !asked.insert(Database::artist_key(&name)) {
                continue;
            }
            // An artist no listen has an id for can't be asked about.
            if let Some(mbid) = db.artist_mbid_for(uid, &name).await? {
                add(mbid.to_lowercase(), name, why);
            }
        }
    }
    db.set_radar_tracked(uid, &out).await?;
    Ok(out.len())
}

/// An artist somebody's radar watches, and why.
#[derive(Debug, Clone, PartialEq)]
pub struct Tracked {
    pub mbid: String,
    pub name: String,
    /// `followed`, `loved`, `played` or `shelf`.
    pub why: String,
}

/// An artist named by hand.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct Named {
    /// Their MusicBrainz artist id.
    #[schema(format = "uuid")]
    pub mbid: String,
    pub name: String,
}

/// The whole of what one person's radar is set to.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    pub settings: Settings,
    pub followed: Vec<Named>,
    pub muted: Vec<Named>,
}

/// An artist in the queue, over everyone who has them watched.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Queued {
    pub mbid: String,
    pub name: String,
    pub followed: i64,
    pub checked_at: Option<i64>,
    pub tried_at: Option<i64>,
}

impl Queued {
    fn due(&self, now: i64) -> bool {
        let every = if self.followed > 0 { DAY } else { WEEK };
        self.checked_at.is_none_or(|t| now - t >= every)
            && self
                .tried_at
                .is_none_or(|t| now - t >= RETRY || self.checked_at.is_some_and(|c| c >= t))
    }
}

async fn tick(db: &Database, mb: &MusicBrainzClient) -> anyhow::Result<()> {
    let now = chrono::Utc::now().timestamp();
    for uid in db.radar_stale_users(now - DAY).await? {
        let n = track(db, uid).await?;
        debug!("📡 Radar: watching {n} artists for user {uid}");
    }
    if mb.refuses().is_some() {
        return Ok(());
    }
    let mut due: Vec<Queued> = db.radar_queue().await?.into_iter().filter(|q| q.due(now)).collect();
    // Never asked first, then the longest ago.
    due.sort_by_key(|q| (q.checked_at.unwrap_or(0), std::cmp::Reverse(q.followed)));
    for q in due.iter().take(PER_TICK) {
        if let Err(e) = refresh(db, mb, &q.mbid, &q.name).await {
            // The rest would fail the same way; the next tick starts over.
            warn!("📡 Radar: could not ask about {}: {e}", q.name);
            break;
        }
    }
    Ok(())
}

pub fn spawn_worker(
    db: Arc<Database>,
    mb: Arc<MusicBrainzClient>,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        if let Some(why) = mb.refuses() {
            info!("📡 Radar: MusicBrainz is not asked here ({why})");
        }
        loop {
            tokio::select! {
                r = tick(&db, &mb) => if let Err(e) = r {
                    warn!("📡 Radar: {e}");
                },
                _ = shutdown.changed() => return,
            }
            tokio::select! {
                _ = tokio::time::sleep(TICK) => {}
                _ = WAKE.notified() => {}
                _ = shutdown.changed() => return,
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn day(s: &str) -> NaiveDate {
        s.parse().unwrap()
    }

    #[test]
    fn a_partial_date_is_upcoming_only_when_all_of_it_is() {
        let s = Settings { days: 30, ..Settings::default() };
        let today = day("2026-12-22");
        for (date, want) in [
            ("2027", Some(When::Upcoming)),
            ("2027-01", Some(When::Upcoming)),
            ("2026-12-23", Some(When::Upcoming)),
            ("2026-12-22", Some(When::Recent)),
            // Some day this month, or this year: out for all anybody knows.
            ("2026-12", Some(When::Recent)),
            ("2026", Some(When::Recent)),
            ("2026-11-22", Some(When::Recent)),
            ("2026-11-21", None),
            ("2026-10", None),
            ("2025", None),
            ("", None),
            ("2026-13", None),
            ("????", None),
        ] {
            assert_eq!(s.when(date, today), want, "{date}");
        }
    }

    #[test]
    fn release_groups_are_read_with_their_types_and_credit() {
        let (total, r) = parse_releases(&json!({
            "release-group-count": 214, "release-group-offset": 0,
            "release-groups": [
                {"id": "a", "title": "Harbour", "first-release-date": "2027-01-15",
                 "primary-type": "Album", "secondary-types": ["Live", "DJ-mix"],
                 "artist-credit": [
                    {"name": "Low Water", "joinphrase": " & ", "artist": {"name": "Low Water"}},
                    {"name": "Ilse Varga", "joinphrase": "", "artist": {"name": "Ilse Varga"}}]},
                {"id": "b", "title": "Undated", "first-release-date": "", "primary-type": "Album"},
                {"id": "c", "title": "A podcast", "first-release-date": "2026", "primary-type": "Broadcast"},
                {"id": "d", "title": "No type", "first-release-date": "2026", "primary-type": null}
            ]
        }));
        assert_eq!(total, 214);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].credit.as_deref(), Some("Low Water & Ilse Varga"));
        assert_eq!(r[0].secondary, ["live", "dj-mix"]);
        let mut s = Settings { live: true, ..Settings::default() };
        assert!(!s.wants(&r[0]), "a DJ mix is a remix");
        s.remixes = true;
        assert!(s.wants(&r[0]));
        s.albums = false;
        assert!(!s.wants(&r[0]));
    }

    #[test]
    fn events_are_read_with_their_place_and_who_plays() {
        let (total, e) = parse_events(&json!({
            "event-count": 1, "event-offset": 0,
            "events": [{
                "id": "e1", "name": "Low Water at Alte Feuerwache", "type": "Concert",
                "time": "20:00", "cancelled": false, "setlist": "", "disambiguation": "",
                "life-span": {"begin": "2027-03-04", "end": "2027-03-04", "ended": false},
                "relations": [
                    {"type": "support act", "target-type": "artist", "artist": {"id": "x", "name": "Mette Aas"}},
                    {"type": "main performer", "target-type": "artist", "artist": {"id": "y", "name": "Low Water"}},
                    {"type": "held at", "target-type": "place", "place": {
                        "id": "p", "name": "Alte Feuerwache", "address": "Brückenstraße 2, 68167 Mannheim",
                        "area": {"id": "m", "name": "Mannheim"},
                        "coordinates": {"latitude": 49.4953, "longitude": 8.4731}}}
                ]
            }]
        }));
        assert_eq!(total, 1);
        assert_eq!(e[0].acts, ["Low Water", "Mette Aas"]);
        assert_eq!((e[0].end.as_deref(), e[0].time.as_deref()), (None, Some("20:00")));
        let at = |places: Vec<Place>| Settings { places, ..Settings::default() }.near(&e[0]);
        let p = |name: &str| Place { name: name.into(), latitude: None, longitude: None, km: None };
        assert!(at(vec![]));
        assert!(at(vec![p("Berlin"), p("mannheim")]));
        assert!(!at(vec![p("Mann")]), "whole words");
        let round = |km| Place {
            latitude: Some(49.41),
            longitude: Some(8.71),
            km: Some(km),
            ..p("Heidelberg")
        };
        assert!(at(vec![round(25.0)]));
        assert!(!at(vec![round(10.0)]));
    }

    #[test]
    fn what_cannot_be_is_refused() {
        let place = |latitude, longitude, km| Place { name: " x ".into(), latitude, longitude, km };
        for bad in [
            Settings { top: 201, ..Settings::default() },
            Settings { days: 0, ..Settings::default() },
            Settings { places: vec![place(Some(1.0), None, None)], ..Settings::default() },
            Settings {
                places: vec![place(Some(91.0), Some(0.0), Some(5.0))],
                ..Settings::default()
            },
            Settings {
                places: vec![place(Some(f64::NAN), Some(0.0), Some(5.0))],
                ..Settings::default()
            },
        ] {
            assert!(bad.clone().checked().is_err(), "{bad:?}");
        }
        let ok = Settings { places: vec![place(None, None, None)], ..Settings::default() };
        assert_eq!(ok.checked().unwrap().places[0].name, "x");
    }

    #[test]
    fn an_artist_is_asked_about_weekly_and_a_failure_waits() {
        let q = |followed, checked_at, tried_at| Queued {
            mbid: String::new(),
            name: String::new(),
            followed,
            checked_at,
            tried_at,
        };
        let now = 100 * DAY;
        assert!(q(0, None, None).due(now));
        assert!(!q(0, None, Some(now - 60)).due(now), "it just failed");
        assert!(q(0, None, Some(now - RETRY)).due(now));
        assert!(!q(0, Some(now - DAY), Some(now - DAY)).due(now));
        assert!(q(1, Some(now - DAY), Some(now - DAY)).due(now));
        assert!(q(0, Some(now - WEEK), Some(now - WEEK)).due(now));
        assert!(!q(0, Some(now - WEEK), Some(now - 60)).due(now));
    }
}
