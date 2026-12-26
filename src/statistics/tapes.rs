//! The shelf on Reports: every month or week there is, with whoever was
//! played most in it.

use super::*;
use crate::rack::Family;

#[derive(Debug, Serialize, ToSchema)]
#[schema(as = StatisticsTapes)]
pub struct Tapes {
    /// `month` or `week`.
    pub unit: &'static str,
    /// Oldest first, periods without plays left out. A week starts on Monday,
    /// as in a report.
    pub tapes: Vec<Tape>,
    /// The calendar years they fall in, oldest first.
    pub years: Vec<Tape>,
    pub timezone: String,
    pub capped: bool,
}

#[derive(Debug, Serialize, ToSchema)]
#[schema(as = StatisticsReportTape)]
pub struct Tape {
    /// The report's key: `2026-08`, `2026-W31` or `2026`.
    pub key: String,
    /// Its first day, `YYYY-MM-DD`.
    pub start: String,
    pub plays: i64,
    pub hours: f64,
    pub artists: i64,
    /// Artists never played before it.
    pub new_artists: i64,
    /// By plays among all of its kind, 1 the most.
    pub rank: i64,
    /// The artist played most.
    pub top: Option<Played>,
    /// The genre family of that artist, over the whole history: `french`,
    /// `pop`, `tamil`, `rock` or `other`, as on the artists' rack.
    pub family: &'static str,
}

/// A period's key and first day.
type Named = (String, NaiveDate);

fn year(d: NaiveDate) -> Named {
    (d.year().to_string(), NaiveDate::from_ymd_opt(d.year(), 1, 1).unwrap_or(d))
}

fn month(d: NaiveDate) -> Named {
    (d.format("%Y-%m").to_string(), d.with_day(1).unwrap_or(d))
}

fn week(d: NaiveDate) -> Named {
    let monday = d - chrono::Duration::days(d.weekday().num_days_from_monday().into());
    (d.format("%G-W%V").to_string(), monday)
}

fn cut(h: &History, firsts: &Firsts, named: fn(NaiveDate) -> Named) -> Vec<(Tape, Option<u32>)> {
    let mut out: Vec<(Tape, Option<u32>)> = Vec::new();
    for listens in discovery::runs(&h.listens, |l| named(date(l.day)).1) {
        let (key, start) = named(date(listens[0].day));
        let mut artists: HashMap<u32, (i64, i64)> = HashMap::new();
        for l in listens {
            for &a in h.credits(l) {
                let e = artists.entry(a).or_default();
                e.0 += 1;
                e.1 += l.secs;
            }
        }
        // The report's own tie-break, or a tape could name another artist than
        // the chapter it opens.
        let name = |a: u32| h.artists[a as usize].name.to_lowercase();
        let top = artists
            .iter()
            .max_by(|a, b| a.1 .0.cmp(&b.1 .0).then_with(|| name(*b.0).cmp(&name(*a.0))))
            .map(|(a, _)| *a);
        let tape = Tape {
            key,
            start: start.to_string(),
            plays: listens.len() as i64,
            hours: hours(listens.iter().map(|l| l.secs).sum()),
            artists: artists.len() as i64,
            new_artists: artists
                .keys()
                .filter(|a| firsts.artists[**a as usize] >= listens[0].ts)
                .count() as i64,
            rank: 0,
            top: top.map(|a| h.played(Kind::Artist, a, artists[&a])),
            family: Family::Other.as_str(),
        };
        out.push((tape, top));
    }
    // Equal plays share a place, as in the chapters (`server::reports`).
    let mut most: Vec<i64> = out.iter().map(|(t, _)| t.plays).collect();
    most.sort_unstable_by_key(|n| -n);
    for (t, _) in &mut out {
        t.rank = most.partition_point(|n| *n > t.plays) as i64 + 1;
    }
    out
}

pub fn tapes(h: &History, weeks: bool) -> Tapes {
    let firsts = h.firsts();
    let mut tapes = cut(h, &firsts, if weeks { week } else { month });
    let mut years = cut(h, &firsts, year);

    let mut tags: HashMap<u32, HashMap<u32, i64>> = HashMap::new();
    tapes.iter().chain(&years).filter_map(|t| t.1).for_each(|a| {
        tags.entry(a).or_default();
    });
    for l in &h.listens {
        for a in h.credits(l) {
            if let Some(t) = tags.get_mut(a) {
                h.genres_of(l).iter().for_each(|g| *t.entry(*g).or_default() += 1);
            }
        }
    }
    let family: HashMap<u32, Family> = tags
        .into_iter()
        .map(|(a, t)| {
            let named: Vec<_> =
                t.into_iter().map(|(g, n)| (h.genres[g as usize].clone(), n)).collect();
            (a, Family::of(&named))
        })
        .collect();
    for (tape, top) in tapes.iter_mut().chain(&mut years) {
        if let Some(f) = top.and_then(|a| family.get(&a)) {
            tape.family = f.as_str();
        }
    }
    let plain = |v: Vec<(Tape, Option<u32>)>| v.into_iter().map(|t| t.0).collect();
    Tapes {
        unit: if weeks { "week" } else { "month" },
        tapes: plain(tapes),
        years: plain(years),
        timezone: h.tz.name().to_string(),
        capped: h.capped,
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use super::*;

    #[test]
    fn a_tape_names_its_period_and_who_was_on_it() {
        let tagged = |ts, artist: &str, tag: &str| StatRow {
            genres: Some(format!("[\"{tag}\"]")),
            ..row(ts, artist, "x", None)
        };
        // T0 is Monday 5 January 2026; a week before it is 29 December.
        let h = history(
            vec![
                tagged(T0 - 7 * DAY, "Alizée", "chanson"),
                tagged(T0 - 4 * DAY, "Alizée", "chanson"),
                tagged(T0, "Blur", "britpop"),
                tagged(T0 + 1, "Air", "electronica"),
                row(T0 + 2, "Alizée", "y", None),
            ],
            T0 + DAY,
        );
        let m = tapes(&h, false);
        let keys: Vec<_> = m.tapes.iter().map(|t| (t.key.as_str(), t.start.as_str())).collect();
        assert_eq!(keys, [("2025-12", "2025-12-01"), ("2026-01", "2026-01-01")]);
        assert_eq!((m.tapes[1].plays, m.tapes[1].artists, m.tapes[1].new_artists), (4, 3, 2));
        assert_eq!((m.tapes[0].rank, m.tapes[1].rank), (2, 1));
        let even = history(
            [0, 31, 59, 60].map(|d| row(T0 + d * DAY, "A", "x", None)).to_vec(),
            T0 + 61 * DAY,
        );
        let ranks: Vec<_> = tapes(&even, false).tapes.iter().map(|t| (t.plays, t.rank)).collect();
        assert_eq!(ranks, [(1, 2), (1, 2), (2, 1)], "equal months share a place");
        assert_eq!(m.tapes[1].top.as_ref().unwrap().item.name, "Alizée");
        assert_eq!(m.tapes[1].family, "french");
        assert_eq!(m.years.len(), 2);

        let w = tapes(&h, true);
        let keys: Vec<_> = w.tapes.iter().map(|t| (t.key.as_str(), t.start.as_str())).collect();
        assert_eq!(keys, [("2026-W01", "2025-12-29"), ("2026-W02", "2026-01-05")]);
        // Three artists with one play each: the first by name, as in a report.
        assert_eq!(w.tapes[1].top.as_ref().unwrap().item.name, "Air");
    }
}
