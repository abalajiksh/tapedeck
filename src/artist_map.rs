//! Similar artists and the Artist Map (#160): similarity from genres alone.
//!
//! An artist's genres are the MusicBrainz tags on the owner's own listens of
//! them, matched to Every Noise genres by `genre_key`. Each artist sits at the
//! play-weighted centroid of its genres in Every Noise space, so a position is
//! **artist-level**, never finer. Two artists are similar by
//!
//! ```text
//! sim(a, b) = 0.6 · jaccard(genres(a), genres(b)) + 0.4 · (1 − min(1, d / D))
//! ```
//!
//! with `d` the distance between their centroids in true map coordinates.
//! Every Noise's exemplar artists for an artist's genres are the "New to you"
//! names: never the owner's history, and every path that shows them says so.
//!
//! Computed here in Rust, because the genres live in the Every Noise store
//! (a separate database) and the listens in the main one; cached per user by
//! `db::artist_map`, recomputed by [`spawn_worker`], never on a request.
//! Sonic similarity (AudioMuse-AI, vafthrudnir) can join later as another
//! `source` beside `genre`.

use std::collections::{BTreeSet, HashMap, HashSet};

/// The distance at which the spatial half of the score reaches zero, in map
/// units. The map is 1,500 wide, so this is "the far side of the map".
pub const DISTANCE_CUTOFF: f64 = 1500.0;
/// Similar artists kept per artist, from the history.
pub const KEEP_PER_ARTIST: usize = 24;
/// "New to you" exemplars kept per artist.
pub const EXEMPLARS_PER_ARTIST: usize = 4;
/// Below this a pair isn't worth keeping at all.
pub const MIN_SCORE: f64 = 0.2;
/// A genre has to carry this share of an artist's placed plays to be one of
/// its genres: a single album tagged "jazz" doesn't make a pop singer jazz.
const GENRE_SHARE: f64 = 0.05;
/// And at most this many genres per artist, the biggest first.
const MAX_GENRES: usize = 12;

/// An Every Noise genre: its slug (the store's key) and where it sits.
#[derive(Debug, Clone)]
pub struct GenrePoint {
    pub slug: String,
    pub name: String,
    pub x: f64,
    pub y: f64,
}

/// One of the owner's artists as the history has it.
#[derive(Debug, Clone)]
pub struct HistoryArtist {
    /// `scrobble_artists.artist_key`.
    pub key: String,
    pub name: String,
    /// Every counted listen crediting them, tagged or not.
    pub plays: i64,
    /// `(tag as sent, plays)` for the listens that carry tags.
    pub tags: Vec<(String, i64)>,
}

/// An artist placed on the map, with the genres that define them.
#[derive(Debug, Clone, PartialEq)]
pub struct Placed {
    pub key: String,
    pub name: String,
    pub plays: i64,
    pub x: f64,
    pub y: f64,
    /// Genre keys, biggest first.
    pub genres: Vec<String>,
}

/// One similarity link from an artist.
#[derive(Debug, Clone, PartialEq)]
pub struct Link {
    pub from: String,
    /// The other artist's key: an `artist_key` from the history, or for an
    /// exemplar the store's `norm_name` prefixed with `x:`.
    pub to: String,
    pub to_name: String,
    pub in_history: bool,
    pub score: f64,
    /// Display names of the genres they share.
    pub shared: Vec<String>,
    /// Where the other artist sits.
    pub x: f64,
    pub y: f64,
}

/// An Every Noise exemplar: the genres (slugs) it is listed under.
#[derive(Debug, Clone)]
pub struct Exemplar {
    pub name: String,
    pub norm: String,
    pub slugs: Vec<String>,
}

/// A small fixed nudge from the name, so artists of one genre don't stack.
/// Deterministic: the map looks the same on every visit.
fn jitter(key: &str) -> (f64, f64) {
    // FNV-1a: stable across Rust versions, unlike the std hasher.
    let mut h: u64 = 0xcbf29ce484222325;
    for b in key.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    let a = (h & 0xffff) as f64 / 65535.0 - 0.5;
    let b = ((h >> 16) & 0xffff) as f64 / 65535.0 - 0.5;
    // The map is fifteen times taller than wide and drawn compressed, so the
    // vertical nudge is larger to look the same.
    (a * 16.0, b * 160.0)
}

/// Place every artist whose tags land on the map. `points` is keyed by
/// `genre_key`. Artists with no placed tag are left out: there is nowhere to
/// put them, and the caller counts them as unplaced.
pub fn place(artists: &[HistoryArtist], points: &HashMap<String, GenrePoint>) -> Vec<Placed> {
    let mut out = Vec::new();
    for a in artists {
        // Several spellings of one tag ("hip hop", "hip-hop") fold to one key.
        let mut by_key: HashMap<String, i64> = HashMap::new();
        for (tag, plays) in &a.tags {
            let k = crate::everynoise::store::genre_key(tag);
            if points.contains_key(&k) && *plays > 0 {
                *by_key.entry(k).or_default() += plays;
            }
        }
        let total: i64 = by_key.values().sum();
        if total == 0 {
            continue;
        }
        let (mut sx, mut sy) = (0.0, 0.0);
        for (k, p) in &by_key {
            let g = &points[k];
            sx += g.x * *p as f64;
            sy += g.y * *p as f64;
        }
        let mut genres: Vec<(String, i64)> =
            by_key.into_iter().filter(|(_, p)| *p as f64 >= total as f64 * GENRE_SHARE).collect();
        genres.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        genres.truncate(MAX_GENRES);
        let (jx, jy) = jitter(&a.key);
        out.push(Placed {
            key: a.key.clone(),
            name: a.name.clone(),
            plays: a.plays,
            x: sx / total as f64 + jx,
            y: sy / total as f64 + jy,
            genres: genres.into_iter().map(|(k, _)| k).collect(),
        });
    }
    out
}

/// The score, from the size of the two genre sets, what they share, and the
/// distance between the artists.
pub fn score(shared: usize, a_len: usize, b_len: usize, distance: f64) -> f64 {
    let union = a_len + b_len - shared;
    let jaccard = if union == 0 { 0.0 } else { shared as f64 / union as f64 };
    0.6 * jaccard + 0.4 * (1.0 - (distance / DISTANCE_CUTOFF).min(1.0))
}

fn distance(a: (f64, f64), b: (f64, f64)) -> f64 {
    ((a.0 - b.0).powi(2) + (a.1 - b.1).powi(2)).sqrt()
}

/// Keep the best `n` by score, ties broken by plays then name, so the result
/// never depends on hash order.
fn best(mut links: Vec<(Link, i64)>, n: usize) -> Vec<Link> {
    links.sort_by(|a, b| {
        b.0.score
            .total_cmp(&a.0.score)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| a.0.to_name.cmp(&b.0.to_name))
    });
    links.truncate(n);
    links.into_iter().map(|(l, _)| l).collect()
}

/// Similar artists from the history. Only pairs that share a genre are
/// compared: without one, the score can't reach `MIN_SCORE` from distance
/// alone unless two centroids nearly coincide, and comparing every pair of a
/// 4,000-artist history would be sixteen million comparisons for nothing.
pub fn similar(placed: &[Placed], points: &HashMap<String, GenrePoint>) -> Vec<Link> {
    let mut postings: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, a) in placed.iter().enumerate() {
        for g in &a.genres {
            postings.entry(g.as_str()).or_default().push(i);
        }
    }
    let mut out = Vec::new();
    for (i, a) in placed.iter().enumerate() {
        let mut shared: HashMap<usize, Vec<&str>> = HashMap::new();
        for g in &a.genres {
            for &j in &postings[g.as_str()] {
                if j != i {
                    shared.entry(j).or_default().push(g.as_str());
                }
            }
        }
        let mut links = Vec::with_capacity(shared.len());
        for (j, genres) in shared {
            let b = &placed[j];
            let s = score(
                genres.len(),
                a.genres.len(),
                b.genres.len(),
                distance((a.x, a.y), (b.x, b.y)),
            );
            if s < MIN_SCORE {
                continue;
            }
            links.push((
                Link {
                    from: a.key.clone(),
                    to: b.key.clone(),
                    to_name: b.name.clone(),
                    in_history: true,
                    score: s,
                    shared: genres.iter().take(3).map(|k| points[*k].name.clone()).collect(),
                    x: b.x,
                    y: b.y,
                },
                b.plays,
            ));
        }
        out.extend(best(links, KEEP_PER_ARTIST));
    }
    out
}

/// "New to you": Every Noise exemplars of an artist's genres that aren't in
/// the history. `known` holds `db::normalise_artist` of every history name,
/// the store's own identity for an exemplar. `slug_key` maps a slug to its
/// `genre_key`.
pub fn exemplar_links(
    placed: &[Placed],
    exemplars: &[Exemplar],
    points: &HashMap<String, GenrePoint>,
    known: &HashSet<String>,
) -> Vec<Link> {
    let slug_key: HashMap<&str, &str> =
        points.iter().map(|(k, g)| (g.slug.as_str(), k.as_str())).collect();
    // Each exemplar's genres and centroid, once.
    struct Ex<'a> {
        name: &'a str,
        norm: &'a str,
        genres: BTreeSet<&'a str>,
        at: (f64, f64),
    }
    let mut by_genre: HashMap<&str, Vec<usize>> = HashMap::new();
    let mut exs: Vec<Ex> = Vec::new();
    for e in exemplars {
        if known.contains(&e.norm) {
            continue;
        }
        let genres: BTreeSet<&str> =
            e.slugs.iter().filter_map(|s| slug_key.get(s.as_str()).copied()).collect();
        if genres.is_empty() {
            continue;
        }
        let n = genres.len() as f64;
        let at =
            genres.iter().fold((0.0, 0.0), |acc, k| (acc.0 + points[*k].x, acc.1 + points[*k].y));
        let (jx, jy) = jitter(&e.norm);
        let idx = exs.len();
        for g in &genres {
            by_genre.entry(g).or_default().push(idx);
        }
        exs.push(Ex { name: &e.name, norm: &e.norm, genres, at: (at.0 / n + jx, at.1 / n + jy) });
    }
    let mut out = Vec::new();
    for a in placed {
        let mine: BTreeSet<&str> = a.genres.iter().map(String::as_str).collect();
        let mut seen = HashSet::new();
        let mut links = Vec::new();
        for g in &a.genres {
            for &i in by_genre.get(g.as_str()).map(Vec::as_slice).unwrap_or_default() {
                if !seen.insert(i) {
                    continue;
                }
                let e = &exs[i];
                let shared: Vec<&str> =
                    a.genres.iter().map(String::as_str).filter(|k| e.genres.contains(k)).collect();
                let s = score(shared.len(), mine.len(), e.genres.len(), distance((a.x, a.y), e.at));
                if s < MIN_SCORE {
                    continue;
                }
                links.push((
                    Link {
                        from: a.key.clone(),
                        to: format!("x:{}", e.norm),
                        to_name: e.name.to_string(),
                        in_history: false,
                        score: s,
                        shared: shared.iter().take(3).map(|k| points[*k].name.clone()).collect(),
                        x: e.at.0,
                        y: e.at.1,
                    },
                    0,
                ));
            }
        }
        out.extend(best(links, EXEMPLARS_PER_ARTIST));
    }
    out
}

// ---------------------------------------------------------------- the pass

use crate::db::Database;
use crate::everynoise::store::EveryNoiseStore;
use std::sync::Arc;
use tracing::{info, warn};

/// How often the worker looks for histories that moved.
const TICK: std::time::Duration = std::time::Duration::from_secs(600);
/// A map is recomputed at most this often, however busy the history: a pass
/// reads the whole history, and an hour-old map is still the same map.
const MIN_AGE_SECS: i64 = 3600;
/// Exemplars read per genre, before scoring keeps the best few per artist.
const EXEMPLARS_PER_GENRE: usize = 8;
/// Exemplars are looked up for each artist's biggest genres only.
const EXEMPLAR_GENRES: usize = 3;

/// What the map is computed from, in both databases. The store's counts make
/// a new scrape a reason to recompute.
pub async fn fingerprint(
    db: &Database,
    store: &EveryNoiseStore,
    user_id: i64,
) -> Result<String, sqlx::Error> {
    let mine = db.artist_map_fingerprint(user_id).await?;
    let held = store.summary().await?;
    Ok(format!("{mine}:{}:{}", held.genres, held.artists))
}

/// Recompute one user's map and similar artists. `None` when there is no
/// genre map to place anyone on yet, in which case nothing is written.
pub async fn recompute(
    db: &Database,
    store: &EveryNoiseStore,
    user_id: i64,
    fingerprint: &str,
) -> Result<Option<(usize, usize)>, sqlx::Error> {
    let index = store.genre_index().await?;
    if index.is_empty() {
        return Ok(None);
    }
    let points: HashMap<String, GenrePoint> = index
        .into_iter()
        .map(|(slug, name, key, x, y)| (key, GenrePoint { slug, name, x, y }))
        .collect();
    let history = db.artist_map_history(user_id).await?;
    let placed = place(&history, &points);
    let mut links = similar(&placed, &points);

    let slugs: BTreeSet<String> = placed
        .iter()
        .flat_map(|p| p.genres.iter().take(EXEMPLAR_GENRES))
        .map(|k| points[k].slug.clone())
        .collect();
    let slugs: Vec<String> = slugs.into_iter().collect();
    let names = store.exemplar_names(&slugs, EXEMPLARS_PER_GENRE).await?;
    if !names.is_empty() {
        let norms: Vec<String> = names.iter().map(|(_, n)| n.clone()).collect();
        let mut listed: HashMap<String, Vec<String>> = HashMap::new();
        for (norm, slug) in store.slugs_of_artists(&norms).await? {
            listed.entry(norm).or_default().push(slug);
        }
        let exemplars: Vec<Exemplar> = names
            .into_iter()
            .map(|(name, norm)| Exemplar {
                slugs: listed.remove(&norm).unwrap_or_default(),
                name,
                norm,
            })
            .collect();
        let known: HashSet<String> =
            history.iter().map(|a| crate::db::normalise_artist(&a.name)).collect();
        links.extend(exemplar_links(&placed, &exemplars, &points, &known));
    }
    db.put_artist_map(user_id, fingerprint, history.len() as i64, &placed, &links).await?;
    Ok(Some((placed.len(), links.len())))
}

/// Keep every user's map in step with their history, in the background.
pub fn spawn_worker(
    db: Arc<Database>,
    store: EveryNoiseStore,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        if crate::replica::is_replica() {
            return;
        }
        loop {
            match db.artist_map_users().await {
                Ok(users) => {
                    for uid in users {
                        if *shutdown.borrow() {
                            return;
                        }
                        let fp = match fingerprint(&db, &store, uid).await {
                            Ok(f) => f,
                            Err(e) => {
                                warn!("🧭 Artist map: could not read user {uid}'s history: {e}");
                                continue;
                            }
                        };
                        // Unreadable is skipped and said, not taken for "never
                        // drawn": that would redraw the map on every tick.
                        let state = match db.artist_map_state(uid).await {
                            Ok(s) => s,
                            Err(e) => {
                                warn!("🧭 Artist map: could not read user {uid}'s last pass: {e}");
                                continue;
                            }
                        };
                        let now = chrono::Utc::now().timestamp();
                        let due = match &state {
                            None => true,
                            Some(s) => s.fingerprint != fp && now - s.computed_at >= MIN_AGE_SECS,
                        };
                        if !due {
                            continue;
                        }
                        let started = std::time::Instant::now();
                        match recompute(&db, &store, uid, &fp).await {
                            Ok(Some((placed, links))) => info!(
                                "🧭 Artist map for user {uid}: {placed} artists placed, {links} links, in {:.1}s",
                                started.elapsed().as_secs_f64()
                            ),
                            Ok(None) => {}
                            Err(e) => warn!("🧭 Artist map for user {uid} failed: {e}"),
                        }
                        tokio::task::yield_now().await;
                    }
                }
                Err(e) => warn!("🧭 Artist map: could not list users: {e}"),
            }
            tokio::select! {
                _ = tokio::time::sleep(TICK) => {}
                _ = shutdown.changed() => return,
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn points() -> HashMap<String, GenrePoint> {
        [
            ("frenchpop", "french pop", 400.0, 8800.0),
            ("chanson", "chanson", 420.0, 8900.0),
            ("frenchindiepop", "french indie pop", 405.0, 8760.0),
            ("deathmetal", "death metal", 1300.0, 2000.0),
            ("idm", "idm", 900.0, 15000.0),
        ]
        .into_iter()
        .map(|(k, n, x, y)| {
            (k.to_string(), GenrePoint { slug: n.replace(' ', ""), name: n.to_string(), x, y })
        })
        .collect()
    }

    fn artist(key: &str, plays: i64, tags: &[(&str, i64)]) -> HistoryArtist {
        HistoryArtist {
            key: key.into(),
            name: key.into(),
            plays,
            tags: tags.iter().map(|(t, p)| (t.to_string(), *p)).collect(),
        }
    }

    #[test]
    fn an_artist_sits_at_the_play_weighted_centroid_of_their_genres() {
        let p = place(
            &[artist("alizée", 100, &[("French Pop", 30), ("chanson", 10), ("saxophone", 50)])],
            &points(),
        );
        assert_eq!(p.len(), 1);
        let (jx, jy) = jitter("alizée");
        // (400·30 + 420·10) / 40 = 405; "saxophone" has no place on the map.
        assert!((p[0].x - jx - 405.0).abs() < 1e-9);
        assert!((p[0].y - jy - 8825.0).abs() < 1e-9);
        assert_eq!(p[0].genres, vec!["frenchpop", "chanson"]);
    }

    #[test]
    fn a_stray_tag_is_not_one_of_their_genres_and_an_untagged_artist_is_unplaced() {
        let p = place(
            &[
                artist("a", 100, &[("french pop", 99), ("death metal", 1)]),
                artist("b", 50, &[("polka", 10)]),
            ],
            &points(),
        );
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].genres, vec!["frenchpop"]);
    }

    #[test]
    fn the_score_mixes_shared_genres_and_distance() {
        assert!((score(2, 2, 2, 0.0) - 1.0).abs() < 1e-9);
        assert!((score(1, 2, 2, 750.0) - (0.6 / 3.0 + 0.2)).abs() < 1e-9);
        assert!((score(0, 2, 2, 5000.0)).abs() < 1e-9);
    }

    #[test]
    fn similar_artists_share_a_genre_and_rank_by_score() {
        let pts = points();
        let placed = place(
            &[
                artist("alizée", 100, &[("french pop", 12), ("chanson", 10)]),
                artist("cœur de pirate", 80, &[("french pop", 10), ("chanson", 5)]),
                artist("zaz", 40, &[("chanson", 10)]),
                artist("cannibal corpse", 500, &[("death metal", 10)]),
            ],
            &pts,
        );
        let links = similar(&placed, &pts);
        let from_alizee: Vec<&Link> = links.iter().filter(|l| l.from == "alizée").collect();
        assert_eq!(from_alizee[0].to, "cœur de pirate");
        assert_eq!(from_alizee[0].shared, vec!["french pop", "chanson"]);
        assert_eq!(from_alizee[1].to, "zaz");
        assert!(links.iter().all(|l| l.from != "cannibal corpse" && l.to != "cannibal corpse"));
    }

    #[test]
    fn new_to_you_never_names_someone_in_the_history() {
        let pts = points();
        let placed = place(&[artist("alizée", 100, &[("french pop", 10)])], &pts);
        let ex = |n: &str, norm: &str| Exemplar {
            name: n.into(),
            norm: norm.into(),
            slugs: vec!["frenchpop".into(), "frenchindiepop".into()],
        };
        let known: HashSet<String> = ["alizee".to_string()].into();
        let links = exemplar_links(
            &placed,
            &[ex("Fishbach", "fishbach"), ex("Alizée", "alizee")],
            &pts,
            &known,
        );
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].to_name, "Fishbach");
        assert_eq!(links[0].to, "x:fishbach");
        assert!(!links[0].in_history);
        assert_eq!(links[0].shared, vec!["french pop"]);
    }
}
