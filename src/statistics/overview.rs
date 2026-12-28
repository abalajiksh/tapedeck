//! The first tab: the headline counts, the top of each chart, and a sentence
//! from each of the others.

use super::*;
use crate::db::WindowExtras;
use crate::rhythm::{self, BusiestWeek, DayPlays, Days, Streak};

/// Fewer plays than this in both stretches is not a trend.
pub(super) const TREND_FLOOR: i64 = 5;
/// Under half a minute is an interlude or a cut file, not a short song.
const SHORTEST_SECS: i64 = 30;
const TOP: usize = 5;

#[derive(Debug, Serialize, ToSchema)]
#[schema(as = StatisticsOverview)]
pub struct Overview {
    pub totals: Totals,
    /// The same counts for the stretch before: the whole calendar period
    /// before a calendar period, so a running year is held against all of the
    /// last one. Absent for all time.
    pub previous: Option<Totals>,
    /// What each of `bars` is: `day`, `month` or `year`.
    pub bar: &'static str,
    /// Plays over the window, oldest first, empty ones included, up to today.
    pub bars: Vec<Bar>,
    pub artists: Ranked,
    pub albums: Ranked,
    pub tracks: Ranked,
    /// Different genres played.
    pub genre_total: i64,
    /// The five most played.
    pub genres: Vec<Named>,
    /// Artists with more plays than in the stretch before, by how many more.
    /// Only artists with at least 5 plays in one of the two. Empty for all
    /// time.
    pub rising: Vec<Trend>,
    /// Artists with fewer, by how many fewer.
    pub falling: Vec<Trend>,
    /// Who moved up most in the all-time ranking.
    pub climbers: Climbers,
    pub rhythm: Rhythm,
    pub fresh: Fresh,
    pub library: Library,
    pub closer: Closer,
}

#[derive(Debug, PartialEq, Serialize, ToSchema)]
#[schema(as = StatisticsBar)]
pub struct Bar {
    /// `YYYY-MM-DD`, `YYYY-MM` or `YYYY`, as `bar` says.
    pub key: String,
    pub plays: i64,
    /// Plays in the matching day or month of the stretch before.
    pub previous: Option<i64>,
}

/// The same chart ranked both ways: the top five by hours are not the top
/// five by plays in another order.
#[derive(Debug, Serialize, ToSchema)]
#[schema(as = StatisticsRanked)]
pub struct Ranked {
    pub by_plays: Vec<Played>,
    pub by_hours: Vec<Played>,
}

#[derive(Debug, Serialize, ToSchema)]
#[schema(as = StatisticsTrend)]
pub struct Trend {
    #[serde(flatten)]
    pub item: Item,
    pub plays: i64,
    pub previous: i64,
    /// A whole percentage of `previous`; absent when there was nothing before.
    pub change_pct: Option<i64>,
}

#[derive(Debug, Serialize, ToSchema)]
#[schema(as = StatisticsRhythm)]
pub struct Rhythm {
    /// Plays per calendar day, one decimal place, days without any included.
    pub per_day: f64,
    pub busiest_day: Option<DayPlays>,
    /// By your week start; a week the window cuts counts its part.
    pub busiest_week: Option<BusiestWeek>,
    pub longest_streak: Option<Streak>,
    /// Over the whole history. A run that ended yesterday still counts.
    pub current_streak: Option<Streak>,
    /// 0 to 23, the hour with the most plays. Absent without a play.
    pub peak_hour: Option<i64>,
    pub peak_hour_plays: i64,
}

#[derive(Debug, Serialize, ToSchema)]
#[schema(as = StatisticsFresh)]
pub struct Fresh {
    /// Of the window's plays, those of a track played before, at any time.
    pub repeats: i64,
    /// Tracks played for the first time ever.
    pub first_plays: i64,
    /// Artists heard for the first time ever.
    pub new_artists: i64,
    /// Of `new_artists`, those played on a second day.
    pub went_back: i64,
}

#[derive(Debug, Serialize, ToSchema)]
#[schema(as = StatisticsLibrary)]
pub struct Library {
    /// The very first listen, unix seconds. All time, not ranged.
    pub first_listen: Option<i64>,
    /// Loved tracks, albums and artists. All time, not ranged.
    pub loves: i64,
    /// Skips, which no other figure counts.
    pub skipped: i64,
    /// Listens whose format is known.
    pub format_known: i64,
    /// Of `format_known`, lossless or DSD.
    pub lossless: i64,
    pub longest: Option<Length>,
    /// Leaving out anything under 30 seconds.
    pub shortest: Option<Length>,
}

#[derive(Debug, Serialize, ToSchema)]
#[schema(as = StatisticsLength)]
pub struct Length {
    #[serde(flatten)]
    pub track: Item,
    pub seconds: i64,
}

/// One fact from each of the other tabs.
#[derive(Debug, Serialize, ToSchema)]
#[schema(as = StatisticsCloser)]
pub struct Closer {
    /// The first-time artist played most.
    pub biggest_new: Option<Played>,
    /// The latest artist back after a year or more.
    pub back: Option<Back>,
    /// The latest round-number play.
    pub milestone: Option<Reached>,
    /// The era with the most plays, of those with a release year.
    pub era: Option<EraShare>,
}

#[derive(Debug, Serialize, ToSchema)]
#[schema(as = StatisticsEraShare)]
pub struct EraShare {
    /// `2010s`, or `Before 1980`.
    pub name: String,
    /// A whole percentage of the plays with a release year.
    pub pct: i64,
}

fn days(listens: &[Listen]) -> Days {
    let mut days = Days::new();
    for run in discovery::runs(listens, |l| l.day) {
        days.insert(date(run[0].day), run.len() as i64);
    }
    days
}

/// The window drawn as bars. `last` is its last local day so far.
fn bars(h: &History, w: &Window, last: i32) -> (&'static str, Vec<Bar>) {
    let inside = h.within(w);
    let day = |t: i64| crate::analytics::local(t, h.tz).num_days_from_ce();
    let month = |day: i32| {
        let d = date(day);
        d.year() * 12 + d.month0() as i32
    };
    let Some(start) = w.start else {
        let Some(first) = h.listens.first() else { return ("year", Vec::new()) };
        let of = |l: &Listen| l.month.div_euclid(12);
        let mut n = vec![0i64; (month(last).div_euclid(12) - of(first) + 1).max(1) as usize];
        inside.iter().for_each(|l| n[(of(l) - of(first)) as usize] += 1);
        let bar = |(i, plays): (usize, i64)| Bar {
            key: format!("{:04}", of(first) + i as i32),
            plays,
            previous: None,
        };
        return ("year", n.into_iter().enumerate().map(bar).collect());
    };
    let before = w.previous.map_or(&[][..], |(a, b)| h.between(Some(a), Some(b)));
    let (unit, at, from, was_from, len): (_, fn(&Listen) -> i32, i32, i32, i32) =
        if w.before.is_some_and(|b| b - start > 40 * 86_400) {
            // A whole year, so the year before shows its later months too.
            let from = month(day(start));
            ("month", |l| l.month, from, from - 12, 12)
        } else {
            let was = w.previous.map_or(start, |p| p.0);
            ("day", |l| l.day, day(start), day(was), last - day(start) + 1)
        };
    let count = |listens: &[Listen], from: i32| {
        let mut n = vec![0i64; len.max(0) as usize];
        for l in listens {
            if let Some(n) = usize::try_from(at(l) - from).ok().and_then(|i| n.get_mut(i)) {
                *n += 1;
            }
        }
        n
    };
    let (now, was) = (count(inside, from), count(before, was_from));
    let bar = |(i, (plays, previous)): (usize, (i64, i64))| Bar {
        key: if unit == "month" { iso_month(from + i as i32) } else { iso(from + i as i32) },
        plays,
        previous: Some(previous),
    };
    (unit, now.into_iter().zip(was).enumerate().map(bar).collect())
}

fn ranked(h: &History, t: &Tally, kind: Kind) -> Ranked {
    let by = |of: fn(&(i64, i64)) -> i64| {
        top_by(t.of(kind).iter().enumerate().map(|(i, p)| (i as u32, of(p))), TOP)
            .into_iter()
            .map(|(i, _)| h.played(kind, i, t.of(kind)[i as usize]))
            .collect()
    };
    Ranked { by_plays: by(|p| p.0), by_hours: by(|p| p.1) }
}

fn trends(h: &History, now: &Tally, was: &Tally) -> (Vec<Trend>, Vec<Trend>) {
    let pairs = || now.artists.iter().zip(&was.artists).map(|(a, b)| (a.0, b.0)).enumerate();
    let side = |sign: i64| {
        let moved = pairs().filter(|(_, (a, b))| *a.max(b) >= TREND_FLOOR);
        top_by(moved.map(|(i, (a, b))| (i as u32, (a - b) * sign)), TOP)
            .into_iter()
            .map(|(i, _)| {
                let (plays, previous) = (now.artists[i as usize].0, was.artists[i as usize].0);
                Trend {
                    item: h.artists[i as usize].clone(),
                    plays,
                    previous,
                    change_pct: (previous > 0).then(|| eras::pct(plays - previous, previous)),
                }
            })
            .collect()
    };
    (side(1), side(-1))
}

pub fn overview(h: &History, w: &Window, extras: &WindowExtras) -> Overview {
    let inside = h.within(w);
    let tally = h.tally(inside);
    let firsts = h.firsts();
    let was = w.previous.map(|(a, b)| h.tally(h.between(Some(a), Some(b))));
    let day = |t: i64| crate::analytics::local(t, h.tz).num_days_from_ce();
    let last = w.before.map_or(h.today(), |b| day(b - 1).min(h.today()));

    let new = |v: &[i64], i: usize| w.start.is_none_or(|s| v[i] >= s);
    let first_plays =
        tally.tracks.iter().enumerate().filter(|(i, p)| p.0 > 0 && new(&firsts.tracks, *i)).count()
            as i64;
    let stuck = discovery::stuck(h, w, &firsts, &tally);
    let biggest = top_by(
        tally
            .artists
            .iter()
            .enumerate()
            .filter(|(i, _)| new(&firsts.artists, *i))
            .map(|(i, p)| (i as u32, p.0)),
        1,
    );

    let played = days(inside);
    let everything = days(&h.listens);
    let mut hour = [0i64; 24];
    inside.iter().for_each(|l| hour[l.hour as usize] += 1);
    // The earliest of equal hours.
    let peak = (0..24).rev().max_by_key(|&i| hour[i]).filter(|&i| hour[i] > 0);
    // From the first listen when the window opens before it: a history that
    // began in November has no January to average over.
    let from = h.listens.first().map_or(last, |l| w.start.map_or(l.day, |s| day(s).max(l.day)));
    let span = (last - from + 1).max(1) as f64;

    let length = |l: &Listen| Length { track: h.tracks[l.track as usize].clone(), seconds: l.secs };
    let long_enough = || inside.iter().filter(|l| l.secs >= SHORTEST_SECS);

    let eras = eras::eras(h, w, &Releases::new());
    let genres = sound::genre_counts(h, inside);
    let (bar, bars) = bars(h, w, last);
    let (rising, falling) = was.as_ref().map(|was| trends(h, &tally, was)).unwrap_or_default();

    Overview {
        totals: tally.totals(),
        previous: was.as_ref().map(Tally::totals),
        bar,
        bars,
        artists: ranked(h, &tally, Kind::Artist),
        albums: ranked(h, &tally, Kind::Album),
        tracks: ranked(h, &tally, Kind::Track),
        genre_total: genres.len() as i64,
        genres: sound::named(h, &genres[..genres.len().min(TOP)]),
        rising,
        falling,
        climbers: climbers(h, w),
        rhythm: Rhythm {
            per_day: (tally.plays as f64 / span * 10.0).round() / 10.0,
            busiest_day: played
                .iter()
                .max_by_key(|&(d, n)| (*n, *d))
                .map(|(&day, &plays)| DayPlays { day, plays }),
            busiest_week: rhythm::busiest_week(&played, h.week_start),
            longest_streak: rhythm::longest_streak(&played),
            current_streak: rhythm::current_streak(&everything, date(h.today())),
            peak_hour: peak.map(|i| i as i64),
            peak_hour_plays: peak.map_or(0, |i| hour[i]),
        },
        fresh: Fresh {
            repeats: tally.plays - first_plays,
            first_plays,
            new_artists: stuck.new,
            went_back: stuck.again,
        },
        library: Library {
            first_listen: h.listens.first().map(|l| l.ts),
            loves: extras.loves,
            skipped: extras.skipped,
            format_known: extras.format_known,
            lossless: extras.lossless,
            longest: long_enough().max_by_key(|l| (l.secs, l.ts)).map(length),
            shortest: long_enough().min_by_key(|l| (l.secs, std::cmp::Reverse(l.ts))).map(length),
        },
        closer: Closer {
            biggest_new: biggest
                .first()
                .map(|&(a, _)| h.played(Kind::Artist, a, tally.artists[a as usize])),
            back: returning::back(h, w, Kind::Artist, 1).pop(),
            milestone: calendar::milestones(h).first().and_then(|m| m.reached.first().cloned()),
            era: eras
                .eras
                .iter()
                .max_by_key(|e| e.plays)
                .map(|e| EraShare { name: e.name.clone(), pct: e.pct }),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use super::*;

    fn over(h: &History, range: &str, now: i64) -> Overview {
        overview(h, &window(range, now), &WindowExtras::default())
    }

    #[test]
    fn a_running_year_is_held_against_the_whole_one_before() {
        // Ten plays in December 2025, six this January, two of them new.
        let mut rows: Vec<StatRow> =
            (0..10).map(|i| row(T0 - 20 * DAY + i, "Then", "x", Some("R"))).collect();
        rows.extend((0..6).map(|i| row(T0 + i, if i < 4 { "Then" } else { "New" }, "x", None)));
        let h = history(rows, T0 + DAY);
        let o = over(&h, "this_year", T0 + DAY);
        assert_eq!((o.totals.plays, o.previous.as_ref().unwrap().plays), (6, 10));
        assert_eq!((o.bar, o.bars.len()), ("month", 12));
        assert_eq!((o.bars[0].plays, o.bars[0].previous), (6, Some(0)));
        assert_eq!((o.bars[11].plays, o.bars[11].previous), (0, Some(10)));
        assert_eq!(o.falling[0].change_pct, Some(-60));
        assert!(o.rising.is_empty(), "two plays are no trend");
        assert_eq!((o.fresh.repeats, o.fresh.first_plays, o.fresh.new_artists), (5, 1, 1));
        assert_eq!(o.closer.biggest_new.unwrap().item.name, "New");
        // Six plays over the six days of January so far.
        assert_eq!(o.rhythm.per_day, 1.0);
        assert_eq!((o.rhythm.peak_hour, o.rhythm.peak_hour_plays), (Some(12), 6));
        assert_eq!(o.rhythm.current_streak.unwrap().days, 1);
    }

    #[test]
    fn all_time_has_years_and_nothing_before_it() {
        let h =
            history(vec![row(T0 - 400 * DAY, "A", "x", None), row(T0, "A", "x", None)], T0 + DAY);
        let o = over(&h, "all", T0 + DAY);
        assert!(o.previous.is_none() && o.rising.is_empty());
        let keys: Vec<_> = o.bars.iter().map(|b| (b.key.as_str(), b.plays)).collect();
        assert_eq!(keys, [("2024", 1), ("2025", 0), ("2026", 1)]);
        assert_eq!(o.fresh.first_plays, 1);
    }

    #[test]
    fn a_month_is_drawn_by_day_up_to_today() {
        let h = history(
            vec![row(T0 - 31 * DAY, "A", "x", None), row(T0, "A", "x", None)],
            T0 + 2 * DAY,
        );
        let o = over(&h, "2026-01", T0 + 2 * DAY);
        assert_eq!((o.bar, o.bars.len()), ("day", 7));
        // 5 January against 5 December.
        assert_eq!((o.bars[4].plays, o.bars[4].previous), (1, Some(1)));
        // A finished month is drawn whole.
        assert_eq!(over(&h, "2025-12", T0 + 2 * DAY).bars.len(), 31);
        let empty = over(&history(vec![], T0), "all", T0);
        assert!(empty.bars.is_empty() && empty.rhythm.peak_hour.is_none());
    }

    #[test]
    fn hours_rank_apart_from_plays() {
        let mut long = row(T0, "Long", "symphony", None);
        long.duration = Some(4_000);
        let h = history(
            vec![long, row(T0 + 1, "Short", "a", None), row(T0 + 2, "Short", "b", None)],
            T0 + 3,
        );
        let o = over(&h, "all", T0 + 3);
        assert_eq!(o.artists.by_plays[0].item.name, "Short");
        assert_eq!(o.artists.by_hours[0].item.name, "Long");
        assert_eq!(o.library.longest.unwrap().seconds, 4_000);
        assert_eq!(o.library.shortest.unwrap().track.name, "b", "the latest of equals");
    }
}
