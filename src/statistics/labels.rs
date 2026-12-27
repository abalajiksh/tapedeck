//! Who put out what is played. A listen counts for its album's labels, so for
//! two when two are on the sleeve, and a label's figures never add up to the
//! listens.

use super::*;

#[derive(Debug, Default, Serialize, ToSchema)]
#[schema(as = StatisticsLabels)]
pub struct Labels {
    /// Listens in the window whose album has a label.
    pub known: i64,
    /// How many labels there are.
    pub total: i64,
    /// Most plays first.
    pub rows: Vec<Label>,
}

#[derive(Debug, Serialize, ToSchema)]
#[schema(as = StatisticsLabel)]
pub struct Label {
    pub mbid: String,
    pub name: String,
    pub plays: i64,
    /// Over the listens with a known length, one decimal place.
    pub hours: f64,
    /// Different albums played.
    pub albums: i64,
    /// The last play in the window, unix seconds.
    pub last: i64,
    /// Who its albums are filed under, the two most played.
    pub artists: Vec<String>,
    /// Its three most-played albums.
    pub top: Vec<Item>,
}

/// Each album's labels as indices into the names, by [`History::issues`].
pub(super) fn by_album(h: &History, releases: &Releases) -> (Vec<(String, String)>, Vec<Vec<u32>>) {
    let mut ids: HashMap<String, u32> = HashMap::new();
    let mut names = Vec::new();
    let of = h
        .issues(releases)
        .into_iter()
        .map(|i| {
            i.labels
                .into_iter()
                .map(|(mbid, name)| {
                    *ids.entry(mbid.clone()).or_insert_with(|| {
                        names.push((mbid, name));
                        names.len() as u32 - 1
                    })
                })
                .collect()
        })
        .collect();
    (names, of)
}

pub fn labels(h: &History, w: &Window, releases: &Releases, limit: usize) -> Labels {
    let (names, of) = by_album(h, releases);
    let mut plays = vec![(0i64, 0i64); names.len()];
    let mut last = vec![0i64; names.len()];
    let mut albums: Vec<HashMap<u32, i64>> = vec![HashMap::new(); names.len()];
    let mut known = 0;
    for l in h.within(w).iter().filter(|l| l.album != NONE) {
        let on = &of[l.album as usize];
        known += i64::from(!on.is_empty());
        for &id in on {
            let id = id as usize;
            plays[id].0 += 1;
            plays[id].1 += l.secs;
            last[id] = l.ts;
            *albums[id].entry(l.album).or_default() += 1;
        }
    }
    let ranked = top_by(plays.iter().enumerate().map(|(i, p)| (i as u32, p.0)), usize::MAX);
    Labels {
        known,
        total: ranked.len() as i64,
        rows: ranked
            .into_iter()
            .take(limit)
            .map(|(id, _)| {
                let id = id as usize;
                let mut who: HashMap<&str, i64> = HashMap::new();
                for (a, n) in &albums[id] {
                    let by = h.albums[*a as usize].artist.as_deref().unwrap_or("");
                    if !crate::db::is_various_artists(by) {
                        *who.entry(by).or_default() += n;
                    }
                }
                let mut who: Vec<(&str, i64)> = who.into_iter().collect();
                who.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
                Label {
                    mbid: names[id].0.clone(),
                    name: names[id].1.clone(),
                    plays: plays[id].0,
                    hours: hours(plays[id].1),
                    albums: albums[id].len() as i64,
                    last: last[id],
                    artists: who.into_iter().take(2).map(|(a, _)| a.to_string()).collect(),
                    top: top_by(albums[id].iter().map(|(a, n)| (*a, *n)), 3)
                        .into_iter()
                        .map(|(a, _)| h.albums[a as usize].clone())
                        .collect(),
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
    fn a_listen_counts_for_every_label_on_the_sleeve() {
        let on = |ts, artist: &str, album: &str| StatRow {
            mbid_release: Some(album.into()),
            ..row(ts, artist, "x", Some(album))
        };
        let h = history(
            vec![
                on(T0, "Daft Punk", "Discovery"),
                on(T0 + 1, "Daft Punk", "Homework"),
                on(T0 + 2, "Air", "Moon Safari"),
                on(T0 + 3, "Various Artists", "Source Lab"),
                row(T0 + 4, "Air", "y", Some("Nobody asked")),
                row(T0 + 5, "Air", "z", None),
            ],
            T0 + DAY,
        );
        let release = |title: &str, labels: &[&str]| {
            let r = crate::musicbrainz::ReleaseIssue {
                title: title.into(),
                labels: labels.iter().map(|l| (l.to_lowercase(), l.to_string())).collect(),
                ..Default::default()
            };
            (title.to_string(), r)
        };
        let known = Releases::from([
            release("Discovery", &["Virgin", "Daft Life"]),
            release("Homework", &["Virgin"]),
            release("Moon Safari", &["Source", "Virgin"]),
            release("Source Lab", &["Source"]),
        ]);
        let l = labels(&h, &window("all", T0 + DAY), &known, 2);
        assert_eq!((l.known, l.total), (4, 3));
        let got: Vec<_> = l.rows.iter().map(|r| (r.name.as_str(), r.plays, r.albums)).collect();
        assert_eq!(got, [("Virgin", 3, 3), ("Source", 2, 2)]);
        assert_eq!(l.rows[0].artists, ["Daft Punk", "Air"]);
        assert_eq!(l.rows[1].artists, ["Air"], "Various Artists is nobody");
        assert_eq!((l.rows[0].last, l.rows[0].top.len()), (T0 + 2, 3));
    }
}
