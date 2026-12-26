//! What was new, and whether it stayed.

use super::*;

/// Months with fewer plays than this are left out of the most curious and the
/// most loyal: ten plays by ten artists is not a curious month.
pub const CURIOUS_FLOOR: i64 = 100;
const FRESH_MONTHS: usize = 4;
const ARRIVED: usize = 12;

#[derive(Debug, Serialize, ToSchema)]
#[schema(as = StatisticsDiscovery)]
pub struct Discovery {
    /// Every year with a listen, newest first, whatever the window.
    pub years: Vec<NewYear>,
    /// Every month from the first listen to now, whatever the window. A month
    /// without a listen has 0 plays.
    pub curiosity: Vec<CuriousMonth>,
    /// The months of at least 100 plays with the most different artists per
    /// 100 listens, most first.
    pub most_curious: Vec<Extreme>,
    /// And with the fewest, fewest first.
    pub most_loyal: Vec<Extreme>,
    /// The months with the most first-time artists. The month of the very
    /// first listen is left out: everything in it was new.
    pub fresh: Vec<FreshMonth>,
    /// What became, within the window, of the artists first heard in it.
    pub stuck: Stuck,
    /// The window's most-played artists, in the order they were first heard.
    pub arrived: Vec<Arrived>,
}

#[derive(Debug, Serialize, ToSchema)]
#[schema(as = StatisticsNewYear)]
pub struct NewYear {
    pub year: i32,
    pub artists: NewOf,
    pub albums: NewOf,
    pub tracks: NewOf,
}

/// How many of a year's artists, albums or tracks were first heard in it.
#[derive(Debug, Serialize, ToSchema)]
#[schema(as = StatisticsNewOf)]
pub struct NewOf {
    pub new: i64,
    /// Of this many played that year.
    pub total: i64,
    /// The new one played most, that year.
    pub top: Option<Played>,
}

#[derive(Debug, PartialEq, Serialize, ToSchema)]
#[schema(as = StatisticsCuriousMonth)]
pub struct CuriousMonth {
    /// `YYYY-MM`.
    pub month: String,
    pub plays: i64,
    /// Different artists played.
    pub artists: i64,
    /// Of `artists`, those never heard before this month.
    pub new: i64,
}

#[derive(Debug, Serialize, ToSchema)]
#[schema(as = StatisticsExtreme)]
pub struct Extreme {
    /// `YYYY-MM`.
    pub month: String,
    /// Different artists per 100 listens, a whole number.
    pub per_hundred: i64,
    /// Who was played most.
    pub mostly: Item,
}

#[derive(Debug, Serialize, ToSchema)]
#[schema(as = StatisticsFreshMonth)]
pub struct FreshMonth {
    /// `YYYY-MM`.
    pub month: String,
    pub new: i64,
    /// The three of them played most, that month.
    pub top: Vec<Played>,
}

#[derive(Debug, Default, PartialEq, Serialize, ToSchema)]
#[schema(as = StatisticsStuck)]
pub struct Stuck {
    /// Artists first heard in the window.
    pub new: i64,
    /// Of them, played on a second day.
    pub again: i64,
    pub ten_plays: i64,
    pub fifty_plays: i64,
    pub hundred_plays: i64,
}

#[derive(Debug, Serialize, ToSchema)]
#[schema(as = StatisticsArrived)]
pub struct Arrived {
    #[serde(flatten)]
    pub played: Played,
    /// The very first listen, unix seconds.
    pub first: i64,
}

/// `listens` cut wherever `key` changes, in order.
pub(super) fn runs<K: PartialEq>(
    listens: &[Listen],
    key: impl Fn(&Listen) -> K,
) -> impl Iterator<Item = &[Listen]> {
    listens.chunk_by(move |a, b| key(a) == key(b))
}

pub(super) fn stuck(h: &History, w: &Window, firsts: &Firsts, tally: &Tally) -> Stuck {
    let mut day = vec![0i32; h.artists.len()];
    let mut again = vec![false; h.artists.len()];
    for l in h.within(w) {
        for &a in h.credits(l) {
            let d = &mut day[a as usize];
            if *d == 0 {
                *d = l.day;
            } else if *d != l.day {
                again[a as usize] = true;
            }
        }
    }
    let mut s = Stuck::default();
    for (a, &(plays, _)) in tally.artists.iter().enumerate() {
        if plays == 0 || w.start.is_some_and(|t| firsts.artists[a] < t) {
            continue;
        }
        s.new += 1;
        s.again += again[a] as i64;
        s.ten_plays += (plays >= 10) as i64;
        s.fifty_plays += (plays >= 50) as i64;
        s.hundred_plays += (plays >= 100) as i64;
    }
    s
}

pub fn discovery(h: &History, w: &Window) -> Discovery {
    let firsts = h.firsts();
    let year_of = |l: &Listen| l.month.div_euclid(12);

    let mut years: Vec<NewYear> = runs(&h.listens, year_of)
        .map(|listens| {
            let since = listens[0].ts;
            let t = h.tally(listens);
            let of = |kind: Kind| {
                // First heard at or after the year's own first listen is first
                // heard this year.
                let new = |i: usize| firsts.of(kind)[i] >= since;
                let played = t.of(kind);
                let fresh = played.iter().enumerate().filter(|(i, p)| p.0 > 0 && new(*i));
                NewOf {
                    new: fresh.clone().count() as i64,
                    total: t.count(kind),
                    top: top_by(fresh.map(|(i, p)| (i as u32, p.0)), 1)
                        .first()
                        .map(|&(i, _)| h.played(kind, i, played[i as usize])),
                }
            };
            NewYear {
                year: year_of(&listens[0]),
                artists: of(Kind::Artist),
                albums: of(Kind::Album),
                tracks: of(Kind::Track),
            }
        })
        .collect();
    years.reverse();

    let mut curiosity: Vec<CuriousMonth> = Vec::new();
    let mut extremes: Vec<(i64, i32, u32)> = Vec::new();
    // (new artists, month, each new one's plays and seconds)
    type Fresh = Vec<(u32, (i64, i64))>;
    let mut fresh: Vec<(i64, i32, Fresh)> = Vec::new();
    let mut next = h.listens.first().map_or(0, |l| l.month);
    let opening = next;
    for listens in runs(&h.listens, |l| l.month) {
        let month = listens[0].month;
        while next < month {
            curiosity.push(CuriousMonth { month: iso_month(next), plays: 0, artists: 0, new: 0 });
            next += 1;
        }
        next = month + 1;
        let since = listens[0].ts;
        let mut played: HashMap<u32, (i64, i64)> = HashMap::new();
        for l in listens {
            for &a in h.credits(l) {
                let e = played.entry(a).or_default();
                e.0 += 1;
                e.1 += l.secs;
            }
        }
        let first_time = |a: u32| firsts.artists[a as usize] >= since;
        let new = played.keys().filter(|a| first_time(**a)).count() as i64;
        let plays = listens.len() as i64;
        let artists = played.len() as i64;
        curiosity.push(CuriousMonth { month: iso_month(month), plays, artists, new });
        if plays >= CURIOUS_FLOOR {
            if let Some(&(most, _)) = top_by(played.iter().map(|(a, p)| (*a, p.0)), 1).first() {
                // Compared in hundredths, shown whole.
                extremes.push((artists * 10_000 / plays, month, most));
            }
        }
        if new > 0 && month != opening {
            let mine =
                top_by(played.iter().filter(|(a, _)| first_time(**a)).map(|(a, p)| (*a, p.0)), 3);
            fresh.push((new, month, mine.iter().map(|(a, _)| (*a, played[a])).collect()));
        }
    }
    let extreme = |&(rate, month, most): &(i64, i32, u32)| Extreme {
        month: iso_month(month),
        per_hundred: (rate + 50) / 100,
        mostly: h.artists[most as usize].clone(),
    };
    extremes.sort_unstable_by_key(|e| (-e.0, -e.1));
    let most_curious: Vec<Extreme> = extremes.iter().take(3).map(extreme).collect();
    // With six months or fewer the two lists would share some.
    let loyal = extremes.len().saturating_sub(most_curious.len()).min(3);
    let most_loyal = extremes.iter().rev().take(loyal).map(extreme).collect();
    fresh.sort_unstable_by_key(|f| (-f.0, -f.1));

    let tally = h.tally(h.within(w));
    let mut arrived: Vec<Arrived> =
        top_by(tally.artists.iter().enumerate().map(|(i, p)| (i as u32, p.0)), ARRIVED)
            .into_iter()
            .map(|(a, _)| Arrived {
                played: h.played(Kind::Artist, a, tally.artists[a as usize]),
                first: firsts.artists[a as usize],
            })
            .collect();
    arrived.sort_by_key(|a| a.first);

    Discovery {
        years,
        curiosity,
        most_curious,
        most_loyal,
        fresh: fresh
            .into_iter()
            .take(FRESH_MONTHS)
            .map(|(new, month, top)| FreshMonth {
                month: iso_month(month),
                new,
                top: top.into_iter().map(|(a, p)| h.played(Kind::Artist, a, p)).collect(),
            })
            .collect(),
        stuck: stuck(h, w, &firsts, &tally),
        arrived,
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use super::*;

    #[test]
    fn new_means_first_heard_that_year_not_merely_played() {
        // T0 is 5 January 2026; the first listen is the year before.
        let h = history(
            vec![
                row(T0 - 20 * DAY, "Old", "a", Some("X")),
                row(T0, "Old", "b", Some("X")),
                row(T0 + 1, "New", "c", None),
                row(T0 + 2, "New", "c", None),
            ],
            T0 + DAY,
        );
        let d = discovery(&h, &window("this_year", T0 + DAY));
        assert_eq!(d.years.iter().map(|y| y.year).collect::<Vec<_>>(), [2026, 2025]);
        let y = &d.years[0];
        assert_eq!((y.artists.new, y.artists.total), (1, 2));
        assert_eq!((y.albums.new, y.albums.total), (0, 1));
        assert!(y.albums.top.is_none());
        assert_eq!((y.tracks.new, y.tracks.total), (2, 2));
        assert_eq!(y.artists.top.as_ref().unwrap().item.name, "New");
        assert_eq!(d.arrived[0].played.item.name, "Old");
    }

    #[test]
    fn sticking_is_another_day_not_another_play() {
        let mut rows = vec![row(T0 - 40 * DAY, "Known", "k", None)];
        rows.extend((0..12).map(|i| row(T0 + i, "Binged", "b", None)));
        rows.push(row(T0 + 60, "Back", "c", None));
        rows.push(row(T0 + DAY, "Back", "c", None));
        rows.push(row(T0 + DAY + 1, "Known", "k", None));
        let h = history(rows, T0 + 2 * DAY);
        let s = discovery(&h, &window("this_year", T0 + 2 * DAY)).stuck;
        assert_eq!(s, Stuck { new: 2, again: 1, ten_plays: 1, fifty_plays: 0, hundred_plays: 0 });
    }

    #[test]
    fn quiet_months_are_drawn_but_never_the_most_curious() {
        let mut rows = vec![row(T0 - 70 * DAY, "A", "x", None)]; // October
        rows.extend((0..100).map(|i| row(T0 + i, &format!("B{}", i % 4), "y", None)));
        let h = history(rows, T0 + DAY);
        let d = discovery(&h, &window("all", T0 + DAY));
        assert_eq!(d.curiosity.iter().map(|m| m.plays).collect::<Vec<_>>(), [1, 0, 0, 100]);
        assert_eq!(d.most_curious.len(), 1);
        assert_eq!(d.most_curious[0].per_hundred, 4);
        assert!(d.most_loyal.is_empty(), "one month is not both");
        // The first month of all is not a fresh find.
        assert_eq!(d.fresh.len(), 1);
        assert_eq!((d.fresh[0].month.as_str(), d.fresh[0].new), ("2026-01", 4));
        assert_eq!(d.fresh[0].top.len(), 3);
    }
}
