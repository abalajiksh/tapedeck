//! Kinds of sessions (item 22, module F): k-means over the sittings'
//! feature vectors, k chosen by silhouette, and each new cluster matched to
//! the last run's by the Hungarian method so a kind keeps its id, its name
//! and when it was first seen while the history grows.
//!
//! Pure: `db::session_stats` loads the members and the previous clusters and
//! stores what comes back.

use chrono::{TimeZone, Timelike};

use super::math;

/// Kinds need this many sittings of 8+ listens.
pub const MIN_SESSIONS: usize = 60;
/// Below this average silhouette the groups are not clear enough to name.
pub const MIN_SILHOUETTE: f64 = 0.15;
/// A new cluster inherits an old one's id only when their centres are this
/// alike (cosine).
const SAME_KIND: f32 = 0.6;
const SEED: u64 = 0x7a9e_d3c4;

/// One sitting to cluster.
#[derive(Debug, Clone)]
pub struct Member {
    pub session_id: i64,
    pub started_at: i64,
    pub vec: Vec<f32>,
    pub mode: Option<String>,
    pub main_language: Option<String>,
    pub main_artist: Option<String>,
}

/// A stored kind.
#[derive(Debug, Clone, PartialEq)]
pub struct Kind {
    pub cluster_id: i64,
    pub label: String,
    pub centroid: Vec<f32>,
    pub first_seen: i64,
    pub size: usize,
}

/// A run's result: the kinds, and each member's kind (None: not clustered).
#[derive(Debug, Clone)]
pub struct Run {
    pub kinds: Vec<Kind>,
    pub assign: Vec<(i64, Option<i64>)>,
    pub silhouette: f64,
}

fn time_word(h: f64) -> &'static str {
    match h as u32 {
        5..=10 => "Morning",
        11..=16 => "Afternoon",
        17..=21 => "Evening",
        _ => "Late-night",
    }
}

fn mode_word(m: &str) -> &'static str {
    match m {
        "album" => "albums",
        "artist" => "artist dives",
        "loop" => "on repeat",
        _ => "mixes",
    }
}

/// A name from what the members share: when they start, their language
/// when most share one, and how they are played when most agree.
fn label(members: &[&Member], tz: chrono_tz::Tz) -> String {
    let hours: Vec<(f64, f64)> = members
        .iter()
        .filter_map(|m| tz.timestamp_opt(m.started_at, 0).single())
        .map(|t| (t.hour() as f64 + t.minute() as f64 / 60.0, 1.0))
        .collect();
    let mut parts = Vec::new();
    match math::circular_hour(&hours) {
        Some((h, r)) if r >= 0.3 => parts.push(time_word(h).to_string()),
        _ => parts.push("Any time".to_string()),
    }
    let majority = |f: &dyn Fn(&Member) -> Option<String>| -> Option<String> {
        let mut c: std::collections::BTreeMap<String, usize> = Default::default();
        for m in members {
            if let Some(v) = f(m) {
                *c.entry(v).or_insert(0) += 1;
            }
        }
        c.into_iter()
            .filter(|(_, k)| *k * 2 > members.len())
            .max_by_key(|(_, k)| *k)
            .map(|(v, _)| v)
    };
    if let Some(l) = majority(&|m| m.main_language.clone()) {
        parts.push(l);
    }
    if let Some(m) = majority(&|m| m.mode.clone()) {
        parts.push(mode_word(&m).to_string());
    }
    parts.join(" · ")
}

/// Cluster `members` (oldest first), matching against `previous`.
/// None when there are too few sittings or no clear groups.
pub fn run(members: &[Member], previous: &[Kind], tz: chrono_tz::Tz) -> Option<Run> {
    if members.len() < MIN_SESSIONS {
        return None;
    }
    let points: Vec<Vec<f32>> = members.iter().map(|m| m.vec.clone()).collect();
    // (silhouette, centres, assignment, k)
    type Fit = (f64, Vec<Vec<f32>>, Vec<usize>, usize);
    let mut best: Option<Fit> = None;
    for k in 3..=8usize.min(members.len() / 10) {
        let (c, a) = math::kmeans(&points, k, SEED);
        let s = math::silhouette(&points, &a, k, 400, SEED);
        if best.as_ref().is_none_or(|b| s > b.0 + 1e-9) {
            best = Some((s, c, a, k));
        }
    }
    let (sil, centroids, assign, k) = best?;
    if sil < MIN_SILHOUETTE {
        return None;
    }
    // Hungarian: rows are the new clusters, columns the old kinds.
    let cost: Vec<Vec<f64>> = centroids
        .iter()
        .map(|c| previous.iter().map(|p| 1.0 - math::cosine(c, &p.centroid) as f64).collect())
        .collect();
    let matched = if previous.is_empty() { vec![None; k] } else { math::hungarian(&cost) };
    let mut next_id = previous.iter().map(|p| p.cluster_id).max().unwrap_or(0) + 1;
    let mut ids = vec![0i64; k];
    let mut kinds = Vec::with_capacity(k);
    for j in 0..k {
        let group: Vec<&Member> =
            members.iter().zip(&assign).filter(|(_, a)| **a == j).map(|(m, _)| m).collect();
        let earliest = group.iter().map(|m| m.started_at).min().unwrap_or(0);
        let inherited = matched
            .get(j)
            .copied()
            .flatten()
            .filter(|&o| math::cosine(&centroids[j], &previous[o].centroid) >= SAME_KIND)
            .map(|o| &previous[o]);
        let (id, first_seen) = match inherited {
            Some(p) => (p.cluster_id, p.first_seen.min(earliest)),
            None => {
                next_id += 1;
                (next_id - 1, earliest)
            }
        };
        ids[j] = id;
        kinds.push(Kind {
            cluster_id: id,
            label: label(&group, tz),
            centroid: centroids[j].clone(),
            first_seen,
            size: group.len(),
        });
    }
    kinds.retain(|k| k.size > 0);
    // Two kinds with one name: each gets the artist most of its sittings
    // lean on ("Late-night · artist dives · Night Artist 2"), then a number.
    let dup = |kinds: &[Kind], l: &str| kinds.iter().filter(|k| k.label == l).count() > 1;
    let names: Vec<Option<String>> = kinds
        .iter()
        .map(|k| {
            if !dup(&kinds, &k.label) {
                return None;
            }
            let mut c: std::collections::BTreeMap<&str, usize> = Default::default();
            for (m, a) in members.iter().zip(&assign) {
                if ids[*a] == k.cluster_id {
                    if let Some(x) = m.main_artist.as_deref() {
                        *c.entry(x).or_insert(0) += 1;
                    }
                }
            }
            c.into_iter()
                .max_by(|a, b| a.1.cmp(&b.1).then(b.0.cmp(a.0)))
                .map(|(a, _)| format!("{} · {a}", k.label))
        })
        .collect();
    for (k, n) in kinds.iter_mut().zip(names) {
        if let Some(n) = n {
            k.label = n;
        }
    }
    let mut seen: std::collections::HashMap<String, usize> = Default::default();
    for k in kinds.iter_mut() {
        let c = seen.entry(k.label.clone()).or_insert(0);
        *c += 1;
        if *c > 1 {
            k.label = format!("{} ({c})", k.label);
        }
    }
    let assign = members.iter().zip(&assign).map(|(m, a)| (m.session_id, Some(ids[*a]))).collect();
    Some(Run { kinds, assign, silhouette: sil })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Three well-separated groups in 390 dimensions.
    fn groups(n_each: usize, shift: i64) -> Vec<Member> {
        let mut v = Vec::new();
        for g in 0..3usize {
            for i in 0..n_each {
                let mut x = vec![0f32; super::super::VEC_DIM];
                x[g * 10] = 1.0;
                // Continuous jitter, no sub-groups.
                for (d, v) in x.iter_mut().enumerate().skip(100).take(40) {
                    let h = ((g * 7919 + i * 104_729 + d * 31) % 1000) as f32 / 1000.0;
                    *v = 0.08 * h;
                }
                v.push(Member {
                    session_id: (g * 1000 + i) as i64 + shift,
                    // Morning, afternoon, late night, UTC.
                    started_at: 1_790_000_000 - 1_790_000_000 % 86_400
                        + [8, 14, 23][g] * 3600
                        + i as i64 * 86_400,
                    vec: x,
                    mode: Some(["album", "mix", "artist"][g].into()),
                    main_language: (g == 2).then(|| "Tamil".to_string()),
                    main_artist: Some(format!("Artist {g}")),
                });
            }
        }
        v
    }

    #[test]
    fn clear_groups_are_found_named_and_keep_their_ids() {
        let tz = chrono_tz::Tz::UTC;
        let m = groups(25, 0);
        let r = run(&m, &[], tz).expect("clusters");
        assert_eq!(r.kinds.len(), 3, "{:?}", r.kinds.iter().map(|k| &k.label).collect::<Vec<_>>());
        let mut labels: Vec<&str> = r.kinds.iter().map(|k| k.label.as_str()).collect();
        labels.sort();
        assert_eq!(
            labels,
            ["Afternoon · mixes", "Late-night · Tamil · artist dives", "Morning · albums"]
        );
        // A second run over a grown history keeps every id.
        let more = groups(30, 0);
        let r2 = run(&more, &r.kinds, tz).unwrap();
        let mut a: Vec<(String, i64)> =
            r.kinds.iter().map(|k| (k.label.clone(), k.cluster_id)).collect();
        let mut b: Vec<(String, i64)> =
            r2.kinds.iter().map(|k| (k.label.clone(), k.cluster_id)).collect();
        a.sort();
        b.sort();
        assert_eq!(a, b);
    }

    #[test]
    fn too_few_or_formless_sittings_make_no_kinds() {
        let tz = chrono_tz::Tz::UTC;
        assert!(run(&groups(10, 0), &[], tz).is_none());
        // Noise: every sitting its own direction.
        let noise: Vec<Member> = (0..80)
            .map(|i| {
                let mut x = vec![0f32; super::super::VEC_DIM];
                x[i % super::super::VEC_DIM] = 1.0;
                Member {
                    session_id: i as i64,
                    started_at: i as i64 * 3600,
                    vec: x,
                    mode: None,
                    main_language: None,
                    main_artist: None,
                }
            })
            .collect();
        assert!(run(&noise, &[], tz).is_none());
    }
}
