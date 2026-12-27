//! What is come back to: every year, after a year away, in waves.

use super::*;
use std::collections::HashSet;

/// A year with fewer plays than this is left out of the year-by-year grid:
/// nobody was missed in a year that was barely recorded.
pub const YEAR_FLOOR: usize = 100;
/// Away this many days before coming back is worth a mention.
pub const AWAY_DAYS: i32 = 365;
const WAVES: usize = 6;
const PEAKS: usize = 3;

#[derive(Debug, Serialize, ToSchema)]
#[schema(as = StatisticsReturning)]
pub struct Returning {
    /// The years counted below, oldest first: those with at least 100 plays.
    /// Whatever the window, as are the three grids.
    pub years: Vec<i32>,
    /// The years left out, with how many plays each has.
    pub thin_years: Vec<YearPlays>,
    pub artists: EveryYear,
    pub albums: EveryYear,
    pub tracks: EveryYear,
    /// Heard in the window for the first time in a year or more, the newest
    /// return first.
    pub back_artists: Vec<Back>,
    pub back_albums: Vec<Back>,
    pub back_tracks: Vec<Back>,
    /// Each year's six most-played artists, month by month, oldest first.
    /// Every year with a listen, whatever the window.
    pub waves: Vec<YearWaves>,
    /// The most plays of one artist in any seven days in a row.
    pub peak_artists: Vec<Peak>,
    pub peak_albums: Vec<Peak>,
    pub peak_tracks: Vec<Peak>,
    /// Weeks in the window, by your week start.
    pub weeks: i64,
    /// Heard in the most of those weeks.
    pub regulars: Vec<Counted>,
    /// The artists with the most different tracks played.
    pub deep: Vec<Counted>,
    /// Artists with one song in your whole history, by its plays.
    pub one_hit: Vec<OneHit>,
}

#[derive(Debug, PartialEq, Serialize, ToSchema)]
#[schema(as = StatisticsYearPlays)]
pub struct YearPlays {
    pub year: i32,
    pub plays: i64,
}

#[derive(Debug, Default, Serialize, ToSchema)]
#[schema(as = StatisticsEveryYear)]
pub struct EveryYear {
    /// How many were played in every counted year.
    pub all_total: i64,
    /// The most played of them, at most 12. Empty with a single year.
    pub all: Vec<AcrossYears>,
    /// The most played of those that missed exactly one, at most 6. Empty
    /// under three years: whoever is on a list was there in two.
    pub missed_one: Vec<AcrossYears>,
    /// Exactly two, the same way. Empty under four years.
    pub missed_two: Vec<AcrossYears>,
    /// Exactly three. Empty under five years.
    pub missed_three: Vec<AcrossYears>,
}

#[derive(Debug, Serialize, ToSchema)]
#[schema(as = StatisticsAcrossYears)]
pub struct AcrossYears {
    #[serde(flatten)]
    pub item: Item,
    /// Plays in each counted year, in the order of `years`.
    pub by_year: Vec<i64>,
    /// The sum of `by_year`.
    pub plays: i64,
}

#[derive(Debug, Serialize, ToSchema)]
#[schema(as = StatisticsBack)]
pub struct Back {
    #[serde(flatten)]
    pub item: Item,
    /// The last play before the gap, unix seconds.
    pub left: i64,
    /// The play that ended it, unix seconds.
    pub returned: i64,
    pub days: i64,
    /// The track an artist came back with.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub with_track: Option<Item>,
}

#[derive(Debug, Serialize, ToSchema)]
#[schema(as = StatisticsYearWaves)]
pub struct YearWaves {
    pub year: i32,
    pub artists: Vec<YearWave>,
}

#[derive(Debug, Serialize, ToSchema)]
#[schema(as = StatisticsYearWave)]
pub struct YearWave {
    #[serde(flatten)]
    pub played: Played,
    /// Plays in each month, January first.
    pub months: Vec<i64>,
}

#[derive(Debug, Serialize, ToSchema)]
#[schema(as = StatisticsPeak)]
pub struct Peak {
    #[serde(flatten)]
    pub item: Item,
    pub plays: i64,
    /// The first and last of the seven days, `YYYY-MM-DD`.
    pub from: String,
    pub to: String,
}

/// An item and a count that is not its plays; the list says of what.
#[derive(Debug, Serialize, ToSchema)]
#[schema(as = StatisticsCounted)]
pub struct Counted {
    #[serde(flatten)]
    pub item: Item,
    pub count: i64,
}

#[derive(Debug, Serialize, ToSchema)]
#[schema(as = StatisticsOneHit)]
pub struct OneHit {
    #[serde(flatten)]
    pub played: Played,
    /// The song.
    pub track: Item,
}

/// Coming back after `AWAY_DAYS` or more, the latest return of each inside
/// the window, newest first.
pub(super) fn back(h: &History, w: &Window, kind: Kind, limit: usize) -> Vec<Back> {
    // Per item: its last listen so far, and the latest return.
    let mut last: Vec<u32> = vec![NONE; h.items(kind).len()];
    let mut found: HashMap<u32, (usize, usize)> = HashMap::new();
    for (i, l) in h.listens.iter().enumerate() {
        if w.before.is_some_and(|b| l.ts >= b) {
            break;
        }
        for &id in h.of(kind, l) {
            let before = std::mem::replace(&mut last[id as usize], i as u32);
            if before != NONE
                && l.day - h.listens[before as usize].day >= AWAY_DAYS
                && w.start.is_none_or(|s| l.ts >= s)
            {
                found.insert(id, (before as usize, i));
            }
        }
    }
    let mut found: Vec<(u32, (usize, usize))> = found.into_iter().collect();
    // Two credited on the same listen came back together: the index breaks the tie.
    found.sort_unstable_by_key(|(id, (_, i))| (std::cmp::Reverse(*i), *id));
    found.truncate(limit);
    found
        .into_iter()
        .map(|(id, (left, returned))| {
            let (left, returned) = (&h.listens[left], &h.listens[returned]);
            Back {
                item: h.items(kind)[id as usize].clone(),
                left: left.ts,
                returned: returned.ts,
                days: (returned.day - left.day) as i64,
                with_track: (kind == Kind::Artist)
                    .then(|| h.tracks[returned.track as usize].clone()),
            }
        })
        .collect()
}

/// `(year, its listens)`, oldest first.
pub(super) fn by_year(h: &History) -> Vec<(i32, &[Listen])> {
    discovery::runs(&h.listens, |l| l.month.div_euclid(12))
        .map(|l| (l[0].month.div_euclid(12), l))
        .collect()
}

fn every_year(h: &History, years: &[(i32, &[Listen])], kind: Kind) -> EveryYear {
    if years.len() < 2 {
        return EveryYear::default();
    }
    let mut grid = vec![vec![0i64; years.len()]; h.items(kind).len()];
    for (y, (_, listens)) in years.iter().enumerate() {
        for l in *listens {
            for &id in h.of(kind, l) {
                grid[id as usize][y] += 1;
            }
        }
    }
    let row = |id: u32| {
        let by_year = grid[id as usize].clone();
        AcrossYears {
            item: h.items(kind)[id as usize].clone(),
            plays: by_year.iter().sum(),
            by_year,
        }
    };
    let pick = |missing: usize, n: usize| {
        let rows = grid.iter().enumerate();
        let some = rows.filter(|(_, r)| r.iter().filter(|p| **p == 0).count() == missing);
        top_by(some.map(|(i, r)| (i as u32, r.iter().sum())), n)
    };
    // One year on its own is no habit, whatever it missed.
    let missed = |k: usize| -> Vec<AcrossYears> {
        let n = if years.len() < k + 2 { 0 } else { 6 };
        pick(k, n).iter().map(|(i, _)| row(*i)).collect()
    };
    let all = pick(0, usize::MAX);
    EveryYear {
        all_total: all.len() as i64,
        all: all.iter().take(12).map(|(i, _)| row(*i)).collect(),
        missed_one: missed(1),
        missed_two: missed(2),
        missed_three: missed(3),
    }
}

fn peaks(h: &History, listens: &[Listen], kind: Kind) -> Vec<Peak> {
    let mut days: Vec<Vec<(i32, i64)>> = vec![Vec::new(); h.items(kind).len()];
    for l in listens {
        for &id in h.of(kind, l) {
            let d = &mut days[id as usize];
            match d.last_mut() {
                Some((day, n)) if *day == l.day => *n += 1,
                _ => d.push((l.day, 1)),
            }
        }
    }
    // The best seven days of each always start on a day it was played.
    let best = |days: &[(i32, i64)]| {
        let (mut sum, mut end, mut best) = (0, 0, (0, 0));
        for (i, &(from, n)) in days.iter().enumerate() {
            while end < days.len() && days[end].0 < from + 7 {
                sum += days[end].1;
                end += 1;
            }
            if sum > best.0 {
                best = (sum, from);
            }
            sum -= n;
            debug_assert!(end > i);
        }
        best
    };
    let best: Vec<(i64, i32)> = days.iter().map(|d| best(d)).collect();
    top_by(best.iter().enumerate().map(|(i, b)| (i as u32, b.0)), PEAKS)
        .into_iter()
        .map(|(id, plays)| {
            let from = best[id as usize].1;
            Peak {
                item: h.items(kind)[id as usize].clone(),
                plays,
                from: iso(from),
                to: iso((from + 6).min(h.today().max(from))),
            }
        })
        .collect()
}

pub fn returning(h: &History, w: &Window) -> Returning {
    let all_years = by_year(h);
    let (years, thin): (Vec<_>, Vec<_>) =
        all_years.iter().copied().partition(|(_, l)| l.len() >= YEAR_FLOOR);

    let waves = all_years
        .iter()
        .map(|(year, listens)| {
            let t = h.tally(listens);
            let top = top_by(t.artists.iter().enumerate().map(|(i, p)| (i as u32, p.0)), WAVES);
            let mut months = vec![vec![0i64; 12]; top.len()];
            for l in *listens {
                for a in h.credits(l) {
                    if let Some(i) = top.iter().position(|(t, _)| t == a) {
                        months[i][l.month.rem_euclid(12) as usize] += 1;
                    }
                }
            }
            YearWaves {
                year: *year,
                artists: top
                    .iter()
                    .zip(months)
                    .map(|((a, _), months)| YearWave {
                        played: h.played(Kind::Artist, *a, t.artists[*a as usize]),
                        months,
                    })
                    .collect(),
            }
        })
        .collect();

    let inside = h.within(w);
    let week = |day: i32| (day - h.week_start as i32).div_euclid(7);
    let mut weeks: Vec<(i32, i64)> = vec![(i32::MIN, 0); h.artists.len()];
    let mut played: Vec<HashSet<u32>> = vec![HashSet::new(); h.artists.len()];
    for l in inside {
        for &a in h.credits(l) {
            let e = &mut weeks[a as usize];
            if e.0 != week(l.day) {
                *e = (week(l.day), e.1 + 1);
            }
            played[a as usize].insert(l.track);
        }
    }
    let counted = |v: Vec<(u32, i64)>| {
        v.into_iter()
            .map(|(a, count)| Counted { item: h.artists[a as usize].clone(), count })
            .collect()
    };
    let span = match (inside.first(), inside.last()) {
        (Some(a), Some(b)) => {
            let last = if w.before.is_some_and(|b| b <= h.now) { b.day } else { h.today() };
            (week(last.max(b.day)) - week(a.day) + 1) as i64
        }
        _ => 0,
    };

    // One song ever, not one song in the window: a favourite played once this
    // week is no one-hit wonder. The song has to be theirs, too, or every
    // guest singer would be one.
    let mut only: Vec<u32> = vec![NONE; h.artists.len()];
    let mut several = vec![false; h.artists.len()];
    for l in &h.listens {
        for (i, &a) in h.credits(l).iter().enumerate() {
            let one = &mut only[a as usize];
            if i > 0 || (*one != NONE && *one != l.track) {
                several[a as usize] = true;
            }
            *one = l.track;
        }
    }
    let tally = h.tally(inside);
    let one_hit = top_by(
        tally
            .artists
            .iter()
            .enumerate()
            .filter(|(i, _)| !several[*i])
            .map(|(i, p)| (i as u32, p.0)),
        8,
    )
    .into_iter()
    .filter(|(_, plays)| *plays > 1)
    .map(|(a, _)| OneHit {
        played: h.played(Kind::Artist, a, tally.artists[a as usize]),
        track: h.tracks[only[a as usize] as usize].clone(),
    })
    .collect();

    Returning {
        artists: every_year(h, &years, Kind::Artist),
        albums: every_year(h, &years, Kind::Album),
        tracks: every_year(h, &years, Kind::Track),
        years: years.iter().map(|y| y.0).collect(),
        thin_years: thin
            .iter()
            .map(|(year, l)| YearPlays { year: *year, plays: l.len() as i64 })
            .collect(),
        back_artists: back(h, w, Kind::Artist, 12),
        back_albums: back(h, w, Kind::Album, 12),
        back_tracks: back(h, w, Kind::Track, 12),
        waves,
        peak_artists: peaks(h, inside, Kind::Artist),
        peak_albums: peaks(h, inside, Kind::Album),
        peak_tracks: peaks(h, inside, Kind::Track),
        weeks: span,
        regulars: counted(top_by(weeks.iter().enumerate().map(|(i, x)| (i as u32, x.1)), 8)),
        deep: counted(top_by(
            played.iter().enumerate().map(|(i, t)| (i as u32, t.len() as i64)),
            8,
        )),
        one_hit,
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use super::*;

    fn names<'a>(v: impl IntoIterator<Item = &'a Item>) -> Vec<String> {
        v.into_iter().map(|i| i.name.clone()).collect()
    }

    #[test]
    fn a_year_barely_recorded_is_left_out_rather_than_missed() {
        // T0 is January 2026. Three full years, and four plays in 2022.
        let mut rows = Vec::new();
        for y in (0..3).rev() {
            for i in 0..100 {
                let artist = if y == 1 || i % 2 == 0 { "Always" } else { "Gap" };
                rows.push(row(T0 - y * 366 * DAY + i, artist, "t", Some("R")));
            }
        }
        for i in 0..4 {
            rows.insert(0, row(T0 - 1200 * DAY - i, "Early", "e", None));
        }
        let r = returning(&history(rows, T0 + DAY), &window("all", T0 + DAY));
        assert_eq!(r.years, [2024, 2025, 2026]);
        assert_eq!(r.thin_years, [YearPlays { year: 2022, plays: 4 }]);
        assert_eq!(names(r.artists.all.iter().map(|a| &a.item)), ["Always"]);
        assert_eq!(r.artists.all[0].by_year, [50, 100, 50]);
        assert_eq!(names(r.artists.missed_one.iter().map(|a| &a.item)), ["Gap"]);
    }

    #[test]
    fn a_missed_list_needs_two_years_that_were_not() {
        // By how many of the latest years each one was played in.
        let years = |n: i64| {
            let mut rows = Vec::new();
            for y in (0..n).rev() {
                for i in 0..100 {
                    let artist = ["One", "Two", "Three", "Four", "Five"][(i % 5) as usize];
                    let artist = if i % 5 >= y { artist } else { "Five" };
                    rows.push(row(T0 - y * 366 * DAY + i, artist, "t", None));
                }
            }
            returning(&history(rows, T0 + DAY), &window("all", T0 + DAY)).artists
        };
        let of = |v: &[AcrossYears]| names(v.iter().map(|a| &a.item));
        let five = years(5);
        assert_eq!(of(&five.all), ["Five"]);
        assert_eq!(of(&five.missed_one), ["Four"]);
        assert_eq!(of(&five.missed_two), ["Three"]);
        assert_eq!(of(&five.missed_three), ["Two"], "and nobody lists One, there for a year");
        assert_eq!(five.missed_three[0].by_year, [0, 0, 0, 20, 20]);
        let four = years(4);
        assert_eq!(of(&four.missed_two), ["Two"]);
        assert!(four.missed_three.is_empty());
    }

    #[test]
    fn back_after_a_year_not_a_day_less() {
        let h = history(
            vec![
                row(T0 - 800 * DAY, "Long", "old", None),
                row(T0 - 364 * DAY, "Short", "s", None),
                row(T0, "Long", "new", None),
                row(T0 + 1, "Short", "s", None),
                row(T0 + 2, "Long", "newer", None),
            ],
            T0 + DAY,
        );
        let r = returning(&h, &window("this_year", T0 + DAY));
        assert_eq!(names(r.back_artists.iter().map(|b| &b.item)), ["Long"]);
        assert_eq!(r.back_artists[0].days, 800);
        assert_eq!(r.back_artists[0].with_track.as_ref().unwrap().name, "new");
        assert!(r.back_tracks.is_empty(), "the song itself had never been played");
        // The return was this year, so last year has none.
        assert!(returning(&h, &window("2025", T0 + DAY)).back_artists.is_empty());
    }

    #[test]
    fn a_peak_is_any_seven_days_in_a_row() {
        // Wednesday to the next Tuesday beats either calendar week.
        let mut rows = Vec::new();
        for d in [2i64, 3, 8] {
            rows.extend((0..5).map(|i| row(T0 + d * DAY + i, "A", "x", Some("R"))));
        }
        rows.push(row(T0 + 9 * DAY, "A", "x", Some("R")));
        let r = returning(&history(rows, T0 + 30 * DAY), &window("all", T0 + 30 * DAY));
        let p = &r.peak_artists[0];
        assert_eq!((p.plays, p.from.as_str(), p.to.as_str()), (15, "2026-01-07", "2026-01-13"));
        assert_eq!(r.peak_tracks[0].plays, 15);
    }

    #[test]
    fn regulars_count_weeks_and_one_hits_need_one_song_ever() {
        let mut guest = row(T0 + 3, "Star", "duet", None);
        guest.artist_credit = Some("Star; Guest".into());
        let h = history(
            vec![
                row(T0 - 30 * DAY, "Star", "early", None),
                row(T0, "Star", "a", None),
                row(T0 + 1, "Once", "o", None),
                row(T0 + 2, "Once", "o", None),
                guest.clone(),
                StatRow { timestamp: T0 + 4, ..guest },
                row(T0 + 7 * DAY, "Star", "a", None),
                row(T0 + 7 * DAY + 1, "Star", "a", None),
            ],
            T0 + 15 * DAY,
        );
        let r = returning(&h, &window("this_year", T0 + 15 * DAY));
        assert_eq!(r.weeks, 3, "two with a listen and the one running now");
        assert_eq!((r.regulars[0].item.name.as_str(), r.regulars[0].count), ("Star", 2));
        assert_eq!((r.deep[0].item.name.as_str(), r.deep[0].count), ("Star", 2));
        assert_eq!(names(r.one_hit.iter().map(|o| &o.played.item)), ["Once"]);
        assert_eq!(r.one_hit[0].track.name, "o");
    }
}
