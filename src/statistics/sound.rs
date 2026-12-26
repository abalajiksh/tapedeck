//! What it is and how it was heard: genres, languages, formats, services,
//! chains.

use super::*;
use crate::db::SoundRow;

const GENRES: usize = 100;

#[derive(Debug, Serialize, ToSchema)]
#[schema(as = StatisticsSound)]
pub struct Sound {
    /// Listens in the window.
    pub plays: i64,
    /// Different genres played.
    pub genre_total: i64,
    /// The hundred most played. One listen carries several, so these are
    /// plays that carry the genre and never add up to `plays`.
    pub genres: Vec<Named>,
    /// How evenly they are spread, and how much of the genre map they reach.
    /// Absent until the genre map has been fetched.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub breadth: Option<crate::server::everynoise::Breadth>,
    /// Languages, over the listens that have one.
    pub languages: Shares,
    /// `DSD`, `Lossless`, `Lossy` and `Vinyl and tape`, over the listens
    /// whose format somebody reported.
    pub formats: Shares,
    /// Listens with no format reported, but one declared by a rule or a
    /// listening profile. Left out of `formats`.
    pub declared: i64,
    /// Music services, over the listens whose client named one.
    pub services: Shares,
    /// The players and apps it was played in, over the listens that named one.
    pub players: Shares,
    /// Your signal chains, over the listens that went through one.
    pub chains: Shares,
    /// The eight labels most played.
    pub labels: Labels,
}

#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
#[schema(as = StatisticsNamed)]
pub struct Named {
    pub name: String,
    pub plays: i64,
    /// Over the listens with a known length, one decimal place.
    pub hours: f64,
}

/// A breakdown and what it is a breakdown of.
#[derive(Debug, Default, PartialEq, Serialize, ToSchema)]
#[schema(as = StatisticsShares)]
pub struct Shares {
    /// Listens the breakdown knows about: the sum of `rows`' plays.
    pub known: i64,
    /// Most plays first.
    pub rows: Vec<Named>,
}

/// Every genre in a stretch with its plays, most first.
pub fn genre_counts(h: &History, listens: &[Listen]) -> Vec<(u32, (i64, i64))> {
    let mut n = vec![(0i64, 0i64); h.genres.len()];
    for l in listens {
        for &g in h.genres_of(l) {
            n[g as usize].0 += 1;
            n[g as usize].1 += l.secs;
        }
    }
    top_by(n.iter().enumerate().map(|(i, p)| (i as u32, p.0)), usize::MAX)
        .into_iter()
        .map(|(g, _)| (g, n[g as usize]))
        .collect()
}

pub fn named(h: &History, counts: &[(u32, (i64, i64))]) -> Vec<Named> {
    counts
        .iter()
        .map(|&(g, (plays, secs))| Named {
            name: h.genres[g as usize].clone(),
            plays,
            hours: hours(secs),
        })
        .collect()
}

fn shares(rows: &[SoundRow], of: impl Fn(&SoundRow) -> Option<&str>) -> Shares {
    let mut sums: HashMap<&str, (i64, i64)> = HashMap::new();
    for r in rows {
        if let Some(name) = of(r) {
            let e = sums.entry(name).or_default();
            e.0 += r.plays;
            e.1 += r.secs;
        }
    }
    let mut rows: Vec<Named> = sums
        .into_iter()
        .map(|(name, (plays, secs))| Named { name: name.into(), plays, hours: hours(secs) })
        .collect();
    rows.sort_by(|a, b| b.plays.cmp(&a.plays).then_with(|| a.name.cmp(&b.name)));
    Shares { known: rows.iter().map(|r| r.plays).sum(), rows }
}

pub fn sound(h: &History, w: &Window, rows: &[SoundRow], releases: &Releases) -> Sound {
    let inside = h.within(w);
    let counts = genre_counts(h, inside);
    Sound {
        plays: inside.len() as i64,
        genre_total: counts.len() as i64,
        genres: named(h, &counts[..counts.len().min(GENRES)]),
        breadth: None,
        languages: shares(rows, |r| r.language.as_deref()),
        formats: shares(rows, |r| match r.tier.as_str() {
            "Analog" => Some("Vinyl and tape"),
            "DSD" | "Lossless" | "Lossy" => Some(&r.tier),
            // A concert has no format, and a declared one is somebody's guess.
            _ => None,
        }),
        declared: rows.iter().filter(|r| r.tier == "Declared").map(|r| r.plays).sum(),
        services: shares(rows, |r| r.service.as_deref()),
        players: shares(rows, |r| r.player.as_deref()),
        chains: shares(rows, |r| r.chain.as_deref()),
        labels: labels(h, w, releases, 8),
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use super::*;

    #[test]
    fn a_breakdown_counts_only_what_it_knows() {
        let part = |tier: &str, service: Option<&str>, plays| SoundRow {
            tier: tier.into(),
            service: service.map(Into::into),
            plays,
            secs: plays * 360,
            ..Default::default()
        };
        let rows = [
            part("Unknown", Some("Tidal"), 90),
            part("Lossless", None, 6),
            part("Lossless", Some("Tidal"), 1),
            part("Analog", None, 3),
            part("Concert", None, 5),
            part("Declared", None, 4),
        ];
        let mut a = row(T0, "A", "x", None);
        a.genres = Some(r#"["rock","pop"]"#.into());
        let mut b = row(T0 + 1, "A", "y", None);
        b.genres = Some(r#"["pop"]"#.into());
        let s =
            sound(&history(vec![a, b], T0 + 2), &window("all", T0 + 2), &rows, &Releases::new());
        assert_eq!((s.formats.known, s.declared), (10, 4));
        assert_eq!(s.formats.rows[0], Named { name: "Lossless".into(), plays: 7, hours: 0.7 });
        assert_eq!(s.formats.rows[1].name, "Vinyl and tape");
        assert_eq!((s.services.known, s.services.rows.len()), (91, 1));
        assert_eq!(s.chains, Shares::default());
        assert_eq!((s.genre_total, s.genres[0].name.as_str(), s.genres[0].plays), (2, "pop", 2));
    }
}
