//! When the music came out, against when it was heard.

use super::*;

/// The eras, oldest first; `era` below indexes them.
pub const ERAS: [&str; 6] = ["Before 1980", "1980s", "1990s", "2000s", "2010s", "2020s"];
/// An artist needs this many plays before an average play date says much.
const OLDIES_FLOOR: i64 = 50;
/// A listening year with fewer dated plays than this has no shares to show.
const YEAR_FLOOR: i64 = 100;

#[derive(Debug, Serialize, ToSchema)]
#[schema(as = StatisticsEras)]
pub struct Eras {
    /// Plays in the window, and how many of them have a release year. Every
    /// figure here is about the second.
    pub plays: i64,
    pub known: i64,
    /// Plays by release year, oldest first, years without any left out.
    pub years: Vec<YearPlays>,
    /// The eras from newest to oldest, those without plays left out.
    pub eras: Vec<Era>,
    /// Each era's plays in each year of listening, whatever the window.
    pub shift: Vec<EraYear>,
    /// Artists with 50 plays or more whose average play is furthest back,
    /// over the whole history.
    pub oldies: Vec<Oldie>,
}

#[derive(Debug, Serialize, ToSchema)]
#[schema(as = StatisticsEra)]
pub struct Era {
    /// `2010s`, or `Before 1980`.
    pub name: String,
    pub plays: i64,
    /// A whole percentage of `known`.
    pub pct: i64,
    /// Its three most-played albums.
    pub albums: Vec<Played>,
}

#[derive(Debug, Serialize, ToSchema)]
#[schema(as = StatisticsEraYear)]
pub struct EraYear {
    pub year: i32,
    /// Plays with a release year.
    pub known: i64,
    /// Plays of each era, oldest first: before 1980, then the 1980s to the
    /// 2020s.
    pub plays: Vec<i64>,
}

#[derive(Debug, Serialize, ToSchema)]
#[schema(as = StatisticsOldie)]
pub struct Oldie {
    #[serde(flatten)]
    pub played: Played,
    /// The average date of all their plays, unix seconds.
    pub average: i64,
    pub last: i64,
}

fn era(year: i32) -> usize {
    ((year.max(1970) - 1970) / 10).min(5) as usize
}

pub(super) fn pct(part: i64, whole: i64) -> i64 {
    if whole > 0 {
        (part as f64 / whole as f64 * 100.0).round() as i64
    } else {
        0
    }
}

pub fn eras(h: &History, w: &Window) -> Eras {
    let inside = h.within(w);
    let mut years: std::collections::BTreeMap<i32, i64> = Default::default();
    let mut plays = [0i64; 6];
    let mut albums: [HashMap<u32, (i64, i64)>; 6] = Default::default();
    for l in inside.iter().filter(|l| l.year > 0) {
        *years.entry(l.year).or_default() += 1;
        let e = era(l.year);
        plays[e] += 1;
        if l.album != NONE {
            let a = albums[e].entry(l.album).or_default();
            a.0 += 1;
            a.1 += l.secs;
        }
    }
    let known: i64 = plays.iter().sum();

    let shift = discovery::runs(&h.listens, |l| l.month.div_euclid(12))
        .map(|listens| {
            let mut plays = vec![0i64; 6];
            listens.iter().filter(|l| l.year > 0).for_each(|l| plays[era(l.year)] += 1);
            EraYear { year: listens[0].month.div_euclid(12), known: plays.iter().sum(), plays }
        })
        .filter(|y| y.known >= YEAR_FLOOR)
        .collect();

    // An average of offsets from the first listen, so it cannot overflow.
    let origin = h.listens.first().map_or(0, |l| l.ts);
    let mut when = vec![(0i64, 0i64); h.artists.len()];
    for l in &h.listens {
        for &a in h.credits(l) {
            when[a as usize].0 += l.ts - origin;
            when[a as usize].1 = l.ts;
        }
    }
    let tally = h.tally(&h.listens);
    let mut oldies: Vec<(i64, u32)> = tally
        .artists
        .iter()
        .enumerate()
        .filter(|(_, p)| p.0 >= OLDIES_FLOOR)
        .map(|(i, p)| (origin + when[i].0 / p.0, i as u32))
        .collect();
    oldies.sort_unstable();
    oldies.truncate(8);

    Eras {
        plays: inside.len() as i64,
        known,
        years: years.into_iter().map(|(year, plays)| YearPlays { year, plays }).collect(),
        eras: (0..6)
            .rev()
            .filter(|&e| plays[e] > 0)
            .map(|e| Era {
                name: ERAS[e].into(),
                plays: plays[e],
                pct: pct(plays[e], known),
                albums: top_by(albums[e].iter().map(|(a, p)| (*a, p.0)), 3)
                    .into_iter()
                    .map(|(a, _)| h.played(Kind::Album, a, albums[e][&a]))
                    .collect(),
            })
            .collect(),
        shift,
        oldies: oldies
            .into_iter()
            .map(|(average, a)| Oldie {
                played: h.played(Kind::Artist, a, tally.artists[a as usize]),
                average,
                last: when[a as usize].1,
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use super::*;

    #[test]
    fn eras_count_only_what_has_a_year() {
        let dated = |ts, album: &str, year| StatRow {
            release_year: Some(year),
            ..row(ts, "A", "x", Some(album))
        };
        let h = history(
            vec![
                dated(T0, "Old", 1969),
                dated(T0 + 1, "New", 2024),
                dated(T0 + 2, "New", 2024),
                dated(T0 + 3, "Nobody knows", 0),
                row(T0 + 4, "A", "x", None),
                dated(T0 + 5, "Eighty", 1980),
            ],
            T0 + DAY,
        );
        let e = eras(&h, &window("all", T0 + DAY));
        assert_eq!((e.plays, e.known), (6, 4));
        let names: Vec<_> = e.eras.iter().map(|e| (e.name.as_str(), e.pct)).collect();
        assert_eq!(names, [("2020s", 50), ("1980s", 25), ("Before 1980", 25)]);
        assert_eq!(e.eras[0].albums[0].plays, 2);
        assert_eq!(e.years.len(), 3);
        assert!(e.shift.is_empty(), "four dated plays are no year's shares");
    }

    #[test]
    fn an_oldie_is_dated_by_all_its_plays() {
        let mut rows: Vec<StatRow> =
            (0..50).map(|i| row(T0 - 500 * DAY + i, "Then", "x", None)).collect();
        rows.extend((0..60).map(|i| row(T0 + i, "Now", "y", None)));
        rows.push(row(T0 + 70, "Then", "x", None));
        rows.push(row(T0 + 80, "Few", "z", None));
        let o = eras(&history(rows, T0 + DAY), &window("all", T0 + DAY)).oldies;
        let names: Vec<_> = o.iter().map(|o| o.played.item.name.as_str()).collect();
        assert_eq!(names, ["Then", "Now"]);
        assert!(o[0].average < T0 - 480 * DAY);
        assert_eq!(o[0].last, T0 + 70);
    }
}
