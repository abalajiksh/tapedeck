//! What MusicBrainz says about the releases an album was heard on: when the
//! album came out, and who put it out.

use super::*;
use crate::musicbrainz::{titles_agree, ReleaseIssue};

/// By release MBID (`Database::release_issues`).
pub type Releases = HashMap<String, ReleaseIssue>;

/// The day something came out, as far as anybody knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct CameOut {
    /// The day, as `Listen::day` counts. When only the month or year is
    /// known, its last day, so an age never comes out too long.
    pub day: i32,
    pub exact: bool,
}

pub fn came_out(date: &str) -> Option<CameOut> {
    let mut parts = date.split('-').map(|p| p.parse::<u32>().ok());
    let year = parts.next()?? as i32;
    let month = parts.next().flatten().filter(|m| (1..=12).contains(m));
    let day = parts.next().flatten().filter(|_| month.is_some());
    let exact = day.and_then(|d| NaiveDate::from_ymd_opt(year, month?, d));
    let end = exact.or_else(|| {
        let (y, m) = match month {
            Some(m) if m < 12 => (year, m + 1),
            _ => (year + 1, 1),
        };
        NaiveDate::from_ymd_opt(y, m, 1)?.pred_opt()
    })?;
    Some(CameOut { day: end.num_days_from_ce(), exact: exact.is_some() })
}

/// One album's facts, from the releases its listens name.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Issue {
    pub out: Option<CameOut>,
    /// As it is written: `2013-05-17`, `2013-05` or `2013`.
    pub released: Option<String>,
    /// MBID and name, from the release most of its listens name.
    pub labels: Vec<(String, String)>,
    /// That release's group, and how many tracks are on it.
    pub group: Option<String>,
    pub tracks: Option<i64>,
}

impl Issue {
    /// The year it came out, 0 when nobody knows.
    pub fn year(&self) -> i32 {
        self.released.as_deref().and_then(|d| d.get(..4)?.parse().ok()).unwrap_or(0)
    }
}

impl History {
    /// The release most of an album's listens name, unless MusicBrainz has
    /// said that it is another record.
    pub fn release_of(&self, album: u32, known: &Releases) -> Option<String> {
        let name = &self.albums[album as usize].name;
        self.album_releases[album as usize]
            .iter()
            .filter(|(mbid, _)| known.get(mbid).is_none_or(|r| titles_agree(name, &r.title)))
            .max_by_key(|(_, n)| *n)
            .map(|(mbid, _)| mbid.clone())
    }

    /// Per album. A release only speaks for an album of its own name: a
    /// single's listens can carry the MBID of a compilation it is also on.
    pub fn issues(&self, known: &Releases) -> Vec<Issue> {
        let mut out = vec![Issue::default(); self.albums.len()];
        for (album, names) in self.album_releases.iter().enumerate() {
            let mut releases: Vec<(&ReleaseIssue, i64)> = names
                .iter()
                .filter_map(|(mbid, n)| Some((known.get(mbid)?, *n)))
                .filter(|(r, _)| titles_agree(&self.albums[album].name, &r.title))
                .collect();
            releases.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.released.cmp(&b.0.released)));
            let issue = &mut out[album];
            if let Some((r, _)) = releases.first() {
                issue.group.clone_from(&r.group_mbid);
                issue.tracks = r.tracks;
            }
            for (r, _) in releases {
                if issue.labels.is_empty() {
                    issue.labels.clone_from(&r.labels);
                }
                let Some(date) = r.released.as_deref() else { continue };
                let Some(when) = came_out(date) else { continue };
                if issue.out.is_none_or(|o| when.day < o.day) {
                    issue.out = Some(when);
                    issue.released = Some(date.into());
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use super::*;

    pub fn issue(title: &str, released: &str, labels: &[&str]) -> ReleaseIssue {
        ReleaseIssue {
            title: title.into(),
            released: Some(released.into()),
            labels: labels.iter().map(|l| (format!("mbid-{l}"), l.to_string())).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn a_date_is_as_exact_as_it_is_written() {
        let day = |y, m, d| NaiveDate::from_ymd_opt(y, m, d).unwrap().num_days_from_ce();
        assert_eq!(came_out("2013-05-17"), Some(CameOut { day: day(2013, 5, 17), exact: true }));
        assert_eq!(came_out("2013-02"), Some(CameOut { day: day(2013, 2, 28), exact: false }));
        assert_eq!(came_out("2013-12"), Some(CameOut { day: day(2013, 12, 31), exact: false }));
        assert_eq!(came_out("1935"), Some(CameOut { day: day(1935, 12, 31), exact: false }));
        assert_eq!(came_out(""), None);
        assert_eq!(came_out("????-05"), None);
    }

    #[test]
    fn a_release_speaks_only_for_an_album_of_its_own_name() {
        let on = |ts, album: &str, release: &str| StatRow {
            mbid_release: Some(release.into()),
            ..row(ts, "A", "x", Some(album))
        };
        let h = history(
            vec![
                on(T0, "Discovery", "deluxe"),
                on(T0 + 1, "Discovery", "deluxe"),
                on(T0 + 2, "Discovery", "first"),
                on(T0 + 3, "Single", "hits"),
                row(T0 + 4, "A", "x", Some("Unnamed")),
            ],
            T0 + DAY,
        );
        let known = Releases::from([
            ("deluxe".into(), issue("Discovery (Deluxe Edition)", "2021-01-01", &["Reissues"])),
            ("first".into(), issue("Discovery", "2001-02-26", &["Virgin"])),
            ("hits".into(), issue("Now That's What I Call Music", "1999", &["EMI"])),
        ]);
        let i = h.issues(&known);
        assert_eq!(i[0].released.as_deref(), Some("2001-02-26"), "the earliest");
        assert_eq!(i[0].labels[0].1, "Reissues", "the one most listens are on");
        assert_eq!(i[1], Issue::default());
        assert_eq!(i[2], Issue::default());
    }
}
