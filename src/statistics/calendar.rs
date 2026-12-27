//! When: every day, the round-number plays, one day on its own, the hours of
//! the week.

use super::*;

#[derive(Debug, Serialize, ToSchema)]
#[schema(as = StatisticsCalendar)]
pub struct Calendar {
    /// The day of the first listen, `YYYY-MM-DD`. Absent without one.
    pub first_day: Option<String>,
    /// Plays on every day from `first_day` to today, whatever the window.
    pub daily: Vec<i64>,
    /// The plays that made round numbers, at two spacings. Empty when the
    /// history was too long to read whole (see `/api/v1/stats/tape`): the
    /// count would start in the middle.
    pub milestones: Vec<Milestones>,
    /// The window's plays by hour: seven rows of 24, Monday first.
    pub hours: Vec<Vec<i64>>,
}

#[derive(Debug, Serialize, ToSchema)]
#[schema(as = StatisticsMilestones)]
pub struct Milestones {
    /// Every this many plays.
    pub every: i64,
    /// The next one, and the plays left to it.
    pub next: i64,
    pub to_go: i64,
    /// Newest first, at most 12.
    pub reached: Vec<Reached>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
#[schema(as = StatisticsReached)]
pub struct Reached {
    /// Which play it was.
    pub play: i64,
    /// The track it was.
    #[serde(flatten)]
    pub track: Item,
    /// Unix seconds.
    pub at: i64,
}

/// One day, and the same date in the years before it.
#[derive(Debug, Serialize, ToSchema)]
#[schema(as = StatisticsDay)]
pub struct Day {
    /// `YYYY-MM-DD`.
    pub day: String,
    pub plays: i64,
    /// More plays than any other day.
    pub busiest: bool,
    pub artists: Vec<Played>,
    pub albums: Vec<Played>,
    pub tracks: Vec<Played>,
    /// Every earlier year back to the first listen, the nearest first; years
    /// with nothing played on the date are there with 0 plays.
    pub earlier: Vec<EarlierYear>,
}

#[derive(Debug, Serialize, ToSchema)]
#[schema(as = StatisticsEarlierYear)]
pub struct EarlierYear {
    pub year: i32,
    pub plays: i64,
    /// The two most-played artists of the day, its album and its track.
    pub artists: Vec<Played>,
    pub albums: Vec<Played>,
    pub tracks: Vec<Played>,
}

fn at(h: &History, play: i64) -> Option<Reached> {
    let l = h.listens.get(usize::try_from(play - 1).ok()?)?;
    Some(Reached { play, track: h.tracks[l.track as usize].clone(), at: l.ts })
}

/// Spacings a history of this size has something to say at.
fn spacings(plays: i64) -> [i64; 2] {
    match plays {
        0..=999 => [100, 500],
        1_000..=9_999 => [1_000, 5_000],
        _ => [10_000, 25_000],
    }
}

pub fn milestones(h: &History) -> Vec<Milestones> {
    if h.capped || h.listens.is_empty() {
        return Vec::new();
    }
    let plays = h.listens.len() as i64;
    spacings(plays)
        .into_iter()
        .map(|every| {
            let made = plays / every;
            Milestones {
                every,
                next: (made + 1) * every,
                to_go: (made + 1) * every - plays,
                reached: (1..=made).rev().take(12).filter_map(|n| at(h, n * every)).collect(),
            }
        })
        .collect()
}

pub fn calendar(h: &History, w: &Window) -> Calendar {
    let first = h.listens.first().map(|l| l.day);
    let last = h.listens.last().map_or(0, |l| l.day.max(h.today()));
    let mut daily = vec![0i64; first.map_or(0, |f| (last - f + 1) as usize)];
    for l in &h.listens {
        daily[(l.day - first.unwrap_or(l.day)) as usize] += 1;
    }
    let mut hours = vec![vec![0i64; 24]; 7];
    for l in h.within(w) {
        hours[(l.day - 1).rem_euclid(7) as usize][l.hour as usize] += 1;
    }
    Calendar { first_day: first.map(iso), daily, milestones: milestones(h), hours }
}

/// `None` for a date that isn't one.
pub fn day(h: &History, date: NaiveDate) -> Day {
    let on = |day: i32| {
        let a = h.listens.partition_point(|l| l.day < day);
        let b = h.listens.partition_point(|l| l.day <= day);
        &h.listens[a..b.max(a)]
    };
    let top = |t: &Tally, kind: Kind, n: usize| -> Vec<Played> {
        top_by(t.of(kind).iter().enumerate().map(|(i, p)| (i as u32, p.0)), n)
            .into_iter()
            .map(|(i, _)| h.played(kind, i, t.of(kind)[i as usize]))
            .collect()
    };
    let the_day = date.num_days_from_ce();
    let listens = on(the_day);
    let t = h.tally(listens);
    let most = h.listens.chunk_by(|a, b| a.day == b.day).map(<[Listen]>::len).max().unwrap_or(0);
    let first = h.listens.first().map_or(date.year(), |l| l.month.div_euclid(12));
    Day {
        day: date.to_string(),
        plays: t.plays,
        busiest: !listens.is_empty() && listens.len() == most,
        artists: top(&t, Kind::Artist, 3),
        albums: top(&t, Kind::Album, 3),
        tracks: top(&t, Kind::Track, 3),
        earlier: (first..date.year())
            .rev()
            .map(|year| {
                // 29 February is nothing at all in most years.
                let same = date.with_year(year).map_or(&[][..], |d| on(d.num_days_from_ce()));
                let t = h.tally(same);
                EarlierYear {
                    year,
                    plays: t.plays,
                    artists: top(&t, Kind::Artist, 2),
                    albums: top(&t, Kind::Album, 1),
                    tracks: top(&t, Kind::Track, 1),
                }
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use super::*;

    #[test]
    fn every_day_is_there_and_monday_is_the_first_row() {
        let h =
            history(vec![row(T0, "A", "x", None), row(T0 + 3 * DAY, "A", "x", None)], T0 + 5 * DAY);
        let c = calendar(&h, &window("all", T0 + 5 * DAY));
        assert_eq!(c.first_day.as_deref(), Some("2026-01-05"));
        assert_eq!(c.daily, [1, 0, 0, 1, 0, 0]);
        // T0 is a Monday at noon; three days on is a Thursday.
        assert_eq!((c.hours[0][12], c.hours[3][12]), (1, 1));
        assert!(calendar(&history(vec![], T0), &window("all", T0)).daily.is_empty());
    }

    #[test]
    fn a_milestone_is_the_play_itself() {
        let rows = (0..250).map(|i| row(T0 + i, "A", &format!("t{i}"), None)).collect();
        let m = milestones(&history(rows, T0 + DAY));
        assert_eq!((m[0].every, m[0].next, m[0].to_go), (100, 300, 50));
        assert_eq!(m[0].reached.iter().map(|r| r.play).collect::<Vec<_>>(), [200, 100]);
        assert_eq!(m[0].reached[1].track.name, "t99", "the hundredth, counted from one");
        assert!(m[1].reached.is_empty());
        // Half a history cannot say which play was the ten-thousandth.
        let mut half = history(vec![row(T0, "A", "x", None)], T0);
        half.capped = true;
        assert!(milestones(&half).is_empty());
    }

    #[test]
    fn a_day_with_its_earlier_years() {
        // 5 January 2026, 2025 (nothing) and 2024 (one play).
        let h = history(
            vec![
                row(T0 - 731 * DAY, "Old", "o", None),
                row(T0, "A", "x", Some("R")),
                row(T0 + 1, "A", "y", Some("R")),
            ],
            T0 + DAY,
        );
        let d = day(&h, "2026-01-05".parse().unwrap());
        assert_eq!((d.plays, d.busiest, d.albums[0].plays), (2, true, 2));
        let years: Vec<_> = d.earlier.iter().map(|e| (e.year, e.plays)).collect();
        assert_eq!(years, [(2025, 0), (2024, 1)]);
        let leap = day(&h, "2028-02-29".parse().unwrap());
        assert_eq!(leap.earlier.len(), 4);
        assert!(!leap.busiest);
    }
}
