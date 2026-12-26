//! When the music came out, against when it was heard.

use super::releases::Issue;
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
    /// Albums heard for the first time, against when they came out.
    pub found: Found,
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

/// How old albums were when they were first heard. An album whose release date
/// nobody knows, or known only to the year when that decides nothing, is in
/// `albums` alone.
#[derive(Debug, Default, Serialize, ToSchema)]
#[schema(as = StatisticsFound)]
pub struct Found {
    /// Albums first heard in the window, and how many of them have an age.
    pub albums: i64,
    pub known: i64,
    /// Of `known`: on the release day; within a week; a month; a year; 1 to 5
    /// years; 5 to 10; 10 to 20; 20 to 40; over 40.
    pub ages: Vec<i64>,
    /// The same for each year of listening, whatever the window.
    pub years: Vec<FoundYear>,
    /// First heard in the window within a week of coming out, the most played
    /// first.
    pub day_one: Vec<FoundAlbum>,
    /// First heard in the window the longest after coming out.
    pub oldest: Vec<FoundAlbum>,
}

#[derive(Debug, Serialize, ToSchema)]
#[schema(as = StatisticsFoundYear)]
pub struct FoundYear {
    pub year: i32,
    pub known: i64,
    /// Albums within a month of coming out, within a year, 1 to 5 years, 5 to
    /// 20 and over 20.
    pub albums: Vec<i64>,
}

#[derive(Debug, Serialize, ToSchema)]
#[schema(as = StatisticsFoundAlbum)]
pub struct FoundAlbum {
    /// Over the whole history.
    #[serde(flatten)]
    pub played: Played,
    /// `2013-05-17`, `2013-05` or `2013`, as much as is known.
    pub released: String,
    /// From then to the first listen.
    pub days: i64,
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

/// Upper ends of `Found::ages`, in days.
const AGES: [i64; 8] = [0, 7, 30, 365, 1826, 3652, 7305, 14610];
/// A year with fewer dated albums than this has no shares to show.
const FOUND_FLOOR: i64 = 10;
const FOUND_ALBUMS: usize = 4;

fn found(h: &History, w: &Window, issues: &[Issue]) -> Found {
    let firsts = h.firsts();
    let tally = h.tally(&h.listens);
    let inside = |ts: i64| w.start.is_none_or(|s| ts >= s) && w.before.is_none_or(|b| ts < b);
    let mut f = Found { ages: vec![0; 9], ..Default::default() };
    let mut years: std::collections::BTreeMap<i32, [i64; 5]> = Default::default();
    let mut ages: Vec<(u32, i64, String)> = Vec::new();
    for (i, issue) in issues.iter().enumerate() {
        let first = firsts.albums[i];
        let here = inside(first);
        f.albums += i64::from(here);
        let (Some(out), Some(released)) = (issue.out, issue.released.clone()) else { continue };
        let heard = crate::analytics::local(first, h.tz);
        let days = i64::from(heard.num_days_from_ce() - out.day);
        // The day before is another time zone's release day. Earlier than
        // that the date is about something else; and a bare year says nothing
        // about an album first heard within a year of it.
        if days < -1 || (!out.exact && days < 365) {
            continue;
        }
        let days = days.max(0);
        let age = AGES.partition_point(|end| *end < days);
        years.entry(heard.year()).or_default()[match age {
            0..=2 => 0,
            3 => 1,
            4 => 2,
            5 | 6 => 3,
            _ => 4,
        }] += 1;
        if here {
            f.known += 1;
            f.ages[age] += 1;
            ages.push((i as u32, days, released));
        }
    }
    let show = |(i, days, released): &(u32, i64, String)| FoundAlbum {
        played: h.played(Kind::Album, *i, tally.albums[*i as usize]),
        released: released.clone(),
        days: *days,
    };
    ages.sort_by_key(|(i, days, _)| (-days, *i));
    f.oldest = ages.iter().filter(|a| a.1 > 365).take(FOUND_ALBUMS).map(show).collect();
    ages.retain(|a| a.1 <= AGES[1]);
    ages.sort_by_key(|(i, days, _)| (-tally.albums[*i as usize].0, *days, *i));
    f.day_one = ages.iter().take(FOUND_ALBUMS).map(show).collect();
    f.years = years
        .into_iter()
        .map(|(year, n)| FoundYear { year, known: n.iter().sum(), albums: n.to_vec() })
        .filter(|y| y.known >= FOUND_FLOOR)
        .collect();
    f
}

pub fn eras(h: &History, w: &Window, releases: &Releases) -> Eras {
    let inside = h.within(w);
    let issues = h.issues(releases);
    let released: Vec<i32> = issues.iter().map(Issue::year).collect();
    // The listen's own year, or its album's: many a listen names a release and
    // was never given its year (#219).
    let year_of = |l: &Listen| match (l.year, l.album) {
        (0, NONE) => 0,
        (0, album) => released[album as usize],
        (year, _) => year,
    };
    let mut years: std::collections::BTreeMap<i32, i64> = Default::default();
    let mut plays = [0i64; 6];
    let mut albums: [HashMap<u32, (i64, i64)>; 6] = Default::default();
    for (l, year) in inside.iter().map(|l| (l, year_of(l))).filter(|(_, year)| *year > 0) {
        *years.entry(year).or_default() += 1;
        let e = era(year);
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
            listens.iter().map(year_of).filter(|y| *y > 0).for_each(|y| plays[era(y)] += 1);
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
        found: found(h, w, &issues),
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
        let e = eras(&h, &window("all", T0 + DAY), &Releases::new());
        assert_eq!((e.plays, e.known), (6, 4));
        let names: Vec<_> = e.eras.iter().map(|e| (e.name.as_str(), e.pct)).collect();
        assert_eq!(names, [("2020s", 50), ("1980s", 25), ("Before 1980", 25)]);
        assert_eq!(e.eras[0].albums[0].plays, 2);
        assert_eq!(e.years.len(), 3);
        assert!(e.shift.is_empty(), "four dated plays are no year's shares");
    }

    #[test]
    fn a_listen_without_a_year_takes_its_albums() {
        let on = |ts, album: &str, year| StatRow {
            mbid_release: Some(album.into()),
            release_year: year,
            ..row(ts, "A", "x", Some(album))
        };
        let releases: Releases = [("Dated", "1994-05-01"), ("Both", "1971")]
            .into_iter()
            .map(|(title, released)| {
                let r = crate::musicbrainz::ReleaseIssue {
                    title: title.into(),
                    released: Some(released.into()),
                    ..Default::default()
                };
                (title.to_string(), r)
            })
            .collect();
        let rows = vec![
            on(T0, "Dated", None),
            on(T0 + 1, "Both", Some(2011)),
            on(T0 + 2, "Neither", None),
        ];
        let e = eras(&history(rows, T0 + DAY), &window("all", T0 + DAY), &releases);
        assert_eq!((e.plays, e.known), (3, 2));
        let years: Vec<_> = e.years.iter().map(|y| y.year).collect();
        assert_eq!(years, [1994, 2011], "a listen's own year comes first");
    }

    /// T0 is 5 January 2026.
    #[test]
    fn an_album_is_as_old_as_its_first_listen_makes_it() {
        let releases: Releases = [
            ("Out today", "2026-01-05"),
            ("Out tomorrow here", "2026-01-06"),
            ("Last week", "2025-12-29"),
            ("Not out for weeks", "2026-02-01"),
            ("Only this year", "2026"),
            ("Only a year", "1935"),
            ("Ten years", "2016-01-05"),
        ]
        .into_iter()
        .map(|(title, released)| {
            let r = crate::musicbrainz::ReleaseIssue {
                title: title.into(),
                released: Some(released.into()),
                ..Default::default()
            };
            (title.to_string(), r)
        })
        .collect();
        let mut rows: Vec<StatRow> = releases
            .keys()
            .chain([&"Never asked".to_string()])
            .map(|title| StatRow {
                mbid_release: Some(title.clone()),
                ..row(T0, "A", title, Some(title))
            })
            .collect();
        // Played again on another day: only the first listen counts.
        rows.push(StatRow {
            mbid_release: Some("Last week".into()),
            ..row(T0 + 9 * DAY, "A", "again", Some("Last week"))
        });
        let h = history(rows, T0 + 10 * DAY);
        let f = found(&h, &window("this_year", T0 + 10 * DAY), &h.issues(&releases));
        assert_eq!((f.albums, f.known), (8, 5));
        assert_eq!(f.ages, [2, 1, 0, 0, 0, 0, 1, 0, 1]);
        assert_eq!(f.day_one[0].played.item.name, "Last week", "the most played");
        assert_eq!((f.day_one[0].days, f.day_one.len()), (7, 3));
        let old: Vec<_> = f.oldest.iter().map(|o| o.released.as_str()).collect();
        assert_eq!(old, ["1935", "2016-01-05"]);
        assert!(f.years.is_empty(), "five albums are no year's shares");
        let before = found(&h, &window("2025", T0), &h.issues(&releases));
        assert_eq!((before.albums, before.known), (0, 0));
    }

    #[test]
    fn an_oldie_is_dated_by_all_its_plays() {
        let mut rows: Vec<StatRow> =
            (0..50).map(|i| row(T0 - 500 * DAY + i, "Then", "x", None)).collect();
        rows.extend((0..60).map(|i| row(T0 + i, "Now", "y", None)));
        rows.push(row(T0 + 70, "Then", "x", None));
        rows.push(row(T0 + 80, "Few", "z", None));
        let o = eras(&history(rows, T0 + DAY), &window("all", T0 + DAY), &Releases::new()).oldies;
        let names: Vec<_> = o.iter().map(|o| o.played.item.name.as_str()).collect();
        assert_eq!(names, ["Then", "Now"]);
        assert!(o[0].average < T0 - 480 * DAY);
        assert_eq!(o[0].last, T0 + 70);
    }
}
