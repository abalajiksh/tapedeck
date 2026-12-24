//! Per-session statistics (`design/0007-v0.139.md` item 20), computed once a
//! sitting has settled and stored in `session_stats`.
//!
//! Pure: [`compute`] reads a [`SessionCtx`] — the sitting's listens and skips
//! and the user's own history before it, aggregated by [`Baseline`] — and
//! never touches the database. `db::session_stats` loads the context and
//! walks a user's sittings in time order, so every baseline is strictly
//! prior. No LLM is anywhere in this: headlines are templates.
//!
//! Rules carried from `listening_profile`: every share names its population,
//! genre statistics are artist-level, and skips explain nothing.

pub mod clusters;
pub mod math;
pub mod overview;

use std::collections::{HashMap, HashSet, VecDeque};

use chrono::{Datelike, TimeZone, Timelike};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// Bumped whenever a statistic's definition changes: every stored row with
/// an older version is recomputed by the worker.
// 5 (v0.140.0, #164): the Shared Spool chapter, and joint listens left out
// of the baselines unless the reader keeps them.
pub const STATS_VERSION: i64 = 5;
/// Skips this close outside a sitting still belong to it.
const SKIP_EPSILON: i64 = 120;
/// Distribution statistics need this many listens.
const MIN_DIST_N: usize = 8;
const MIN_COVERAGE: f64 = 0.6;
pub const VEC_DIM: usize = 256 + 32 + 64 + 14 + 24;

/// One listen as the statistics see it: only what they read.
#[derive(Debug, Clone, Default)]
pub struct Listen {
    /// The scrobble's id: the tie-break the spec asks for.
    #[allow(dead_code)]
    pub id: i64,
    pub ts: i64,
    pub session_id: Option<i64>,
    pub artist: String,
    pub title: String,
    pub album: Option<String>,
    /// Every credited artist key, primary first (`scrobble_artists`).
    pub artists: Vec<(String, String)>,
    pub duration: Option<i64>,
    pub listened_ms: Option<i64>,
    pub track_number: Option<i64>,
    /// ISO code; `None` when unknown or only the default guess.
    pub language: Option<String>,
    pub genres: Vec<String>,
    pub year: Option<i64>,
    pub mbid_recording: Option<String>,
    pub mbid_release: Option<String>,
    pub isrc: Option<String>,
    pub chain_id: Option<i64>,
    pub chain_variant_id: Option<i64>,
    pub client: Option<String>,
    pub service: Option<String>,
    pub codec: Option<String>,
    pub bit_depth: Option<i64>,
    pub sample_rate: Option<i64>,
    pub is_lossless: Option<bool>,
    pub is_transcoded: Option<bool>,
    pub transcode_reason: Option<String>,
    pub quality_score: Option<f64>,
    pub joint: bool,
    /// The Shared Spool it was part of (`joint_session_id`).
    pub spool: Option<String>,
    /// Who else was in the room, as the listen stored it (comma-joined).
    pub company: Option<String>,
}

impl Listen {
    /// A track's identity: its recording MBID, else its folded names.
    pub fn track_key(&self) -> String {
        match self.mbid_recording.as_deref().map(str::trim).filter(|m| !m.is_empty()) {
            Some(m) => format!("mbid:{}", m.to_lowercase()),
            None => {
                format!("{}\u{1f}{}", crate::db::normalise_artist(&self.artist), fold(&self.title))
            }
        }
    }
    fn release_key(&self) -> Option<String> {
        self.mbid_release
            .as_deref()
            .filter(|m| !m.trim().is_empty())
            .map(|m| m.trim().to_lowercase())
            .or_else(|| self.album.as_deref().filter(|a| !a.trim().is_empty()).map(fold))
    }
    fn decade(&self) -> Option<String> {
        self.year.filter(|y| (1000..3000).contains(y)).map(|y| format!("{}s", y / 10 * 10))
    }
    /// The categorical features, with fractional weight where one listen has
    /// several values (credited artists, genres).
    fn feature(&self, f: Feature) -> Vec<(String, f64)> {
        match f {
            Feature::Artist => {
                let n = self.artists.len().max(1) as f64;
                if self.artists.is_empty() {
                    vec![(crate::db::normalise_artist(&self.artist), 1.0)]
                } else {
                    self.artists.iter().map(|(k, _)| (k.clone(), 1.0 / n)).collect()
                }
            }
            Feature::Language => self.language.iter().map(|l| (l.clone(), 1.0)).collect(),
            Feature::Genre => {
                let n = self.genres.len() as f64;
                self.genres.iter().map(|g| (g.clone(), 1.0 / n)).collect()
            }
            Feature::Decade => self.decade().into_iter().map(|d| (d, 1.0)).collect(),
        }
    }
}

/// A skip near a sitting.
#[derive(Debug, Clone, Default)]
pub struct Skip {
    pub ts: i64,
    pub listened_ms: Option<i64>,
    pub title: String,
    pub release: Option<String>,
}

pub fn fold(s: &str) -> String {
    s.trim().to_lowercase().split_whitespace().collect::<Vec<_>>().join(" ")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Feature {
    Artist,
    Language,
    Genre,
    Decade,
}
pub const FEATURES: [Feature; 4] =
    [Feature::Artist, Feature::Language, Feature::Genre, Feature::Decade];
impl Feature {
    pub fn name(self) -> &'static str {
        match self {
            Feature::Artist => "artist",
            Feature::Language => "language",
            Feature::Genre => "genre",
            Feature::Decade => "decade",
        }
    }
    fn population(self) -> &'static str {
        match self {
            Feature::Artist => "listens (credited artists, fractional)",
            Feature::Language => "listens with a known language",
            Feature::Genre => "listens with genres (artist-level, fractional)",
            Feature::Decade => "listens with a release year",
        }
    }
}

/// The envelope every statistic is served in: a value and what it is a
/// share or measure *of*.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq)]
pub struct Stat {
    pub value: Option<f64>,
    /// What `value` is computed over, in words.
    pub population: String,
    /// Members of the population with the field known.
    pub k: u32,
    /// Members of the population.
    pub n: u32,
    /// `k / n`.
    pub coverage: f64,
    /// True when the minimum-sample rule failed; `value` is then null.
    pub suppressed: bool,
    /// Why it was suppressed.
    pub reason: Option<String>,
}

impl Stat {
    fn of(value: f64, population: &str, k: usize, n: usize) -> Self {
        Stat {
            value: value.is_finite().then_some(round(value)),
            population: population.into(),
            k: k as u32,
            n: n as u32,
            coverage: if n == 0 { 0.0 } else { round(k as f64 / n as f64) },
            suppressed: false,
            reason: None,
        }
    }
    fn none(population: &str, k: usize, n: usize, reason: impl Into<String>) -> Self {
        Stat {
            value: None,
            suppressed: true,
            reason: Some(reason.into()),
            ..Stat::of(0.0, population, k, n)
        }
    }
    pub fn get(&self) -> Option<f64> {
        self.value.filter(|_| !self.suppressed)
    }
}

fn round(v: f64) -> f64 {
    (v * 10_000.0).round() / 10_000.0
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq)]
pub struct Shape {
    /// Seconds from the first listen to the end of the last.
    pub wall_time_s: i64,
    pub play_time_s: Stat,
    /// Play time over wall time: near 1 is an unbroken sitting.
    pub continuity: Stat,
    pub tracks_per_hour: Stat,
    pub gap_p50_s: Stat,
    pub gap_p90_s: Stat,
    pub gap_max_s: Stat,
    /// Gaps longer than two minutes.
    pub long_gaps: u32,
    /// Listens that began before the previous one could have ended.
    pub gap_negative_count: u32,
    /// The longest stretch with no gap over 30 s.
    pub longest_run_s: Stat,
    /// RFC 3339, in the user's zone.
    pub start_local: String,
    pub end_local: String,
    pub crosses_midnight: bool,
    /// 0 = the user's quietest hours, 1 = their busiest.
    pub hour_typicality: Stat,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq)]
#[schema(as = SessionAnchor)]
pub struct Anchor {
    pub title: String,
    pub artist: String,
    pub count: u32,
    pub positions: Vec<u32>,
    /// RFC 3339, local.
    pub local_times: Vec<String>,
    pub return_intervals_s: Vec<i64>,
    pub is_opener: bool,
    pub is_closer: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq)]
pub struct RepeatTrack {
    pub title: String,
    pub artist: String,
    pub count: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq)]
pub struct ArtistRun {
    pub artist: String,
    pub length: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq)]
pub struct Attention {
    pub unique_track_ratio: Stat,
    pub anchor: Option<Anchor>,
    pub repeat_tracks: Vec<RepeatTrack>,
    pub max_artist_run: Option<ArtistRun>,
    /// Transitions to the next track of the same release.
    pub album_mode_share: Stat,
    /// `album` (≥ 0.6), `partial`, or `mixed` (≤ 0.1).
    #[schema(example = "mixed")]
    pub album_mode: Option<String>,
    /// The release played front to back, when `album_mode` is `album`.
    pub album_release: Option<String>,
    pub skip_count: u32,
    pub skip_rate: Stat,
    /// Against the user's skip rate before this sitting.
    pub skip_rate_lift: Stat,
    pub early_skip_share: Stat,
    /// Skips in the first 15 minutes. A pattern, not a reason.
    pub skip_front_load: Stat,
    pub mean_completion: Stat,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq)]
pub struct FeatureEntropy {
    #[schema(example = "language")]
    pub feature: String,
    /// Miller–Madow corrected, nats.
    pub entropy: Stat,
    /// The effective number of categories.
    pub effective: Stat,
    pub evenness: Stat,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq)]
pub struct GenreWalk {
    /// All distances are shares of the map's span. Artist-level.
    pub path_length: Stat,
    pub displacement: Stat,
    pub wander_ratio: Stat,
    pub radius_gyration: Stat,
    /// How far the sitting's centre sat from the user's all-time centre.
    pub centroid_shift_a: Stat,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq)]
pub struct Chapter {
    pub start_idx: u32,
    pub end_idx: u32,
    pub start_local: String,
    pub end_local: String,
    #[schema(example = "language")]
    pub label_feature: String,
    #[schema(example = "tam")]
    pub label_value: String,
    /// What to call it on screen ("Tamil").
    #[schema(example = "Tamil")]
    pub label: String,
    pub n: u32,
    pub share_of_session: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq)]
pub struct Arc {
    /// The largest first-third vs last-third divergence over the features.
    pub jsd: Stat,
    pub feature: Option<String>,
    pub first_label: Option<String>,
    pub last_label: Option<String>,
    pub lift: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq)]
pub struct Flow {
    pub entropy: Vec<FeatureEntropy>,
    pub lang_switch_rate: Stat,
    pub decade_switch_rate: Stat,
    pub mean_year_jump: Stat,
    pub walk: GenreWalk,
    pub chapters: Vec<Chapter>,
    pub arc: Arc,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq)]
pub struct Lift {
    #[schema(example = "language")]
    pub feature: String,
    pub value: String,
    /// Listens (fractional for artists and genres).
    pub count: f64,
    pub k: f64,
    /// Against all history before the sitting.
    pub lift_a: f64,
    /// Against the trailing window.
    pub lift_w: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq)]
pub struct Absence {
    pub feature: String,
    pub value: String,
    /// What to call it on screen.
    #[serde(default)]
    pub label: String,
    /// Its rank in the user's history.
    pub rank: u32,
    /// Listens it would have had at its usual share.
    pub expected: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq)]
pub struct Divergence {
    pub feature: String,
    pub jsd: Stat,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq)]
#[schema(as = SessionRediscovery)]
pub struct Rediscovery {
    pub title: String,
    pub artist: String,
    pub dormant_days: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq)]
pub struct Nearest {
    pub session_id: i64,
    pub similarity: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq)]
pub struct Contrast {
    pub lifts: Vec<Lift>,
    pub absences: Vec<Absence>,
    pub divergence: Vec<Divergence>,
    /// 1 − the mean divergence from all prior history.
    pub typicality_a: Stat,
    pub first_listen_share: Stat,
    pub new_artist_share: Stat,
    /// Median prior plays of the sitting's tracks.
    pub deep_cut_index: Stat,
    /// Jaccard overlap with the user's top 50 tracks before it.
    pub canon_overlap: Stat,
    pub rediscoveries: Vec<Rediscovery>,
    pub loves_in_session: u32,
    pub nearest: Vec<Nearest>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq)]
pub struct ChainTime {
    pub chain_id: Option<i64>,
    pub chain_variant_id: Option<i64>,
    pub play_time_s: i64,
    pub listens: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq)]
pub struct FormatCount {
    pub codec: Option<String>,
    pub bit_depth: Option<i64>,
    pub sample_rate: Option<i64>,
    pub listens: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq)]
pub struct ReasonCount {
    pub reason: String,
    pub listens: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq)]
pub struct Fidelity {
    pub chains: Vec<ChainTime>,
    pub source_switches: u32,
    pub format_mix: Vec<FormatCount>,
    pub lossless_share: Stat,
    pub transcoded_count: u32,
    pub transcode_reasons: Vec<ReasonCount>,
    pub quality_mean: Stat,
}

/// Something in the sitting's metadata worth fixing. Advisory: it links to
/// the review queues and changes nothing on its own.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq)]
pub struct HygieneFlag {
    /// `split_artist`, `suspect_version`, `duplicate_catalogue` or `unmatched`.
    #[schema(example = "split_artist")]
    pub kind: String,
    #[schema(value_type = Object)]
    pub subject: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq)]
pub struct Hygiene {
    pub mbid_coverage: Stat,
    pub isrc_coverage: Stat,
    pub flags: Vec<HygieneFlag>,
}

/// One sentence about the sitting, filled from a template.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq)]
pub struct Headline {
    /// The template: `H1` … `H13`.
    #[schema(example = "H4")]
    pub id: String,
    pub text: String,
    #[schema(value_type = Object)]
    pub params: serde_json::Value,
}

/// Every statistic of one sitting.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq)]
pub struct SessionStats {
    pub version: i64,
    pub n: u32,
    /// Some listen was part of a Shared Spool. Whether such listens count in
    /// later baselines is the reader's setting (left out by default, #164).
    pub joint: bool,
    /// *(since v0.140.0)* The Shared Spool stretch of the sitting, as a
    /// chapter: when, with whom, its share, and how it differed from the solo
    /// stretch. Null when no listen was part of one.
    #[serde(default)]
    pub spool: Option<SpoolChapter>,
    /// How the sitting was played: `loop`, `album`, `artist` or `mix`;
    /// ordering-based, null under 5 listens.
    #[schema(example = "mix")]
    pub mode: Option<String>,
    /// The language most of its listens are in, as a name; null when none
    /// has one. What names a kind of session on the overview.
    #[serde(default)]
    #[schema(example = "Tamil")]
    pub main_language: Option<String>,
    /// The artist with the most listens in it (primary credit). Tells two
    /// kinds of session with the same time and mode apart.
    #[serde(default)]
    pub main_artist: Option<String>,
    pub shape: Shape,
    pub attention: Attention,
    pub flow: Flow,
    pub contrast: Contrast,
    pub fidelity: Fidelity,
    pub hygiene: Hygiene,
    /// Headlines that do not depend on the other sittings; the rank and
    /// typicality ones are added when read.
    pub headlines: Vec<Headline>,
}

// ── Baselines ────────────────────────────────────────────────────────────

#[derive(Default, Clone)]
struct Counts {
    by: HashMap<String, f64>,
    total: f64,
}
impl Counts {
    fn add(&mut self, v: &[(String, f64)], sign: f64) {
        for (k, w) in v {
            let e = self.by.entry(k.clone()).or_insert(0.0);
            *e += sign * w;
            self.total += sign * w;
            if *e <= 1e-9 {
                self.by.remove(k);
            }
        }
    }
}

/// The user's history before a point in time, kept up to date as the
/// worker walks forward. Everything a sitting is compared with.
pub struct Baseline {
    tz: chrono_tz::Tz,
    window_secs: i64,
    /// Whether Shared Spool listens are folded in (#164).
    keep_joint: bool,
    all: HashMap<Feature, Counts>,
    win: HashMap<Feature, Counts>,
    win_q: VecDeque<usize>,
    heat: [[f64; 24]; 7],
    track: HashMap<String, (u32, i64)>,
    artist: HashMap<String, (u32, i64)>,
    /// Artist key → the name it was last credited as, for naming an artist
    /// a sitting is missing.
    names: HashMap<String, String>,
    listens: u64,
    skips: u64,
    centroid: (f64, f64, f64),
    /// Index of the next history listen not yet folded in.
    next: usize,
    next_skip: usize,
}

impl Baseline {
    pub fn new(tz: chrono_tz::Tz, window_days: i64, keep_joint: bool) -> Self {
        Baseline {
            tz,
            window_secs: window_days.max(1) * 86_400,
            keep_joint,
            all: HashMap::new(),
            win: HashMap::new(),
            win_q: VecDeque::new(),
            heat: [[0.0; 24]; 7],
            track: HashMap::new(),
            artist: HashMap::new(),
            names: HashMap::new(),
            listens: 0,
            skips: 0,
            centroid: (0.0, 0.0, 0.0),
            next: 0,
            next_skip: 0,
        }
    }

    /// Fold in every listen and skip strictly before `t`, less the Shared
    /// Spool ones unless they are kept.
    pub fn advance(&mut self, history: &[Listen], skips: &[Skip], pos: &Positions, t: i64) {
        while self.next < history.len() && history[self.next].ts < t {
            let l = &history[self.next];
            if l.joint && !self.keep_joint {
                self.next += 1;
                continue;
            }
            for f in FEATURES {
                let v = l.feature(f);
                self.all.entry(f).or_default().add(&v, 1.0);
                self.win.entry(f).or_default().add(&v, 1.0);
            }
            self.win_q.push_back(self.next);
            let lt = self.tz.timestamp_opt(l.ts, 0).single();
            if let Some(lt) = lt {
                self.heat[lt.weekday().num_days_from_monday() as usize][lt.hour() as usize] +=
                    l.duration.unwrap_or(210) as f64;
            }
            let e = self.track.entry(l.track_key()).or_insert((0, l.ts));
            e.0 += 1;
            e.1 = l.ts;
            for (k, name) in &l.artists {
                let e = self.artist.entry(k.clone()).or_insert((0, l.ts));
                e.0 += 1;
                e.1 = l.ts;
                if self.names.get(k) != Some(name) {
                    self.names.insert(k.clone(), name.clone());
                }
            }
            if let Some((x, y)) = pos.of(l) {
                self.centroid.0 += x;
                self.centroid.1 += y;
                self.centroid.2 += 1.0;
            }
            self.listens += 1;
            self.next += 1;
        }
        while self.next_skip < skips.len() && skips[self.next_skip].ts < t {
            self.skips += 1;
            self.next_skip += 1;
        }
        while let Some(&i) = self.win_q.front() {
            if history[i].ts >= t - self.window_secs {
                break;
            }
            for f in FEATURES {
                self.win.entry(f).or_default().add(&history[i].feature(f), -1.0);
            }
            self.win_q.pop_front();
        }
    }
}

/// Every Noise positions of genres, for the artist-level walk.
#[derive(Default)]
pub struct Positions {
    pub by_genre: HashMap<String, (f64, f64)>,
    /// The map's width (or height, whichever is larger).
    pub span: f64,
}
impl Positions {
    fn of(&self, l: &Listen) -> Option<(f64, f64)> {
        let pts: Vec<(f64, f64)> = l
            .genres
            .iter()
            .filter_map(|g| self.by_genre.get(&crate::everynoise::store::genre_key(g)).copied())
            .collect();
        if pts.is_empty() || self.span <= 0.0 {
            return None;
        }
        let n = pts.len() as f64;
        Some((pts.iter().map(|p| p.0).sum::<f64>() / n, pts.iter().map(|p| p.1).sum::<f64>() / n))
    }
}

/// Everything [`compute`] reads.
pub struct SessionCtx<'a> {
    pub listens: &'a [Listen],
    pub skips: &'a [Skip],
    pub started_at: i64,
    pub ended_at: i64,
    pub base: &'a Baseline,
    pub positions: &'a Positions,
    pub loved: &'a HashSet<String>,
    /// Pending alias suggestions: alias key → (alias, its listens, canonical,
    /// its listens).
    pub split: &'a HashMap<String, (String, i64, String, i64)>,
    /// Earlier sittings' vectors (n ≥ 8), oldest first.
    pub past: &'a [PastVec],
}

/// An earlier sitting's vector, for nearest-session search.
#[derive(Debug, Clone)]
pub struct PastVec {
    pub started_at: i64,
    pub session_id: i64,
    pub vec: Vec<f32>,
}

/// Statistics and the vector for nearest-session search.
pub struct Computed {
    pub stats: SessionStats,
    pub feature_vec: Vec<f32>,
}

fn local(tz: chrono_tz::Tz, t: i64) -> Option<chrono::DateTime<chrono_tz::Tz>> {
    tz.timestamp_opt(t, 0).single()
}
fn local_str(tz: chrono_tz::Tz, t: i64) -> String {
    local(tz, t).map(|d| d.to_rfc3339()).unwrap_or_default()
}
fn hhmm(tz: chrono_tz::Tz, t: i64) -> String {
    local(tz, t).map(|d| d.format("%H:%M").to_string()).unwrap_or_default()
}

fn dist_gate(n: usize, k: usize) -> Result<(), String> {
    if n < MIN_DIST_N {
        return Err(format!("n={n} < {MIN_DIST_N}"));
    }
    let c = k as f64 / n as f64;
    if c < MIN_COVERAGE {
        return Err(format!("coverage {c:.2} < {MIN_COVERAGE}"));
    }
    Ok(())
}

fn counts_of(ls: &[Listen], f: Feature) -> (HashMap<String, f64>, usize) {
    let mut c: HashMap<String, f64> = HashMap::new();
    let mut k = 0;
    for l in ls {
        let v = l.feature(f);
        if !v.is_empty() {
            k += 1;
        }
        for (key, w) in v {
            *c.entry(key).or_insert(0.0) += w;
        }
    }
    (c, k)
}

/// A stable "largest first" order: by weight, then by name.
fn ranked(c: &HashMap<String, f64>) -> Vec<(String, f64)> {
    let mut v: Vec<(String, f64)> = c.iter().map(|(k, w)| (k.clone(), *w)).collect();
    v.sort_by(|a, b| {
        b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal).then(a.0.cmp(&b.0))
    });
    v
}

/// What a feature value is called on screen.
pub fn label(f: Feature, v: &str, names: &HashMap<String, String>) -> String {
    match f {
        Feature::Language => crate::language::iso_to_display(v),
        Feature::Artist => names.get(v).cloned().unwrap_or_else(|| v.to_string()),
        _ => v.to_string(),
    }
}

/// Compute every statistic of one settled sitting.
pub fn compute(ctx: &SessionCtx) -> Computed {
    let ls = ctx.listens;
    let n = ls.len();
    let tz = ctx.base.tz;
    let names: HashMap<String, String> =
        ls.iter().flat_map(|l| l.artists.iter().cloned()).collect();

    // ── Shape ──
    let last_d = ls.last().and_then(|l| l.duration).unwrap_or(0);
    let first_ts = ls.first().map(|l| l.ts).unwrap_or(ctx.started_at);
    let last_ts = ls.last().map(|l| l.ts).unwrap_or(ctx.ended_at);
    let wall = (last_ts - first_ts + last_d).max(0);
    let with_d: Vec<i64> = ls.iter().filter_map(|l| l.duration.filter(|d| *d > 0)).collect();
    let play: i64 = with_d.iter().sum();
    let d_pop = "listens with a known duration";
    let play_time_s = Stat::of(play as f64, d_pop, with_d.len(), n);
    let d_cov = if n == 0 { 0.0 } else { with_d.len() as f64 / n as f64 };
    let continuity = if d_cov < 0.8 || wall <= 0 {
        Stat::none(d_pop, with_d.len(), n, format!("duration coverage {d_cov:.2} < 0.8"))
    } else {
        Stat::of((play as f64 / wall as f64).clamp(0.0, 1.0), d_pop, with_d.len(), n)
    };
    // Under ten minutes a rate per hour is noise ("3,724 an hour").
    let tracks_per_hour = if wall >= 600 {
        Stat::of(n as f64 / (wall as f64 / 3600.0), "listens", n, n)
    } else {
        Stat::none("listens", n, n, "shorter than ten minutes")
    };
    let mut gaps = Vec::new();
    let mut negative = 0u32;
    let mut run = 0i64;
    let mut longest = 0i64;
    for w in ls.windows(2) {
        let Some(d) = w[0].duration else {
            run = 0;
            continue;
        };
        let g = w[1].ts - (w[0].ts + d);
        if g < 0 {
            negative += 1;
        }
        let g = g.max(0);
        gaps.push(g as f64);
        if g <= 30 {
            run += w[1].ts - w[0].ts;
            longest = longest.max(run + w[1].duration.unwrap_or(0));
        } else {
            run = 0;
        }
    }
    let gpop = "gaps between listens with a known duration";
    let gk = gaps.len();
    let gn = n.saturating_sub(1);
    let gap_stat = |q: f64, gaps: &mut Vec<f64>| -> Stat {
        if d_cov < 0.8 || gaps.is_empty() {
            Stat::none(gpop, gk, gn, "duration coverage < 0.8")
        } else {
            Stat::of(math::quantile(gaps, q).unwrap_or(0.0), gpop, gk, gn)
        }
    };
    let gap_p50_s = gap_stat(0.5, &mut gaps);
    let gap_p90_s = gap_stat(0.9, &mut gaps);
    let gap_max_s = gap_stat(1.0, &mut gaps);
    let long_gaps = gaps.iter().filter(|g| **g > 120.0).count() as u32;
    let longest_run_s = if d_cov < 0.8 {
        Stat::none(gpop, gk, gn, "duration coverage < 0.8")
    } else {
        Stat::of(longest.max(ls.first().and_then(|l| l.duration).unwrap_or(0)) as f64, gpop, gk, gn)
    };
    let (s_loc, e_loc) = (local(tz, first_ts), local(tz, last_ts + last_d));
    let crosses_midnight =
        matches!((s_loc, e_loc), (Some(a), Some(b)) if a.date_naive() != b.date_naive());
    // Hour typicality: the sitting's hours, weighted by play, ranked within
    // the user's heatmap.
    let cells: Vec<f64> = ctx.base.heat.iter().flatten().copied().collect();
    let hour_typicality = if ctx.base.listens < 200 {
        Stat::none("hours of the week", 0, 0, "fewer than 200 earlier listens")
    } else {
        let mut acc = 0.0;
        let mut w = 0.0;
        for l in ls {
            if let Some(t) = local(tz, l.ts) {
                let cell =
                    ctx.base.heat[t.weekday().num_days_from_monday() as usize][t.hour() as usize];
                let wt = l.duration.unwrap_or(210) as f64;
                acc += wt * math::pct_rank(&cells, cell);
                w += wt;
            }
        }
        Stat::of(if w > 0.0 { acc / w } else { 0.5 }, "listens, weighted by length", n, n)
    };
    let shape = Shape {
        wall_time_s: wall,
        play_time_s,
        continuity,
        tracks_per_hour,
        gap_p50_s,
        gap_p90_s,
        gap_max_s,
        long_gaps,
        gap_negative_count: negative,
        longest_run_s,
        start_local: local_str(tz, first_ts),
        end_local: local_str(tz, last_ts + last_d),
        crosses_midnight,
        hour_typicality,
    };

    // ── Repeats, runs, album mode ──
    let keys: Vec<String> = ls.iter().map(Listen::track_key).collect();
    let mut by_key: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, k) in keys.iter().enumerate() {
        by_key.entry(k.as_str()).or_default().push(i);
    }
    let unique_track_ratio = if n == 0 {
        Stat::none("listens", 0, 0, "no listens")
    } else {
        Stat::of(by_key.len() as f64 / n as f64, "listens", n, n)
    };
    let mut repeats: Vec<(&str, &Vec<usize>)> =
        by_key.iter().filter(|(_, v)| v.len() >= 2).map(|(k, v)| (*k, v)).collect();
    repeats.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then(a.1[0].cmp(&b.1[0])));
    let anchor = repeats.first().map(|(_, pos)| {
        let l = &ls[pos[0]];
        Anchor {
            title: l.title.clone(),
            artist: l.artist.clone(),
            count: pos.len() as u32,
            positions: pos.iter().map(|p| *p as u32).collect(),
            local_times: pos.iter().map(|p| local_str(tz, ls[*p].ts)).collect(),
            return_intervals_s: pos.windows(2).map(|w| ls[w[1]].ts - ls[w[0]].ts).collect(),
            is_opener: pos[0] == 0,
            is_closer: *pos.last().unwrap_or(&0) == n - 1,
        }
    });
    let repeat_tracks = repeats
        .iter()
        .map(|(_, pos)| RepeatTrack {
            title: ls[pos[0]].title.clone(),
            artist: ls[pos[0]].artist.clone(),
            count: pos.len() as u32,
        })
        .collect();
    let mut max_artist_run: Option<ArtistRun> = None;
    let mut i = 0;
    while i < n {
        let a = crate::db::normalise_artist(&ls[i].artist);
        let mut j = i + 1;
        while j < n && crate::db::normalise_artist(&ls[j].artist) == a {
            j += 1;
        }
        if j - i >= 2 && max_artist_run.as_ref().is_none_or(|r| (j - i) as u32 > r.length) {
            max_artist_run =
                Some(ArtistRun { artist: ls[i].artist.clone(), length: (j - i) as u32 });
        }
        i = j;
    }
    let mut trans = 0usize;
    let mut seq = 0usize;
    let mut seq_release: HashMap<String, usize> = HashMap::new();
    for w in ls.windows(2) {
        if let (Some(r0), Some(r1), Some(t0), Some(t1)) =
            (w[0].release_key(), w[1].release_key(), w[0].track_number, w[1].track_number)
        {
            trans += 1;
            if r0 == r1 && t1 == t0 + 1 {
                seq += 1;
                *seq_release.entry(w[0].album.clone().unwrap_or(r0)).or_insert(0) += 1;
            }
        }
    }
    let am_pop = "transitions with release and track number on both sides";
    let (album_mode_share, album_mode) = if trans == 0 || n < 3 {
        (Stat::none(am_pop, trans, gn, "no transitions with track numbers"), None)
    } else {
        let s = seq as f64 / trans as f64;
        let m = if s >= 0.6 {
            "album"
        } else if s <= 0.1 {
            "mixed"
        } else {
            "partial"
        };
        (Stat::of(s, am_pop, trans, gn), Some(m.to_string()))
    };
    let album_release = (album_mode.as_deref() == Some("album"))
        .then(|| ranked(&seq_release.iter().map(|(k, v)| (k.clone(), *v as f64)).collect()))
        .and_then(|r| r.first().map(|(k, _)| k.clone()));

    // Skips in the window.
    let lo = ctx.started_at - SKIP_EPSILON;
    let hi = ctx.ended_at + SKIP_EPSILON;
    let skips: Vec<&Skip> = ctx.skips.iter().filter(|s| s.ts >= lo && s.ts <= hi).collect();
    let sc = skips.len();
    let ev = n + sc;
    let skip_rate = if ev == 0 {
        Stat::none("listens and skips", 0, 0, "no events")
    } else {
        Stat::of(sc as f64 / ev as f64, "listens and skips", ev, ev)
    };
    let base_ev = ctx.base.listens + ctx.base.skips;
    let skip_rate_lift = if base_ev < 200 || ctx.base.skips == 0 {
        Stat::none("listens and skips", ev, ev, "fewer than 200 earlier events")
    } else {
        let b = ctx.base.skips as f64 / base_ev as f64;
        Stat::of(skip_rate.get().unwrap_or(0.0) / b, "listens and skips", ev, ev)
    };
    let known_ms: Vec<i64> = skips.iter().filter_map(|s| s.listened_ms).collect();
    let early_skip_share = if known_ms.is_empty() {
        Stat::none("skips with a known listened time", 0, sc, "no skip says how long it played")
    } else {
        Stat::of(
            known_ms.iter().filter(|m| **m < 10_000).count() as f64 / known_ms.len() as f64,
            "skips with a known listened time",
            known_ms.len(),
            sc,
        )
    };
    let skip_front_load = if sc == 0 {
        Stat::none("skips", 0, 0, "no skips")
    } else {
        Stat::of(
            skips.iter().filter(|s| s.ts < ctx.started_at + 900).count() as f64 / sc as f64,
            "skips",
            sc,
            sc,
        )
    };
    let comp: Vec<f64> = ls
        .iter()
        .filter_map(|l| match (l.listened_ms, l.duration) {
            (Some(m), Some(d)) if d > 0 && m > 0 => Some((m as f64 / (d as f64 * 1000.0)).min(1.0)),
            _ => None,
        })
        .collect();
    let mean_completion = if comp.is_empty() {
        Stat::none(
            "listens with listened time and duration",
            0,
            n,
            "no listen says how long it played",
        )
    } else {
        Stat::of(
            comp.iter().sum::<f64>() / comp.len() as f64,
            "listens with listened time and duration",
            comp.len(),
            n,
        )
    };
    let attention = Attention {
        unique_track_ratio,
        anchor,
        repeat_tracks,
        max_artist_run,
        album_mode_share,
        album_mode,
        album_release,
        skip_count: sc as u32,
        skip_rate,
        skip_rate_lift,
        early_skip_share,
        skip_front_load,
        mean_completion,
    };

    // ── Diversity and flow ──
    let mut entropy = Vec::new();
    let mut session_counts: HashMap<Feature, (HashMap<String, f64>, usize)> = HashMap::new();
    for f in FEATURES {
        let (c, k) = counts_of(ls, f);
        let pop = f.population();
        let e = match dist_gate(n, k) {
            Err(r) => FeatureEntropy {
                feature: f.name().into(),
                entropy: Stat::none(pop, k, n, r.clone()),
                effective: Stat::none(pop, k, n, r.clone()),
                evenness: Stat::none(pop, k, n, r),
            },
            Ok(()) => {
                let v: Vec<f64> = ranked(&c).into_iter().map(|(_, w)| w).collect();
                let (h, eff, even) = math::entropy(&v);
                FeatureEntropy {
                    feature: f.name().into(),
                    entropy: Stat::of(h, pop, k, n),
                    effective: Stat::of(eff, pop, k, n),
                    evenness: match even {
                        Some(e) => Stat::of(e, pop, k, n),
                        None => Stat::none(pop, k, n, "one category"),
                    },
                }
            }
        };
        entropy.push(e);
        session_counts.insert(f, (c, k));
    }
    let switch = |get: &dyn Fn(&Listen) -> Option<String>, pop: &str| -> Stat {
        let mut t = 0;
        let mut ch = 0;
        for w in ls.windows(2) {
            if let (Some(a), Some(b)) = (get(&w[0]), get(&w[1])) {
                t += 1;
                if a != b {
                    ch += 1;
                }
            }
        }
        if t == 0 || n < MIN_DIST_N {
            Stat::none(pop, t, gn, format!("{t} transitions with both sides known"))
        } else {
            Stat::of(ch as f64 / t as f64, pop, t, gn)
        }
    };
    let lang_switch_rate =
        switch(&|l| l.language.clone(), "transitions with a known language on both sides");
    let decade_switch_rate =
        switch(&|l| l.decade(), "transitions with a release year on both sides");
    let jumps: Vec<f64> =
        ls.windows(2).filter_map(|w| Some((w[1].year? - w[0].year?).abs() as f64)).collect();
    let mean_year_jump = if jumps.is_empty() || n < MIN_DIST_N {
        Stat::none(
            "transitions with a release year on both sides",
            jumps.len(),
            gn,
            "too few transitions",
        )
    } else {
        Stat::of(
            jumps.iter().sum::<f64>() / jumps.len() as f64,
            "transitions with a release year on both sides",
            jumps.len(),
            gn,
        )
    };

    // Walk on the genre map, artist-level.
    let pts: Vec<(f64, f64)> = ls.iter().filter_map(|l| ctx.positions.of(l)).collect();
    let wpop = "listens with a genre-map position (artist-level)";
    let span = ctx.positions.span.max(1e-9);
    let walk = if pts.len() < 6 {
        let r = format!("{} listens with a position < 6", pts.len());
        let s = Stat::none(wpop, pts.len(), n, r);
        GenreWalk {
            path_length: s.clone(),
            displacement: s.clone(),
            wander_ratio: s.clone(),
            radius_gyration: s.clone(),
            centroid_shift_a: s,
        }
    } else {
        let d = |a: (f64, f64), b: (f64, f64)| {
            ((a.0 - b.0).powi(2) + (a.1 - b.1).powi(2)).sqrt() / span
        };
        let path: f64 = pts.windows(2).map(|w| d(w[0], w[1])).sum();
        let disp = d(pts[0], pts[pts.len() - 1]);
        let c = (
            pts.iter().map(|p| p.0).sum::<f64>() / pts.len() as f64,
            pts.iter().map(|p| p.1).sum::<f64>() / pts.len() as f64,
        );
        let rg = (pts.iter().map(|p| d(*p, c).powi(2)).sum::<f64>() / pts.len() as f64).sqrt();
        let (k, nn) = (pts.len(), n);
        let shift = if ctx.base.centroid.2 > 0.0 {
            let ca = (
                ctx.base.centroid.0 / ctx.base.centroid.2,
                ctx.base.centroid.1 / ctx.base.centroid.2,
            );
            Stat::of(d(c, ca), wpop, k, nn)
        } else {
            Stat::none(wpop, k, nn, "no earlier listens with a position")
        };
        GenreWalk {
            path_length: Stat::of(path, wpop, k, nn),
            displacement: Stat::of(disp, wpop, k, nn),
            wander_ratio: Stat::of(path / disp.max(0.01), wpop, k, nn),
            radius_gyration: Stat::of(rg, wpop, k, nn),
            centroid_shift_a: shift,
        }
    };

    let chapters = chapters(ls, tz);
    let arc = arc(ls, &names);

    // ── Contrast ──
    let mut lifts = Vec::new();
    let mut divergence = Vec::new();
    let mut absences = Vec::new();
    let mut typ = Vec::new();
    for f in FEATURES {
        let (c, k) = &session_counts[&f];
        let pop = f.population();
        let base = ctx.base.all.get(&f).cloned().unwrap_or_default();
        let win = ctx.base.win.get(&f);
        let ks: f64 = c.values().sum();
        let gate = dist_gate(n, *k).and_then(|_| {
            if base.total <= 0.0 {
                Err("no earlier history".into())
            } else {
                Ok(())
            }
        });
        match gate {
            Err(r) => divergence
                .push(Divergence { feature: f.name().into(), jsd: Stat::none(pop, *k, n, r) }),
            Ok(()) => {
                let j = math::jsd(c, &base.by, base.total);
                divergence
                    .push(Divergence { feature: f.name().into(), jsd: Stat::of(j, pop, *k, n) });
                if *k as f64 / n as f64 >= 0.7 {
                    typ.push(j);
                }
                let m = (c.len() + base.by.len()) as f64;
                for (v, cv) in c {
                    if *cv < 2.0 {
                        continue;
                    }
                    let la =
                        math::lift(*cv, ks, base.by.get(v).copied().unwrap_or(0.0), base.total, m);
                    let lw = win.filter(|w| w.total > 0.0).map(|w| {
                        round(math::lift(
                            *cv,
                            ks,
                            w.by.get(v).copied().unwrap_or(0.0),
                            w.total,
                            (c.len() + w.by.len()) as f64,
                        ))
                    });
                    lifts.push(Lift {
                        feature: f.name().into(),
                        value: label(f, v, &names),
                        count: round(*cv),
                        k: round(ks),
                        lift_a: round(la),
                        lift_w: lw,
                    });
                }
                // Notable absences: the user's top artists and top languages
                // or genres, missing though their usual share says ≥ 3.
                let top = match f {
                    Feature::Artist => 5,
                    Feature::Language | Feature::Genre => 3,
                    Feature::Decade => 0,
                };
                for (rank, (v, cb)) in ranked(&base.by).into_iter().take(top).enumerate() {
                    let expected = ks * cb / base.total;
                    if !c.contains_key(&v) && expected >= 3.0 {
                        absences.push(Absence {
                            feature: f.name().into(),
                            label: label(f, &v, &ctx.base.names),
                            value: v,
                            rank: rank as u32 + 1,
                            expected: round(expected),
                        });
                    }
                }
            }
        }
    }
    lifts.sort_by(|a, b| {
        let s = |l: &Lift| l.lift_a * (1.0 + l.count).ln();
        s(b).partial_cmp(&s(a)).unwrap_or(std::cmp::Ordering::Equal).then(a.value.cmp(&b.value))
    });
    lifts.truncate(5);
    let typicality_a = if typ.is_empty() {
        Stat::none(
            "features with coverage ≥ 0.7",
            0,
            FEATURES.len(),
            "no feature passes the sample rule",
        )
    } else {
        Stat::of(
            1.0 - typ.iter().sum::<f64>() / typ.len() as f64,
            "features with coverage ≥ 0.7",
            typ.len(),
            FEATURES.len(),
        )
    };
    let priors: Vec<u32> =
        keys.iter().map(|k| ctx.base.track.get(k).map(|p| p.0).unwrap_or(0)).collect();
    let hist_ok = ctx.base.listens > 0;
    let first_listen_share = if n == 0 || !hist_ok {
        Stat::none("listens", 0, n, "no earlier history")
    } else {
        Stat::of(priors.iter().filter(|p| **p == 0).count() as f64 / n as f64, "listens", n, n)
    };
    let new_artist_share = if n == 0 || !hist_ok {
        Stat::none("listens", 0, n, "no earlier history")
    } else {
        let new = ls
            .iter()
            .filter(|l| l.artists.first().is_some_and(|(k, _)| !ctx.base.artist.contains_key(k)))
            .count();
        Stat::of(new as f64 / n as f64, "listens", n, n)
    };
    let mut pf: Vec<f64> = priors.iter().map(|p| *p as f64).collect();
    let deep_cut_index = match math::median(&mut pf) {
        Some(m) if hist_ok => Stat::of(m, "listens (prior plays of each track)", n, n),
        _ => Stat::none("listens (prior plays of each track)", 0, n, "no earlier history"),
    };
    let canon_overlap = if ctx.base.track.len() < 50 {
        Stat::none("distinct tracks", 0, by_key.len(), "fewer than 50 earlier tracks")
    } else {
        let mut all: Vec<(&String, &(u32, i64))> = ctx.base.track.iter().collect();
        all.sort_by(|a, b| b.1 .0.cmp(&a.1 .0).then(a.0.cmp(b.0)));
        let top: HashSet<&str> = all.iter().take(50).map(|(k, _)| k.as_str()).collect();
        let mine: HashSet<&str> = by_key.keys().copied().collect();
        let inter = mine.intersection(&top).count();
        let uni = mine.union(&top).count();
        Stat::of(inter as f64 / uni.max(1) as f64, "distinct tracks", mine.len(), mine.len())
    };
    let mut rediscoveries = Vec::new();
    let mut seen = HashSet::new();
    for (i, l) in ls.iter().enumerate() {
        if !seen.insert(&keys[i]) {
            continue;
        }
        if let Some((_, last)) = ctx.base.track.get(&keys[i]) {
            let days = (l.ts - last) / 86_400;
            if days > 90 {
                rediscoveries.push(Rediscovery {
                    title: l.title.clone(),
                    artist: l.artist.clone(),
                    dormant_days: days,
                });
            }
        }
    }
    rediscoveries.sort_by(|a, b| b.dormant_days.cmp(&a.dormant_days).then(a.title.cmp(&b.title)));
    let loves_in_session = ls
        .iter()
        .filter(|l| {
            let k = format!(
                "recording|{}|{}",
                l.artist.trim().to_lowercase(),
                l.title.trim().to_lowercase()
            );
            ctx.loved.contains(&k)
                || l.mbid_recording.as_deref().is_some_and(|m| {
                    ctx.loved.contains(&crate::db::Database::mbid_key("recording", m))
                })
        })
        .count() as u32;

    let feature_vec = feature_vec(ls, tz);
    let nearest = if ctx.past.len() < 30 || n < MIN_DIST_N {
        Vec::new()
    } else {
        let mut sims: Vec<(i64, f32)> =
            ctx.past.iter().map(|p| (p.session_id, math::cosine(&feature_vec, &p.vec))).collect();
        sims.sort_by(|a, b| {
            b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal).then(a.0.cmp(&b.0))
        });
        sims.into_iter()
            .take(3)
            .map(|(id, s)| Nearest { session_id: id, similarity: round(s as f64) })
            .collect()
    };
    let contrast = Contrast {
        lifts,
        absences,
        divergence,
        typicality_a,
        first_listen_share,
        new_artist_share,
        deep_cut_index,
        canon_overlap,
        rediscoveries: rediscoveries.into_iter().take(5).collect(),
        loves_in_session,
        nearest,
    };

    // ── Fidelity ──
    let mut chains: Vec<ChainTime> = Vec::new();
    for l in ls {
        match chains
            .iter_mut()
            .find(|c| c.chain_id == l.chain_id && c.chain_variant_id == l.chain_variant_id)
        {
            Some(c) => {
                c.play_time_s += l.duration.unwrap_or(0);
                c.listens += 1;
            }
            None => chains.push(ChainTime {
                chain_id: l.chain_id,
                chain_variant_id: l.chain_variant_id,
                play_time_s: l.duration.unwrap_or(0),
                listens: 1,
            }),
        }
    }
    chains.retain(|c| c.chain_id.is_some());
    let source_switches = ls
        .windows(2)
        .filter(|w| w[0].client != w[1].client || w[0].service != w[1].service)
        .count() as u32;
    let mut format_mix: Vec<FormatCount> = Vec::new();
    for l in
        ls.iter().filter(|l| l.codec.is_some() || l.bit_depth.is_some() || l.sample_rate.is_some())
    {
        match format_mix.iter_mut().find(|f| {
            f.codec == l.codec && f.bit_depth == l.bit_depth && f.sample_rate == l.sample_rate
        }) {
            Some(f) => f.listens += 1,
            None => format_mix.push(FormatCount {
                codec: l.codec.clone(),
                bit_depth: l.bit_depth,
                sample_rate: l.sample_rate,
                listens: 1,
            }),
        }
    }
    format_mix.sort_by(|a, b| b.listens.cmp(&a.listens).then(a.codec.cmp(&b.codec)));
    let known_lossless: Vec<bool> = ls.iter().filter_map(|l| l.is_lossless).collect();
    let fpop = "listens with a known format";
    let fcov = if n == 0 { 0.0 } else { known_lossless.len() as f64 / n as f64 };
    let lossless_share = if fcov < 0.5 {
        Stat::none(fpop, known_lossless.len(), n, format!("format coverage {fcov:.2} < 0.5"))
    } else {
        Stat::of(
            known_lossless.iter().filter(|b| **b).count() as f64 / known_lossless.len() as f64,
            fpop,
            known_lossless.len(),
            n,
        )
    };
    let mut reasons: HashMap<String, u32> = HashMap::new();
    let mut transcoded_count = 0;
    for l in ls.iter().filter(|l| l.is_transcoded == Some(true)) {
        transcoded_count += 1;
        *reasons
            .entry(l.transcode_reason.clone().unwrap_or_else(|| "unknown".into()))
            .or_insert(0) += 1;
    }
    let mut transcode_reasons: Vec<ReasonCount> =
        reasons.into_iter().map(|(reason, listens)| ReasonCount { reason, listens }).collect();
    transcode_reasons.sort_by(|a, b| b.listens.cmp(&a.listens).then(a.reason.cmp(&b.reason)));
    let q: Vec<f64> = ls.iter().filter_map(|l| l.quality_score).collect();
    let quality_mean = if q.is_empty() {
        Stat::none("listens with a quality score", 0, n, "no listen has a quality score")
    } else {
        Stat::of(q.iter().sum::<f64>() / q.len() as f64, "listens with a quality score", q.len(), n)
    };
    let fidelity = Fidelity {
        chains,
        source_switches,
        format_mix,
        lossless_share,
        transcoded_count,
        transcode_reasons,
        quality_mean,
    };

    let hygiene = hygiene(ls, &skips, ctx.split);

    // ── Mode (ordering-based) ──
    let top_artist_share =
        session_counts[&Feature::Artist].0.values().cloned().fold(0.0, f64::max) / n.max(1) as f64;
    let mode = (n >= 5).then(|| {
        let ams = attention.album_mode_share.get().unwrap_or(0.0);
        let theta = (1.0 - 1.5 / (n as f64).sqrt()).max(0.5);
        if attention.unique_track_ratio.get().unwrap_or(1.0) < 0.5 {
            "loop"
        } else if ams >= 0.6 {
            "album"
        } else if top_artist_share >= theta {
            "artist"
        } else {
            "mix"
        }
        .to_string()
    });

    let mut stats = SessionStats {
        version: STATS_VERSION,
        n: n as u32,
        joint: ls.iter().any(|l| l.joint),
        mode,
        main_language: {
            let mut c: HashMap<&str, usize> = HashMap::new();
            for l in ls.iter().filter_map(|l| l.language.as_deref()) {
                *c.entry(l).or_insert(0) += 1;
            }
            c.into_iter()
                .filter(|(_, k)| *k * 2 >= n)
                .max_by(|a, b| a.1.cmp(&b.1).then(b.0.cmp(a.0)))
                .map(|(k, _)| crate::language::iso_to_display(k))
        },
        main_artist: {
            let mut c: HashMap<&str, usize> = HashMap::new();
            for l in ls {
                *c.entry(l.artist.as_str()).or_insert(0) += 1;
            }
            c.into_iter()
                .max_by(|a, b| a.1.cmp(&b.1).then(b.0.cmp(a.0)))
                .map(|(k, _)| k.to_string())
        },
        shape,
        attention,
        flow: Flow {
            entropy,
            lang_switch_rate,
            decade_switch_rate,
            mean_year_jump,
            walk,
            chapters,
            arc,
        },
        contrast,
        fidelity,
        hygiene,
        spool: spool_chapter(ls, ctx.base),
        headlines: Vec::new(),
    };
    stats.headlines = headlines(&stats, tz, ls);
    Computed { stats, feature_vec }
}

/// Run-length chapters on language, tolerating one interloper; on the
/// first genre when language is too sparse. n ≥ 12.
fn chapters(ls: &[Listen], tz: chrono_tz::Tz) -> Vec<Chapter> {
    let n = ls.len();
    if n < 12 {
        return Vec::new();
    }
    let lang_k = ls.iter().filter(|l| l.language.is_some()).count();
    let (feature, labels): (&str, Vec<Option<String>>) = if lang_k as f64 / n as f64 >= 0.7 {
        ("language", ls.iter().map(|l| l.language.clone()).collect())
    } else {
        ("genre", ls.iter().map(|l| l.genres.first().cloned()).collect())
    };
    let mut out = Vec::new();
    let mut i = 0;
    while i < n {
        let Some(v) = labels[i].clone() else {
            i += 1;
            continue;
        };
        let mut j = i + 1;
        let mut end = i;
        while j < n {
            if labels[j].as_ref() == Some(&v) {
                end = j;
                j += 1;
            } else if j + 1 < n && labels[j + 1].as_ref() == Some(&v) {
                // one interloper is tolerated
                j += 1;
            } else {
                break;
            }
        }
        let len = end - i + 1;
        let mins = (ls[end].ts + ls[end].duration.unwrap_or(0) - ls[i].ts) / 60;
        if len >= 5 || mins >= 25 {
            out.push(Chapter {
                start_idx: i as u32,
                end_idx: end as u32,
                start_local: local_str(tz, ls[i].ts),
                end_local: local_str(tz, ls[end].ts + ls[end].duration.unwrap_or(0)),
                label_feature: feature.into(),
                label: if feature == "language" {
                    crate::language::iso_to_display(&v)
                } else {
                    v.clone()
                },
                label_value: v,
                n: len as u32,
                share_of_session: round(len as f64 / n as f64),
            });
        }
        i = end + 1;
    }
    out
}

/// First third against last: the largest drift over the features.
fn arc(ls: &[Listen], names: &HashMap<String, String>) -> Arc {
    let n = ls.len();
    let pop = "listens in the first and last thirds";
    if n < 15 {
        return Arc {
            jsd: Stat::none(pop, n, n, format!("n={n} < 15")),
            feature: None,
            first_label: None,
            last_label: None,
            lift: None,
        };
    }
    let third = n / 3;
    let (first, last) = (&ls[..third], &ls[n - third..]);
    type Drift = (f64, Feature, HashMap<String, f64>, HashMap<String, f64>);
    let mut best: Option<Drift> = None;
    for f in [Feature::Language, Feature::Decade, Feature::Genre, Feature::Artist] {
        let (a, ka) = counts_of(first, f);
        let (b, kb) = counts_of(last, f);
        if ka < 5 || kb < 5 {
            continue;
        }
        let j = math::jsd_pair(&b, &a);
        if best.as_ref().is_none_or(|x| j > x.0 + 1e-12) {
            best = Some((j, f, a, b));
        }
    }
    let Some((j, f, a, b)) = best else {
        return Arc {
            jsd: Stat::none(pop, 0, 2 * third, "fewer than 5 known per third"),
            feature: None,
            first_label: None,
            last_label: None,
            lift: None,
        };
    };
    let first_label = ranked(&a).first().map(|(k, _)| label(f, k, names));
    let (ka, kb): (f64, f64) = (a.values().sum(), b.values().sum());
    let m = (a.len() + b.len()) as f64;
    let top = ranked(&b)
        .into_iter()
        .map(|(v, c)| {
            let l = math::lift(c, kb, a.get(&v).copied().unwrap_or(0.0), ka, m);
            (v, l)
        })
        .max_by(|x, y| {
            x.1.partial_cmp(&y.1).unwrap_or(std::cmp::Ordering::Equal).then(y.0.cmp(&x.0))
        });
    Arc {
        jsd: Stat::of(j, pop, 2 * third, 2 * third),
        feature: Some(f.name().into()),
        first_label,
        last_label: top.as_ref().map(|(v, _)| label(f, v, names)),
        lift: top.map(|(_, l)| round(l)),
    }
}

fn hygiene(
    ls: &[Listen],
    skips: &[&Skip],
    split: &HashMap<String, (String, i64, String, i64)>,
) -> Hygiene {
    let n = ls.len();
    let mb =
        ls.iter().filter(|l| l.mbid_recording.as_deref().is_some_and(|m| !m.is_empty())).count();
    let isrc = ls.iter().filter(|l| l.isrc.as_deref().is_some_and(|m| !m.is_empty())).count();
    let mut flags = Vec::new();
    let mut done = HashSet::new();
    for l in ls {
        for (k, _) in &l.artists {
            if let Some((a, pa, b, pb)) = split.get(k) {
                if done.insert(k.clone()) {
                    flags.push(HygieneFlag {
                        kind: "split_artist".into(),
                        subject: serde_json::json!({"a": a, "b": b, "plays_a": pa, "plays_b": pb}),
                    });
                }
            }
        }
    }
    static SUSPECT: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?i)karaoke|tribute|made famous by|in the style of|instrumental version|backing track").expect("regex")
    });
    let mut seen = HashSet::new();
    for l in ls {
        let hay =
            format!("{} \u{1f} {} \u{1f} {}", l.artist, l.album.as_deref().unwrap_or(""), l.title);
        if SUSPECT.is_match(&hay) && seen.insert(l.track_key()) {
            flags.push(HygieneFlag {
                kind: "suspect_version".into(),
                subject: serde_json::json!({"title": l.title, "artist": l.artist, "album": l.album}),
            });
        }
    }
    for s in skips.iter().filter(|s| s.listened_ms.is_some_and(|m| m <= 2000)) {
        let next = ls.iter().find(|l| l.ts >= s.ts);
        if let Some(l) = next {
            let rel = l.album.as_deref().map(fold);
            if fold(&l.title) == fold(&s.title)
                && rel != s.release.as_deref().map(fold)
                && l.ts - s.ts <= 600
            {
                flags.push(HygieneFlag {
                    kind: "duplicate_catalogue".into(),
                    subject: serde_json::json!({"title": l.title, "skipped_release": s.release, "played_release": l.album}),
                });
            }
        }
    }
    let unmatched = ls
        .iter()
        .filter(|l| l.mbid_recording.as_deref().is_none_or(str::is_empty) && l.genres.is_empty())
        .count();
    // A sitting where most listens are unmatched is the norm for an old
    // import; only a quarter or more is worth a flag.
    if n > 0 && unmatched * 4 >= n {
        flags.push(HygieneFlag {
            kind: "unmatched".into(),
            subject: serde_json::json!({"listens": unmatched, "of": n}),
        });
    }
    Hygiene {
        mbid_coverage: Stat::of(if n == 0 { 0.0 } else { mb as f64 / n as f64 }, "listens", mb, n),
        isrc_coverage: Stat::of(
            if n == 0 { 0.0 } else { isrc as f64 / n as f64 },
            "listens",
            isrc,
            n,
        ),
        flags,
    }
}

fn fnv(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// The sitting as one vector: hashed artists (256), languages (32), genres
/// (64), decades 1900s–2030s (14) and start hour (24, circularly smoothed),
/// each block L2-normalised.
pub fn feature_vec(ls: &[Listen], tz: chrono_tz::Tz) -> Vec<f32> {
    let mut v = vec![0f32; VEC_DIM];
    let blocks = [(0usize, 256usize), (256, 32), (288, 64), (352, 14), (366, 24)];
    for l in ls {
        for (k, w) in l.feature(Feature::Artist) {
            v[(fnv(&k) % 256) as usize] += w as f32;
        }
        for (k, w) in l.feature(Feature::Language) {
            v[256 + (fnv(&k) % 32) as usize] += w as f32;
        }
        for (k, w) in l.feature(Feature::Genre) {
            v[288 + (fnv(&k) % 64) as usize] += w as f32;
        }
        if let Some(y) = l.year.filter(|y| (1900..2040).contains(y)) {
            v[352 + ((y - 1900) / 10) as usize] += 1.0;
        }
    }
    if let Some(t) = ls.first().and_then(|l| local(tz, l.ts)) {
        let h = t.hour() as f32 + t.minute() as f32 / 60.0;
        for b in 0..24 {
            let mut d = (b as f32 - h).abs();
            d = d.min(24.0 - d);
            v[366 + b] = (-0.5 * d * d).exp();
        }
    }
    for (s, len) in blocks {
        let norm: f32 = v[s..s + len].iter().map(|x| x * x).sum::<f32>().sqrt();
        if norm > 0.0 {
            for x in &mut v[s..s + len] {
                *x /= norm;
            }
        }
    }
    v
}

/// The template headlines that need nothing but this sitting and its
/// baseline. H1 and H10 depend on every sitting and are added at read time
/// ([`with_population`]); H12 needs signal analysis Tapedeck does not do.
/// The Shared Spool stretch of a sitting (#164). The sitting stays one
/// sitting (no grouping change); the Spool is a chapter of it.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq)]
pub struct SpoolChapter {
    /// The sitting's page is `/spool/{uuid}`: the one most of its joint
    /// listens belong to.
    pub uuid: String,
    /// First and last joint listen, unix seconds.
    pub started_at: i64,
    pub ended_at: i64,
    /// Joint listens, and their share of the sitting.
    pub listens: u32,
    pub share: f64,
    /// Everyone named as company on its listens, in first-heard order.
    pub company: Vec<String>,
    pub together: Stretch,
    /// The rest of the sitting; null when every listen was joint.
    pub solo: Option<Stretch>,
}

/// One stretch of a sitting, for the together-against-solo comparison.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq)]
pub struct Stretch {
    pub listens: u32,
    /// Distinct artists (primary credit).
    pub artists: u32,
    pub main_artist: Option<String>,
    pub main_genre: Option<String>,
    /// Tracks with no listen before this sitting.
    pub first_listens: u32,
}

fn stretch(ls: &[&Listen], base: &Baseline) -> Stretch {
    let mut artists: HashMap<&str, usize> = HashMap::new();
    let mut genres: HashMap<&str, usize> = HashMap::new();
    for l in ls {
        *artists.entry(l.artist.as_str()).or_insert(0) += 1;
        for g in &l.genres {
            *genres.entry(g.as_str()).or_insert(0) += 1;
        }
    }
    let top = |m: &HashMap<&str, usize>| {
        m.iter().max_by(|a, b| a.1.cmp(b.1).then(b.0.cmp(a.0))).map(|(k, _)| k.to_string())
    };
    Stretch {
        listens: ls.len() as u32,
        artists: artists.len() as u32,
        main_artist: top(&artists),
        main_genre: top(&genres),
        first_listens: ls.iter().filter(|l| !base.track.contains_key(&l.track_key())).count()
            as u32,
    }
}

fn spool_chapter(ls: &[Listen], base: &Baseline) -> Option<SpoolChapter> {
    let (together, solo): (Vec<&Listen>, Vec<&Listen>) = ls.iter().partition(|l| l.joint);
    if together.is_empty() {
        return None;
    }
    let mut uuids: HashMap<&str, usize> = HashMap::new();
    for l in &together {
        if let Some(u) = l.spool.as_deref() {
            *uuids.entry(u).or_insert(0) += 1;
        }
    }
    let uuid = uuids.into_iter().max_by(|a, b| a.1.cmp(&b.1).then(b.0.cmp(a.0)))?.0.to_string();
    let mut company: Vec<String> = Vec::new();
    for l in &together {
        for name in l.company.as_deref().unwrap_or("").split(',').map(str::trim) {
            if !name.is_empty() && !company.iter().any(|c| c == name) {
                company.push(name.to_string());
            }
        }
    }
    Some(SpoolChapter {
        uuid,
        started_at: together.iter().map(|l| l.ts).min().unwrap_or(0),
        ended_at: together.iter().map(|l| l.ts).max().unwrap_or(0),
        listens: together.len() as u32,
        share: together.len() as f64 / ls.len().max(1) as f64,
        company,
        together: stretch(&together, base),
        solo: (!solo.is_empty()).then(|| stretch(&solo, base)),
    })
}

/// "Colin", "Colin and Priya", "Colin, Priya and Sam".
fn names_list(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

fn headlines(s: &SessionStats, tz: chrono_tz::Tz, ls: &[Listen]) -> Vec<Headline> {
    let mut out = Vec::new();
    let h = |id: &str, text: String, params: serde_json::Value| Headline {
        id: id.into(),
        text,
        params,
    };
    if let Some(sp) = &s.spool {
        // Who was there and how much of the sitting it was. Never whose picks
        // they were: the Spool does not record who queued a track.
        let with = if sp.company.is_empty() {
            "A Shared Spool".to_string()
        } else {
            format!("A Shared Spool with {}", names_list(&sp.company))
        };
        let text = if sp.share >= 0.995 {
            format!("{with}, start to finish.")
        } else {
            format!("{with}: {:.0}% of the sitting.", sp.share * 100.0)
        };
        out.push(h(
            "H14",
            text,
            serde_json::json!({"share": sp.share, "company": sp.company, "uuid": sp.uuid}),
        ));
    }
    if let Some(l) = s.contrast.lifts.iter().find(|l| l.lift_a >= 3.0 && l.count >= 5.0) {
        let what = if l.feature == "decade" {
            format!("music from the {}", l.value)
        } else {
            l.value.clone()
        };
        // Past 20× the multiple says only "almost never otherwise".
        let much = if l.lift_a >= 20.0 {
            format!("Far more {what} than usual")
        } else {
            format!("{:.0}× more {what} than usual", l.lift_a)
        };
        out.push(h("H2", format!("{much} ({:.0} of {:.0} tracks).", l.count, l.k), serde_json::json!({"lift": l.lift_a, "value": l.value, "feature": l.feature, "c": l.count, "k": l.k})));
    }
    // A block in the sitting's own main language says nothing; a block in
    // another one is the story.
    let main_of = |feature: &str| -> Option<String> {
        let mut c: HashMap<String, usize> = HashMap::new();
        for l in ls {
            let v =
                if feature == "language" { l.language.clone() } else { l.genres.first().cloned() };
            if let Some(v) = v {
                *c.entry(v).or_insert(0) += 1;
            }
        }
        c.into_iter().max_by(|a, b| a.1.cmp(&b.1).then(b.0.cmp(&a.0))).map(|(k, _)| k)
    };
    let chapter = s
        .flow
        .chapters
        .iter()
        .filter(|c| {
            c.share_of_session >= 0.2
                && main_of(&c.label_feature).as_deref() != Some(c.label_value.as_str())
        })
        .max_by_key(|c| (c.n, std::cmp::Reverse(c.start_idx)));
    if let Some(c) = chapter {
        let lab = if c.label_feature == "language" {
            crate::language::iso_to_display(&c.label_value)
        } else {
            c.label_value.clone()
        };
        let (a, b) = (hhmm(tz, ls[c.start_idx as usize].ts), {
            let e = &ls[c.end_idx as usize];
            hhmm(tz, e.ts + e.duration.unwrap_or(0))
        });
        out.push(h(
            "H3",
            format!("{a}–{b}: {} {lab} tracks in a row.", c.n),
            serde_json::json!({"start": a, "end": b, "n": c.n, "label": lab}),
        ));
    }
    if let Some(a) = s.attention.anchor.as_ref().filter(|a| a.count >= 3) {
        let suffix = if a.is_closer { " and closed the session" } else { "" };
        out.push(h("H4", format!("{} played {}×{suffix}.", a.title, a.count), serde_json::json!({"title": a.title, "artist": a.artist, "count": a.count, "is_closer": a.is_closer})));
    }
    if let Some(a) = s.contrast.absences.iter().find(|a| a.feature == "artist") {
        let name = if a.label.is_empty() { a.value.clone() } else { a.label.clone() };
        out.push(h(
            "H5",
            format!("No {name} — one of your top 5 artists."),
            serde_json::json!({"artist": name, "rank": a.rank}),
        ));
    }
    if let (Some(j), Some(f), Some(l)) =
        (s.flow.arc.jsd.get(), s.flow.arc.first_label.as_ref(), s.flow.arc.last_label.as_ref())
    {
        if j > 0.4 && f != l {
            out.push(h(
                "H11",
                format!("Drifted from {f} to {l}."),
                serde_json::json!({"first_label": f, "last_label": l, "jsd": j}),
            ));
        }
    }
    if let Some(t) = s.shape.hour_typicality.get().filter(|t| *t < 0.15) {
        let (a, b) = (
            hhmm(tz, ls.first().map(|l| l.ts).unwrap_or(0)),
            hhmm(tz, ls.last().map(|l| l.ts + l.duration.unwrap_or(0)).unwrap_or(0)),
        );
        out.push(h(
            "H6",
            format!("Played during your quietest hours ({a}–{b})."),
            serde_json::json!({"start": a, "end": b, "hour_typicality": t}),
        ));
    }
    if let Some(r) = s.contrast.rediscoveries.first() {
        out.push(h(
            "H9",
            format!("Back after {} days: {}.", r.dormant_days, r.title),
            serde_json::json!({"days": r.dormant_days, "title": r.title, "artist": r.artist}),
        ));
    }
    if let (Some("album"), Some(rel)) =
        (s.attention.album_mode.as_deref(), s.attention.album_release.as_ref())
    {
        out.push(h(
            "H7",
            format!("Album listening: {rel} front to back."),
            serde_json::json!({"release": rel}),
        ));
    }
    if let Some(f) = s.contrast.first_listen_share.get().filter(|f| *f >= 0.3) {
        out.push(h(
            "H8",
            format!("{:.0}% first listens.", f * 100.0),
            serde_json::json!({"share": f}),
        ));
    }
    let issues = s.hygiene.flags.len();
    if issues > 0 {
        out.push(h(
            "H13",
            format!("{issues} metadata issue{} to fix.", if issues == 1 { "" } else { "s" }),
            serde_json::json!({"count": issues}),
        ));
    }
    out
}

/// The order headlines are shown in.
pub const PRIORITY: [&str; 14] =
    ["H1", "H14", "H2", "H3", "H4", "H5", "H11", "H6", "H9", "H7", "H8", "H10", "H12", "H13"];

/// What the reader's own choices do to the list (item 25): hidden templates
/// go, pinned ones come first in the order given, the rest keep [`PRIORITY`].
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema, PartialEq)]
pub struct HeadlinePrefs {
    #[serde(default)]
    pub pinned: Vec<String>,
    #[serde(default)]
    pub hidden: Vec<String>,
}

/// Where this sitting stands among the user's others, for H1 and H10.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema, PartialEq)]
pub struct Standing {
    /// Share of the user's sittings that are more typical than this one.
    pub typicality_pct: Option<f64>,
    /// Rank by wall time within the calendar year, 1 = longest.
    pub rank_length_year: Option<u32>,
    pub year: Option<i32>,
    /// Share of all the user's sittings shorter than this one.
    pub rank_length_pct: Option<f64>,
    pub rank_tracks_year: Option<u32>,
    /// Sittings in that calendar year: a rank among fewer than ten makes
    /// no headline.
    pub sessions_in_year: Option<u32>,
}

fn ordinal(n: u32) -> String {
    match n {
        1 => String::new(),
        2 => "2nd ".into(),
        3 => "3rd ".into(),
        n => format!("{n}th "),
    }
}

/// The headlines to show: the stored ones plus H1 and H10, the reader's
/// pins and hides applied, then at most five; H13 rides separately as a
/// badge and is never cut.
pub fn with_population(
    stored: &[Headline],
    st: &Standing,
    prefs: &HeadlinePrefs,
) -> (Vec<Headline>, Option<Headline>) {
    let mut all: Vec<Headline> = stored.to_vec();
    if let Some(p) = st.typicality_pct.filter(|p| *p >= 0.9) {
        all.push(Headline {
            id: "H1".into(),
            text: format!("More unusual than {:.0}% of your sessions.", (p * 100.0).floor()),
            params: serde_json::json!({"pct": p}),
        });
    }
    let enough = st.sessions_in_year.is_some_and(|n| n >= 10);
    if let (Some(r), Some(y), true) = (st.rank_length_year.filter(|r| *r <= 5), st.year, enough) {
        let text = if r == 1 {
            format!("Your longest session of {y}.")
        } else {
            format!("Your {}longest session of {y}.", ordinal(r))
        };
        all.push(Headline {
            id: "H10".into(),
            text,
            params: serde_json::json!({"rank": r, "year": y}),
        });
    }
    let badge = all
        .iter()
        .find(|h| h.id == "H13")
        .cloned()
        .filter(|_| !prefs.hidden.iter().any(|x| x == "H13"));
    all.retain(|h| h.id != "H13" && !prefs.hidden.contains(&h.id));
    let rank = |id: &str| -> (usize, usize) {
        match prefs.pinned.iter().position(|p| p == id) {
            Some(i) => (0, i),
            None => (1, PRIORITY.iter().position(|p| *p == id).unwrap_or(PRIORITY.len())),
        }
    };
    all.sort_by_key(|h| rank(&h.id));
    all.truncate(5);
    (all, badge)
}

#[cfg(test)]
mod lb_bench;
#[cfg(test)]
mod tests;
