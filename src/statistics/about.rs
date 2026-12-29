//! One artist, album, track, genre or label: its figures, its place among its
//! kind and its history; and the whole ranking its place is in.

use super::*;
use std::collections::HashSet;

/// What a page can be about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Subject {
    Artist,
    Album,
    Track,
    Genre,
    Label,
}

impl Subject {
    /// `artist` or `artists`: a page is about one, a ranking about many.
    pub fn parse(s: &str) -> Option<Subject> {
        Some(match s.strip_suffix('s').unwrap_or(s) {
            "artist" => Subject::Artist,
            "album" => Subject::Album,
            "track" => Subject::Track,
            "genre" => Subject::Genre,
            "label" => Subject::Label,
            _ => return None,
        })
    }
}

/// Which one.
#[derive(Debug, Clone, Default)]
pub struct Named {
    /// The artist, album, track or genre.
    pub name: String,
    /// Whose album or track it is.
    pub artist: String,
    /// A label goes by its MBID: many share a name.
    pub mbid: String,
}

/// A year's top five is a place worth keeping.
const PODIUM: i64 = 5;
const TOP_ALBUMS: usize = 60;
const TOP_ARTISTS: usize = 24;
const TOP_TRACKS: usize = 10;
/// A label's page has a view of its tracks, as long as the one of its albums.
const LABEL_TRACKS: usize = TOP_ALBUMS;

#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
#[schema(as = StatisticsStanding)]
pub struct Standing {
    pub plays: i64,
    /// By plays among everything of its kind, 1 the most; the same plays are
    /// the same place. 0 without plays.
    pub rank: i64,
    /// How many were played at all.
    pub of: i64,
}

/// All-time places as they were. `null` when it had not been played yet.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
#[schema(as = StatisticsRankBefore)]
pub struct RankBefore {
    /// When this month began, in your timezone.
    #[schema(example = 20)]
    pub month: Option<i64>,
    /// When this year began.
    #[schema(example = 34)]
    pub year: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
#[schema(as = StatisticsPlaced)]
pub struct Placed {
    /// 1 to 5.
    pub place: i64,
    /// Oldest first. The current year counts as it stands.
    pub years: Vec<i32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
#[schema(as = StatisticsRepeats)]
pub struct Repeats {
    /// `YYYY-MM`.
    pub month: String,
    pub plays: i64,
    /// Those of a track played before, ever.
    pub again: i64,
}

/// An album with its editions as one.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
#[schema(as = StatisticsAboutAlbum)]
pub struct AboutAlbum {
    #[serde(flatten)]
    pub played: Played,
    /// Different tracks heard of it.
    pub heard: i64,
    /// How many there are, when MusicBrainz has said and it is not fewer
    /// than were heard.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tracks: Option<i64>,
    /// When it first came out: `2013-05-17`, `2013-05` or `2013`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub released: Option<String>,
    /// Differently named editions counted together.
    pub editions: i64,
}

/// Everything a page about one thing says.
#[derive(Debug, Serialize, ToSchema)]
#[schema(as = StatisticsAbout)]
pub struct About {
    #[serde(flatten)]
    pub item: Item,
    /// Its MusicBrainz ID: the artist, the release most of an album's listens
    /// name, the recording or the label.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mbid: Option<String>,
    pub hours: f64,
    /// Unix seconds.
    pub first: i64,
    pub last: i64,
    /// The genres most of its listens carry, up to six.
    pub genres: Vec<String>,
    /// Different ones on its listens.
    pub tracks: i64,
    /// Editions of one release count once.
    pub albums: i64,
    pub artists: i64,
    /// Over everything.
    pub all_time: Standing,
    /// Where `all_time.rank` was.
    pub rank_before: RankBefore,
    /// Since 1 January.
    pub this_year: Standing,
    /// Its share of the plays of its kind, out of 100. A listen is a play of
    /// everyone credited on it, and of every genre and label it has.
    pub share: f64,
    /// Plays of a track already heard before.
    pub again: i64,
    /// The same, month by month from the first to the last.
    pub repeats: Vec<Repeats>,
    /// The years it was among the five most played of its kind; years with
    /// under 100 plays in all are left out.
    pub placed: Vec<Placed>,
    /// Played in every one of those years, when there are two or more.
    pub every_year: bool,
    /// Its first day, and plays a day from there until today.
    pub start_day: String,
    pub daily: Vec<i64>,
    /// The first day of your week, 0 for Sunday.
    pub week_start: u32,
    /// Most played first. A list about itself is empty.
    pub top_albums: Vec<AboutAlbum>,
    pub top_artists: Vec<Played>,
    /// At most 10, and 60 of a label.
    pub top_tracks: Vec<Played>,
    pub timezone: String,
    pub capped: bool,
}

#[derive(Debug, Serialize, ToSchema)]
#[schema(as = StatisticsRanking)]
pub struct Ranking {
    /// How many there are in all.
    pub total: i64,
    pub rows: Vec<Ranked>,
    pub capped: bool,
}

#[derive(Debug, Serialize, ToSchema)]
#[schema(as = StatisticsRankingRow)]
pub struct Ranked {
    /// The same plays are the same place.
    pub place: i64,
    #[serde(flatten)]
    pub played: Played,
    /// A label's, which opens it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mbid: Option<String>,
}

/// One kind's numbering, whatever the kind.
struct Of<'a> {
    h: &'a History,
    subject: Subject,
    /// A label's MBID and name, and each album's labels.
    labels: (Vec<(String, String)>, Vec<Vec<u32>>),
}

impl<'a> Of<'a> {
    fn new(h: &'a History, subject: Subject, releases: &Releases) -> Of<'a> {
        let labels = match subject {
            Subject::Label => labels::by_album(h, releases),
            _ => Default::default(),
        };
        Of { h, subject, labels }
    }

    fn len(&self) -> usize {
        match self.subject {
            Subject::Artist => self.h.artists.len(),
            Subject::Album => self.h.albums.len(),
            Subject::Track => self.h.tracks.len(),
            Subject::Genre => self.h.genres.len(),
            Subject::Label => self.labels.0.len(),
        }
    }

    /// What a listen is a play of.
    fn on<'b>(&'b self, l: &'b Listen) -> &'b [u32] {
        match self.subject {
            Subject::Artist => self.h.credits(l),
            Subject::Album => self.h.of(Kind::Album, l),
            Subject::Track => std::slice::from_ref(&l.track),
            Subject::Genre => self.h.genres_of(l),
            Subject::Label if l.album == NONE => &[],
            Subject::Label => &self.labels.1[l.album as usize],
        }
    }

    fn item(&self, id: u32) -> Item {
        let i = id as usize;
        let named = |name: &str| Item { name: name.to_string(), ..Default::default() };
        match self.subject {
            Subject::Artist => self.h.artists[i].clone(),
            Subject::Album => self.h.albums[i].clone(),
            Subject::Track => self.h.tracks[i].clone(),
            Subject::Genre => named(&self.h.genres[i]),
            Subject::Label => named(&self.labels.0[i].1),
        }
    }

    fn find(&self, want: &Named) -> Option<u32> {
        let same = |a: &str, b: &str| a.trim().to_lowercase() == b.trim().to_lowercase();
        let by = |i: &Item| {
            same(&i.name, &want.name) && same(i.artist.as_deref().unwrap_or(""), &want.artist)
        };
        let at = match self.subject {
            Subject::Artist => self.h.artists.iter().position(|a| same(&a.name, &want.name)),
            Subject::Album => self.h.albums.iter().position(by),
            Subject::Track => self.h.tracks.iter().position(by),
            Subject::Genre => self.h.genres.iter().position(|g| same(g, &want.name)),
            Subject::Label => self.labels.0.iter().position(|(mbid, _)| *mbid == want.mbid),
        };
        at.map(|i| i as u32)
    }

    /// `(plays, seconds)` of each.
    fn tally(&self, listens: &[Listen]) -> Vec<(i64, i64)> {
        let mut out = vec![(0, 0); self.len()];
        for l in listens {
            for &id in self.on(l) {
                out[id as usize].0 += 1;
                out[id as usize].1 += l.secs;
            }
        }
        out
    }
}

fn standing(tally: &[(i64, i64)], id: u32) -> Standing {
    let plays = tally[id as usize].0;
    let above = tally.iter().filter(|t| t.0 > plays).count() as i64;
    Standing {
        plays,
        rank: if plays > 0 { above + 1 } else { 0 },
        of: tally.iter().filter(|t| t.0 > 0).count() as i64,
    }
}

/// The albums among `listens`, editions of one release group as one: how many,
/// and the most played.
fn albums(h: &History, listens: &[&Listen], releases: &Releases) -> (i64, Vec<AboutAlbum>) {
    let issues = h.issues(releases);
    // The group's most-played album stands for it.
    let mut plays: HashMap<u32, (i64, i64)> = HashMap::new();
    for l in listens.iter().filter(|l| l.album != NONE) {
        let p = plays.entry(l.album).or_default();
        p.0 += 1;
        p.1 += l.secs;
    }
    let mut groups: Vec<(u32, (i64, i64), Vec<u32>)> = Vec::new();
    let mut by_group: HashMap<&str, usize> = HashMap::new();
    for (id, _) in top_by(plays.iter().map(|(id, p)| (*id, p.0)), usize::MAX) {
        let p = plays[&id];
        let at = issues[id as usize].group.as_deref().map(|g| {
            let next = groups.len();
            *by_group.entry(g).or_insert(next)
        });
        match at.filter(|at| *at < groups.len()) {
            Some(at) => {
                let g = &mut groups[at];
                g.1 = (g.1 .0 + p.0, g.1 .1 + p.1);
                g.2.push(id);
            }
            None => groups.push((id, p, vec![id])),
        }
    }
    groups.sort_by_key(|g| std::cmp::Reverse(g.1 .0));
    let count = groups.len() as i64;
    groups.truncate(TOP_ALBUMS);

    // What was heard of a record counts whoever sang it.
    let slot: HashMap<u32, usize> =
        groups.iter().enumerate().flat_map(|(i, g)| g.2.iter().map(move |a| (*a, i))).collect();
    let mut heard: Vec<HashSet<String>> = vec![HashSet::new(); groups.len()];
    let mut seen: HashSet<(usize, u32)> = HashSet::new();
    for l in &h.listens {
        if let Some(&i) = slot.get(&l.album) {
            if seen.insert((i, l.track)) {
                heard[i].insert(h.tracks[l.track as usize].name.to_lowercase());
            }
        }
    }
    let top = groups
        .into_iter()
        .zip(heard)
        .map(|((id, p, editions), heard)| {
            let heard = heard.len() as i64;
            let issue = &issues[id as usize];
            AboutAlbum {
                played: h.played(Kind::Album, id, p),
                heard,
                tracks: issue.tracks.filter(|n| *n >= heard),
                released: issue.released.clone(),
                editions: editions.len() as i64,
            }
        })
        .collect();
    (count, top)
}

fn genres(h: &History, listens: &[&Listen]) -> Vec<String> {
    let mut plays: HashMap<u32, i64> = HashMap::new();
    for g in listens.iter().flat_map(|l| h.genres_of(l)) {
        *plays.entry(*g).or_default() += 1;
    }
    top_by(plays.into_iter(), 6).into_iter().map(|(g, _)| h.genres[g as usize].clone()).collect()
}

/// `None` when it was never played.
pub fn about(h: &History, subject: Subject, want: &Named, releases: &Releases) -> Option<About> {
    let of = Of::new(h, subject, releases);
    let id = of.find(want)?;
    let mine: Vec<&Listen> = h.listens.iter().filter(|l| of.on(l).contains(&id)).collect();
    let (first, last) = (*mine.first()?, *mine.last()?);
    let tally = of.tally(&h.listens);

    // A repeat is of a track heard before anywhere: an album's opener is no
    // news to whoever had the single.
    let mut heard = vec![false; h.tracks.len()];
    let mut seen = HashSet::new();
    let mut months: Vec<(i64, i64)> = vec![(0, 0); (last.month - first.month + 1).max(1) as usize];
    let mut daily = vec![0i64; (h.today().max(last.day) - first.day + 1) as usize];
    let mut artists = HashSet::new();
    for l in &h.listens {
        let again = std::mem::replace(&mut heard[l.track as usize], true);
        if !of.on(l).contains(&id) {
            continue;
        }
        let m = &mut months[(l.month - first.month) as usize];
        m.0 += 1;
        m.1 += i64::from(again);
        seen.insert(l.track);
        daily[(l.day - first.day) as usize] += 1;
        artists.extend(h.credits(l).iter().copied());
    }

    let mut placed: Vec<Placed> = Vec::new();
    let years: Vec<_> = returning::by_year(h)
        .into_iter()
        .filter(|(_, l)| l.len() >= returning::YEAR_FLOOR)
        .collect();
    let mut every_year = years.len() > 1;
    for (year, listens) in years {
        let s = standing(&of.tally(listens), id);
        every_year &= s.plays > 0;
        if (1..=PODIUM).contains(&s.rank) {
            match placed.iter_mut().find(|p| p.place == s.rank) {
                Some(p) => p.years.push(year),
                None => placed.push(Placed { place: s.rank, years: vec![year] }),
            }
        }
    }
    placed.sort_by_key(|p| p.place);

    let this_year = Window::parse(Some("this_year"), h.now, h.tz)?;
    let month = crate::analytics::local(h.now, h.tz).format("%Y-%m").to_string();
    let this_month = Window::parse(Some(&month), h.now, h.tz)?;
    let rank_at_start = |w: &Window| {
        let s = standing(&of.tally(h.between(None, w.start)), id);
        (s.rank > 0).then_some(s.rank)
    };
    let mut counts = Tally {
        plays: 0,
        secs: 0,
        artists: vec![(0, 0); h.artists.len()],
        albums: Vec::new(),
        tracks: vec![(0, 0); h.tracks.len()],
    };
    for l in &mine {
        for &a in h.credits(l) {
            counts.artists[a as usize].0 += 1;
            counts.artists[a as usize].1 += l.secs;
        }
        counts.tracks[l.track as usize].0 += 1;
        counts.tracks[l.track as usize].1 += l.secs;
    }
    let top = |kind: Kind, n: usize| -> Vec<Played> {
        top_by(counts.of(kind).iter().enumerate().map(|(i, p)| (i as u32, p.0)), n)
            .into_iter()
            .map(|(i, _)| h.played(kind, i, counts.of(kind)[i as usize]))
            .collect()
    };
    let everything: i64 = tally.iter().map(|t| t.0).sum();
    let (album_count, top_albums) = albums(h, &mine, releases);
    Some(About {
        item: of.item(id),
        mbid: match subject {
            Subject::Album => h.release_of(id, releases),
            Subject::Label => Some(want.mbid.clone()),
            _ => None,
        },
        hours: hours(tally[id as usize].1),
        first: first.ts,
        last: last.ts,
        genres: match subject {
            Subject::Genre => Vec::new(),
            _ => genres(h, &mine),
        },
        tracks: seen.len() as i64,
        albums: album_count,
        artists: artists.len() as i64,
        all_time: standing(&tally, id),
        rank_before: RankBefore {
            month: rank_at_start(&this_month),
            year: rank_at_start(&this_year),
        },
        this_year: standing(&of.tally(h.within(&this_year)), id),
        share: (tally[id as usize].0 as f64 * 1000.0 / everything.max(1) as f64).round() / 10.0,
        again: months.iter().map(|m| m.1).sum(),
        repeats: months
            .iter()
            .enumerate()
            .map(|(i, m)| Repeats {
                month: iso_month(first.month + i as i32),
                plays: m.0,
                again: m.1,
            })
            .collect(),
        placed,
        every_year,
        start_day: iso(first.day),
        daily,
        week_start: h.week_start,
        top_albums: match subject {
            Subject::Album => Vec::new(),
            _ => top_albums,
        },
        top_artists: match subject {
            Subject::Artist => Vec::new(),
            _ => top(Kind::Artist, TOP_ARTISTS),
        },
        top_tracks: match subject {
            Subject::Track => Vec::new(),
            Subject::Label => top(Kind::Track, LABEL_TRACKS),
            _ => top(Kind::Track, TOP_TRACKS),
        },
        timezone: h.tz.name().to_string(),
        capped: h.capped,
    })
}

/// Everything of one kind, most played first, from `offset` on.
pub fn ranking(
    h: &History,
    w: &Window,
    subject: Subject,
    releases: &Releases,
    by_hours: bool,
    (offset, limit): (usize, usize),
) -> Ranking {
    let of = Of::new(h, subject, releases);
    let listens = h.within(w);
    let tally = of.tally(listens);
    let value = |t: &(i64, i64)| if by_hours { t.1 } else { t.0 };
    let all = top_by(tally.iter().enumerate().map(|(i, t)| (i as u32, value(t))), usize::MAX);
    let page: Vec<(u32, i64)> = all.iter().skip(offset).take(limit).copied().collect();

    // A label has no picture of its own: its most-played album's cover.
    let mut covers: HashMap<u32, HashMap<u32, i64>> = HashMap::new();
    if subject == Subject::Label {
        for l in listens {
            for id in of.on(l) {
                if page.iter().any(|(p, _)| p == id) {
                    *covers.entry(*id).or_default().entry(l.album).or_default() += 1;
                }
            }
        }
    }
    let cover = |id: u32| {
        let on = covers.get(&id)?;
        top_by(on.iter().map(|(a, n)| (*a, *n)), usize::MAX)
            .into_iter()
            .find_map(|(a, _)| h.albums[a as usize].image_url.clone())
    };
    Ranking {
        total: all.len() as i64,
        rows: page
            .into_iter()
            .map(|(id, v)| {
                let (plays, secs) = tally[id as usize];
                let mut item = of.item(id);
                if subject == Subject::Label {
                    item.image_url = cover(id);
                }
                Ranked {
                    // `all` is in order, so everything above has more.
                    place: all.partition_point(|(_, x)| *x > v) as i64 + 1,
                    played: Played { item, plays, hours: hours(secs) },
                    mbid: match subject {
                        Subject::Label => Some(of.labels.0[id as usize].0.clone()),
                        _ => None,
                    },
                }
            })
            .collect(),
        capped: h.capped,
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use super::*;

    fn want(name: &str, artist: &str) -> Named {
        Named { name: name.into(), artist: artist.into(), ..Default::default() }
    }

    fn release(title: &str, group: &str, tracks: i64) -> crate::musicbrainz::ReleaseIssue {
        crate::musicbrainz::ReleaseIssue {
            title: title.into(),
            group_mbid: Some(group.into()),
            tracks: Some(tracks),
            labels: vec![("l1".into(), "Epic".into())],
            ..Default::default()
        }
    }

    #[test]
    fn a_place_is_shared_and_a_page_agrees_with_the_ranking() {
        let rows = ["A", "A", "A", "B", "B", "C", "C", "D"];
        let rows = rows.iter().enumerate().map(|(i, a)| row(T0 + i as i64, a, "x", None));
        let h = history(rows.collect(), T0 + DAY);
        let none = Releases::new();
        let all = window("all", T0 + DAY);
        let r = ranking(&h, &all, Subject::Artist, &none, false, (1, 3));
        let got: Vec<_> = r.rows.iter().map(|r| (r.played.item.name.as_str(), r.place)).collect();
        assert_eq!((r.total, got), (4, vec![("B", 2), ("C", 2), ("D", 4)]));
        for (name, rank) in [("a", 1), ("C", 2), ("D", 4)] {
            let a = about(&h, Subject::Artist, &want(name, ""), &none).unwrap();
            assert_eq!((a.all_time.rank, a.all_time.of), (rank, 4), "{name}");
        }
        assert!(about(&h, Subject::Artist, &want("Nobody", ""), &none).is_none());
        // A title is only a track with its artist.
        let t = about(&h, Subject::Track, &want("x", "B"), &none).unwrap();
        assert_eq!((t.all_time.plays, t.again), (2, 1));
        assert!(about(&h, Subject::Track, &want("x", ""), &none).is_none());
    }

    #[test]
    fn a_place_is_held_against_the_start_of_the_month_and_of_the_year() {
        // Now is 5 March 2026: A led until B passed it in February; C is new
        // this month, and D since January.
        let now = T0 + 59 * DAY;
        let mut rows = Vec::new();
        for (days, artist, n) in
            [(-30, "A", 5), (-29, "B", 3), (10, "D", 1), (40, "B", 4), (57, "D", 7), (58, "C", 2)]
        {
            rows.extend((0..n).map(|i| row(T0 + days * DAY + i, artist, "x", None)));
        }
        let h = history(rows, now);
        for (name, rank, month, year) in [
            ("A", 3, Some(2), Some(1)),
            ("B", 2, Some(1), Some(2)),
            ("C", 4, None, None),
            ("D", 1, Some(3), None),
        ] {
            let a = about(&h, Subject::Artist, &want(name, ""), &Releases::new()).unwrap();
            assert_eq!(
                (a.all_time.rank, a.rank_before),
                (rank, RankBefore { month, year }),
                "{name}"
            );
        }
    }

    #[test]
    fn repeats_and_days_run_from_the_first_play() {
        let h = history(
            vec![
                row(T0, "A", "x", Some("One")),
                row(T0 + DAY, "A", "x", Some("One")),
                row(T0 + 60 * DAY, "A", "y", None),
                row(T0 + 61 * DAY, "A", "x", None),
            ],
            T0 + 62 * DAY,
        );
        let a = about(&h, Subject::Artist, &want("A", ""), &Releases::new()).unwrap();
        let got: Vec<_> = a.repeats.iter().map(|m| (m.plays, m.again)).collect();
        assert_eq!(got, [(2, 1), (0, 0), (2, 1)]);
        assert_eq!((a.again, a.tracks, a.albums), (2, 2, 1));
        assert_eq!((a.daily.len(), a.daily[0], a.start_day.as_str()), (63, 1, "2026-01-05"));
        assert_eq!(a.share, 100.0);
    }

    #[test]
    fn a_song_known_from_the_single_is_a_repeat_on_the_album() {
        let h = history(
            vec![
                row(T0, "A", "x", Some("Single")),
                row(T0 + DAY, "A", "x", Some("Album")),
                row(T0 + 2 * DAY, "A", "y", Some("Album")),
            ],
            T0 + 3 * DAY,
        );
        let a = about(&h, Subject::Album, &want("Album", "A"), &Releases::new()).unwrap();
        assert_eq!((a.all_time.plays, a.tracks, a.again), (2, 2, 1));
        assert_eq!(a.repeats.iter().map(|m| (m.plays, m.again)).collect::<Vec<_>>(), [(2, 1)]);
    }

    #[test]
    fn editions_are_one_album_and_its_tracks_are_counted_once() {
        let on = |i: i64, title: &str, album: &str, mbid: &str| StatRow {
            mbid_release: Some(mbid.into()),
            ..row(T0 + i, "MJ", title, Some(album))
        };
        let h = history(
            vec![
                on(0, "Jam", "Dangerous", "r1"),
                on(1, "Jam", "Dangerous (Special Edition)", "r2"),
                on(2, "Heal the World", "Dangerous (Special Edition)", "r2"),
                on(3, "Bad", "Bad", "r3"),
            ],
            T0 + DAY,
        );
        let known = Releases::from([
            ("r1".to_string(), release("Dangerous", "g1", 14)),
            ("r2".to_string(), release("Dangerous (Special Edition)", "g1", 25)),
            ("r3".to_string(), release("Bad", "g2", 0)),
        ]);
        let label = Named { mbid: "l1".into(), ..Default::default() };
        let l = about(&h, Subject::Label, &label, &known).unwrap();
        assert_eq!((l.item.name.as_str(), l.albums), ("Epic", 2));
        let a = &l.top_albums[0];
        assert_eq!((a.played.plays, a.editions, a.heard, a.tracks), (3, 2, 2, Some(25)));
        assert_eq!(l.top_albums[1].tracks, None, "fewer than were heard is no count");
        let one = about(&h, Subject::Album, &want("Bad", "MJ"), &known).unwrap();
        assert_eq!(one.mbid.as_deref(), Some("r3"));
        let r = ranking(&h, &window("all", T0), Subject::Label, &known, false, (0, 9));
        assert_eq!((r.total, r.rows[0].mbid.as_deref()), (1, Some("l1")));
    }

    #[test]
    fn a_label_lists_more_tracks_than_other_pages() {
        let rows = (0..70).map(|i| StatRow {
            mbid_release: Some("r1".into()),
            ..row(T0 + i, "A", &format!("t{i}"), Some("Box"))
        });
        let h = history(rows.collect(), T0 + DAY);
        let known = Releases::from([("r1".to_string(), release("Box", "g1", 70))]);
        let label = Named { mbid: "l1".into(), ..Default::default() };
        let l = about(&h, Subject::Label, &label, &known).unwrap();
        assert_eq!((l.tracks, l.top_tracks.len()), (70, LABEL_TRACKS));
        let a = about(&h, Subject::Artist, &want("A", ""), &known).unwrap();
        assert_eq!(a.top_tracks.len(), TOP_TRACKS);
    }

    #[test]
    fn a_year_counts_once_it_holds_a_hundred_plays() {
        let year = 365 * DAY;
        let mut rows = Vec::new();
        // 2024 and 2025 in full, and nine plays in 2023.
        for (back, n) in [(3, 9), (2, 100), (1, 100)] {
            for i in 0..n {
                let artist = if i % 10 < 6 { "A" } else { "B" };
                rows.push(row(T0 - back * year + i, artist, "x", None));
            }
        }
        let h = history(rows, T0);
        let a = about(&h, Subject::Artist, &want("A", ""), &Releases::new()).unwrap();
        assert_eq!(a.placed, [Placed { place: 1, years: vec![2024, 2025] }]);
        assert!(a.every_year);
        let b = about(&h, Subject::Artist, &want("B", ""), &Releases::new()).unwrap();
        assert_eq!(b.placed[0].place, 2);
        assert_eq!((b.this_year.plays, b.this_year.rank), (0, 0));
    }
}
