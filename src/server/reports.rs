//! Weekly / monthly / yearly reports — a feed of period cards, newest first.
//!
//! **Its own surface, not a tab under Statistics** (Ashwin's call, 2026-08-06).
//! The design package offered both and this is the Last.fm shape: its own
//! sidebar entry, its own period stepper. The cost is real and worth naming —
//! it is a second analytics surface whose range can drift out of step with
//! Statistics and Top Charts — and organising all four is a separate piece of
//! work that has been explicitly deferred.
//!
//! ## One pass, not a query per number
//!
//! A card carries a dozen aggregates and every one of them is bucketed in the
//! **user's** timezone, which the SQL layer here cannot do. So this reads the
//! history once, ascending, and folds it in Rust. A year of monthly cards is
//! one query rather than a few hundred.
//!
//! Walking forwards is what makes discoveries cheap: the first time an artist's
//! name appears *is* the first time they were played, so "new this month" and
//! the artist crush fall straight out of the scan with no extra work.
//!
//! ## What this deliberately does not report
//!
//! The design mocks "You out-listened 88% of Tapedeck listeners". That needs
//! other people's listening, and on a private invite-only instance it would
//! quietly expose how much the rest of the household plays. There is no
//! percentile here and there should not be one.

use crate::logging::OrWarn;
use axum::{
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Json},
    routing::get,
    Router,
};
use chrono::{DateTime, Datelike, Duration, NaiveDate, TimeZone, Timelike};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use utoipa::ToSchema;

use super::auth::ReadAuth;
use super::models::ErrorResponse;
use super::AppState;
use crate::db::ReportRow;
use crate::openapi::{BadRequest, Forbidden, Unauthorized};

fn err(code: u16, msg: impl Into<String>) -> axum::response::Response {
    let status = StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (status, Json(ErrorResponse { code, error: msg.into() })).into_response()
}

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ReportQuery {
    /// One period by its key: `2026-W31`, `2026-08` or `2026`, which also says
    /// the unit. `unit`, `limit` and `offset` are then not read, `periods`
    /// is empty when nothing was played in it, and pictures are filled in.
    /// *(since v0.144)*
    #[param(
        pattern = "^[0-9]{4}(-(0[1-9]|1[0-2])|-W(0[1-9]|[1-4][0-9]|5[0-3]))?$",
        example = "2026-08"
    )]
    pub key: Option<String>,
    /// `week`, `month` (default) or `year`.
    #[param(pattern = "^(week|month|year)$", default = "month")]
    pub unit: Option<String>,
    /// How many periods to return, newest first. 12 by default, at most 60.
    #[param(minimum = 1, maximum = 60, default = 12)]
    pub limit: Option<usize>,
    /// Periods to skip, counting back from the newest. The stepper on the
    /// Reports page walks this one period at a time. Costs nothing extra — the
    /// whole history is folded on every call regardless.
    // Paging costs nothing extra: the handler already folds the *whole*
    // history into buckets on every call, so an offset is a slice of work that
    // has been done regardless — see `report_rows`.
    #[param(minimum = 0, default = 0)]
    pub offset: Option<usize>,
}

/// A feed of period cards, newest first.
#[derive(Serialize, ToSchema)]
pub struct Reports {
    /// `week`, `month` or `year`.
    pub unit: &'static str,
    /// The IANA zone the buckets were cut in.
    pub timezone: String,
    pub periods: Vec<Period>,
    /// Where this page sits, counting back from the newest.
    pub offset: usize,
    /// How many periods exist at this bucket size — what tells a stepper where
    /// the ends are.
    pub total_periods: usize,
    /// The scan hit the analytics row cap, so the oldest periods are partial
    /// and must not be presented as final. Absent with no listening at all.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capped: Option<bool>,
}

/// One week, month or year.
#[derive(Serialize, ToSchema)]
pub struct Period {
    /// `2026-W31`, `2026-08`, `2026`.
    #[schema(example = "2026-08")]
    pub key: String,
    #[schema(example = "August 2026")]
    pub label: String,
    /// Unix seconds — the first listen in the period.
    pub start: i64,
    /// Unix seconds — the last listen in the period.
    pub end: i64,
    pub plays: i64,
    pub hours: f64,
    /// Plays per **calendar** day — a finished period by its full length, one
    /// still running by the days it has actually had.
    pub avg_daily: i64,
    pub artists: usize,
    pub albums: usize,
    pub tracks: usize,
    /// Artists with no earlier listen anywhere in the history.
    pub new_artists: usize,
    /// Never "Various Artists", which is a filing convention, not an artist.
    pub top_artist: Option<PeriodArtist>,
    pub top_album: Option<PeriodAlbum>,
    pub top_track: Option<PeriodTrack>,
    /// The five most-played artists, `top_artist` first, picked the same way
    /// and with the same tie-break. For the mixdown's lists.
    pub top_artists: Vec<PeriodArtist>,
    /// The five most-played records, `top_album` first.
    pub top_albums: Vec<PeriodAlbum>,
    /// The five most-played tracks, `top_track` first.
    pub top_tracks: Vec<PeriodTrack>,
    /// 24 counts, local hours.
    pub clock: [i64; 24],
    /// One level finer than the period — days across a week, weeks across a
    /// month, months across a year.
    pub sub: Vec<i64>,
    pub sub_labels: Vec<String>,
    /// The six biggest genres. Shares of **tag mentions**, not of listens.
    pub genres: Vec<GenreShare>,
    pub genre_bands: GenreBands,
    /// Where this period sits among *your own* periods by plays, 1 being the
    /// busiest. This is what fills the slot the design gave to a cross-user
    /// percentile — there is no such thing here: it needs other people's
    /// listening, and on a private instance it would leak how much the rest of
    /// the household plays.
    pub rank: usize,
    /// How many periods `rank` is out of.
    pub rank_of: usize,
    /// Play-weighted blend of the period's genre colours, in linear light.
    /// Null until the genre map is fetched.
    pub colour: Option<String>,
    /// The heaviest single days of single tracks — three plays or more.
    pub on_repeat: Vec<PeriodTrack>,
    /// Most-played artist never played before, with at least five plays.
    /// Null for the oldest period, where every artist is new by construction
    /// and it would just be the top artist relabelled.
    pub crush: Option<Crush>,
    /// Sides played off the shelf.
    pub shelf: ShelfSummary,
    /// The chain most listens went through.
    pub top_chain: Option<String>,
    pub gear: PeriodGear,
    pub company: PeriodCompany,
    pub fingerprint: Fingerprint,
    /// Sentences worth a line of their own — "your 10,000th listen".
    pub milestones: Vec<String>,
    /// The period before, for deltas. Null for the oldest.
    pub prev: Option<PrevPeriod>,
    /// The next period with plays. Null for the newest.
    pub newer: Option<PeriodLink>,
    /// What kind of listener the year heard. Absent for a week or a month.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub personality: Option<PeriodPersonality>,
}

#[derive(Serialize, ToSchema)]
pub struct PeriodLink {
    pub key: String,
    pub label: String,
}

/// Four leanings, each a share out of 100, and the two furthest from your
/// usual year in words.
#[derive(Serialize, ToSchema)]
pub struct PeriodPersonality {
    #[schema(example = "Devoted, with a nocturnal streak")]
    pub headline: String,
    pub leanings: Vec<Leaning>,
}

#[derive(Serialize, ToSchema)]
pub struct Leaning {
    /// What 0 means.
    pub low: &'static str,
    /// What 100 means.
    pub high: &'static str,
    pub score: i64,
    /// The mean of your other years. Null when there are none to compare with.
    pub usual: Option<i64>,
    pub said: String,
}

#[derive(Clone, Serialize, ToSchema)]
pub struct PeriodArtist {
    /// The latest spelling actually submitted.
    pub name: String,
    pub plays: i64,
    pub hours: f64,
    /// A wide image, when you chose one for this artist. Absent otherwise —
    /// nothing Tapedeck can reach supplies one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub landscape_url: Option<String>,
    /// Their portrait. Only when one period was asked for by `key`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image_url: Option<String>,
}

#[derive(Clone, Serialize, ToSchema)]
pub struct PeriodAlbum {
    pub name: String,
    pub artist: String,
    pub plays: i64,
    /// The cover. Only when one period was asked for by `key`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image_url: Option<String>,
}

#[derive(Clone, Serialize, ToSchema)]
pub struct PeriodTrack {
    pub title: String,
    pub artist: String,
    /// Everyone credited, `"; "`-joined and primary first, when there is more
    /// than one.
    pub artist_credit: Option<String>,
    pub plays: i64,
    /// The artist's album it was played from most, and its cover. Only when
    /// one period was asked for by `key`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub album: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image_url: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct Crush {
    /// The first spelling it arrived under.
    pub name: String,
    pub plays: i64,
    /// Unix seconds of the first listen.
    pub since: i64,
    /// The crush's record you played most, among records filed under them.
    pub album: Option<CrushPick>,
    /// The crush's track you played most.
    pub track: Option<CrushPick>,
    /// Their portrait. Only when one period was asked for by `key`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image_url: Option<String>,
}

/// One record or track of the crush's, and its plays in the period.
#[derive(Serialize, ToSchema)]
pub struct CrushPick {
    pub title: String,
    pub plays: i64,
}

#[derive(Serialize, ToSchema)]
pub struct GenreShare {
    pub name: String,
    /// A whole percentage of tag mentions.
    pub pct: i64,
}

/// The period's three biggest genres **by name**, fixed across every
/// sub-bucket, plus `other` as the remainder. Drawn as stacked bands by the
/// year chapter. A sub-bucket with no tags at all is all zeroes rather than
/// 100% `other` — an empty month is an absence, not a genre.
///
/// Shares of tag *mentions*, like `genres`.
#[derive(Serialize, ToSchema)]
pub struct GenreBands {
    /// At most three.
    pub names: Vec<String>,
    /// One row per sub-bucket; each row is the named shares then `other`.
    pub shares: Vec<Vec<f64>>,
}

#[derive(Serialize, ToSchema)]
pub struct ShelfSummary {
    pub sides: i64,
    /// The five most-played sides.
    pub rows: Vec<ShelfRow>,
}

#[derive(Serialize, ToSchema)]
pub struct ShelfRow {
    pub title: String,
    pub artist: String,
    pub side: String,
    pub spins: i64,
}

/// What the period was listened *through*. `unattributed` and `no_duration`
/// are stated rather than folded away: on most histories the first is nearly
/// everything, and the hours are a floor without the second.
#[derive(Serialize, ToSchema)]
pub struct PeriodGear {
    pub chains: Vec<GearChain>,
    /// The eight pieces of gear with the most hours, each counted once per
    /// chain even when a chain names it twice.
    pub items: Vec<GearItem>,
    /// Listens with no chain at all.
    pub unattributed: i64,
    /// Chained listens whose source reported no length.
    pub no_duration: i64,
}

#[derive(Serialize, ToSchema)]
pub struct GearChain {
    pub name: String,
    pub icon: Option<String>,
    pub plays: i64,
    pub hours: f64,
    /// The chain's steps in signal order, source first.
    pub components: Vec<ChainStep>,
}

/// One step of a chain: what it is called and what kind of thing it is.
#[derive(Serialize, ToSchema)]
pub struct ChainStep {
    pub name: String,
    /// The component type, lowercased, as `GearItem::kind` writes it.
    #[serde(rename = "type")]
    pub kind: String,
}

#[derive(Serialize, ToSchema)]
pub struct GearItem {
    pub name: String,
    /// The component type, lowercased — `dac`, `amp`, `transducer`…
    #[serde(rename = "type")]
    pub kind: String,
    pub plays: i64,
    pub hours: f64,
}

/// Listens **marked** as heard with somebody. `company` is null on
/// everything nobody has tagged, so `of_plays` travels as the denominator —
/// never present a bare share, and never read the complement as "alone".
#[derive(Serialize, ToSchema)]
pub struct PeriodCompany {
    pub marked_plays: i64,
    pub marked_hours: f64,
    pub of_plays: i64,
    /// The eight people heard with most.
    pub people: Vec<Person>,
    /// The five artists played most in the marked listens: what was on
    /// when somebody was there, without saying who. The mixdown draws this
    /// rather than `people`, because a mixdown is made to be shared.
    pub artists: Vec<Person>,
}

#[derive(Serialize, ToSchema)]
pub struct Person {
    pub name: String,
    pub plays: i64,
}

/// Five ratios between 0 and 1, and the same five for *you, usually* — every
/// one answerable from any history, and **none of them a comparison against
/// another person**. The baseline is the mean of your own periods, not one
/// shape over the whole history: `variety` shrinks as plays grow and
/// `discovery` is pinned at 1.0 over a whole history, so a whole-history
/// baseline would report every period as more varied and less exploratory
/// than usual.
#[derive(Serialize, ToSchema)]
pub struct Fingerprint {
    /// `Variety`, `Repeat`, `Discovery`, `Spread`, `Runs`.
    pub axes: [&'static str; 5],
    pub you: [f64; 5],
    pub usual: [f64; 5],
    /// How many periods the baseline rests on. One is not a habit — a radar
    /// comparing a month against itself draws two identical shapes and means
    /// nothing by it, so decline to draw the baseline below two.
    pub usual_periods: usize,
}

/// The period before, for deltas.
#[derive(Serialize, ToSchema)]
pub struct PrevPeriod {
    pub key: String,
    pub label: String,
    pub plays: i64,
    pub hours: f64,
    pub avg_daily: i64,
    pub artists: usize,
    pub albums: usize,
    pub tracks: usize,
    pub sub: Vec<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Unit {
    Week,
    Month,
    Year,
}

impl Unit {
    /// `month` when absent; `None` for anything outside the three (#91).
    fn parse(s: Option<&str>) -> Option<Self> {
        match s.unwrap_or("month") {
            "week" => Some(Unit::Week),
            "month" => Some(Unit::Month),
            "year" => Some(Unit::Year),
            _ => None,
        }
    }
    /// The unit a period's key is of, when it is one.
    fn of_key(key: &str) -> Option<Self> {
        crate::statistics::Window::parse(Some(key), 0, chrono_tz::UTC).filter(|w| w.key == key)?;
        match key.len() {
            4 => Some(Unit::Year),
            7 if key.as_bytes()[4] == b'-' => Some(Unit::Month),
            8 => Some(Unit::Week),
            _ => None,
        }
    }
    fn as_str(self) -> &'static str {
        match self {
            Unit::Week => "week",
            Unit::Month => "month",
            Unit::Year => "year",
        }
    }
}

/// Every artist a row credits, folded, primary first.
///
/// `artist_credit` is everyone credited joined with `"; "` — the shape
/// `save_scrobble` and `fold_artist_credit` both write — so splitting it is
/// reading our own format rather than guessing at a tag.
///
/// The primary comes in already decided by the caller, because on a compilation
/// it is *not* `scrobbles.artist`: that column holds the "Various Artists"
/// placeholder and the real performer is the first of the credit. The
/// placeholder is dropped wherever it appears here for the same reason — it is
/// a filing convention, and letting it into the tally puts it back on top of
/// every superlative it was removed from in v0.57.0.
fn credited_names(primary: &str, credit: Option<&str>) -> Vec<String> {
    // One implementation, shared with the Statistics graphs, so the two
    // screens cannot disagree about who a listen credits.
    crate::graphs::credited(primary, credit).into_iter().map(|(key, _)| key).collect()
}

/// The period a local datetime falls in, as a sortable key and a label.
///
/// Weeks start on Monday. That is deliberately *not* the user's week-start
/// preference: that setting exists so the dashboard counter and the heatmap
/// rows match how someone thinks about their week, whereas a report is a named
/// object — "24 Jul – 30 Jul" — and its boundary has to be stable, or last
/// month's report changes shape when the preference does.
fn period_of(dt: DateTime<Tz>, unit: Unit) -> (String, String) {
    match unit {
        Unit::Year => (format!("{:04}", dt.year()), format!("{}", dt.year())),
        Unit::Month => (
            format!("{:04}-{:02}", dt.year(), dt.month()),
            format!("{} {}", month_name(dt.month()), dt.year()),
        ),
        Unit::Week => {
            let iso = dt.iso_week();
            let monday = NaiveDate::from_isoywd_opt(iso.year(), iso.week(), chrono::Weekday::Mon)
                .unwrap_or_else(|| dt.date_naive());
            let sunday = monday + Duration::days(6);
            (
                format!("{:04}-W{:02}", iso.year(), iso.week()),
                format!(
                    "{} {} – {} {}",
                    monday.day(),
                    short_month(monday.month()),
                    sunday.day(),
                    short_month(sunday.month())
                ),
            )
        }
    }
}

fn month_name(m: u32) -> &'static str {
    [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ][(m as usize).clamp(1, 12) - 1]
}

fn short_month(m: u32) -> &'static str {
    ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"]
        [(m as usize).clamp(1, 12) - 1]
}

/// The sub-bucket a period is charted by: days across a week, weeks across a
/// month, months across a year. Always the granularity one level finer than
/// the period itself, so the bar chart says something the headline doesn't.
fn sub_bucket(dt: DateTime<Tz>, unit: Unit) -> (usize, String) {
    match unit {
        Unit::Week => {
            let d = dt.weekday().num_days_from_monday() as usize;
            (d, ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"][d].to_string())
        }
        Unit::Month => {
            let w = ((dt.day() - 1) / 7) as usize;
            (w.min(4), format!("W{}", w.min(4) + 1))
        }
        Unit::Year => {
            let m = (dt.month() - 1) as usize;
            (m, short_month(dt.month()).to_string())
        }
    }
}

/// How many sub-buckets a period is drawn in.
///
/// Worth knowing before reaching for another distribution chart: a **month is
/// five**, not thirty. `genre_bands` is emitted for every unit and is drawn
/// only on the year, and that is deliberate — twelve points show a mix moving,
/// five sit under a ranked list that already says the same thing better. The
/// design's own argument against giving the week a genre split ("seven days
/// make a thin genre split") applies to a month at five just as well.
fn sub_bucket_count(unit: Unit) -> usize {
    match unit {
        Unit::Week => 7,
        Unit::Month => 5,
        Unit::Year => 12,
    }
}

/// Below this a period is left out of the "usually" average.
///
/// The same reasoning the genre trajectory's own floor carries: a shape from a
/// handful of listens is a fact about a handful of listens, and inside an
/// average it reads as a habit. It does not stop such a period being *drawn* —
/// only from distorting what it is drawn against.
const MIN_PLAYS_FOR_SHAPE: i64 = 20;

/// The five axes, in the order the radar draws them.
pub const FINGERPRINT_AXES: [&str; 5] = ["Variety", "Repeat", "Discovery", "Spread", "Runs"];

/// A period's shape, as five numbers between 0 and 1.
///
/// **Every axis is answerable from `timestamp`, `artist`, `title` and `album`
/// alone**, and that is the whole of why these five and not others. The
/// tempting axes are the Tapedeck-only ones — signal chain, format, attention —
/// and each of those is *unknown* for most of a real history: a shape drawn
/// from them would be a picture of how the listening was **recorded** wearing
/// the clothes of a picture of the listening, which is the fidelity-card
/// failure exactly. Those live in "Through what" instead, where a panel can
/// state its own coverage; a radar cannot legibly carry five different
/// denominators.
///
/// **Compared against the reader's own history, never against other people.**
/// The Last.fm chart this borrows its form from plots you against a "global
/// average"; the equivalent here needs other members' listening and quietly
/// exposes how much they play — the rule Reports settled in v0.41.0 when it
/// refused the cross-user percentile and used a rank against your own periods
/// instead. So the second shape is *you, usually*.
///
/// Each axis is a ratio with no dial on it except [`RUN_LEN`], for the reason
/// the breadth metric records: a number dominated by a parameter somebody
/// invented is a confident-looking way of saying nothing.
fn fingerprint(b: &Bucket) -> [f64; 5] {
    let plays = b.plays.max(0) as f64;
    if plays <= 0.0 {
        return [0.0; 5];
    }

    // Variety — effective artists as a share of plays, via `exp(H)`. 1.0 is a
    // different artist every time; low is a few on heavy rotation. The same
    // measure the genre breadth uses, and parameter-free for the same reason.
    let h: f64 = b
        .artists
        .values()
        .map(|(n, _)| *n as f64 / plays)
        .filter(|p| *p > 0.0)
        .map(|p| -p * p.ln())
        .sum();
    let variety = (h.exp() / plays).clamp(0.0, 1.0);

    // Repeat — how much of the period was hearing something again.
    let repeat = (1.0 - (b.tracks.len() as f64 / plays)).clamp(0.0, 1.0);

    // Discovery — of the artists played, how many were new *anywhere*, not
    // merely new to this period. `new_artists` is keyed on the first sighting
    // across the whole history, which is what makes it mean anything.
    let discovery = if b.artists.is_empty() {
        0.0
    } else {
        (b.new_artists.len() as f64 / b.artists.len() as f64).clamp(0.0, 1.0)
    };

    // Spread — how evenly the listening falls across the hours of the day,
    // as a share of the most even it could be. Bucketed in the reader's own
    // timezone upstream, so this is not quietly UTC.
    let ch: f64 =
        b.clock.iter().map(|n| *n as f64 / plays).filter(|p| *p > 0.0).map(|p| -p * p.ln()).sum();
    // `+ 0.0` after the clamp: a period entirely inside one hour has an
    // entropy of `-1 * ln(1)`, which is **negative zero** — `clamp` keeps it
    // and the axis then renders as "-0". Harmless arithmetically, and it reads
    // as a bug, which for a number nobody can check by eye is the same thing as
    // being one.
    //
    // Not `.max(0.0)`, which is what this was: IEEE 754 leaves the sign of
    // `max(-0.0, 0.0)` to the implementation, and current Rust hands back the
    // negative zero — the guard compiled, did nothing, and its own test failed.
    // Adding positive zero is defined to give positive zero in round-to-nearest.
    let spread = (ch / 24f64.ln()).clamp(0.0, 1.0) + 0.0;

    // Runs — the share of plays inside a run of one album. The "did you put a
    // record on, or did you shuffle" axis, and the one nothing else here says.
    let runs = (b.run_plays as f64 / plays).clamp(0.0, 1.0);

    [variety, repeat, discovery, spread, runs]
}

/// How many consecutive listens from one album make a *run*.
///
/// A stated parameter, and the only one in the fingerprint — the rest are
/// ratios with no dial on them, for the reason the breadth metric records: a
/// number dominated by a value somebody invented is a confident-looking way of
/// saying nothing. Three is the smallest count that is not an accident: two in
/// a row happens on shuffle often enough to mean little, and a side of vinyl or
/// an album played through is many more than three.
const RUN_LEN: i64 = 3;

/// Everything accumulated for one period while scanning.
#[derive(Default)]
struct Bucket {
    label: String,
    plays: i64,
    seconds: i64,
    start: i64,
    end: i64,
    artists: HashMap<String, (i64, i64)>, // name -> (plays, seconds)
    albums: HashMap<String, (String, i64)>, // "artist|album" -> (display, plays)
    tracks: HashMap<String, (String, String, i64)>, // key -> (title, artist, plays)
    clock: [i64; 24],
    sub: Vec<i64>,
    genres: HashMap<String, i64>,
    /// Genre tag counts per sub-bucket, for the year chapter's band chart.
    /// Same fan-out as `genres` and therefore the same caveat: a share of tag
    /// *mentions*, not of listens.
    sub_genres: Vec<HashMap<String, i64>>,
    /// chain id -> (plays, seconds). Seconds as well as plays because "what
    /// did I listen *through*" is a question about time, and a chain used for
    /// three long records is not the one used for thirty short tracks.
    chains: HashMap<i64, (i64, i64)>,
    /// Listens whose duration nobody reported. The gear hours are a **floor**
    /// without them, and the card says so rather than implying a total.
    chain_seconds_unknown: i64,
    /// Listens with no chain at all. Named rather than folded away: on most
    /// histories this is nearly everything, and a gear panel that quietly
    /// ignored it would look like a complete account of the period.
    chainless: i64,
    /// Listens **marked** as heard with somebody, and who.
    ///
    /// Marked, not "social" — `company` is null on everything nobody has
    /// tagged, which is almost all listening, and reading null as "alone"
    /// is the fidelity-card mistake exactly. `plays` above is the denominator
    /// the payload carries so nothing can present a share without it.
    company_plays: i64,
    company_seconds: i64,
    company_people: HashMap<String, i64>,
    /// Folded primary artist -> plays, over the marked listens only.
    company_artists: HashMap<String, i64>,
    /// Plays that fall inside a run of [`RUN_LEN`] or more consecutive listens
    /// from one album — the "did you put a record on, or shuffle" axis.
    run_plays: i64,
    /// Transient, for the ascending scan that computes the above.
    run_album: Option<String>,
    run_len: i64,
    /// (track key, local day) -> plays, for "on repeat".
    per_day: HashMap<(String, i32), (String, String, i64)>,
    /// Folded album-artist key -> the spelling as stored, for naming the
    /// record's artist where they are not among the credited artists.
    filed_names: HashMap<String, String>,
    /// Track key -> everyone credited, for the track lines. Kept beside
    /// `tracks` rather than in its tuple, which a dozen readers index by
    /// position.
    track_credits: HashMap<String, String>,
    /// Artists whose very first listen anywhere falls inside this period.
    new_artists: HashMap<String, i64>,
    first_seen_at: HashMap<String, i64>,
    days: HashSet<i32>,
}

/// Period reports — a feed of week / month / year cards, newest first.
///
/// Scope: `read` *(since v0.41)*.
///
/// Reads the history **once** and folds it in Rust. A card carries a dozen
/// aggregates and every one is bucketed in the caller's own timezone, which
/// SQL here cannot do — a year of monthly cards would otherwise be hundreds
/// of round trips.
///
/// Weeks are ISO (Monday-start), deliberately **not** the caller's
/// week-start preference: that setting shapes the dashboard counter and the
/// heatmap rows, whereas a report is a named object and its boundary has to
/// stay put, or last month's report changes shape when the preference does.
///
/// `avg_daily` divides by **calendar** days — a finished period by its full
/// length, one still running by the days it has actually had. Dividing by
/// days-with-listens would report the rate of your busiest fortnight as the
/// month's average.
///
/// Two things deliberately absent. There is **no percentile against other
/// users** ("you out-listened 88% of listeners"): that needs other people's
/// listening, and on a private instance it would leak how much the rest of
/// the household plays. And `crush` is omitted for the oldest period, where
/// every artist is new by construction and it would just be the top artist
/// relabelled.
#[utoipa::path(
    get,
    path = "/api/v1/reports",
    tag = "Statistics",
    security(("sessionCookie" = []), ("apiToken" = ["read"])),
    params(ReportQuery),
    responses(
        (status = 200, description = "OK.", body = Reports),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
    )
)]
pub async fn reports(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
    Query(q): Query<ReportQuery>,
) -> impl IntoResponse {
    // Checked beside a key too, which then decides the unit.
    let Some(asked) = Unit::parse(q.unit.as_deref()) else {
        return err(400, "unit must be week, month or year");
    };
    let unit = match q.key.as_deref() {
        None => asked,
        Some(key) => match Unit::of_key(key) {
            Some(unit) => unit,
            None => return err(400, format!("{key} is not a year, a month or a week")),
        },
    };
    let mut limit = match super::bounded("limit", q.limit.map(|n| n as i64), 12, 1..=60) {
        Ok(n) => n as usize,
        Err(e) => return err(400, e),
    };
    let mut offset = q.offset.unwrap_or(0);

    let rows: Vec<ReportRow> =
        match state.db.report_rows(user.user_id, state.analytics_row_cap).await {
            Ok(r) => r,
            Err(e) => {
                tracing::error!("Report rows failed: {}", e);
                return err(500, "Could not read your listening");
            }
        };
    if rows.is_empty() {
        return (
            StatusCode::OK,
            Json(Reports {
                unit: unit.as_str(),
                periods: Vec::new(),
                timezone: "UTC".into(),
                offset: 0,
                total_periods: 0,
                capped: None,
            }),
        )
            .into_response();
    }

    let tz = crate::server::scrobbles::user_tz_for(&state, user.user_id).await;

    // Taken before the rows move: the response says whether the scan hit the
    // analytics cap, and that is a fact about what was read rather than about
    // what the fold produced.
    let scanned = rows.len() as i64;

    // ── One pass, off the async worker ─────────────────────────────────────
    //
    // The fold walks the **whole history** and builds a dense map per period.
    // It is ordinary synchronous work, and doing it in an async handler pins a
    // tokio worker for its full duration — one of four on a Pi — so several
    // concurrent report requests can starve everything else the runtime has to
    // do, including the poll tick and health checks.
    //
    // `rows` and `tz` are not read again after this, so the whole thing moves.
    let folded = match tokio::task::spawn_blocking(move || fold_periods(rows, tz, unit)).await {
        Ok(f) => f,
        Err(e) => {
            tracing::error!("Report fold panicked: {}", e);
            return err(500, "Could not build your report");
        }
    };
    let Folded { buckets, mut order, milestones, display } = folded;

    // "You, usually" — the shape every period is held against.
    //
    // **The mean of the period shapes, not one shape over the whole history**,
    // and the difference is not cosmetic. `variety` is `exp(H) / plays`, which
    // shrinks as plays grow: a whole-history figure would sit systematically
    // below any single month's, so *every* card would report itself as more
    // varied than usual. `discovery` is worse — over the whole history every
    // artist is new exactly once, so it would be pinned at 1.0 and every period
    // would look like a drought. Averaging the periods compares like with like.
    //
    // Periods with almost nothing in them are left out for the reason the genre
    // trajectory omits them: a shape from four listens is a fact about four
    // listens, and inside an average it reads as a habit.
    // Two periods are left out of the average, each for its own reason.
    //
    // A **thin** one, because a shape from a handful of listens is a fact about
    // a handful of listens and inside an average it reads as a habit — the
    // floor the genre trajectory already carries.
    //
    // The **oldest** one, for the reason `crush` is omitted there: the history
    // begins inside it, so every artist in it is new by construction and its
    // `discovery` is pinned at 1.0. That is a fact about where the records
    // start, not about the listener, and in the baseline it would make every
    // later period read as a discovery drought — the same bias averaging the
    // periods was chosen to avoid.
    //
    // `order` is still ascending here; it is reversed below.
    let oldest = order.first().cloned();
    let (usual, usual_periods): ([f64; 5], usize) = {
        let shapes: Vec<[f64; 5]> = buckets
            .iter()
            .filter(|(k, b)| b.plays >= MIN_PLAYS_FOR_SHAPE && Some(*k) != oldest.as_ref())
            .map(|(_, b)| fingerprint(b))
            .collect();
        let mut m = [0.0; 5];
        for sh in &shapes {
            for (i, v) in sh.iter().enumerate() {
                m[i] += v;
            }
        }
        if !shapes.is_empty() {
            for v in m.iter_mut() {
                *v /= shapes.len() as f64;
            }
        }
        (m, shapes.len())
    };

    // Newest first, and only as many as were asked for — plus one extra kept
    // aside so the oldest card still has a previous period to compare against.
    order.sort();
    order.reverse();
    let total_periods = order.len();
    if let Some(key) = &q.key {
        let at = order.iter().position(|k| k == key);
        (offset, limit) = (at.unwrap_or(0), usize::from(at.is_some()));
    }

    // Busiest period first, so a card can say "your 3rd busiest month". Ranked
    // over *every* period, not the requested page — the page is a window, and a
    // rank that only counted the window would change as you stepped.
    let rank_of: HashMap<&String, usize> = {
        let mut by_plays: Vec<&String> = order.iter().collect();
        by_plays.sort_by_key(|k| std::cmp::Reverse(buckets[*k].plays));
        // Equal plays share a place, as on the shelf (`statistics::tapes`).
        let place = |k: &String| by_plays.partition_point(|b| buckets[*b].plays > buckets[k].plays);
        by_plays.iter().map(|k| (*k, place(k) + 1)).collect()
    };
    let wanted: Vec<String> = order.iter().skip(offset).take(limit).cloned().collect();

    let chains =
        state.db.get_chains(user.user_id).await.or_warn("reports: get_chains").unwrap_or_default();
    let chain_name: HashMap<i64, String> =
        chains.iter().filter_map(|c| c.id.map(|id| (id, c.name.clone()))).collect();
    // The chains themselves, for the gear panel — it needs the icon and the
    // components, not only the name.
    let chain_by_id: HashMap<i64, &crate::models::SignalChain> =
        chains.iter().filter_map(|c| c.id.map(|id| (id, c))).collect();

    let mut periods = Vec::new();
    for (i, key) in wanted.iter().enumerate() {
        let b = &buckets[key];
        // The previous period in the *ordered* list, which is the one before it
        // in time — not "the key minus one", which would be wrong across a
        // month with no listening.
        //
        // `i` indexes `wanted`, which starts at `offset` — so the offset has to
        // come back in here. Without it every paged-to period would be compared
        // against whatever sat one past the *window*, and "up 14% on July" would
        // name a real month and the wrong number.
        let prev = order.get(offset + i + 1).and_then(|k| buckets.get(k));

        // "Various Artists" is not an artist. It is a filing convention meaning
        // *look at the track*, which is why `is_various_artists` already guards
        // the Plex source and the sanitiser — and why a month headed "your top
        // artist was Various Artists" says nothing about that month. It wins
        // easily on a shelf with compilations on it, because every track of
        // every compilation credits it.
        //
        // Excluded from the *superlative* only. The plays are still real
        // listening and still count towards the totals, the artist tally and
        // everything else; what they cannot do is name the month.
        let real_artists = b.artists.iter().filter(|(k, _)| !crate::db::is_various_artists(k));
        let artist_row = |(k, v): (&String, &(i64, i64))| {
            // Display the spelling actually used, not the lowercased key —
            // the trap `top_album` hit once and shipped as "epitone project".
            //
            // Both columns are checked, because the key may have come from
            // `artist_credit` on a compilation track, in which case no row's
            // `artist` matches it and the fallback would print the folded key.
            // The latest spelling seen, which is what the reverse scan
            // this replaced was picking.
            let display = display.get(k).map(|(_, last)| last.clone()).unwrap_or_else(|| k.clone());
            PeriodArtist {
                name: display,
                plays: v.0,
                hours: (v.1 as f64 / 3600.0 * 10.0).round() / 10.0,
                landscape_url: None,
                image_url: None,
            }
        };
        let top_artists: Vec<PeriodArtist> =
            top_n(real_artists, |v| v.0, TOP_LIST).into_iter().map(artist_row).collect();
        let top_artist = top_artists.first().cloned();
        let album_row = |(k, v): (&String, &(String, i64))| {
            // The key is lowercased for grouping; show the spelling that was
            // actually submitted, or the card reads "epitone project".
            let akey = k.split('|').next().unwrap_or("");
            let artist = display
                .get(akey)
                .map(|(_, last)| last.clone())
                .or_else(|| b.filed_names.get(akey).cloned())
                .unwrap_or_else(|| akey.to_string());
            PeriodAlbum { name: v.0.clone(), artist, plays: v.1, image_url: None }
        };
        let top_albums: Vec<PeriodAlbum> =
            top_n(&b.albums, |v| v.1, TOP_LIST).into_iter().map(album_row).collect();
        let top_album = top_albums.first().cloned();
        let top_tracks: Vec<PeriodTrack> = top_n(&b.tracks, |v| v.2, TOP_LIST)
            .into_iter()
            .map(|(k, v)| PeriodTrack {
                title: v.0.clone(),
                artist: v.1.clone(),
                artist_credit: b.track_credits.get(k).cloned(),
                plays: v.2,
                album: None,
                image_url: None,
            })
            .collect();
        let top_track = top_tracks.first().cloned();

        // "On repeat": the heaviest single day of a single track.
        let mut repeat: Vec<_> = b.per_day.iter().filter(|(_, v)| v.2 >= 3).collect();
        repeat.sort_by(|a, z| z.1 .2.cmp(&a.1 .2).then_with(|| a.0.cmp(z.0)));
        let on_repeat: Vec<PeriodTrack> = repeat
            .iter()
            .take(4)
            .map(|(k, v)| PeriodTrack {
                title: v.0.clone(),
                artist: v.1.clone(),
                artist_credit: b.track_credits.get(&k.0).cloned(),
                plays: v.2,
                album: None,
                image_url: None,
            })
            .collect();

        // The crush: the most-played artist you had never played before.
        // Only where there was a "before". In the oldest period every artist is
        // new by construction, so the crush would just be the top artist wearing
        // a different label.
        let crush =
            prev.and(top_by(&b.new_artists, |p| *p)).filter(|(_, p)| **p >= 5).map(|(k, p)| {
                // The *first* spelling here, not the latest — the forward scan
                // this replaces took the oldest, and a crush is about how an
                // artist first appeared.
                let display =
                    display.get(k).map(|(first, _)| first.clone()).unwrap_or_else(|| k.clone());
                // Their record and track: the album and track keys both lead
                // with the folded primary artist, the same key the crush is.
                let prefix = format!("{k}|");
                let album =
                    top_by(b.albums.iter().filter(|(ak, _)| ak.starts_with(&prefix)), |v| v.1)
                        .map(|(_, v)| CrushPick { title: v.0.clone(), plays: v.1 });
                let track =
                    top_by(b.tracks.iter().filter(|(tk, _)| tk.starts_with(&prefix)), |v| v.2)
                        .map(|(_, v)| CrushPick { title: v.0.clone(), plays: v.2 });
                Crush {
                    name: display,
                    plays: *p,
                    since: b.first_seen_at.get(k).copied().unwrap_or(0),
                    album,
                    track,
                    image_url: None,
                }
            });

        let tag_total: i64 = b.genres.values().sum();
        let mut gs: Vec<_> = b.genres.iter().collect();
        gs.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
        let genres: Vec<GenreShare> = gs
            .iter()
            .take(6)
            .map(|(n, c)| GenreShare {
                name: (*n).clone(),
                pct: if tag_total > 0 {
                    (**c as f64 / tag_total as f64 * 100.0).round() as i64
                } else {
                    0
                },
            })
            .collect();

        // Genre share per sub-bucket, for the year chapter's band chart. The
        // three biggest genres *of the period* are tracked by name across every
        // bucket and everything else is folded into "other", so the bands stay
        // the same three colours across the year instead of renaming themselves
        // month to month — a stacked area whose series change identity partway
        // along is unreadable.
        let top_names: Vec<String> = gs.iter().take(3).map(|(n, _)| (*n).clone()).collect();
        let sub_genres: Vec<Vec<f64>> = b
            .sub_genres
            .iter()
            .map(|counts| {
                let total: i64 = counts.values().sum();
                let mut shares: Vec<f64> = top_names
                    .iter()
                    .map(|n| {
                        if total > 0 {
                            counts.get(n).copied().unwrap_or(0) as f64 / total as f64
                        } else {
                            0.0
                        }
                    })
                    .collect();
                // A bucket with no tags at all is *empty*, not "100% other" —
                // emitting the remainder there would draw a full-height band
                // across every month you did not listen in, which reads as a
                // genre you played rather than as an absence.
                if total == 0 {
                    shares.push(0.0);
                } else {
                    // "Other" is the remainder rather than its own sum, so the
                    // bands stack to exactly 1 and never overshoot the plot.
                    let named: f64 = shares.iter().sum();
                    shares.push((1.0 - named).max(0.0));
                }
                shares
            })
            .collect();

        // The period's colour, if the genre map has been fetched. Same linear
        // blend the map itself uses, so the two agree.
        let colour = {
            let names: Vec<String> = gs.iter().take(60).map(|(n, _)| (*n).clone()).collect();
            match state.everynoise.coordinates_for(&names).await {
                Ok(coords) if !coords.is_empty() => {
                    let weighted: Vec<(&str, i64)> = gs
                        .iter()
                        .filter_map(|(n, c)| {
                            coords
                                .get(&crate::everynoise::store::genre_key(n))
                                .map(|p| (p.2.as_str(), **c))
                        })
                        .collect();
                    crate::server::everynoise::blend(&weighted)
                }
                _ => None,
            }
        };

        let shelf = state
            .db
            .physical_plays_in(user.user_id, b.start, b.end + 1)
            .await
            .or_warn("reports: physical_plays_in")
            .unwrap_or_default();
        let sides: i64 = shelf.iter().map(|(_, _, _, n)| *n).sum();

        let top_chain = top_by(
            b.chains.iter().filter_map(|(cid, v)| chain_name.get(cid).map(|n| (n, v))),
            |v| v.0,
        )
        .map(|(name, _)| name.clone());

        // ── What you listened *through* ──────────────────────────────────
        //
        // The pillar the rest of this page cannot show: every other card is
        // about *what* played, and this is the only one about how. Hours rather
        // than plays alone, because a chain used for three long records is not
        // the one used for thirty short tracks.
        let mut chain_rows: Vec<(&crate::models::SignalChain, i64, i64)> = b
            .chains
            .iter()
            .filter_map(|(cid, (plays, secs))| chain_by_id.get(cid).map(|c| (*c, *plays, *secs)))
            .collect();
        chain_rows.sort_by(|a, z| {
            z.2.cmp(&a.2).then(z.1.cmp(&a.1)).then_with(|| a.0.name.cmp(&z.0.name))
        });

        // The gear behind those chains. **A set per chain**, because a chain
        // naming the same piece at two steps must not be charged twice for the
        // same hour — the trap `get_equipment` hit once with a `json_each`
        // join. Keyed on the equipment row where the step was picked from the
        // user's gear, and on the name where it was typed.
        let mut gear: HashMap<String, (String, String, i64, i64)> = HashMap::new();
        for (chain, plays, secs) in &chain_rows {
            let mut seen: HashSet<String> = HashSet::new();
            for step in &chain.components {
                let key = step
                    .equipment_id
                    .map(|i| format!("e{i}"))
                    .unwrap_or_else(|| step.name.trim().to_lowercase());
                if key.is_empty() || !seen.insert(key.clone()) {
                    continue;
                }
                let e = gear.entry(key).or_insert_with(|| {
                    (step.name.clone(), format!("{:?}", step.component_type).to_lowercase(), 0, 0)
                });
                e.2 += plays;
                e.3 += secs;
            }
        }
        let mut gear_rows: Vec<_> = gear.into_values().collect();
        gear_rows.sort_by(|a, z| {
            z.3.cmp(&a.3)
                .then(z.2.cmp(&a.2))
                .then_with(|| a.0.cmp(&z.0))
                .then_with(|| a.1.cmp(&z.1))
        });

        let gear_json = PeriodGear {
            chains: chain_rows
                .iter()
                .map(|(c, plays, secs)| GearChain {
                    name: c.name.clone(),
                    icon: c.icon.clone(),
                    plays: *plays,
                    hours: (*secs as f64 / 3600.0 * 10.0).round() / 10.0,
                    components: c
                        .components
                        .iter()
                        .map(|step| ChainStep {
                            name: step.name.clone(),
                            kind: format!("{:?}", step.component_type).to_lowercase(),
                        })
                        .collect(),
                })
                .collect(),
            items: gear_rows
                .iter()
                .take(8)
                .map(|(name, kind, plays, secs)| GearItem {
                    name: name.clone(),
                    kind: kind.clone(),
                    plays: *plays,
                    hours: (*secs as f64 / 3600.0 * 10.0).round() / 10.0,
                })
                .collect(),
            // Both stated, never implied. Most listens on most histories have
            // no chain, and a panel that folded those away would read as a
            // complete account of the period rather than of the part of it
            // anybody attributed.
            unattributed: b.chainless,
            // The hours are a **floor**: a listen whose source reported no
            // length contributes plays but no time, the same confession
            // `total_hours` makes on the dashboard.
            no_duration: b.chain_seconds_unknown,
        };

        // ── Who you heard it with ────────────────────────────────────────
        //
        // **Marked, never "social".** `company` is null on everything nobody
        // has tagged, which is almost all listening — so `plays` travels beside
        // it as the denominator, and nothing here presents a share. Reading
        // null as "alone" is the fidelity-card mistake exactly: a number that
        // looks like it is about listening and is actually about how the
        // listening was recorded.
        let mut people: Vec<(&String, &i64)> = b.company_people.iter().collect();
        people.sort_by(|a, z| z.1.cmp(a.1).then(a.0.cmp(z.0)));
        let company_json = PeriodCompany {
            marked_plays: b.company_plays,
            marked_hours: (b.company_seconds as f64 / 3600.0 * 10.0).round() / 10.0,
            of_plays: b.plays,
            people: people
                .iter()
                .take(8)
                .map(|(name, plays)| Person { name: (*name).clone(), plays: **plays })
                .collect(),
            artists: top_n(
                b.company_artists.iter().filter(|(k, _)| !crate::db::is_various_artists(k)),
                |p| *p,
                TOP_LIST,
            )
            .into_iter()
            .map(|(k, plays)| Person {
                name: display.get(k).map(|(_, last)| last.clone()).unwrap_or_else(|| k.clone()),
                plays: *plays,
            })
            .collect(),
        };

        // Calendar days, not days you happened to play something. Dividing by
        // listening days answers "how much on the days you listened", which is
        // a different and much larger number — 846 plays over five active days
        // reads as 169/day when the month's real rate is 27.
        //
        // For a period still in progress it counts days *elapsed*, so the
        // current month is not quietly halved by dividing through a full 31.
        let days = elapsed_days(b, unit, tz) as f64;
        let prev_json = prev.map(|p| {
            let pd = elapsed_days(p, unit, tz) as f64;
            PrevPeriod {
                key: order[offset + i + 1].clone(),
                label: p.label.clone(),
                plays: p.plays,
                hours: (p.seconds as f64 / 3600.0 * 10.0).round() / 10.0,
                avg_daily: (p.plays as f64 / pd).round() as i64,
                artists: p.artists.len(),
                albums: p.albums.len(),
                tracks: p.tracks.len(),
                sub: p.sub.clone(),
            }
        });

        periods.push(Period {
            key: key.clone(),
            label: b.label.clone(),
            start: b.start,
            end: b.end,
            plays: b.plays,
            hours: (b.seconds as f64 / 3600.0 * 10.0).round() / 10.0,
            avg_daily: (b.plays as f64 / days).round() as i64,
            artists: b.artists.len(),
            albums: b.albums.len(),
            tracks: b.tracks.len(),
            new_artists: b.new_artists.len(),
            top_artist,
            top_album,
            top_track,
            top_artists,
            top_albums,
            top_tracks,
            clock: b.clock,
            sub: b.sub.clone(),
            sub_labels: sub_labels(unit),
            genres,
            // The three biggest genres by name plus "other", and their share in
            // each sub-bucket. Only the year chapter draws these.
            genre_bands: GenreBands { names: top_names, shares: sub_genres },
            // Where this period sits among *your own* periods by play count,
            // 1 being the busiest. This is what fills the slot the design gave
            // to "you out-listened 88% of Tapedeck listeners" — a cross-user
            // percentile needs other people's listening and, on a private
            // household instance, quietly reports how much everyone else plays.
            // A rank against your own history says something comparable and
            // needs nobody else.
            rank: rank_of.get(key).copied().unwrap_or(0),
            rank_of: total_periods,
            colour,
            on_repeat,
            crush,
            shelf: ShelfSummary {
                sides,
                rows: shelf
                    .iter()
                    .take(5)
                    .map(|(title, artist, side, spins)| ShelfRow {
                        title: title.clone(),
                        artist: artist.clone(),
                        side: side.clone(),
                        spins: *spins,
                    })
                    .collect(),
            },
            top_chain,
            gear: gear_json,
            company: company_json,
            // Five numbers between 0 and 1, and the same five for "you,
            // usually" — every one answerable from any history, and none of
            // them a comparison against another person. See `fingerprint`.
            fingerprint: Fingerprint {
                axes: FINGERPRINT_AXES,
                you: fingerprint(b),
                usual,
                // Whether the baseline rests on anything. One period is not a
                // habit, and a radar that silently compared a month against
                // itself would draw two identical shapes and mean nothing by it.
                usual_periods,
            },
            milestones: milestones.get(key).cloned().unwrap_or_default(),
            prev: prev_json,
            newer: (offset + i).checked_sub(1).map(|n| PeriodLink {
                key: order[n].clone(),
                label: buckets[&order[n]].label.clone(),
            }),
            personality: (unit == Unit::Year).then(|| {
                let others: Vec<[i64; 4]> = buckets
                    .iter()
                    .filter(|(k, b)| {
                        *k != key && b.plays >= MIN_PLAYS_FOR_SHAPE && Some(*k) != oldest.as_ref()
                    })
                    .map(|(_, b)| leanings(b))
                    .collect();
                personality(leanings(b), &others)
            }),
        });
    }

    // Wide images for the artists that head a chapter.
    //
    // One query for the whole page rather than one per card — a year view has
    // twelve of them. Asked for *after* the periods are built, since only then
    // is it known which artists actually won; the alternative is fetching an
    // image for every artist in the history to use twelve.
    //
    // A missing one is normal and not a gap to fill: nothing Tapedeck can reach
    // supplies a landscape, so it is there only if the user chose one. The card
    // falls back to the initial, which is the design rather than a placeholder
    // for a photo that never arrives.
    let top_names: Vec<String> =
        periods.iter().filter_map(|p| p.top_artist.as_ref().map(|a| a.name.clone())).collect();
    let landscapes = state
        .db
        .artist_landscapes(user.user_id, &top_names)
        .await
        .or_warn("reports: artist_landscapes")
        .unwrap_or_default();
    for p in &mut periods {
        let Some(a) = p.top_artist.as_mut() else {
            continue;
        };
        if let Some(url) = landscapes.get(&crate::db::Database::artist_key(&a.name)) {
            a.landscape_url = Some(url.clone());
        }
    }

    if q.key.is_some() {
        for p in &mut periods {
            add_pictures(&state, user.user_id, p).await;
        }
    }

    (
        StatusCode::OK,
        Json(Reports {
            unit: unit.as_str(),
            timezone: tz.name().to_string(),
            periods,
            // What the stepper needs to know where the ends are: how many
            // periods exist at this bucket size, and where this page sits.
            offset,
            total_periods,
            // The scan is capped like every other analytics read; say so rather
            // than silently reporting on a truncated history.
            capped: Some(scanned >= state.analytics_row_cap),
        }),
    )
        .into_response()
}

/// The pictures of everything a chapter names. A dozen point lookups, so only
/// for the one chapter on screen.
async fn add_pictures(state: &Arc<AppState>, user_id: i64, p: &mut Period) {
    let mut names: Vec<String> = p.top_artists.iter().map(|a| a.name.clone()).collect();
    names.extend(p.crush.iter().map(|c| c.name.clone()));
    let portraits = state
        .db
        .artist_images(user_id, &names)
        .await
        .or_warn("reports: artist_images")
        .unwrap_or_default();
    let of = |name: &str| portraits.get(&crate::db::Database::artist_key(name)).cloned();
    for a in p.top_artists.iter_mut().chain(&mut p.top_artist) {
        a.image_url = of(&a.name);
    }
    if let Some(c) = &mut p.crush {
        c.image_url = of(&c.name);
    }
    let cover = |artist: String, album: String| async move {
        super::report_mixdown::album_cover(state, user_id, &artist, &album).await
    };
    for a in &mut p.top_albums {
        a.image_url = cover(a.artist.clone(), a.name.clone()).await;
    }
    p.top_album = p.top_albums.first().cloned();
    for t in p.top_tracks.iter_mut().chain(&mut p.on_repeat) {
        t.album = state
            .db
            .track_album(user_id, &t.artist, &t.title)
            .await
            .or_warn("reports: track_album")
            .flatten();
        if let Some(album) = t.album.clone() {
            t.image_url = cover(t.artist.clone(), album).await;
        }
    }
    p.top_track = p.top_tracks.first().cloned();
}

const LEANINGS: [(&str, &str, &str, &str); 4] = [
    ("A few favourites", "Many artists", "devoted", "wandering"),
    ("Known ground", "New artists", "settled", "curious"),
    ("Daytime", "Evening and night", "daylight", "nocturnal"),
    ("Shuffled", "Album by album", "restless", "patient"),
];

/// Each leaning as a share out of 100: plays outside the ten most played
/// artists, artists that were new, plays from 18:00 to 06:00, and plays in runs
/// of one album.
fn leanings(b: &Bucket) -> [i64; 4] {
    let pct = |n: i64, of: i64| (n as f64 * 100.0 / of.max(1) as f64).round() as i64;
    let mut artists: Vec<i64> = b.artists.values().map(|v| v.0).collect();
    artists.sort_unstable_by_key(|n| -n);
    let ten: i64 = artists.iter().take(10).sum();
    // Of the credits rather than of the plays: a listen can credit several of
    // the ten.
    let night: i64 = b.clock[18..].iter().chain(&b.clock[..6]).sum();
    [
        100 - pct(ten, artists.iter().sum()),
        pct(b.new_artists.len() as i64, b.artists.len() as i64),
        pct(night, b.plays),
        pct(b.run_plays, b.plays),
    ]
}

fn personality(you: [i64; 4], others: &[[i64; 4]]) -> PeriodPersonality {
    let usual = |i: usize| {
        let n = others.len() as f64;
        (n > 0.0).then(|| (others.iter().map(|o| o[i]).sum::<i64>() as f64 / n).round() as i64)
    };
    // How far from the usual year, or from the middle in the only one.
    let mut off: Vec<(i64, usize)> =
        (0..4).map(|i| (you[i] - usual(i).unwrap_or(50), i)).filter(|o| o.0.abs() >= 5).collect();
    off.sort_by_key(|(by, i)| (-by.abs(), *i));
    let word = |&(by, i): &(i64, usize)| if by < 0 { LEANINGS[i].2 } else { LEANINGS[i].3 };
    let capital = |s: &str| s[..1].to_uppercase() + &s[1..];
    let headline = match (off.first(), off.get(1)) {
        (Some(a), Some(b)) => format!("{}, with a {} streak", capital(word(a)), word(b)),
        (Some(a), None) => capital(word(a)),
        (None, _) if others.is_empty() => "A bit of everything".into(),
        (None, _) => "Much like your other years".into(),
    };
    let said = [
        format!("Your top ten artists make up {}% of what you played", 100 - you[0]),
        format!("{}% of the artists you played were new", you[1]),
        format!("{}% of plays between 6 pm and 6 am", you[2]),
        format!("{}% of plays came in runs from one album", you[3]),
    ];
    PeriodPersonality {
        headline,
        leanings: said
            .into_iter()
            .enumerate()
            .map(|(i, said)| Leaning {
                low: LEANINGS[i].0,
                high: LEANINGS[i].1,
                score: you[i],
                usual: usual(i),
                said,
            })
            .collect(),
    }
}

/// Calendar days the period covers — the denominator for "average daily".
///
/// Two cases, and both were wrong in the obvious version. A **finished** period
/// divides by its full length: someone who played nothing between the 5th and
/// the 20th still had a 31-day month, and dividing by the span between their
/// first and last listen would report the rate of their busiest fortnight as
/// the month's average.
///
/// A period **still running** divides by the days it has actually had, or the
/// current month reads as a slump for its first three weeks. It counts to
/// *today*, not to the last listen — stopping two days ago is part of the
/// average, not an exclusion from it.
fn elapsed_days(b: &Bucket, unit: Unit, tz: Tz) -> i64 {
    let local = |ts: i64| {
        tz.from_utc_datetime(&DateTime::from_timestamp(ts, 0).unwrap_or_default().naive_utc())
    };
    let start = local(b.start);
    let full = match unit {
        Unit::Week => 7,
        Unit::Month => days_in_month(start.year(), start.month()),
        Unit::Year => {
            if is_leap(start.year()) {
                366
            } else {
                365
            }
        }
    };

    // The first day of the period this listen sits in, not the day of the
    // listen itself — otherwise a month whose first play was on the 9th would
    // only ever count 23 days.
    let period_start_day = match unit {
        Unit::Week => start.num_days_from_ce() - start.weekday().num_days_from_monday() as i32,
        Unit::Month => start.num_days_from_ce() - (start.day() as i32 - 1),
        Unit::Year => start.num_days_from_ce() - (start.ordinal() as i32 - 1),
    };

    let today = local(chrono::Utc::now().timestamp());
    let (today_key, _) = period_of(today, unit);
    let (this_key, _) = period_of(start, unit);
    if today_key != this_key {
        return full;
    }
    ((today.num_days_from_ce() - period_start_day + 1) as i64).clamp(1, full)
}

fn is_leap(y: i32) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

fn days_in_month(y: i32, m: u32) -> i64 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap(y) => 29,
        2 => 28,
        _ => 30,
    }
}

fn sub_labels(unit: Unit) -> Vec<String> {
    match unit {
        Unit::Week => ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"]
            .iter()
            .map(|s| s.to_string())
            .collect(),
        Unit::Month => (1..=5).map(|w| format!("W{w}")).collect(),
        Unit::Year => (1..=12).map(short_month).map(|s| s.to_string()).collect(),
    }
}

/// `4182` → `4,182`. Shared with the share image, so a card cannot group a
/// number differently from the chapter it was rendered from.
pub fn thousands(n: i64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ReportGraphsQuery {
    /// `week`, `month` or `year` — the bucket the key is from.
    #[param(pattern = "^(week|month|year)$")]
    pub unit: String,
    /// The period, as a report's `key` names it: `2026-W31`, `2026-08` or
    /// `2026`.
    #[param(example = "2026-08")]
    pub key: String,
}

/// The graphs drawn under one report chapter.
#[derive(Serialize, ToSchema)]
pub struct ReportGraphs {
    /// `week`, `month` or `year`.
    pub unit: String,
    pub key: String,
    /// The IANA zone the period and its days are bucketed in.
    pub timezone: String,
    /// The Statistics graphs over this period's calendar window — up to today
    /// while it is still running. The page draws the ones that suit the
    /// period's size; all of them are here.
    pub graphs: crate::graphs::StatsGraphs,
    /// Who topped each week of a month, or each month of a year. Empty for a
    /// week.
    pub throne: Vec<crate::graphs::Throne>,
}

// GET /api/v1/reports/graphs?unit=…&key=… — the graphs under one chapter.
//
// Apart from `/api/v1/reports` rather than inside each period: a period card
// carries a dozen aggregates and the page pages through them a period at a
// time, while a year's daily series and long tail are thousands of numbers
// nobody needs for the eleven chapters not on screen.
/// The graphs for one report period.
///
/// Scope: `read` *(since v0.130)*. The Statistics graphs (see
/// `GET /api/v1/stats/graphs`) over one week, month or year, plus who topped
/// each part of it. Artists are everyone credited.
#[utoipa::path(
    get,
    path = "/api/v1/reports/graphs",
    tag = "Statistics",
    security(("sessionCookie" = []), ("apiToken" = ["read"])),
    params(ReportGraphsQuery),
    responses(
        (status = 200, description = "OK.", body = ReportGraphs),
        (status = 400, description = "Not a unit, or not a period key of that unit.", body = ErrorResponse),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
    )
)]
pub async fn report_graphs(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
    Query(q): Query<ReportGraphsQuery>,
) -> impl IntoResponse {
    // The key's shape has to match the unit, or "2026" asked as a week would
    // quietly answer for a year.
    let shape_ok = match q.unit.as_str() {
        "week" => q.key.contains("-W"),
        "month" => q.key.len() == 7 && !q.key.contains("-W"),
        "year" => q.key.len() == 4,
        _ => return err(400, "unit must be week, month or year"),
    };
    let tz = crate::server::scrobbles::user_tz_for(&state, user.user_id).await;
    let gap = state
        .db
        .session_gap(user.user_id)
        .await
        .or_warn("report graphs: session gap")
        .unwrap_or(crate::sittings::DEFAULT_GAP_SECS);
    let Some((start, before)) = crate::graphs::period_bounds(&q.key, tz).filter(|_| shape_ok)
    else {
        return err(400, format!("{} is not a {} key", q.key, q.unit));
    };
    let rows =
        match state.db.graph_rows(user.user_id, state.analytics_row_cap, &Default::default()).await
        {
            Ok(r) => r,
            Err(e) => {
                tracing::error!("Report graph rows failed: {}", e);
                return err(500, "Could not read your listening");
            }
        };
    let capped = rows.len() as i64 >= state.analytics_row_cap;
    let now = chrono::Utc::now().timestamp();
    let ReportGraphsQuery { unit, key } = q;
    // Off the async workers, for the reason `reports` gives.
    let out = tokio::task::spawn_blocking(move || {
        let parts = match unit.as_str() {
            "month" => Some(crate::graphs::Parts::Weeks),
            "year" => Some(crate::graphs::Parts::Months),
            _ => None,
        };
        let throne = parts
            .map(|p| crate::graphs::throne(&rows, start, before, now, tz, p))
            .unwrap_or_default();
        let graphs =
            crate::graphs::compute(&rows, &unit, Some(start), Some(before), now, tz, capped, gap);
        ReportGraphs { unit, key, timezone: tz.name().to_string(), graphs, throne }
    })
    .await;
    match out {
        Ok(g) => (StatusCode::OK, Json(g)).into_response(),
        Err(e) => err(500, e.to_string()),
    }
}

#[derive(utoipa::OpenApi)]
#[openapi(paths(reports, report_graphs))]
pub struct Api;

pub fn create_reports_router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/v1/reports", get(reports))
        .route("/api/v1/reports/graphs", get(report_graphs))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An empty or unknown `unit` used to be a month (#91).
    #[test]
    fn only_the_three_units_parse() {
        assert_eq!(Unit::parse(None), Some(Unit::Month));
        assert_eq!(Unit::parse(Some("week")), Some(Unit::Week));
        assert_eq!(Unit::parse(Some("year")), Some(Unit::Year));
        assert_eq!(Unit::parse(Some("")), None);
        assert_eq!(Unit::parse(Some("fortnight")), None);
    }

    #[test]
    fn a_key_says_its_unit() {
        assert_eq!(Unit::of_key("2026"), Some(Unit::Year));
        assert_eq!(Unit::of_key("2026-08"), Some(Unit::Month));
        assert_eq!(Unit::of_key("2026-W31"), Some(Unit::Week));
        for bad in ["", "all", "last30", "this_year", "d7", "2026-13", "2026-W60", "20260-1"] {
            assert_eq!(Unit::of_key(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_year_is_described_by_what_sets_it_apart() {
        let usual = [[60, 40, 50, 30], [70, 50, 50, 30]];
        let p = personality([40, 46, 62, 31], &usual);
        assert_eq!(p.headline, "Devoted, with a nocturnal streak");
        assert_eq!(p.leanings[0].usual, Some(65));
        assert_eq!(p.leanings[0].said, "Your top ten artists make up 60% of what you played");
        assert_eq!(personality([65, 45, 50, 30], &usual).headline, "Much like your other years");
        assert_eq!(personality([48, 52, 50, 90], &[]).headline, "Patient");
    }

    fn row(ts: i64, artist: &str, credit: Option<&str>, album: &str) -> crate::db::ReportRow {
        crate::db::ReportRow {
            timestamp: ts,
            artist: artist.into(),
            artist_credit: credit.map(str::to_string),
            title: "a track".into(),
            album: Some(album.into()),
            album_filed_under: None,
            duration: Some(240),
            genres: None,
            chain_id: None,
            company: None,
        }
    }

    /// A tie names the same winner on every request, and it is the name that
    /// sorts first.
    ///
    /// Every superlative is picked out of a `HashMap`, and each fold makes
    /// fresh ones with fresh seeds — so folding the same rows thirty-two times,
    /// in both orders, is thirty-two chances for `max_by_key`'s "whichever tie
    /// it met last" to answer differently. It did: on a history where every
    /// track had six plays, three requests named three top tracks.
    #[test]
    fn a_tie_names_the_same_winner_however_the_period_was_built() {
        let artists = ["Massive Attack", "Burial", "Heize", "Aphex Twin", "Evanescence"];
        let rows = || -> Vec<_> {
            artists
                .iter()
                .enumerate()
                .flat_map(|(i, a)| {
                    (0..3).map(move |k| {
                        row(1_700_000_000 + (i as i64) * 600 + k * 60, a, None, &format!("{a} LP"))
                    })
                })
                .collect()
        };
        for run in 0..32 {
            let mut rows = rows();
            if run % 2 == 1 {
                rows.reverse();
            }
            let f = fold_periods(rows, Tz::UTC, Unit::Month);
            let b = &f.buckets[&f.order[0]];
            let artist = top_by(&b.artists, |v| v.0).map(|(k, _)| k.as_str());
            let album = top_by(&b.albums, |v| v.1).map(|(_, v)| v.0.as_str());
            let track = top_by(&b.tracks, |v| v.2).map(|(_, v)| v.1.as_str());
            assert_eq!(artist, Some("aphex twin"), "run {run}");
            assert_eq!(album, Some("Aphex Twin LP"), "run {run}");
            assert_eq!(track, Some("Aphex Twin"), "run {run}");
        }
    }

    /// A period entirely inside one hour reports **zero** spread, not "-0".
    ///
    /// `-p * ln(p)` with `p == 1` is a negative zero, and `clamp` keeps it —
    /// so the axis rendered as "-0" on the page. Harmless arithmetically and it
    /// reads as a bug, which for a number nobody can check by eye is the same
    /// thing as being one.
    #[test]
    fn a_single_hour_of_listening_is_no_spread_rather_than_minus_zero() {
        let rows: Vec<_> =
            (0..5).map(|i| row(1_700_000_000 + i * 60, "Burial", None, "Untrue")).collect();
        let f = fold_periods(rows, Tz::UTC, Unit::Month);
        let spread = fingerprint(&f.buckets[&f.order[0]])[3];
        assert_eq!(spread, 0.0);
        assert!(spread.is_sign_positive(), "a negative zero renders as \"-0\"");
    }

    /// A run is three in a row from one album, and the play that completes it
    /// brings the earlier two with it.
    ///
    /// The axis exists to separate "put a record on" from "shuffled", so a run
    /// that is counted from its third play onwards would under-report every
    /// record ever played by exactly two listens.
    #[test]
    fn a_run_counts_the_plays_that_made_it_not_only_the_ones_after() {
        let album = |ts: i64, a: &str| {
            let mut r = row(ts, "Burial", None, a);
            r.album = Some(a.into());
            r
        };
        // Three from one record, then one from another.
        let rows = vec![
            album(1_700_000_000, "Untrue"),
            album(1_700_000_100, "Untrue"),
            album(1_700_000_200, "Untrue"),
            album(1_700_000_300, "Kid A"),
        ];
        let f = fold_periods(rows, Tz::UTC, Unit::Month);
        assert_eq!(f.buckets[&f.order[0]].run_plays, 3, "all three, not one");

        // Two in a row is not a run — it happens on shuffle often enough to
        // mean nothing, which is what `RUN_LEN` is for.
        let rows = vec![album(1_700_000_000, "Untrue"), album(1_700_000_100, "Untrue")];
        let f = fold_periods(rows, Tz::UTC, Unit::Month);
        assert_eq!(f.buckets[&f.order[0]].run_plays, 0);

        // A listen with no album **breaks** a run rather than extending it: it
        // is not evidence of a record being played through.
        let mut broken = vec![album(1_700_000_000, "Untrue"), album(1_700_000_100, "Untrue")];
        broken.push({
            let mut r = row(1_700_000_150, "Burial", None, "");
            r.album = None;
            r
        });
        broken.push(album(1_700_000_200, "Untrue"));
        let f = fold_periods(broken, Tz::UTC, Unit::Month);
        assert_eq!(f.buckets[&f.order[0]].run_plays, 0, "the gap ends the run");
    }

    /// Every axis is answerable from a listen that carries nothing but a time,
    /// an artist and a title — and that is the point of choosing these five.
    ///
    /// The tempting axes are the Tapedeck-only ones (chain, format, attention)
    /// and each is *unknown* for most of a real history, so a shape drawn from
    /// them would picture how the listening was **recorded** while appearing to
    /// picture the listening. This pins that a metadata-free history still
    /// produces a real shape rather than a collapsed one.
    #[test]
    fn the_fingerprint_needs_no_metadata_a_history_might_be_missing() {
        let bare = |ts: i64, artist: &str, title: &str| crate::db::ReportRow {
            timestamp: ts,
            artist: artist.into(),
            artist_credit: None,
            title: title.into(),
            album: None,
            album_filed_under: None,
            duration: None,
            genres: None,
            chain_id: None,
            company: None,
        };
        let rows = vec![
            bare(1_700_000_000, "Burial", "Archangel"),
            bare(1_700_003_600, "Aphex Twin", "Xtal"),
            bare(1_700_007_200, "Burial", "Archangel"),
        ];
        let f = fold_periods(rows, Tz::UTC, Unit::Month);
        let fp = fingerprint(&f.buckets[&f.order[0]]);
        assert_eq!(fp.len(), 5);
        assert!(fp.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v)), "got {fp:?}");
        // Three plays, two distinct tracks — one of them was a repeat.
        assert!((fp[1] - 1.0 / 3.0).abs() < 1e-9, "repeat axis, got {}", fp[1]);
        // Nothing carried an album, so nothing can have been a run.
        assert_eq!(fp[4], 0.0);
    }

    /// An empty period is a flat shape, not a division by zero.
    #[test]
    fn a_period_with_nothing_in_it_has_no_shape_rather_than_a_wrong_one() {
        let b = Bucket::default();
        assert_eq!(fingerprint(&b), [0.0; 5]);
    }

    /// Gear hours charge a chain once per piece, however often it names one.
    ///
    /// A chain can legitimately list the same box at two steps — a
    /// preamp/amp pair from one integrated unit, a cable back through the same
    /// interface — and charging it twice for the same hour is the trap
    /// `get_equipment` hit once with a `json_each` join, where a chain naming
    /// the same gear at two steps counted its whole running time twice.
    #[test]
    fn a_chain_charges_each_piece_of_gear_once_however_often_it_names_it() {
        use crate::models::{ChainComponent, ComponentType};
        let dup = |name: &str, t: ComponentType| ChainComponent {
            component_type: t,
            name: name.into(),
            detail: None,
            since: None,
            equipment_id: None,
            options: None,
            slot_name: None,
        };
        // The fold the emit does, in miniature.
        let components =
            vec![dup("Bifrost", ComponentType::Dac), dup("Bifrost", ComponentType::Amp)];
        let mut seen = std::collections::HashSet::new();
        let mut charged = 0;
        for step in &components {
            if seen.insert(step.name.trim().to_lowercase()) {
                charged += 1;
            }
        }
        assert_eq!(charged, 1, "one box, one charge — not one per step naming it");
    }

    /// Company is **counted**, never turned into a share here.
    ///
    /// `company` is null on everything nobody has tagged, which is almost all
    /// listening. A bare percentage would therefore be answering "how much of
    /// this was *recorded* as social" while appearing to answer "how much of
    /// this *was* social" — the fidelity-card failure exactly, and the reason
    /// the History filter is three states rather than two.
    ///
    /// So the payload carries `marked_plays` **and** `of_plays`, and this pins
    /// that the denominator travels: without it a client can only guess, and
    /// the guess is always the wrong one.
    #[test]
    fn the_company_figure_carries_what_it_is_a_figure_of() {
        let rows = vec![
            {
                let mut r = row(1_700_000_000, "Burial", None, "Untrue");
                r.company = Some("noor, tobias".into());
                r
            },
            {
                let mut r = row(1_700_000_100, "Burial", None, "Untrue");
                r.company = Some("noor".into());
                r
            },
            // Unmarked. Not "alone" — nobody has said either way.
            row(1_700_000_200, "Aphex Twin", None, "SAW"),
        ];
        let f = fold_periods(rows, Tz::UTC, Unit::Month);
        let b = &f.buckets[&f.order[0]];
        assert_eq!(b.company_plays, 2, "only what is marked");
        assert_eq!(b.plays, 3, "and the whole period, so a share is answerable honestly");
        assert_eq!(b.company_people.get("noor"), Some(&2));
        assert_eq!(b.company_people.get("tobias"), Some(&1), "the comma splits into people");
        assert!(
            !b.company_people.contains_key("noor, tobias"),
            "one oddly named person is what not splitting looks like"
        );
    }

    /// A listen with no chain is counted as such rather than folded away.
    ///
    /// On most histories this is nearly everything — a gear panel that quietly
    /// ignored it would read as a complete account of the period instead of an
    /// account of the part somebody attributed. Same for a listen whose source
    /// reported no length: the hours are a floor and the card says so.
    #[test]
    fn the_gear_panel_says_what_it_cannot_account_for() {
        let rows = vec![
            {
                let mut r = row(1_700_000_000, "Burial", None, "Untrue");
                r.chain_id = Some(7);
                r
            },
            {
                let mut r = row(1_700_000_100, "Burial", None, "Untrue");
                r.chain_id = Some(7);
                r.duration = None;
                r
            },
            row(1_700_000_200, "Aphex Twin", None, "SAW"),
        ];
        let f = fold_periods(rows, Tz::UTC, Unit::Month);
        let b = &f.buckets[&f.order[0]];
        assert_eq!(b.chains.get(&7), Some(&(2, 240)), "two plays, one of them timed");
        assert_eq!(b.chain_seconds_unknown, 1, "and the untimed one is admitted");
        assert_eq!(b.chainless, 1, "as is the one that ran through nothing");
    }

    /// The superlatives print the spelling somebody actually submitted, and the
    /// three of them do not agree about *which* one — the top artist and top
    /// album take the newest, the crush takes the oldest. That used to fall out
    /// of scanning `rows` forwards or backwards per period; the fold records
    /// both ends so the same answers survive the scan being removed.
    #[test]
    fn the_fold_keeps_both_ends_of_every_spelling() {
        let mut m = HashMap::new();
        note_spelling(&mut m, "linkin park", "LINKIN PARK");
        note_spelling(&mut m, "linkin park", "Linkin Park");
        assert_eq!(m["linkin park"], ("LINKIN PARK".to_string(), "Linkin Park".to_string()));
        // An empty spelling is not a spelling — it must not become the answer a
        // card prints.
        note_spelling(&mut m, "linkin park", "");
        assert_eq!(m["linkin park"].1, "Linkin Park");
    }

    /// A performer who is only ever a *credit* still gets a real name.
    ///
    /// On a compilation `artist` is the placeholder and the performer is in
    /// `artist_credit` (v0.22.1, v0.57.0). Two of the three lookups this
    /// replaced consulted `artist` alone, so such a key fell back to printing
    /// the lowercased grouping key — which is the "epitone project" bug wearing
    /// different clothes.
    #[test]
    fn a_performer_who_is_only_ever_credited_is_still_named() {
        let rows = vec![
            row(
                1_700_000_000,
                "Various Artists",
                Some("Punch; Kim Na Young"),
                "Do You Like Brahms?",
            ),
            row(
                1_700_003_600,
                "Various Artists",
                Some("Punch; Kim Na Young"),
                "Do You Like Brahms?",
            ),
        ];
        let f = fold_periods(rows, Tz::UTC, Unit::Month);
        assert_eq!(f.display.get("punch").map(|(_, l)| l.as_str()), Some("Punch"));
        assert_eq!(f.display.get("kim na young").map(|(_, l)| l.as_str()), Some("Kim Na Young"));
        // And the placeholder is recorded too — it is a real string on the row.
        // What it must not do is *win* a superlative, which the handler filters.
        assert!(f.display.contains_key("various artists"));
    }

    /// The fold is the whole of the pass: one period here, with its plays and
    /// its ordering. It runs on `spawn_blocking`, so it has to be a plain
    /// function over rows — this is the guard that it stayed one.
    #[test]
    fn the_fold_buckets_by_period_in_the_readers_timezone() {
        let rows = vec![
            // 2023-12-31 23:30 UTC is already 2024-01-01 in CET, the trap the
            // trajectory buckets already document.
            row(1_704_065_400, "Burial", None, "Untrue"),
            row(1_704_100_000, "Burial", None, "Untrue"),
        ];
        let f = fold_periods(rows, Tz::Europe__Berlin, Unit::Month);
        assert_eq!(f.order.len(), 1, "both listens are the same local month");
        assert!(f.order[0].starts_with("2024-01"), "got {}", f.order[0]);
        assert_eq!(f.buckets[&f.order[0]].plays, 2);
    }

    fn at(tz: Tz, y: i32, m: u32, d: u32, h: u32) -> DateTime<Tz> {
        tz.with_ymd_and_hms(y, m, d, h, 0, 0).unwrap()
    }

    #[test]
    fn periods_are_named_the_way_someone_would_say_them() {
        let tz: Tz = "Europe/Berlin".parse().unwrap();
        assert_eq!(period_of(at(tz, 2026, 8, 15, 12), Unit::Month).1, "August 2026");
        assert_eq!(period_of(at(tz, 2026, 8, 15, 12), Unit::Year).1, "2026");
        // 24–30 July 2026 is a Friday-to-Thursday span; the ISO week it sits in
        // runs Monday 20 to Sunday 26.
        let (key, label) = period_of(at(tz, 2026, 7, 24, 12), Unit::Week);
        assert!(key.contains("-W"), "week key should carry the ISO week: {key}");
        assert!(label.contains('–'), "week label should be a range: {label}");
    }

    /// The bucket a listen lands in is decided in the user's zone, not UTC.
    /// A listen at 00:30 on 1 August in Berlin belongs to August, and reporting
    /// it under July would be the same bug the dashboard's "today" had.
    #[test]
    fn a_listen_just_after_midnight_belongs_to_the_local_month() {
        let berlin: Tz = "Europe/Berlin".parse().unwrap();
        let local = at(berlin, 2026, 8, 1, 0); // 00:00 local == 22:00 UTC on 31 Jul
        assert_eq!(period_of(local, Unit::Month).0, "2026-08");
        let utc_view = chrono_tz::UTC.from_utc_datetime(&local.naive_utc());
        assert_eq!(period_of(utc_view, Unit::Month).0, "2026-07", "UTC would have said July");
    }

    #[test]
    fn sub_buckets_are_one_level_finer_than_the_period() {
        let tz: Tz = "Europe/Berlin".parse().unwrap();
        assert_eq!(sub_bucket(at(tz, 2026, 8, 3, 9), Unit::Week).1, "Mon");
        assert_eq!(sub_bucket(at(tz, 2026, 8, 3, 9), Unit::Month).1, "W1");
        assert_eq!(sub_bucket(at(tz, 2026, 8, 3, 9), Unit::Year).1, "Aug");
        assert_eq!(sub_bucket(at(tz, 2026, 8, 29, 9), Unit::Month).1, "W5");
    }

    #[test]
    fn milestones_are_grouped_thousands() {
        assert_eq!(thousands(1000), "1,000");
        assert_eq!(thousands(20_000), "20,000");
        assert_eq!(thousands(100_000), "100,000");
    }
}

/// The entry with the highest count, a tie going to the key that sorts first.
///
/// Every superlative on a card is picked out of a `HashMap`, whose iteration
/// order is seeded per map — so `max_by_key`, which keeps whichever tied entry
/// it happened to meet last, named a different top track, top album or crush
/// on each request for the same period. Found 2026-09-26 by asking one running
/// instance the same question three times and getting three answers. Ties
/// break by name, the rule the spool figures already follow, so a refresh
/// cannot rename a month's top artist.
fn top_by<'a, K: Ord + 'a, V: 'a>(
    entries: impl IntoIterator<Item = (&'a K, &'a V)>,
    count: impl Fn(&V) -> i64,
) -> Option<(&'a K, &'a V)> {
    entries.into_iter().max_by(|a, z| count(a.1).cmp(&count(z.1)).then_with(|| z.0.cmp(a.0)))
}

/// How long the period's top lists run.
const TOP_LIST: usize = 5;

/// The `n` biggest entries, biggest first, with [`top_by`]'s tie-break — so
/// the first of them is always the one `top_by` would name.
fn top_n<'a, K: Ord + 'a, V: 'a>(
    entries: impl IntoIterator<Item = (&'a K, &'a V)>,
    count: impl Fn(&V) -> i64,
    n: usize,
) -> Vec<(&'a K, &'a V)> {
    let mut all: Vec<_> = entries.into_iter().collect();
    all.sort_by(|a, z| count(z.1).cmp(&count(a.1)).then_with(|| a.0.cmp(z.0)));
    all.truncate(n);
    all
}

/// What one pass over the history leaves behind.
struct Folded {
    buckets: HashMap<String, Bucket>,
    /// Folded artist key → the spellings actually submitted, as
    /// `(first seen, last seen)`.
    ///
    /// Built here because the fold is already walking every row. The three
    /// superlatives below used to recover this by re-scanning `rows` **per
    /// period** — a scan of the whole history for each card on the page, which
    /// is the correlated-scan shape this codebase keeps finding. It also kept
    /// `rows` alive past the fold, which is what stopped the whole pass moving
    /// off the async worker.
    ///
    /// Both ends are kept because the three callers genuinely disagreed: the
    /// top artist and top album took the newest spelling and the crush took the
    /// oldest, and quietly unifying them would change what a card says.
    display: HashMap<String, (String, String)>,
    /// Period keys in the order they were first seen — i.e. ascending, since
    /// `report_rows` is the one listing query that scans oldest-first.
    order: Vec<String>,
    milestones: HashMap<String, Vec<String>>,
}

/// Remember a spelling for a folded key, keeping the first and the latest.
fn note_spelling(map: &mut HashMap<String, (String, String)>, key: &str, spelling: &str) {
    if spelling.is_empty() {
        return;
    }
    match map.get_mut(key) {
        Some(e) => e.1 = spelling.to_string(),
        None => {
            map.insert(key.to_string(), (spelling.to_string(), spelling.to_string()));
        }
    }
}

/// Bucket every listen into its period, in the reader's timezone.
///
/// Split out so it can run on [`tokio::task::spawn_blocking`] — see the call
/// site — and because a pure function over a slice of rows is testable, where a
/// hundred and thirty lines inside a handler is not.
fn fold_periods(rows: Vec<ReportRow>, tz: Tz, unit: Unit) -> Folded {
    let mut buckets: HashMap<String, Bucket> = HashMap::new();
    let mut order: Vec<String> = Vec::new();
    // First-ever sighting of an artist, across the whole history. Because the
    // scan is ascending, the first time we see a name is the real first time.
    let mut seen_artists: HashSet<String> = HashSet::new();
    let mut running_total: i64 = 0;
    // Round-number listens, attributed to whichever period crossed them.
    let mut milestones: HashMap<String, Vec<String>> = HashMap::new();
    let mut display: HashMap<String, (String, String)> = HashMap::new();

    for r in &rows {
        // The submitted spellings, for the superlatives. Credits are recorded
        // too, not only the row's own `artist`: a key can belong to a performer
        // who is never the primary, and without this the card falls back to
        // printing the lowercased grouping key.
        note_spelling(&mut display, &r.artist.trim().to_lowercase(), r.artist.trim());
        for c in r.artist_credit.as_deref().into_iter().flat_map(|c| c.split(';')).map(str::trim) {
            note_spelling(&mut display, &c.to_lowercase(), c);
        }
        let dt = tz.from_utc_datetime(
            &DateTime::from_timestamp(r.timestamp, 0).unwrap_or_default().naive_utc(),
        );
        let (key, label) = period_of(dt, unit);
        let b = buckets.entry(key.clone()).or_insert_with(|| {
            order.push(key.clone());
            Bucket {
                label,
                start: r.timestamp,
                sub: vec![0; sub_bucket_count(unit)],
                sub_genres: vec![HashMap::new(); sub_bucket_count(unit)],
                ..Default::default()
            }
        });

        b.plays += 1;
        b.end = r.timestamp;
        b.seconds += r.duration.unwrap_or(0).max(0);
        b.clock[dt.hour() as usize] += 1;
        let (si, _) = sub_bucket(dt, unit);
        if si < b.sub.len() {
            b.sub[si] += 1;
        }
        let sub_index = si.min(b.sub.len().saturating_sub(1));
        b.days.insert(dt.num_days_from_ce());

        // Runs of one album, counted as the ascending scan goes past them.
        // Ascending is what makes this possible at all — `report_rows` is the
        // one listing query that scans oldest-first, and a run is a fact about
        // order.
        match r.album.as_deref().map(str::trim).filter(|a| !a.is_empty()) {
            Some(album) if b.run_album.as_deref() == Some(album) => {
                b.run_len += 1;
                // Nothing counts until a run exists. The play that *completes*
                // one brings the earlier ones with it; every play after that is
                // one more. Three branches, not two — an `else { 1 }` scores the
                // second play of a pair that never becomes a run, which is
                // exactly what shuffle produces all day.
                b.run_plays += match b.run_len.cmp(&RUN_LEN) {
                    std::cmp::Ordering::Less => 0,
                    std::cmp::Ordering::Equal => RUN_LEN,
                    std::cmp::Ordering::Greater => 1,
                };
            }
            Some(album) => {
                b.run_album = Some(album.to_string());
                b.run_len = 1;
            }
            // A listen with no album breaks the run rather than extending it —
            // it is not evidence of a record being played through.
            None => {
                b.run_album = None;
                b.run_len = 0;
            }
        }

        // Who actually played it.
        //
        // On a compilation the `artist` column is "Various Artists" — a filing
        // convention, not a performer — and the real name is in `artist_credit`,
        // which is exactly what v0.22.1 kept it for. Preferring it here means a
        // compilation track counts towards the person who played it rather than
        // piling up under a placeholder that then wins every superlative on the
        // page. Falls back to `artist` when there is no credit, which is the
        // overwhelmingly common case.
        // `artist_credit` is everyone credited, joined with "; " and the
        // primary first — the shape `save_scrobble` and `fold_artist_credit`
        // both write. The primary is the one to count; the whole joined string
        // would be its own key and no more useful than the placeholder.
        let performer = crate::graphs::performer(&r.artist, r.artist_credit.as_deref());
        let akey = performer.trim().to_lowercase();

        // Everyone credited, not only the one whose name the row carries.
        // "Hilary Hahn plays Bach" is a listen for both of them, and a report
        // that named only Bach would disagree with the charts and the artist
        // page, which fan out over `scrobble_artists`. Same question, three
        // screens, one answer.
        //
        // The tally fans out; **everything keyed on `akey` below does not** —
        // an album belongs to one artist, and the crush is about the artist a
        // record introduced you to. Those are facts about the primary.
        let seconds = r.duration.unwrap_or(0).max(0);
        for name in credited_names(performer, r.artist_credit.as_deref()) {
            let e = b.artists.entry(name).or_insert((0, 0));
            e.0 += 1;
            e.1 += seconds;
        }

        if let Some(al) = r.album.as_deref().filter(|a| !a.trim().is_empty()) {
            // Under the record's artist, so a soundtrack is one album and not
            // one per singer.
            let filed = r.album_filed_under.as_deref().map(str::trim).filter(|f| !f.is_empty());
            let fkey = filed.map(str::to_lowercase).unwrap_or_else(|| akey.clone());
            if let Some(f) = filed {
                b.filed_names.entry(fkey.clone()).or_insert_with(|| f.to_string());
            }
            let k = format!("{}|{}", fkey, al.trim().to_lowercase());
            let e = b.albums.entry(k).or_insert((al.trim().to_string(), 0));
            e.1 += 1;
        }

        let tkey = format!("{}|{}", akey, r.title.trim().to_lowercase());
        let e = b.tracks.entry(tkey.clone()).or_insert((r.title.clone(), r.artist.clone(), 0));
        e.2 += 1;
        if let Some(c) = r.artist_credit.as_deref().filter(|c| c.contains(';')) {
            b.track_credits.entry(tkey.clone()).or_insert_with(|| c.to_string());
        }

        let day = dt.num_days_from_ce();
        let e = b.per_day.entry((tkey, day)).or_insert((r.title.clone(), r.artist.clone(), 0));
        e.2 += 1;

        if let Some(cid) = r.chain_id {
            let e = b.chains.entry(cid).or_insert((0, 0));
            e.0 += 1;
            match r.duration {
                Some(d) if d > 0 => e.1 += d,
                _ => b.chain_seconds_unknown += 1,
            }
        } else {
            b.chainless += 1;
        }

        // Who it was heard with. Split on the comma the writer joins with, so
        // "noor F, tobias F" is two people rather than one oddly named one.
        if let Some(with) = r.company.as_deref().map(str::trim).filter(|c| !c.is_empty()) {
            b.company_plays += 1;
            b.company_seconds += r.duration.unwrap_or(0).max(0);
            for name in with.split(',').map(str::trim).filter(|n| !n.is_empty()) {
                *b.company_people.entry(name.to_string()).or_insert(0) += 1;
            }
            *b.company_artists.entry(akey.clone()).or_insert(0) += 1;
        }

        // A track carries several tags; each is counted once. This is a share
        // of *tag mentions*, not of listens, and every consumer must say so.
        if let Some(g) = r.genres.as_deref() {
            if let Ok(tags) = serde_json::from_str::<Vec<String>>(g) {
                for t in tags {
                    let t = t.trim().to_lowercase();
                    if !t.is_empty() {
                        *b.genres.entry(t.clone()).or_insert(0) += 1;
                        if let Some(sg) = b.sub_genres.get_mut(sub_index) {
                            *sg.entry(t).or_insert(0) += 1;
                        }
                    }
                }
            }
        }

        if seen_artists.insert(akey.clone()) {
            *b.new_artists.entry(akey.clone()).or_insert(0) += 1;
            b.first_seen_at.insert(akey.clone(), r.timestamp);
        } else if let Some(n) = b.new_artists.get_mut(&akey) {
            // `Entry`-shaped rather than `contains_key` + `get_mut().unwrap()`:
            // correct as written and one edit to the condition away from
            // panicking a whole report request.
            *n += 1;
        }

        running_total += 1;
        for step in [1000, 5000, 10_000, 20_000, 25_000, 50_000, 100_000] {
            if running_total == step {
                milestones
                    .entry(key.clone())
                    .or_default()
                    .push(format!("{}th listen", thousands(step)));
            }
        }
    }
    Folded { buckets, order, milestones, display }
}
