//! What a listening session ("sitting") is, as pure functions.
//!
//! No database here: the settler in `db::sessions` reads a stretch of the
//! timeline, hands it to [`group`], and writes what comes back. Everything that
//! decides *where a sitting begins* and *which sitting a group of listens is*
//! lives in this file, so it can be tested without a pool and read in one place.
//! `design/0006-derived-sessions.md` has the whole argument; the short form:
//!
//! * **A sitting is a connected component.** Each listen is an interval
//!   `[start, end]` on the timeline. Grow every interval by the gap ε and the
//!   connected components are the sittings: single-linkage clustering, which
//!   on a line is just "a silence longer than ε starts a new one". The
//!   silences are the 0-dimensional persistence barcode of the listens — every
//!   bar dies at exactly one silence — so changing ε is cutting the same merge
//!   tree at another height.
//! * **Hand edits are marks on the edges** between consecutive listens, never
//!   a rewrite of the grouping: a `cut` before a listen always opens a sitting,
//!   a `join` never does. They survive any change of ε because they are not
//!   about ε.
//! * **Identity follows the elder rule.** When two components merge, the
//!   younger dies and the elder survives — the persistence pairing rule, and
//!   the rule `merge_sessions` and the v0.84.1 rebuild anchor already followed.
//!   A group is the sitting whose earliest listen it holds; when it holds the
//!   earliest listen of several, the eldest wins and the others are absorbed —
//!   except sittings the user has *kept* (named, annotated, handed over),
//!   which never swallow each other.

use std::collections::{HashMap, HashSet};

/// The gap a sitting is grouped by when the user has not chosen one.
///
/// Measured, not just inherited: on the household history (63,780 listens,
/// 2026-12-11) the density of silences per unit of log-width is flat from about
/// 15 minutes to 16 hours, with its lowest point at 16–25 minutes. Nothing in
/// the timestamps picks a scale, so any value from 15 to 60 minutes is
/// defensible and the long-standing 30 stays.
pub const DEFAULT_GAP_SECS: i64 = 1800;
/// The smallest gap the setting accepts: five minutes, about one track.
pub const MIN_GAP_SECS: i64 = 300;
/// The largest: four hours. Beyond that a sitting is a day.
pub const MAX_GAP_SECS: i64 = 4 * 3600;
/// What a listen with no known length is taken to last. Zero would open a false
/// silence after every such listen; three minutes is a typical track.
pub const NOMINAL_DURATION_SECS: i64 = 180;
/// The most one listen's length may hold a sitting open. A bad tag claiming ten
/// hours would otherwise swallow the evening after it. Also bounds how far back
/// the settler must read to know a boundary is real.
pub const DURATION_CAP_SECS: i64 = 2 * 3600;

/// A hand edit on the edge *before* a listen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    /// This listen opens a sitting, whatever the silence before it.
    Cut,
    /// This listen never opens a sitting, whatever the silence before it.
    Join,
}

impl Mark {
    pub fn parse(s: &str) -> Option<Mark> {
        match s {
            "cut" => Some(Mark::Cut),
            "join" => Some(Mark::Join),
            _ => None,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Mark::Cut => "cut",
            Mark::Join => "join",
        }
    }
}

/// One listen, as grouping sees it. Skips never reach here.
#[derive(Clone, Debug)]
pub struct Listen {
    pub id: i64,
    pub ts: i64,
    pub duration: Option<i64>,
    pub device_id: Option<i64>,
    pub mark: Option<Mark>,
    /// The sitting the cached grouping has it in now.
    pub session_id: Option<i64>,
}

impl Listen {
    /// When the listen stops holding the sitting open.
    pub fn end(&self) -> i64 {
        let d = self.duration.filter(|d| *d > 0).unwrap_or(NOMINAL_DURATION_SECS);
        self.ts.saturating_add(d.min(DURATION_CAP_SECS))
    }
}

/// Why a listen opens a sitting. `None` from [`opens`] means it continues one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Opening {
    /// The first listen there is.
    First,
    /// A silence longer than the gap.
    Silence,
    /// A `cut` mark.
    Cut,
    /// Both listens name their device, and the devices differ.
    Device,
}

/// For each listen, whether it opens a sitting and why.
///
/// `listens` must be sorted by `(ts, id)`. The silence before a listen is
/// measured from the **latest end of any earlier listen**, not the previous
/// one's: two copies of one play, or two players running at once, overlap, and
/// an overlap must never read as a silence.
///
/// The first element is always [`Opening::First`]; a caller looking at a window
/// of a longer history decides for itself whether that is real (see
/// [`certain`]).
pub fn opens(listens: &[Listen], gap: i64) -> Vec<Option<Opening>> {
    let mut out = Vec::with_capacity(listens.len());
    let mut latest_end = i64::MIN;
    for (i, l) in listens.iter().enumerate() {
        let why = if i == 0 {
            Some(Opening::First)
        } else {
            let prev = &listens[i - 1];
            match l.mark {
                Some(Mark::Cut) => Some(Opening::Cut),
                Some(Mark::Join) => None,
                None if l.ts.saturating_sub(latest_end) > gap => Some(Opening::Silence),
                None => match (prev.device_id, l.device_id) {
                    (Some(a), Some(b)) if a != b => Some(Opening::Device),
                    _ => None,
                },
            }
        };
        out.push(why);
        latest_end = latest_end.max(l.end());
    }
    out
}

/// Whether listen `i` of a window opens a sitting *in the whole history*, not
/// just in the window.
///
/// A boundary found in a window is only real if nothing before the window could
/// bridge it. Lengths are capped at [`DURATION_CAP_SECS`], so only a listen that
/// started within `gap + cap` of this one can reach it; once the window reaches
/// back that far, the answer cannot change. A `cut` is real wherever it is.
/// "Continues" is always real: more history can only shorten a silence.
pub fn certain(
    listens: &[Listen],
    opens: &[Option<Opening>],
    i: usize,
    window_from: i64,
    covers_start: bool,
    gap: i64,
) -> bool {
    match opens[i] {
        None => true,
        Some(Opening::Cut) => true,
        Some(_) if i == 0 => covers_start,
        Some(_) => {
            listens[i].ts.saturating_sub(gap + DURATION_CAP_SECS) >= window_from || covers_start
        }
    }
}

/// What the settler knows about a sitting that some listen in the stretch is in.
#[derive(Clone, Debug)]
pub struct Sitting {
    pub id: i64,
    /// Its earliest listen in the whole history, `(ts, id)`. The elder rule
    /// compares these.
    pub first: (i64, i64),
    /// Named, annotated, or handed over in a Shared Spool. A kept sitting is
    /// never absorbed into another kept one.
    pub kept: bool,
}

/// One sitting as grouping decided it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Group {
    /// Indices into the stretch, in play order.
    pub listens: Vec<usize>,
    /// The existing sitting this group *is*, or `None` for a new one.
    pub identity: Option<i64>,
    /// Sittings whose earliest listen is in this group but which lost to the
    /// elder. Their name and notes may carry over to the survivor.
    pub absorbs: Vec<i64>,
}

/// Group a stretch of listens into sittings.
///
/// `opening` says which listens open a sitting (from [`opens`]), and the first
/// listen of `stretch` must be one. `sittings` describes every sitting a
/// listen in the stretch is cached in.
///
/// Two passes. The first splits at every opening. The second keeps kept
/// sittings apart: where one group holds the earliest listen of two or more
/// kept sittings, each younger one opens its own group at its first listen in
/// the group — unless the user joined that edge by hand, which says they meant
/// it. Then each group takes the identity of the eldest sitting whose earliest
/// listen it holds.
pub fn group(
    stretch: &[Listen],
    opening: &[Option<Opening>],
    sittings: &HashMap<i64, Sitting>,
) -> Vec<Group> {
    let mut starts: Vec<usize> =
        (0..stretch.len()).filter(|&i| i == 0 || opening[i].is_some()).collect();

    // Is listen `i` the earliest listen of its sitting?
    let holds_first = |i: usize| -> Option<&Sitting> {
        let l = &stretch[i];
        let s = sittings.get(&l.session_id?)?;
        (s.first == (l.ts, l.id)).then_some(s)
    };

    // Implicit cuts between kept sittings.
    let mut extra: Vec<usize> = Vec::new();
    for (g, &from) in starts.iter().enumerate() {
        let to = starts.get(g + 1).copied().unwrap_or(stretch.len());
        let kept: Vec<usize> =
            (from..to).filter(|&i| holds_first(i).is_some_and(|s| s.kept)).collect();
        if kept.len() < 2 {
            continue;
        }
        // The eldest stays where it is; each younger one opens at its first
        // listen in this group, which is that very listen.
        for &i in &kept[1..] {
            if i != from && stretch[i].mark != Some(Mark::Join) {
                extra.push(i);
            }
        }
    }
    if !extra.is_empty() {
        starts.extend(extra);
        starts.sort_unstable();
        starts.dedup();
    }

    let mut groups = Vec::with_capacity(starts.len());
    for (g, &from) in starts.iter().enumerate() {
        let to = starts.get(g + 1).copied().unwrap_or(stretch.len());
        let mut claimable: Vec<&Sitting> = (from..to).filter_map(holds_first).collect();
        claimable.sort_by_key(|s| s.first);
        let mut seen = HashSet::new();
        claimable.retain(|s| seen.insert(s.id));
        groups.push(Group {
            listens: (from..to).collect(),
            identity: claimable.first().map(|s| s.id),
            absorbs: claimable.iter().skip(1).map(|s| s.id).collect(),
        });
    }
    groups
}

// ── The gap preview ──────────────────────────────────────────────────────────
//
// Read-only arithmetic over a whole history: how many sittings a gap gives, how
// fragile that choice is, and where the user's own silences suggest the line
// goes. The settler never calls any of this.

/// The silence before each listen and why it opens or not, for every gap at
/// once: what the gap decides is only listens with no mark and no device
/// change.
#[derive(Clone, Debug)]
pub struct Edge {
    /// Index of the listen this edge leads into.
    pub index: usize,
    /// Seconds from the latest earlier end to this listen's start. Negative
    /// for an overlap.
    pub silence: i64,
    /// `Some(true)` when the edge opens a sitting whatever the gap (a cut, a
    /// device change), `Some(false)` when it never does (a join), `None` when
    /// the gap decides.
    pub forced: Option<bool>,
}

/// Every edge of a sorted history.
pub fn edges(listens: &[Listen]) -> Vec<Edge> {
    let mut out = Vec::with_capacity(listens.len().saturating_sub(1));
    let mut latest_end = i64::MIN;
    for (i, l) in listens.iter().enumerate() {
        if i > 0 {
            let prev = &listens[i - 1];
            let forced = match l.mark {
                Some(Mark::Cut) => Some(true),
                Some(Mark::Join) => Some(false),
                None => match (prev.device_id, l.device_id) {
                    (Some(a), Some(b)) if a != b => Some(true),
                    _ => None,
                },
            };
            out.push(Edge { index: i, silence: l.ts.saturating_sub(latest_end), forced });
        }
        latest_end = latest_end.max(l.end());
    }
    out
}

/// Does this edge open a sitting at gap `g`?
pub fn edge_opens(e: &Edge, g: i64) -> bool {
    e.forced.unwrap_or(e.silence > g)
}

/// The shape a gap gives a history.
#[derive(Clone, Debug, PartialEq)]
pub struct Shape {
    pub sittings: usize,
    pub median_listens: usize,
    pub longest_listens: usize,
    /// Breaks the gap decides that lie within five minutes of it either way.
    /// By the stability theorem, moving every timestamp by up to δ moves each
    /// silence by at most 2δ; five minutes is about one track, the size of a
    /// start-time-versus-end-time mix-up. These are the boundaries a small
    /// change of gap, or of clock, would flip.
    pub fragile: usize,
}

/// The fragility band either side of a gap. See [`Shape::fragile`].
pub const FRAGILE_BAND_SECS: i64 = 300;

pub fn shape(listens: &[Listen], edges: &[Edge], g: i64) -> Shape {
    if listens.is_empty() {
        return Shape { sittings: 0, median_listens: 0, longest_listens: 0, fragile: 0 };
    }
    let mut sizes = Vec::new();
    let mut run = 1usize;
    for e in edges {
        if edge_opens(e, g) {
            sizes.push(run);
            run = 1;
        } else {
            run += 1;
        }
    }
    sizes.push(run);
    let longest = sizes.iter().copied().max().unwrap_or(0);
    let mut sorted = sizes.clone();
    sorted.sort_unstable();
    let fragile = edges
        .iter()
        .filter(|e| e.forced.is_none() && (e.silence - g).abs() <= FRAGILE_BAND_SECS)
        .count();
    Shape {
        sittings: sizes.len(),
        median_listens: sorted[sorted.len() / 2],
        longest_listens: longest,
        fragile,
    }
}

/// Where the user's own silences suggest the line goes.
#[derive(Clone, Debug, PartialEq)]
pub struct Suggestion {
    /// Seconds, a whole number of minutes.
    pub gap: i64,
    /// Whether the history has a real break there: the density of silences at
    /// the suggested gap is at most three quarters of its typical level. When
    /// false the suggestion is only the least-bad point of a flat landscape,
    /// and the honest advice is that the default is as good as any.
    pub clear: bool,
    /// The density at the suggestion relative to the median over the range,
    /// e.g. 0.88. Lower is a deeper valley.
    pub depth: f64,
    /// Silences the estimate was made from (those between 5 minutes and 6 hours).
    pub silences: usize,
}

/// The candidates the suggestion considers: 10 to 90 minutes, minute by minute.
const SUGGEST_FROM: i64 = 600;
const SUGGEST_TO: i64 = 5400;
/// Too few silences to say anything.
const SUGGEST_MIN_SILENCES: usize = 100;

/// Suggest a gap from the history's own silences.
///
/// The persistence diagram of a timeline is its silences, and the natural
/// scale, if there is one, is where few bars die: a valley in their density.
/// Density is taken per unit of **log**-width (silences within ±25 % of the
/// candidate), because silences spread over orders of magnitude and a linear
/// window would always favour the longest candidate. The deepest valley
/// between 10 and 90 minutes is the suggestion; ties go to the one nearest the
/// default. Forced edges (cuts, joins, device changes) are not the gap's to
/// decide and are left out.
pub fn suggest(edges: &[Edge]) -> Option<Suggestion> {
    let mut s: Vec<i64> = edges
        .iter()
        .filter(|e| e.forced.is_none() && e.silence >= MIN_GAP_SECS && e.silence <= 6 * 3600)
        .map(|e| e.silence)
        .collect();
    if s.len() < SUGGEST_MIN_SILENCES {
        return None;
    }
    s.sort_unstable();
    let count_in = |lo: f64, hi: f64| -> usize {
        let a = s.partition_point(|&x| (x as f64) < lo);
        let b = s.partition_point(|&x| (x as f64) <= hi);
        b - a
    };
    let candidates: Vec<(i64, usize)> = (SUGGEST_FROM..=SUGGEST_TO)
        .step_by(60)
        .map(|g| (g, count_in(g as f64 / 1.25, g as f64 * 1.25)))
        .collect();
    let mut densities: Vec<usize> = candidates.iter().map(|c| c.1).collect();
    densities.sort_unstable();
    let median = densities[densities.len() / 2].max(1) as f64;
    let (gap, low) = candidates
        .iter()
        .copied()
        .min_by_key(|&(g, d)| (d, (g - DEFAULT_GAP_SECS).abs()))
        .expect("at least one candidate");
    let depth = low as f64 / median;
    Some(Suggestion {
        gap,
        clear: depth <= 0.75,
        depth: (depth * 100.0).round() / 100.0,
        silences: s.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn l(id: i64, ts: i64, dur: i64) -> Listen {
        Listen { id, ts, duration: Some(dur), device_id: None, mark: None, session_id: None }
    }

    fn starts(v: &[Option<Opening>]) -> Vec<usize> {
        v.iter().enumerate().filter(|(_, o)| o.is_some()).map(|(i, _)| i).collect()
    }

    #[test]
    fn a_silence_longer_than_the_gap_opens_a_sitting() {
        let v = vec![l(1, 0, 200), l(2, 200, 200), l(3, 400 + 1801, 200), l(4, 2601 + 200, 200)];
        assert_eq!(starts(&opens(&v, 1800)), vec![0, 2]);
        // Exactly the gap continues: "longer than" is the rule.
        let v = vec![l(1, 0, 200), l(2, 200 + 1800, 200)];
        assert_eq!(starts(&opens(&v, 1800)), vec![0]);
    }

    #[test]
    fn an_overlap_never_reads_as_a_silence() {
        // A long listen, a short one inside it, then one after the long one
        // ends: measured from the short one's end it would be a 40-minute
        // silence; from the latest end it is none.
        let v = vec![l(1, 0, 3600), l(2, 60, 100), l(3, 3600 + 60, 200)];
        assert_eq!(starts(&opens(&v, 1800)), vec![0]);
    }

    #[test]
    fn a_missing_length_counts_as_three_minutes_and_a_huge_one_is_capped() {
        let mut a = l(1, 0, 0);
        a.duration = None;
        // 180 s nominal + 1800 gap: 1980 continues, 1981 opens.
        let v = vec![a.clone(), l(2, 1980, 100)];
        assert_eq!(starts(&opens(&v, 1800)), vec![0]);
        let v = vec![a, l(2, 1981, 100)];
        assert_eq!(starts(&opens(&v, 1800)), vec![0, 1]);
        // A bad tag claiming ten hours holds the sitting open for two.
        let v = vec![l(1, 0, 36_000), l(2, 7200 + 1801, 100)];
        assert_eq!(starts(&opens(&v, 1800)), vec![0, 1]);
    }

    #[test]
    fn marks_override_the_gap_and_a_device_change_opens() {
        let mut v = vec![l(1, 0, 100), l(2, 100, 100), l(3, 100 + 5000, 100)];
        v[1].mark = Some(Mark::Cut);
        v[2].mark = Some(Mark::Join);
        assert_eq!(opens(&v, 1800), vec![Some(Opening::First), Some(Opening::Cut), None]);

        let mut v = vec![l(1, 0, 100), l(2, 100, 100), l(3, 200, 100)];
        v[0].device_id = Some(1);
        v[1].device_id = Some(2);
        // Unknown on either side is no evidence of a change.
        v[2].device_id = None;
        assert_eq!(opens(&v, 1800), vec![Some(Opening::First), Some(Opening::Device), None]);
        // A join outranks the device rule too.
        v[1].mark = Some(Mark::Join);
        assert_eq!(starts(&opens(&v, 1800)), vec![0]);
    }

    #[test]
    fn a_boundary_is_only_certain_once_the_window_reaches_back_far_enough() {
        let v = vec![l(1, 10_000, 100), l(2, 10_000 + 2000, 100)];
        let o = opens(&v, 1800);
        // Window from 9_000: a listen at 8_000 lasting an hour could bridge.
        assert!(!certain(&v, &o, 1, 9_000, false, 1800));
        assert!(certain(&v, &o, 1, 12_000 - 1800 - DURATION_CAP_SECS, false, 1800));
        assert!(!certain(&v, &o, 0, 0, false, 1800));
        assert!(certain(&v, &o, 0, 0, true, 1800));
    }

    fn sit(id: i64, first: (i64, i64), kept: bool) -> (i64, Sitting) {
        (id, Sitting { id, first, kept })
    }

    #[test]
    fn the_elder_survives_a_merge() {
        // Two sittings, then a late listen bridges them.
        let mut v =
            vec![l(1, 0, 100), l(2, 100, 100), l(9, 1000, 100), l(3, 1900, 100), l(4, 2000, 100)];
        for (i, s) in [(0, 10), (1, 10), (3, 20), (4, 20)] {
            v[i].session_id = Some(s);
        }
        let sittings: HashMap<_, _> = [sit(10, (0, 1), false), sit(20, (1900, 3), false)].into();
        let g = group(&v, &opens(&v, 1800), &sittings);
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].identity, Some(10));
        assert_eq!(g[0].absorbs, vec![20]);
    }

    #[test]
    fn kept_sittings_never_swallow_each_other_unless_joined_by_hand() {
        let mut v = vec![l(1, 0, 100), l(9, 1000, 100), l(3, 1900, 100)];
        v[0].session_id = Some(10);
        v[2].session_id = Some(20);
        let sittings: HashMap<_, _> = [sit(10, (0, 1), true), sit(20, (1900, 3), true)].into();
        let g = group(&v, &opens(&v, 1800), &sittings);
        assert_eq!(g.iter().map(|g| g.identity).collect::<Vec<_>>(), vec![Some(10), Some(20)]);
        assert_eq!(g[0].listens, vec![0, 1]);

        v[2].mark = Some(Mark::Join);
        let g = group(&v, &opens(&v, 1800), &sittings);
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].absorbs, vec![20]);
    }

    #[test]
    fn a_late_listen_before_a_sitting_moves_its_start_and_keeps_its_name() {
        // Listen 9 arrives late, five minutes before sitting 10's first listen.
        let mut v = vec![l(9, 0, 200), l(1, 500, 100), l(2, 600, 100)];
        v[1].session_id = Some(10);
        v[2].session_id = Some(10);
        let sittings: HashMap<_, _> = [sit(10, (500, 1), true)].into();
        let g = group(&v, &opens(&v, 1800), &sittings);
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].identity, Some(10));
    }

    #[test]
    fn a_split_keeps_the_identity_on_the_opening_half() {
        let mut v = vec![l(1, 0, 100), l(2, 100, 100), l(3, 200, 100)];
        for x in &mut v {
            x.session_id = Some(10);
        }
        v[2].mark = Some(Mark::Cut);
        let sittings: HashMap<_, _> = [sit(10, (0, 1), false)].into();
        let g = group(&v, &opens(&v, 1800), &sittings);
        assert_eq!(g.iter().map(|g| g.identity).collect::<Vec<_>>(), vec![Some(10), None]);
    }

    #[test]
    fn a_sitting_whose_first_listen_is_elsewhere_is_not_claimed_here() {
        let mut v = vec![l(5, 10_000, 100)];
        v[0].session_id = Some(10);
        let sittings: HashMap<_, _> = [sit(10, (0, 1), false)].into();
        let g = group(&v, &opens(&v, 1800), &sittings);
        assert_eq!(g[0].identity, None);
    }

    #[test]
    fn shape_counts_sittings_and_fragile_breaks() {
        let v = vec![l(1, 0, 100), l(2, 100 + 1700, 100), l(3, 1900 + 4000, 100)];
        let e = edges(&v);
        let s = shape(&v, &e, 1800);
        assert_eq!(s.sittings, 2);
        assert_eq!(s.longest_listens, 2);
        // The 1700-second silence is within five minutes of 1800.
        assert_eq!(s.fragile, 1);
        assert_eq!(shape(&v, &e, 600).sittings, 3);
    }

    #[test]
    fn a_flat_history_gets_an_honest_suggestion_and_a_valley_a_clear_one() {
        // Log-uniform silences: no scale is special.
        let mut v = Vec::new();
        let mut t = 0i64;
        for k in 0..2000 {
            v.push(l(k, t, 1));
            let silence = (300.0 * (72.0f64).powf((k % 200) as f64 / 199.0)) as i64;
            t += 1 + silence;
        }
        let s = suggest(&edges(&v)).unwrap();
        assert!(!s.clear, "{s:?}");

        // Within-sitting pauses under 8 minutes, breaks over 2 hours: a valley
        // everywhere between, so the suggestion is clear.
        let mut v = Vec::new();
        let mut t = 0i64;
        for k in 0..2000 {
            v.push(l(k, t, 1));
            t += 1 + if k % 10 == 9 { 9000 + k } else { 300 + (k % 7) * 20 };
        }
        let s = suggest(&edges(&v)).unwrap();
        assert!(s.clear, "{s:?}");
        assert!(s.gap > 600 && s.gap < 5400);
    }

    #[test]
    fn too_little_history_suggests_nothing() {
        let v = vec![l(1, 0, 100), l(2, 5000, 100)];
        assert_eq!(suggest(&edges(&v)), None);
    }
}
