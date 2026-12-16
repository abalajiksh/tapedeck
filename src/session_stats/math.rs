//! The arithmetic of session statistics, apart from any listen: entropy,
//! Jensen–Shannon divergence, lift, percentiles, k-means with a fixed seed,
//! a sampled silhouette, and the Hungarian assignment that keeps cluster ids
//! stable from one night to the next. Deterministic throughout: ties are
//! broken by a stable order, never by hash order.

// The clustering half (k-means, silhouette, Hungarian, the circular mean)
// feeds the Sessions overview's kinds of sessions (item 22).
#![cfg_attr(not(test), allow(dead_code))]

use std::collections::HashMap;

/// Miller–Madow corrected entropy (nats), the effective number of
/// categories, and evenness. `counts` may be fractional (genres).
pub fn entropy(counts: &[f64]) -> (f64, f64, Option<f64>) {
    let k: f64 = counts.iter().sum();
    let m = counts.iter().filter(|c| **c > 0.0).count();
    if k <= 0.0 || m == 0 {
        return (0.0, 1.0, None);
    }
    let plug: f64 = counts
        .iter()
        .filter(|c| **c > 0.0)
        .map(|c| {
            let p = c / k;
            -p * p.ln()
        })
        .sum();
    let mm = plug + (m as f64 - 1.0) / (2.0 * k);
    // The correction can push past ln(m) on tiny samples; the effective
    // number of categories never exceeds the categories there are.
    let mm = mm.min((m as f64).ln());
    let eff = mm.exp();
    let even = (m > 1).then(|| mm / (m as f64).ln());
    (mm, eff, even)
}

/// Jensen–Shannon divergence, base 2, in [0, 1], between a session
/// distribution `p` (counts over its categories) and a baseline `q` (counts
/// over many more). Categories absent from `p` are summed analytically: each
/// contributes ½·q·log2(q / (q/2)) = ½·q.
pub fn jsd(p: &HashMap<String, f64>, q: &HashMap<String, f64>, q_total: f64) -> f64 {
    let p_total: f64 = p.values().sum();
    if p_total <= 0.0 || q_total <= 0.0 {
        return 0.0;
    }
    let mut d = 0.0;
    let mut q_seen = 0.0;
    for (v, c) in p {
        let ps = c / p_total;
        let qs = q.get(v).copied().unwrap_or(0.0) / q_total;
        q_seen += qs;
        let m = 0.5 * (ps + qs);
        if ps > 0.0 {
            d += 0.5 * ps * (ps / m).log2();
        }
        if qs > 0.0 {
            d += 0.5 * qs * (qs / m).log2();
        }
    }
    d += 0.5 * (1.0 - q_seen).max(0.0);
    d.clamp(0.0, 1.0)
}

/// Two distributions both over their own categories (the arc: first third
/// against last).
pub fn jsd_pair(p: &HashMap<String, f64>, q: &HashMap<String, f64>) -> f64 {
    let qt: f64 = q.values().sum();
    jsd(p, q, qt)
}

/// Smoothed lift of `c` of `k` against `cb` of `kb`, α = 0.5 over `m`
/// categories.
pub fn lift(c: f64, k: f64, cb: f64, kb: f64, m: f64) -> f64 {
    const A: f64 = 0.5;
    let ps = (c + A) / (k + A * m);
    let pb = (cb + A) / (kb + A * m);
    if pb <= 0.0 {
        return 0.0;
    }
    ps / pb
}

/// Share of `all` strictly below `x` (ties count half): 0 = the smallest.
pub fn pct_rank(all: &[f64], x: f64) -> f64 {
    if all.is_empty() {
        return 0.5;
    }
    let below = all.iter().filter(|v| **v < x).count() as f64;
    let same = all.iter().filter(|v| **v == x).count() as f64;
    (below + 0.5 * same) / all.len() as f64
}

pub fn median(v: &mut [f64]) -> Option<f64> {
    quantile(v, 0.5)
}

/// Linear-interpolated quantile; sorts in place.
pub fn quantile(v: &mut [f64], q: f64) -> Option<f64> {
    if v.is_empty() {
        return None;
    }
    v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let pos = q.clamp(0.0, 1.0) * (v.len() - 1) as f64;
    let (lo, hi) = (pos.floor() as usize, pos.ceil() as usize);
    Some(v[lo] + (v[hi] - v[lo]) * (pos - lo as f64))
}

/// Circular mean of hours (0–24) weighted, and the mean resultant length R.
pub fn circular_hour(hours: &[(f64, f64)]) -> Option<(f64, f64)> {
    let w: f64 = hours.iter().map(|(_, w)| w).sum();
    if w <= 0.0 {
        return None;
    }
    let (mut s, mut c) = (0.0, 0.0);
    for (h, wt) in hours {
        let t = std::f64::consts::TAU * h / 24.0;
        s += wt * t.sin();
        c += wt * t.cos();
    }
    let r = (s * s + c * c).sqrt() / w;
    let mut mean = s.atan2(c) / std::f64::consts::TAU * 24.0;
    if mean < 0.0 {
        mean += 24.0;
    }
    Some((mean, r))
}

pub fn cosine(a: &[f32], b: &[f32]) -> f32 {
    let (mut d, mut na, mut nb) = (0.0f32, 0.0f32, 0.0f32);
    for (x, y) in a.iter().zip(b) {
        d += x * y;
        na += x * x;
        nb += y * y;
    }
    if na <= 0.0 || nb <= 0.0 {
        0.0
    } else {
        d / (na.sqrt() * nb.sqrt())
    }
}

fn dist2(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| (x - y) * (x - y)).sum()
}

/// A small deterministic generator (SplitMix64): the same seed, the same
/// clusters, on every machine.
pub struct Rng(u64);
impl Rng {
    pub fn new(seed: u64) -> Self {
        Rng(seed)
    }
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
    pub fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// k-means++ seeding and Lloyd iterations, fixed seed. Returns centroids and
/// each point's cluster.
pub fn kmeans(points: &[Vec<f32>], k: usize, seed: u64) -> (Vec<Vec<f32>>, Vec<usize>) {
    let n = points.len();
    if n == 0 || k == 0 {
        return (Vec::new(), Vec::new());
    }
    let k = k.min(n);
    let mut rng = Rng::new(seed);
    let mut cents: Vec<Vec<f32>> = vec![points[rng.below(n)].clone()];
    while cents.len() < k {
        let d: Vec<f64> = points
            .iter()
            .map(|p| cents.iter().map(|c| dist2(p, c)).fold(f32::MAX, f32::min) as f64)
            .collect();
        let total: f64 = d.iter().sum();
        let pick = if total <= 0.0 {
            rng.below(n)
        } else {
            let mut t = rng.unit() * total;
            let mut i = 0;
            while i < n - 1 && t >= d[i] {
                t -= d[i];
                i += 1;
            }
            i
        };
        cents.push(points[pick].clone());
    }
    let dim = points[0].len();
    let mut assign = vec![0usize; n];
    for _ in 0..50 {
        let mut moved = false;
        for (i, p) in points.iter().enumerate() {
            let best = (0..k)
                .min_by(|&a, &b| {
                    dist2(p, &cents[a])
                        .partial_cmp(&dist2(p, &cents[b]))
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .unwrap_or(0);
            if assign[i] != best {
                assign[i] = best;
                moved = true;
            }
        }
        let mut sums = vec![vec![0f32; dim]; k];
        let mut counts = vec![0usize; k];
        for (i, p) in points.iter().enumerate() {
            counts[assign[i]] += 1;
            for (s, x) in sums[assign[i]].iter_mut().zip(p) {
                *s += x;
            }
        }
        for c in 0..k {
            if counts[c] > 0 {
                cents[c] = sums[c].iter().map(|s| s / counts[c] as f32).collect();
            }
        }
        if !moved {
            break;
        }
    }
    (cents, assign)
}

/// Mean silhouette over at most `sample` points (fixed seed): the whole
/// population's is O(n²), and a sample ranks values of k the same way.
pub fn silhouette(
    points: &[Vec<f32>],
    assign: &[usize],
    k: usize,
    sample: usize,
    seed: u64,
) -> f64 {
    let n = points.len();
    if n < 3 || k < 2 {
        return 0.0;
    }
    let mut idx: Vec<usize> = (0..n).collect();
    let mut rng = Rng::new(seed);
    for i in (1..n).rev() {
        idx.swap(i, rng.below(i + 1));
    }
    idx.truncate(sample.min(n));
    let mut total = 0.0;
    let mut counted = 0usize;
    for &i in &idx {
        let mut sum = vec![0f64; k];
        let mut cnt = vec![0usize; k];
        for &j in &idx {
            if i == j {
                continue;
            }
            sum[assign[j]] += (dist2(&points[i], &points[j]) as f64).sqrt();
            cnt[assign[j]] += 1;
        }
        let own = assign[i];
        if cnt[own] == 0 {
            continue;
        }
        let a = sum[own] / cnt[own] as f64;
        let b = (0..k)
            .filter(|c| *c != own && cnt[*c] > 0)
            .map(|c| sum[c] / cnt[c] as f64)
            .fold(f64::MAX, f64::min);
        if b == f64::MAX {
            continue;
        }
        total += (b - a) / a.max(b).max(1e-12);
        counted += 1;
    }
    if counted == 0 {
        0.0
    } else {
        total / counted as f64
    }
}

/// Minimum-cost assignment of rows to columns (Hungarian, O(n³)). `cost` is
/// rows × cols; returns, for each row, its column or None when there are
/// more rows than columns.
pub fn hungarian(cost: &[Vec<f64>]) -> Vec<Option<usize>> {
    let rows = cost.len();
    if rows == 0 {
        return Vec::new();
    }
    let cols = cost[0].len();
    let n = rows.max(cols);
    let big = 1e9;
    let at = |i: usize, j: usize| if i < rows && j < cols { cost[i][j] } else { big };
    // Standard potentials formulation, 1-indexed.
    let (mut u, mut v) = (vec![0.0; n + 1], vec![0.0; n + 1]);
    let (mut p, mut way) = (vec![0usize; n + 1], vec![0usize; n + 1]);
    for i in 1..=n {
        p[0] = i;
        let mut j0 = 0;
        let mut minv = vec![f64::MAX; n + 1];
        let mut used = vec![false; n + 1];
        loop {
            used[j0] = true;
            let i0 = p[j0];
            let mut delta = f64::MAX;
            let mut j1 = 0;
            for j in 1..=n {
                if !used[j] {
                    let cur = at(i0 - 1, j - 1) - u[i0] - v[j];
                    if cur < minv[j] {
                        minv[j] = cur;
                        way[j] = j0;
                    }
                    if minv[j] < delta {
                        delta = minv[j];
                        j1 = j;
                    }
                }
            }
            for j in 0..=n {
                if used[j] {
                    u[p[j]] += delta;
                    v[j] -= delta;
                } else {
                    minv[j] -= delta;
                }
            }
            j0 = j1;
            if p[j0] == 0 {
                break;
            }
        }
        loop {
            let j1 = way[j0];
            p[j0] = p[j1];
            j0 = j1;
            if j0 == 0 {
                break;
            }
        }
    }
    let mut out = vec![None; rows];
    for j in 1..=n {
        if p[j] >= 1 && p[j] <= rows && j <= cols {
            out[p[j] - 1] = Some(j - 1);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(pairs: &[(&str, f64)]) -> HashMap<String, f64> {
        pairs.iter().map(|(k, v)| (k.to_string(), *v)).collect()
    }

    #[test]
    fn jsd_is_bounded_and_zero_on_itself() {
        let p = h(&[("a", 3.0), ("b", 1.0)]);
        assert!(jsd_pair(&p, &p) < 1e-12);
        let q = h(&[("c", 5.0)]);
        assert!((jsd_pair(&p, &q) - 1.0).abs() < 1e-9, "disjoint is 1");
        let r = h(&[("a", 1.0), ("c", 1.0)]);
        let d = jsd_pair(&p, &r);
        assert!(d > 0.0 && d < 1.0);
        // The analytic tail agrees with summing every category.
        let big = h(&[("a", 1.0), ("b", 1.0), ("x", 2.0), ("y", 4.0)]);
        let tail = jsd(&p, &big, 8.0);
        let mut full = p.clone();
        full.insert("x".into(), 0.0);
        full.insert("y".into(), 0.0);
        assert!((tail - jsd(&full, &big, 8.0)).abs() < 1e-12);
    }

    #[test]
    fn entropy_never_counts_more_categories_than_there_are() {
        for counts in [vec![1.0, 1.0], vec![5.0, 1.0, 1.0], vec![0.5, 0.5, 2.0]] {
            let (_, eff, even) = entropy(&counts);
            assert!(eff <= counts.len() as f64 + 1e-9);
            assert!(even.is_some_and(|e| (0.0..=1.0 + 1e-9).contains(&e)));
        }
        assert_eq!(entropy(&[4.0]).1, 1.0);
    }

    #[test]
    fn lift_is_one_when_the_session_is_the_baseline() {
        assert!((lift(5.0, 20.0, 50.0, 200.0, 4.0) - 1.0).abs() < 1e-9);
        assert!(lift(10.0, 20.0, 5.0, 200.0, 4.0) > 5.0);
    }

    #[test]
    fn hungarian_finds_the_cheapest_matching() {
        let cost = vec![vec![4.0, 1.0, 3.0], vec![2.0, 0.0, 5.0], vec![3.0, 2.0, 2.0]];
        let a = hungarian(&cost);
        let total: f64 = a.iter().enumerate().map(|(i, j)| cost[i][j.unwrap()]).sum();
        assert_eq!(total, 5.0, "{a:?}");
        // More rows than columns: one row goes unmatched.
        let wide = hungarian(&[vec![1.0], vec![0.0]]);
        assert_eq!(wide, vec![None, Some(0)]);
    }

    #[test]
    fn kmeans_is_deterministic_and_separates_blobs() {
        let mut pts = Vec::new();
        for i in 0..20 {
            let e = i as f32 * 0.01;
            pts.push(vec![0.0 + e, 0.0]);
            pts.push(vec![5.0 + e, 5.0]);
        }
        let (c1, a1) = kmeans(&pts, 2, 7);
        let (c2, a2) = kmeans(&pts, 2, 7);
        assert_eq!(a1, a2);
        assert_eq!(c1, c2);
        assert_ne!(a1[0], a1[1]);
        assert!(silhouette(&pts, &a1, 2, 100, 1) > 0.9);
    }

    #[test]
    fn circular_mean_wraps_midnight() {
        let (m, r) = circular_hour(&[(23.0, 1.0), (1.0, 1.0)]).unwrap();
        assert!(m < 0.01 || m > 23.99, "{m}");
        assert!(r > 0.9);
    }
}
