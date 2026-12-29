//! The Statistics tabs: one read of the history, folded once per tab.
//!
//! A tab asks a dozen questions of the same listens, and a query for each was
//! ten seconds on a Pi with a long history. So the history is read once
//! (`Database::stat_rows`), every name in it becomes a number, and the folds
//! here work on the numbers. They are pure: rows in, a serialisable struct
//! out. The handlers (`server::statistics`) do the I/O.
//!
//! What counts as what, on every tab:
//!
//! * **An artist** is everyone credited on a listen; "Various Artists" is a
//!   filing convention and never appears.
//! * **An album** is its name and who it is filed under.
//! * **A track** is its title and primary artist, so one song on two albums is
//!   one track.
//! * **Days** are the listener's own calendar days, weeks start where theirs
//!   do, and skips are never counted (the query leaves them out).

use chrono::{Datelike, NaiveDate, Timelike};
use chrono_tz::Tz;
use serde::Serialize;
use std::collections::HashMap;
use std::ops::Range;
use utoipa::ToSchema;

mod about;
pub use about::{about, ranking, About, Named as Wanted, Ranking, Subject};
mod calendar;
pub use calendar::{calendar, day, Calendar, Day, Reached};
mod climbers;
pub use climbers::{climbers, Climbers};
mod discovery;
pub use discovery::{discovery, Discovery};
mod eras;
pub use eras::{eras, Eras};
mod labels;
pub use labels::{labels, Labels};
mod overview;
pub use overview::{overview, Overview};
mod releases;
pub use releases::Releases;
mod returning;
pub use returning::{returning, Back, Returning, YearPlays};
mod sound;
mod tapes;
pub use sound::{genre_counts, sound, Named, Sound};
pub use tapes::{tapes, Tapes};

use crate::db::StatRow;
use crate::graphs::{credited, day_start, performer, period_bounds};

/// No album on the listen.
pub const NONE: u32 = u32::MAX;

// ── The window ──────────────────────────────────────────────────────────────

/// Which listens a tab is about, and the stretch it is compared with.
#[derive(Debug, Clone, PartialEq)]
pub struct Window {
    /// `d7`, `last30`, `this_year`, `all`, or a period's key: `2025`,
    /// `2026-08`, `2026-W31`.
    pub key: String,
    pub start: Option<i64>,
    /// Exclusive; `None` runs to now.
    pub before: Option<i64>,
    /// The equal stretch before it: the calendar period before a calendar
    /// period, whole. `None` for all time.
    pub previous: Option<(i64, i64)>,
}

pub const RANGES: &str =
    "range must be d7, last30, this_year, all, a year (2025), a month (2026-08) or a week (2026-W31)";

impl Window {
    /// `None` for a range that names nothing. Absent is all time.
    pub fn parse(range: Option<&str>, now: i64, tz: Tz) -> Option<Window> {
        let rolling = |key: &str, days: i64| {
            let len = days * 86_400;
            Window {
                key: key.into(),
                start: Some(now - len),
                before: None,
                previous: Some((now - 2 * len, now - len)),
            }
        };
        Some(match range.unwrap_or("all") {
            "all" => Window { key: "all".into(), start: None, before: None, previous: None },
            "d7" => rolling("d7", 7),
            "last30" => rolling("last30", 30),
            "this_year" => {
                let year = crate::analytics::local(now, tz).year().to_string();
                Window { key: "this_year".into(), ..Window::period(&year, tz)? }
            }
            key => Window::period(key, tz)?,
        })
    }

    fn period(key: &str, tz: Tz) -> Option<Window> {
        // A key as `reports` writes it and nothing looser: "+2026" parses as
        // a number too.
        let shaped = key.bytes().all(|b| b.is_ascii_digit() || b == b'-' || b == b'W')
            && matches!(key.len(), 4 | 7 | 8);
        let (start, before) = period_bounds(key, tz).filter(|_| shaped)?;
        let first = crate::analytics::local(start, tz).date_naive();
        let back = if key.contains("-W") {
            first - chrono::Duration::days(7)
        } else {
            first.checked_sub_months(chrono::Months::new(if key.len() == 4 { 12 } else { 1 }))?
        };
        Some(Window {
            key: key.into(),
            start: Some(start),
            before: Some(before),
            previous: Some((day_start(back, tz), start)),
        })
    }
}

// ── The history, in numbers ─────────────────────────────────────────────────

/// One listen, its names as indices into [`History`].
#[derive(Debug, Clone)]
pub struct Listen {
    pub ts: i64,
    /// The local day, as an ordinal (`NaiveDate::num_days_from_ce`).
    pub day: i32,
    /// Local months since year 0.
    pub month: i32,
    pub hour: u8,
    /// Its length in seconds; 0 when nobody said.
    pub secs: i64,
    pub track: u32,
    /// [`NONE`] without one.
    pub album: u32,
    credits: Range<u32>,
    genres: Range<u32>,
    /// The year the music came out; 0 unknown.
    pub year: i32,
}

/// An artist, album or track, with what it takes to show it and open it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, ToSchema)]
#[schema(as = StatisticsItem)]
pub struct Item {
    /// The artist, the album, or the track's title.
    pub name: String,
    /// An album's or a track's primary artist. Absent on an artist.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artist: Option<String>,
    /// Everyone credited on a track, `"; "`-joined, when there is more than one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artist_credit: Option<String>,
    /// The album a track was last heard on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub album: Option<String>,
    /// Who that album is filed under, which opens it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub album_artist: Option<String>,
    /// The cover, or the artist's picture.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image_url: Option<String>,
}

/// An item and how much it was played.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
#[schema(as = StatisticsPlayed)]
pub struct Played {
    #[serde(flatten)]
    pub item: Item,
    pub plays: i64,
    /// Over the listens with a known length, one decimal place.
    pub hours: f64,
}

/// The whole history, oldest first.
pub struct History {
    pub listens: Vec<Listen>,
    credits: Vec<u32>,
    genre_ids: Vec<u32>,
    pub artists: Vec<Item>,
    pub albums: Vec<Item>,
    pub tracks: Vec<Item>,
    pub genres: Vec<String>,
    /// Per album, who it is filed under, as an artist index ([`NONE`] when
    /// they were never credited on a listen).
    pub album_by: Vec<u32>,
    /// Per album, the releases its listens name and how many name each.
    album_releases: Vec<Vec<(String, i64)>>,
    pub tz: Tz,
    /// The day weeks start on, 0 for Sunday.
    pub week_start: u32,
    pub now: i64,
    /// True when the history was longer than this server reads in one pass.
    pub capped: bool,
}

/// Names in order of first appearance, looked up by a folded key.
#[derive(Default)]
struct Names(HashMap<String, u32>);

impl Names {
    fn id(&mut self, key: String) -> (u32, bool) {
        let next = self.0.len() as u32;
        let id = *self.0.entry(key).or_insert(next);
        (id, id == next)
    }
}

fn some(s: Option<&str>) -> Option<&str> {
    s.map(str::trim).filter(|s| !s.is_empty())
}

impl History {
    /// `rows` oldest first, skips already left out. `portraits` is each
    /// artist's picture by `Database::artist_key`.
    pub fn new(
        rows: Vec<StatRow>,
        portraits: &HashMap<String, String>,
        (tz, week_start): (Tz, u32),
        now: i64,
        capped: bool,
    ) -> History {
        let (mut by_artist, mut by_album) = (Names::default(), Names::default());
        let (mut by_track, mut by_genre) = (Names::default(), Names::default());
        let mut h = History {
            listens: Vec::with_capacity(rows.len()),
            credits: Vec::with_capacity(rows.len() * 2),
            genre_ids: Vec::new(),
            artists: Vec::new(),
            albums: Vec::new(),
            tracks: Vec::new(),
            genres: Vec::new(),
            album_by: Vec::new(),
            album_releases: Vec::new(),
            tz,
            week_start,
            now,
            capped,
        };
        // The tags of one artist's listens are the same text again and again:
        // each distinct text is parsed once.
        let mut tags: HashMap<String, Range<u32>> = HashMap::new();
        let mut filed_keys: Vec<String> = Vec::new();
        for r in rows {
            let local = crate::analytics::local(r.timestamp, tz);
            let credit = r.artist_credit.as_deref();
            let primary = performer(&r.artist, credit).trim();
            let from = h.credits.len() as u32;
            for (key, name) in credited(primary, credit) {
                let (id, new) = by_artist.id(key);
                if new {
                    h.artists.push(Item::default());
                    h.artists[id as usize].image_url = portraits.get(&name.to_lowercase()).cloned();
                }
                // Rows arrive oldest first, so the newest spelling stands.
                if h.artists[id as usize].name != name {
                    h.artists[id as usize].name = name.to_string();
                }
                h.credits.push(id);
            }
            let credits = from..h.credits.len() as u32;

            let filed = some(r.album_filed_under.as_deref()).unwrap_or(primary);
            let cover =
                crate::enrich::stored_cover(Some((r.artwork_url, r.caa_id, r.caa_release_mbid)));
            let album = match some(r.album.as_deref()) {
                None => NONE,
                Some(name) => {
                    let by = filed.to_lowercase();
                    let (id, new) = by_album.id(format!("{by}|{}", name.to_lowercase()));
                    if new {
                        h.albums.push(Item::default());
                        filed_keys.push(by);
                        h.album_releases.push(Vec::new());
                    }
                    if let Some(mbid) = some(r.mbid_release.as_deref()) {
                        let named = &mut h.album_releases[id as usize];
                        match named.iter_mut().find(|(m, _)| m == mbid) {
                            Some(m) => m.1 += 1,
                            None => named.push((mbid.to_string(), 1)),
                        }
                    }
                    let a = &mut h.albums[id as usize];
                    a.name = name.to_string();
                    a.artist = Some(filed.to_string());
                    if cover.is_some() {
                        a.image_url = cover.clone();
                    }
                    id
                }
            };

            let title = r.title.trim();
            let key = format!("{}|{}", primary.to_lowercase(), title.to_lowercase());
            let (track, new) = by_track.id(key);
            if new {
                h.tracks.push(Item::default());
            }
            let t = &mut h.tracks[track as usize];
            t.name = title.to_string();
            t.artist = Some(primary.to_string());
            t.artist_credit = credit.filter(|c| c.contains(';')).map(str::to_string);
            if album != NONE {
                t.album = Some(h.albums[album as usize].name.clone());
                t.album_artist = Some(filed.to_string());
            }
            if cover.is_some() {
                t.image_url = cover;
            }

            let genres = match r.genres {
                None => 0..0,
                Some(json) => match tags.get(&json) {
                    Some(r) => r.clone(),
                    None => {
                        let from = h.genre_ids.len() as u32;
                        for name in serde_json::from_str::<Vec<String>>(&json).unwrap_or_default() {
                            let key = name.trim().to_lowercase();
                            if key.is_empty() {
                                continue;
                            }
                            let (id, new) = by_genre.id(key);
                            if new {
                                h.genres.push(name.trim().to_string());
                            }
                            if !h.genre_ids[from as usize..].contains(&id) {
                                h.genre_ids.push(id);
                            }
                        }
                        let range = from..h.genre_ids.len() as u32;
                        tags.insert(json, range.clone());
                        range
                    }
                },
            };
            h.listens.push(Listen {
                ts: r.timestamp,
                day: local.num_days_from_ce(),
                month: local.year() * 12 + local.month0() as i32,
                hour: local.hour() as u8,
                secs: r.duration.unwrap_or(0).max(0),
                track,
                album,
                credits,
                genres,
                year: r.release_year.filter(|y| *y > 1000).unwrap_or(0) as i32,
            });
        }
        h.album_by =
            filed_keys.iter().map(|k| by_artist.0.get(k).copied().unwrap_or(NONE)).collect();
        h
    }

    /// Everyone credited on a listen, primary first.
    pub fn credits(&self, l: &Listen) -> &[u32] {
        &self.credits[l.credits.start as usize..l.credits.end as usize]
    }

    pub fn genres_of(&self, l: &Listen) -> &[u32] {
        &self.genre_ids[l.genres.start as usize..l.genres.end as usize]
    }

    /// The listens in `[from, to)`, either bound open.
    pub fn between(&self, from: Option<i64>, to: Option<i64>) -> &[Listen] {
        let at = |t: i64| self.listens.partition_point(|l| l.ts < t);
        let a = from.map_or(0, at);
        let b = to.map_or(self.listens.len(), at);
        &self.listens[a..b.max(a)]
    }

    pub fn within(&self, w: &Window) -> &[Listen] {
        self.between(w.start, w.before)
    }

    /// Today, as `Listen::day` counts.
    pub fn today(&self) -> i32 {
        crate::analytics::local(self.now, self.tz).num_days_from_ce()
    }

    /// When each artist, album and track was first heard, over everything.
    pub fn firsts(&self) -> Firsts {
        let mut f = Firsts {
            artists: vec![i64::MAX; self.artists.len()],
            albums: vec![i64::MAX; self.albums.len()],
            tracks: vec![i64::MAX; self.tracks.len()],
        };
        for l in &self.listens {
            for &a in self.credits(l) {
                f.artists[a as usize] = f.artists[a as usize].min(l.ts);
            }
            if l.album != NONE {
                f.albums[l.album as usize] = f.albums[l.album as usize].min(l.ts);
            }
            f.tracks[l.track as usize] = f.tracks[l.track as usize].min(l.ts);
        }
        f
    }

    pub fn tally(&self, listens: &[Listen]) -> Tally {
        let mut t = Tally {
            plays: 0,
            secs: 0,
            artists: vec![(0, 0); self.artists.len()],
            albums: vec![(0, 0); self.albums.len()],
            tracks: vec![(0, 0); self.tracks.len()],
        };
        for l in listens {
            let add = |v: &mut Vec<(i64, i64)>, i: u32| {
                v[i as usize].0 += 1;
                v[i as usize].1 += l.secs;
            };
            t.plays += 1;
            t.secs += l.secs;
            for &a in self.credits(l) {
                add(&mut t.artists, a);
            }
            if l.album != NONE {
                add(&mut t.albums, l.album);
            }
            add(&mut t.tracks, l.track);
        }
        t
    }

    pub fn items(&self, kind: Kind) -> &[Item] {
        match kind {
            Kind::Artist => &self.artists,
            Kind::Album => &self.albums,
            Kind::Track => &self.tracks,
        }
    }

    /// What of `kind` a listen is a play of: everyone credited, or one album
    /// or track.
    pub fn of<'a>(&'a self, kind: Kind, l: &'a Listen) -> &'a [u32] {
        match kind {
            Kind::Artist => self.credits(l),
            Kind::Album if l.album == NONE => &[],
            Kind::Album => std::slice::from_ref(&l.album),
            Kind::Track => std::slice::from_ref(&l.track),
        }
    }

    pub fn played(&self, kind: Kind, id: u32, (plays, secs): (i64, i64)) -> Played {
        Played { item: self.items(kind)[id as usize].clone(), plays, hours: hours(secs) }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Artist,
    Album,
    Track,
}

/// First listens, unix seconds, by index.
pub struct Firsts {
    pub artists: Vec<i64>,
    pub albums: Vec<i64>,
    pub tracks: Vec<i64>,
}

impl Firsts {
    pub fn of(&self, kind: Kind) -> &[i64] {
        match kind {
            Kind::Artist => &self.artists,
            Kind::Album => &self.albums,
            Kind::Track => &self.tracks,
        }
    }
}

/// `(plays, seconds)` per index.
pub struct Tally {
    pub plays: i64,
    pub secs: i64,
    pub artists: Vec<(i64, i64)>,
    pub albums: Vec<(i64, i64)>,
    pub tracks: Vec<(i64, i64)>,
}

impl Tally {
    pub fn of(&self, kind: Kind) -> &[(i64, i64)] {
        match kind {
            Kind::Artist => &self.artists,
            Kind::Album => &self.albums,
            Kind::Track => &self.tracks,
        }
    }

    /// How many of `kind` were played at all.
    pub fn count(&self, kind: Kind) -> i64 {
        self.of(kind).iter().filter(|(n, _)| *n > 0).count() as i64
    }

    pub fn totals(&self) -> Totals {
        Totals {
            plays: self.plays,
            hours: hours(self.secs),
            artists: self.count(Kind::Artist),
            albums: self.count(Kind::Album),
            tracks: self.count(Kind::Track),
        }
    }
}

/// The five headline counts.
#[derive(Debug, Clone, Default, PartialEq, Serialize, ToSchema)]
#[schema(as = StatisticsTotals)]
pub struct Totals {
    pub plays: i64,
    /// Over the listens with a known length, one decimal place.
    pub hours: f64,
    /// Everyone credited.
    pub artists: i64,
    pub albums: i64,
    /// One song on two albums is one track.
    pub tracks: i64,
}

pub fn hours(secs: i64) -> f64 {
    (secs as f64 / 360.0).round() / 10.0
}

/// The `n` largest of `values`, largest first; ties go to the lower index, so
/// a cut never moves between two calls.
pub fn top_by(values: impl Iterator<Item = (u32, i64)>, n: usize) -> Vec<(u32, i64)> {
    let mut v: Vec<(u32, i64)> = values.filter(|(_, x)| *x > 0).collect();
    v.sort_unstable_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    v.truncate(n);
    v
}

pub fn date(day: i32) -> NaiveDate {
    NaiveDate::from_num_days_from_ce_opt(day).unwrap_or_default()
}

/// `YYYY-MM-DD`.
pub fn iso(day: i32) -> String {
    date(day).to_string()
}

/// `YYYY-MM` of a month as `Listen::month` counts.
pub fn iso_month(month: i32) -> String {
    format!("{:04}-{:02}", month.div_euclid(12), month.rem_euclid(12) + 1)
}

// ── The tape ────────────────────────────────────────────────────────────────

/// Plays and hours in one local month.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
#[schema(as = StatisticsMonth)]
pub struct Month {
    /// `YYYY-MM`.
    pub month: String,
    pub plays: i64,
    pub hours: f64,
}

/// The history as a strip of months, and what the chosen window holds.
#[derive(Debug, Serialize, ToSchema)]
#[schema(as = StatisticsTape)]
pub struct Tape {
    /// The window, as it was asked for.
    pub range: String,
    /// The window's first and last day, `YYYY-MM-DD`; the last is today while
    /// it runs. Absent when nothing has been played at all.
    pub from: Option<String>,
    pub to: Option<String>,
    pub plays: i64,
    pub hours: f64,
    /// Every month from the January of the first listen to the December of
    /// this year, empty ones included.
    pub months: Vec<Month>,
    /// The first listen, unix seconds.
    pub first_listen: Option<i64>,
    /// The IANA zone days are bucketed in.
    pub timezone: String,
    /// True when the history was longer than this server reads in one pass;
    /// the oldest listens are the ones left out.
    pub capped: bool,
}

pub fn tape(h: &History, w: &Window) -> Tape {
    let this_year = crate::analytics::local(h.now, h.tz).year();
    let mut months: Vec<(i64, i64)> = Vec::new();
    let first = h.listens.first().map_or(this_year, |l| l.month.div_euclid(12));
    // A listen stamped in the future stretches the strip rather than falling off it.
    let last = h.listens.last().map_or(this_year, |l| l.month.div_euclid(12).max(this_year));
    if !h.listens.is_empty() {
        months.resize(((last - first + 1) * 12) as usize, (0, 0));
    }
    for l in &h.listens {
        let m = &mut months[(l.month - first * 12) as usize];
        m.0 += 1;
        m.1 += l.secs;
    }
    let inside = h.within(w);
    let day = |t: i64| crate::analytics::local(t, h.tz).num_days_from_ce();
    Tape {
        range: w.key.clone(),
        from: w.start.map(day).or(h.listens.first().map(|l| l.day)).map(iso),
        to: h
            .listens
            .first()
            .map(|_| w.before.map_or(h.today(), |b| day(b - 1).min(h.today())))
            .map(iso),
        plays: inside.len() as i64,
        hours: hours(inside.iter().map(|l| l.secs).sum()),
        months: months
            .iter()
            .enumerate()
            .map(|(i, m)| Month {
                month: iso_month(first * 12 + i as i32),
                plays: m.0,
                hours: hours(m.1),
            })
            .collect(),
        first_listen: h.listens.first().map(|l| l.ts),
        timezone: h.tz.name().to_string(),
        capped: h.capped,
    }
}

#[cfg(test)]
pub(crate) mod testing {
    use super::*;

    /// 2026-01-05 12:00 UTC, a Monday.
    pub const T0: i64 = 1_767_614_400;
    pub const DAY: i64 = 86_400;

    pub fn row(ts: i64, artist: &str, title: &str, album: Option<&str>) -> StatRow {
        StatRow {
            timestamp: ts,
            artist: artist.into(),
            title: title.into(),
            album: album.map(Into::into),
            album_filed_under: Some(artist.into()),
            duration: Some(180),
            ..Default::default()
        }
    }

    pub fn history(rows: Vec<StatRow>, now: i64) -> History {
        History::new(rows, &HashMap::new(), (chrono_tz::UTC, 1), now, false)
    }

    pub fn window(range: &str, now: i64) -> Window {
        Window::parse(Some(range), now, chrono_tz::UTC).expect("a range")
    }
}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;

    #[test]
    fn this_year_is_the_calendar_year_and_compares_with_the_whole_one_before() {
        let berlin = chrono_tz::Europe::Berlin;
        let w = Window::parse(Some("this_year"), T0, berlin).unwrap();
        // Midnight in Berlin on 1 January is 23:00 UTC on 31 December.
        assert_eq!(w.start, Some(1_767_222_000));
        assert_eq!(w.previous, Some((1_735_686_000, 1_767_222_000)));
        assert_eq!(w.key, "this_year");
        // A month before March is February, not thirty days.
        let m = Window::parse(Some("2026-03"), T0, chrono_tz::UTC).unwrap();
        let (a, b) = m.previous.unwrap();
        assert_eq!((b - a) / DAY, 28);
        assert_eq!(Window::parse(None, T0, berlin).unwrap().start, None);
        for bad in ["", "year", "2026-13", "+2026", "2026-1", "week"] {
            assert!(Window::parse(Some(bad), T0, berlin).is_none(), "{bad}");
        }
    }

    #[test]
    fn names_fold_and_the_newest_spelling_is_shown() {
        let mut feat = row(T0 + 60, "various artists", "Song", Some("Hits"));
        feat.artist_credit = Some("Ava Max; KYLIE".into());
        let h = history(
            vec![
                row(T0, "Kylie", "Padam", Some("Tension")),
                feat,
                row(T0 + 90, "Kylie", "PADAM", None),
            ],
            T0 + 100,
        );
        let t = h.tally(&h.listens).totals();
        assert_eq!((t.plays, t.artists, t.albums, t.tracks), (3, 2, 2, 2));
        assert!(h.artists.iter().all(|a| !crate::db::is_various_artists(&a.name)));
        assert_eq!(h.tracks[0].name, "PADAM");
        assert_eq!(h.tracks[0].album.as_deref(), Some("Tension"), "a play without one keeps it");
        assert_eq!(t.hours, 0.2);
    }

    #[test]
    fn a_window_ends_where_the_next_one_starts() {
        let h = history(
            vec![
                row(T0 - DAY, "A", "x", None),
                row(T0, "A", "x", None),
                row(T0 + 1, "A", "x", None),
            ],
            T0 + DAY,
        );
        assert_eq!(h.between(None, Some(T0)).len(), 1);
        assert_eq!(h.between(Some(T0), None).len(), 2);
        assert_eq!(h.between(Some(T0 + 9), Some(T0)).len(), 0);
    }

    #[test]
    fn the_tape_runs_whole_years_with_empty_months() {
        // A listen in December 2025 and one in January 2026.
        let h = history(vec![row(T0 - 20 * DAY, "A", "x", None), row(T0, "A", "x", None)], T0);
        let t = tape(&h, &window("this_year", T0));
        assert_eq!(t.months.len(), 24);
        assert_eq!((t.months[0].month.as_str(), t.months[0].plays), ("2025-01", 0));
        assert_eq!((t.months[11].plays, t.months[12].plays), (1, 1));
        assert_eq!(t.plays, 1);
        assert_eq!((t.from.as_deref(), t.to.as_deref()), (Some("2026-01-01"), Some("2026-01-05")));
        let none = tape(&history(vec![], T0), &window("all", T0));
        assert!(none.months.is_empty() && none.from.is_none() && none.to.is_none());
    }

    #[test]
    fn genres_are_read_once_and_never_twice_on_a_listen() {
        let mut a = row(T0, "A", "x", None);
        a.genres = Some(r#"["Pop","pop","rock"]"#.into());
        let mut b = row(T0 + 1, "B", "y", None);
        b.genres = Some("not json".into());
        let h = history(vec![a, b], T0 + 2);
        assert_eq!(h.genres_of(&h.listens[0]).len(), 2);
        assert!(h.genres_of(&h.listens[1]).is_empty());
        assert_eq!(h.genres, vec!["Pop", "rock"]);
    }
}
