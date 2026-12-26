//! The Sessions overview (item 22, `sessions-page-spec.md`): seven modules
//! read from `session_stats` rows alone — nothing scans listens at render
//! time. Pure: `db::session_stats` loads the rows and the clusters.
//!
//! Drop-ins (fewer than 3 listens) are counted and kept out of every shape
//! statistic. Every module carries the reason it is empty when its minimum
//! sample (§11) is not met, and its takeaway sentence comes from a template.

use std::collections::HashMap;

use chrono::{Datelike, TimeZone, Timelike};
use serde::Serialize;
use utoipa::ToSchema;

use super::math;
use super::{Headline, PRIORITY};

/// One sitting's row, as the overview reads it.
#[derive(Debug, Clone, Default)]
pub struct Row {
    pub session_id: i64,
    pub started_at: i64,
    pub n: i64,
    pub wall_time_s: i64,
    pub play_time_s: Option<i64>,
    /// Null when too few listens had a length.
    pub continuity: Option<f64>,
    pub mode: Option<String>,
    pub eff_artist: Option<f64>,
    pub deep_cut_index: Option<f64>,
    pub typicality_a: Option<f64>,
    pub first_listen_share: Option<f64>,
    pub anchor_count: Option<i64>,
    pub cluster_id: Option<i64>,
    pub headlines: Vec<Headline>,
}

impl Row {
    /// Seconds of listening it counts for: play time when the lengths are
    /// known well enough, else its wall time.
    fn hours_weight(&self) -> f64 {
        match (self.continuity, self.play_time_s) {
            (Some(_), Some(p)) if p > 0 => p as f64,
            _ => self.wall_time_s.max(0) as f64,
        }
    }
}

/// A kind of session found by clustering, as stored.
#[derive(Debug, Clone)]
pub struct Cluster {
    pub cluster_id: i64,
    pub label: String,
    pub first_seen: i64,
}

#[derive(Debug, Clone, Serialize, ToSchema, PartialEq)]
pub struct Typical {
    pub median_wall_s: f64,
    /// 25th and 75th percentiles.
    pub iqr_wall_s: [f64; 2],
    pub median_n: f64,
    pub iqr_n: [f64; 2],
    /// Local hour, 0–24; null when there is no fixed time of day (R < 0.3).
    pub start_hour_mean: Option<f64>,
    /// How strongly starts gather round that hour, 0–1.
    pub start_hour_r: f64,
    #[schema(example = "Sunday")]
    pub usual_weekday: Option<String>,
    /// Sittings of 3+ listens a week over the last 12 weeks.
    pub per_week: f64,
    /// Sittings of 3+ listens in each of the last 52 weeks, oldest first.
    pub sparkline: Vec<u32>,
    /// Share of all sittings that are drop-ins of 1–2 listens.
    pub drop_in_share: f64,
}

#[derive(Debug, Clone, Serialize, ToSchema, PartialEq)]
pub struct Latest {
    pub session_id: i64,
    pub wall_s: i64,
    /// Share of sittings shorter than it.
    pub pct: f64,
}

/// Sessions of one length and what they add up to.
#[derive(Debug, Clone, Serialize, ToSchema, PartialEq)]
pub struct LengthHours {
    /// Shorter than this many minutes, and at least as long as the row
    /// before. Absent on the last row, which has no end.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub under_min: Option<i64>,
    pub sessions: u32,
    /// Hours listened in them; 0 under `counts_only`.
    pub hours: f64,
}

/// Upper ends of `Hours::by_length`, in minutes.
const LENGTHS: [i64; 6] = [15, 30, 60, 120, 240, 480];

#[derive(Debug, Clone, Serialize, ToSchema, PartialEq)]
pub struct Hours {
    /// Bin edges in minutes, log-spaced from 3 min to 12 h (one more than
    /// the bins).
    pub bins_min: Vec<f64>,
    /// Share of sittings per bin.
    pub sessions: Vec<f64>,
    /// Share of listening hours per bin.
    pub hours: Vec<f64>,
    /// The sittings in each bin, longest first.
    pub session_ids: Vec<Vec<i64>>,
    /// The same in seven plain lengths, shortest first.
    pub by_length: Vec<LengthHours>,
    pub latest: Option<Latest>,
    /// Sittings left out because too many of their listens lack a length.
    pub excluded_no_duration: u32,
    /// Under 30 sittings with lengths: counts only, no hour weighting.
    pub counts_only: bool,
}

#[derive(Debug, Clone, Serialize, ToSchema, PartialEq)]
pub struct Cell {
    pub starts: u32,
    pub median_wall_s: Option<f64>,
}

#[derive(Debug, Clone, Serialize, ToSchema, PartialEq)]
pub struct Ritual {
    #[schema(example = "Weeknights 21–23")]
    pub label: String,
    pub weeks_hit: u32,
    pub weeks: u32,
    pub median_wall_s: f64,
    pub session_ids: Vec<i64>,
}

#[derive(Debug, Clone, Serialize, ToSchema, PartialEq)]
pub struct Rhythm {
    /// 7 × 24, Monday first, local hours: sittings started there.
    pub grid: Vec<Vec<Cell>>,
    /// Their ids, per weekday and hour.
    pub session_ids: Vec<Vec<Vec<i64>>>,
    pub rituals: Vec<Ritual>,
    /// The latest sitting started at an hour rare for you (under 15%).
    pub latest_unusual_hour: bool,
}

#[derive(Debug, Clone, Default, Serialize, ToSchema, PartialEq)]
pub struct ModeSplit {
    pub album: f64,
    pub artist: f64,
    pub mix: f64,
    #[serde(rename = "loop")]
    #[schema(rename = "loop")]
    pub loop_: f64,
}
impl ModeSplit {
    fn add(&mut self, mode: &str, w: f64) {
        match mode {
            "album" => self.album += w,
            "artist" => self.artist += w,
            "loop" => self.loop_ += w,
            _ => self.mix += w,
        }
    }
    fn total(&self) -> f64 {
        self.album + self.artist + self.mix + self.loop_
    }
    fn normalised(mut self) -> Self {
        let t = self.total();
        if t > 0.0 {
            self.album /= t;
            self.artist /= t;
            self.mix /= t;
            self.loop_ /= t;
        }
        self
    }
    fn get(&self, m: &str) -> f64 {
        match m {
            "album" => self.album,
            "artist" => self.artist,
            "loop" => self.loop_,
            _ => self.mix,
        }
    }
}

#[derive(Debug, Clone, Serialize, ToSchema, PartialEq)]
pub struct ModePeriod {
    #[schema(example = "2026-Q3")]
    pub period: String,
    /// Shares of that period's hours.
    pub split: ModeSplit,
    pub hours: f64,
}

#[derive(Debug, Clone, Serialize, ToSchema, PartialEq)]
pub struct Modes {
    /// The last 90 days, by hours.
    pub current: ModeSplit,
    /// The sittings behind each mode in the last 90 days.
    pub current_ids: HashMap<String, Vec<i64>>,
    /// By quarter, or by month once there are 12 months of data.
    pub series: Vec<ModePeriod>,
}

#[derive(Debug, Clone, Serialize, ToSchema, PartialEq)]
pub struct Point {
    pub session_id: i64,
    /// log10(1 + median prior plays): right is familiar.
    pub x: f64,
    /// Effective number of artists: up is broad.
    pub y: f64,
    pub wall_s: i64,
    pub mode: Option<String>,
    #[schema(example = "Greatest hits")]
    pub quadrant: String,
    pub latest: bool,
}

#[derive(Debug, Clone, Serialize, ToSchema, PartialEq)]
pub struct Scatter {
    pub points: Vec<Point>,
    /// The splits: your own medians.
    pub x_mid: f64,
    pub y_mid: f64,
}

#[derive(Debug, Clone, Serialize, ToSchema, PartialEq)]
pub struct Kind {
    pub cluster_id: i64,
    #[schema(example = "Late-night · Tamil")]
    pub label: String,
    pub sessions: u32,
    pub hours: f64,
    /// Share of the range's listening hours.
    pub share: f64,
    pub typical_wall_s: f64,
    /// Sittings per month, the last 12 months, oldest first.
    pub sparkline: Vec<u32>,
    /// The member nearest the middle of the kind.
    pub exemplar_session_id: Option<i64>,
    /// Unix seconds.
    pub first_seen: i64,
    pub session_ids: Vec<i64>,
}

#[derive(Debug, Clone, Serialize, ToSchema, PartialEq)]
pub struct Remembered {
    pub session_id: i64,
    pub started_at: i64,
    pub wall_s: i64,
    pub n: i64,
    /// Its top two headlines.
    pub headlines: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, ToSchema, PartialEq)]
pub struct Remember {
    pub unusual: Vec<Remembered>,
    pub longest: Vec<Remembered>,
    pub discoveries: Vec<Remembered>,
    pub on_repeat: Vec<Remembered>,
    pub on_this_day: Vec<Remembered>,
}

#[derive(Debug, Clone, Default, Serialize, ToSchema, PartialEq)]
pub struct Takeaways {
    pub typical: Option<String>,
    pub hours: Option<String>,
    pub rhythm: Option<String>,
    pub modes: Option<String>,
    pub scatter: Option<String>,
    pub kinds: Option<String>,
}

/// Why a module is empty.
#[derive(Debug, Clone, Default, Serialize, ToSchema, PartialEq)]
pub struct Gaps {
    pub typical: Option<String>,
    pub hours: Option<String>,
    pub rhythm: Option<String>,
    pub modes: Option<String>,
    pub scatter: Option<String>,
    pub kinds: Option<String>,
}

/// One sitting, for the lists a chart element opens.
#[derive(Debug, Clone, Serialize, ToSchema, PartialEq)]
pub struct SessionRef {
    pub session_id: i64,
    pub started_at: i64,
    pub wall_s: i64,
    pub n: i64,
}

/// The whole page.
#[derive(Debug, Clone, Serialize, ToSchema, PartialEq)]
pub struct Overview {
    /// `90d`, `1y`, `all`, or a report period's key.
    #[schema(example = "1y")]
    pub range: String,
    /// Unix seconds; null for all time.
    pub from: Option<i64>,
    pub to: i64,
    /// Sittings in the range with statistics.
    pub sessions: u32,
    pub drop_ins: u32,
    /// Sittings still waiting for statistics.
    pub pending: u32,
    pub typical: Option<Typical>,
    pub hours: Option<Hours>,
    pub rhythm: Option<Rhythm>,
    pub modes: Option<Modes>,
    pub scatter: Option<Scatter>,
    pub kinds: Vec<Kind>,
    pub remember: Remember,
    pub takeaways: Takeaways,
    /// Why each empty module is empty.
    pub empty: Gaps,
    /// Every sitting of 3+ listens in the range, newest first: what the ids
    /// in the modules refer to.
    pub index: Vec<SessionRef>,
}

const DAYS: [&str; 7] =
    ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"];
const WEEK: i64 = 7 * 86_400;

fn dur(s: f64) -> String {
    let m = (s / 60.0).round() as i64;
    if m < 60 {
        format!("{m} min")
    } else if m % 60 == 0 {
        format!("{} h", m / 60)
    } else {
        format!("{} h {:02}", m / 60, m % 60)
    }
}
fn pct(v: f64) -> String {
    format!("{:.0}%", v * 100.0)
}
fn r4(v: f64) -> f64 {
    (v * 10_000.0).round() / 10_000.0
}

fn quad(x: f64, y: f64, xm: f64, ym: f64) -> &'static str {
    match (x >= xm, y >= ym) {
        (true, true) => "Greatest hits",
        (false, true) => "Exploring",
        (false, false) => "Deep dive",
        (true, false) => "Comfort loop",
    }
}

fn mode_word(m: &str) -> &'static str {
    match m {
        "album" => "albums front to back",
        "artist" => "artist dives",
        "loop" => "loops",
        _ => "mixes",
    }
}

/// The overview over `rows` (every computed sitting of the user, oldest
/// first) for `[from, to)`.
pub fn build(
    rows: &[Row],
    clusters: &[Cluster],
    tz: chrono_tz::Tz,
    range: &str,
    from: Option<i64>,
    to: i64,
    pending: u32,
) -> Overview {
    let in_range: Vec<&Row> = rows
        .iter()
        .filter(|r| from.is_none_or(|f| r.started_at >= f) && r.started_at < to)
        .collect();
    let real: Vec<&Row> = in_range.iter().copied().filter(|r| r.n >= 3).collect();
    let drop_ins = in_range.len() - real.len();
    let local = |t: i64| tz.timestamp_opt(t, 0).single();
    let latest = real.iter().max_by_key(|r| (r.started_at, r.session_id)).copied();
    let mut empty = Gaps::default();
    let mut take = Takeaways::default();

    // ── A. Typical session ──
    let typical = if real.len() < 10 {
        empty.typical =
            Some("Your typical session appears after 10 sessions of 3 or more listens.".into());
        None
    } else {
        let mut walls: Vec<f64> = real.iter().map(|r| r.wall_time_s as f64).collect();
        let mut ns: Vec<f64> = real.iter().map(|r| r.n as f64).collect();
        let q = |v: &mut Vec<f64>, p| math::quantile(v, p).unwrap_or(0.0);
        let hours: Vec<(f64, f64)> = real
            .iter()
            .filter_map(|r| {
                let t = local(r.started_at)?;
                Some((t.hour() as f64 + t.minute() as f64 / 60.0, r.hours_weight().max(1.0)))
            })
            .collect();
        let (mean, rr) = math::circular_hour(&hours).unwrap_or((0.0, 0.0));
        let mut wd = [0u32; 7];
        for r in &real {
            if let Some(t) = local(r.started_at) {
                wd[t.weekday().num_days_from_monday() as usize] += 1;
            }
        }
        let usual =
            (0..7).max_by_key(|i| (wd[*i], std::cmp::Reverse(*i))).map(|i| DAYS[i].to_string());
        let spark: Vec<u32> = (0..52)
            .map(|w| {
                let hi = to - (51 - w) * WEEK;
                real.iter().filter(|r| r.started_at >= hi - WEEK && r.started_at < hi).count()
                    as u32
            })
            .collect();
        let per_week = spark[40..].iter().sum::<u32>() as f64 / 12.0;
        let t = Typical {
            median_wall_s: q(&mut walls, 0.5),
            iqr_wall_s: [q(&mut walls, 0.25), q(&mut walls, 0.75)],
            median_n: q(&mut ns, 0.5),
            iqr_n: [q(&mut ns, 0.25), q(&mut ns, 0.75)],
            start_hour_mean: (rr >= 0.3).then_some(r4(mean)),
            start_hour_r: r4(rr),
            usual_weekday: usual,
            per_week: r4(per_week),
            sparkline: spark,
            drop_in_share: r4(drop_ins as f64 / in_range.len().max(1) as f64),
        };
        let when = match t.start_hour_mean {
            Some(h) => format!(", usually starting around {:02}:00", (h.round() as i64) % 24),
            None => ", at no fixed time of day".into(),
        };
        take.typical = Some(format!(
            "Your typical session runs {} and {:.0} tracks{when}. {} of what Tapedeck splits off are drop-ins of 1–2 plays.",
            dur(t.median_wall_s),
            t.median_n,
            pct(t.drop_in_share)
        ));
        Some(t)
    };

    // ── B. Where the hours go ──
    let timed: Vec<&Row> = real.iter().copied().filter(|r| r.continuity.is_some()).collect();
    let excluded = (real.len() - timed.len()) as u32;
    let hours = if real.is_empty() {
        empty.hours = Some("No sessions of 3 or more listens in this range.".into());
        None
    } else {
        let counts_only = timed.len() < 30;
        let base: Vec<&Row> = if counts_only { real.clone() } else { timed.clone() };
        let lo = 3f64.ln();
        let hi = 720f64.ln();
        let edges: Vec<f64> =
            (0..=12).map(|i| r4((lo + (hi - lo) * i as f64 / 12.0).exp())).collect();
        let bin = |s: i64| -> usize {
            let m = (s as f64 / 60.0).max(0.01);
            edges.windows(2).position(|w| m < w[1]).unwrap_or(11).min(11)
        };
        let mut cnt = [0f64; 12];
        let mut hrs = [0f64; 12];
        let mut ids: Vec<Vec<(i64, i64)>> = vec![Vec::new(); 12];
        let mut by_length: Vec<LengthHours> = LENGTHS
            .iter()
            .map(|m| Some(*m))
            .chain([None])
            .map(|under_min| LengthHours { under_min, sessions: 0, hours: 0.0 })
            .collect();
        for r in &base {
            let row = &mut by_length[LENGTHS.partition_point(|m| m * 60 <= r.wall_time_s)];
            row.sessions += 1;
            if !counts_only {
                row.hours += r.hours_weight() / 3600.0;
            }
            let b = bin(r.wall_time_s);
            cnt[b] += 1.0;
            hrs[b] += r.hours_weight();
            ids[b].push((r.wall_time_s, r.session_id));
        }
        let (tc, th) = (cnt.iter().sum::<f64>().max(1.0), hrs.iter().sum::<f64>().max(1.0));
        let walls: Vec<f64> = base.iter().map(|r| r.wall_time_s as f64).collect();
        let latest_mark = latest.map(|l| Latest {
            session_id: l.session_id,
            wall_s: l.wall_time_s,
            pct: r4(walls.iter().filter(|w| **w < l.wall_time_s as f64).count() as f64
                / walls.len().max(1) as f64),
        });
        let mut wv = walls.clone();
        let med = math::median(&mut wv).unwrap_or(0.0);
        // The hour-weighted median: the length above which half the hours fall.
        let mut by_len: Vec<(i64, f64)> =
            base.iter().map(|r| (r.wall_time_s, r.hours_weight())).collect();
        by_len.sort_by_key(|x| x.0);
        let mut acc = 0.0;
        let t_long = by_len
            .iter()
            .find(|(_, w)| {
                acc += w;
                acc >= th / 2.0
            })
            .map(|(t, _)| *t as f64)
            .unwrap_or(med);
        take.hours = Some(if counts_only {
            format!("Half your sessions are under {}.", dur(med))
        } else {
            format!(
                "Half your sessions are under {}, but half your listening hours are in sessions of {} or more.",
                dur(med),
                dur(t_long)
            )
        });
        Some(Hours {
            bins_min: edges,
            sessions: cnt.iter().map(|c| r4(c / tc)).collect(),
            hours: if counts_only {
                vec![0.0; 12]
            } else {
                hrs.iter().map(|h| r4(h / th)).collect()
            },
            session_ids: ids
                .into_iter()
                .map(|mut v| {
                    v.sort_by(|a, b| b.cmp(a));
                    v.into_iter().map(|(_, id)| id).collect()
                })
                .collect(),
            by_length: by_length
                .into_iter()
                .map(|l| LengthHours { hours: r4(l.hours), ..l })
                .collect(),
            latest: latest_mark,
            excluded_no_duration: excluded,
            counts_only,
        })
    };

    // ── C. When sessions happen ──
    let rhythm = if real.is_empty() {
        empty.rhythm = Some("No sessions of 3 or more listens in this range.".into());
        None
    } else {
        let mut ids: Vec<Vec<Vec<i64>>> = vec![vec![Vec::new(); 24]; 7];
        let mut walls: Vec<Vec<Vec<f64>>> = vec![vec![Vec::new(); 24]; 7];
        for r in &real {
            if let Some(t) = local(r.started_at) {
                let (d, h) = (t.weekday().num_days_from_monday() as usize, t.hour() as usize);
                ids[d][h].push(r.session_id);
                walls[d][h].push(r.wall_time_s as f64);
            }
        }
        let grid: Vec<Vec<Cell>> = walls
            .iter_mut()
            .map(|day| {
                day.iter_mut()
                    .map(|w| Cell {
                        starts: w.len() as u32,
                        median_wall_s: math::median(w).map(r4),
                    })
                    .collect()
            })
            .collect();
        let span_weeks = real.first().map(|f| (to - f.started_at) / WEEK).unwrap_or(0);
        let rituals = if span_weeks >= 4 { rituals(&real, tz, to) } else { Vec::new() };
        let counts: Vec<f64> = grid.iter().flatten().map(|c| c.starts as f64).collect();
        let latest_unusual_hour = latest
            .and_then(|l| local(l.started_at))
            .map(|t| {
                let c = grid[t.weekday().num_days_from_monday() as usize][t.hour() as usize].starts
                    as f64;
                math::pct_rank(&counts, c) < 0.15
            })
            .unwrap_or(false);
        take.rhythm = Some(match rituals.first() {
            Some(r) => format!(
                "{} regular listening slot{}. The steadiest: {}.",
                rituals.len(),
                if rituals.len() == 1 { "" } else { "s" },
                r.label
            ),
            None => "No fixed rhythm; your sessions are spread across the week.".into(),
        });
        Some(Rhythm { grid, session_ids: ids, rituals, latest_unusual_hour })
    };

    // ── D. How you listen ──
    let moded: Vec<&Row> = real.iter().copied().filter(|r| r.n >= 5 && r.mode.is_some()).collect();
    let modes = if moded.is_empty() {
        empty.modes = Some("Listening modes need sessions of 5 or more listens.".into());
        None
    } else {
        let split_of = |lo: i64, hi: i64| -> (ModeSplit, HashMap<String, Vec<i64>>) {
            let mut s = ModeSplit::default();
            let mut ids: HashMap<String, Vec<i64>> = HashMap::new();
            for r in rows.iter().filter(|r| r.n >= 5 && r.started_at >= lo && r.started_at < hi) {
                if let Some(m) = &r.mode {
                    s.add(m, r.hours_weight());
                    ids.entry(m.clone()).or_default().push(r.session_id);
                }
            }
            (s, ids)
        };
        let (cur, current_ids) = split_of(to - 90 * 86_400, to);
        let cur_hours = cur.total();
        let current = cur.normalised();
        let (then, _) = split_of(to - 455 * 86_400, to - 365 * 86_400);
        let then_hours = then.total();
        let then = then.normalised();
        let first = moded.first().map(|r| r.started_at).unwrap_or(to);
        let monthly = to - first >= 365 * 86_400;
        let mut series: Vec<ModePeriod> = Vec::new();
        for r in &moded {
            let Some(t) = local(r.started_at) else { continue };
            let key = if monthly {
                format!("{}-{:02}", t.year(), t.month())
            } else {
                format!("{}-Q{}", t.year(), (t.month() - 1) / 3 + 1)
            };
            if series.last().is_none_or(|p| p.period != key) {
                series.push(ModePeriod { period: key, split: ModeSplit::default(), hours: 0.0 });
            }
            let p = series.last_mut().expect("pushed");
            p.split.add(r.mode.as_deref().unwrap_or("mix"), r.hours_weight());
        }
        for p in &mut series {
            p.hours = r4(p.split.total() / 3600.0);
            p.split = p.split.clone().normalised();
        }
        // Under 20 sittings the history over time is noise: the split alone.
        if moded.len() < 20 {
            series.clear();
        }
        take.modes = Some({
            let biggest = ["album", "artist", "mix", "loop"]
                .into_iter()
                .map(|m| (m, current.get(m) - then.get(m)))
                .max_by(|a, b| {
                    a.1.abs().partial_cmp(&b.1.abs()).unwrap_or(std::cmp::Ordering::Equal)
                });
            match biggest {
                // A year ago needs a real quarter of listening to compare with:
                // ten hours, and at least a quarter of the recent ones.
                Some((m, d))
                    if then_hours >= 10.0 * 3600.0
                        && then_hours >= cur_hours * 0.25
                        && cur_hours > 0.0
                        && d.abs() >= 0.1 =>
                {
                    format!(
                        "You play {} {} than a year ago ({} → {} of your hours).",
                        mode_word(m),
                        if d > 0.0 { "more" } else { "less" },
                        pct(then.get(m)),
                        pct(current.get(m))
                    )
                }
                _ => format!(
                    "{} of your listening is mixes; albums front to back are {}.",
                    pct(current.mix),
                    pct(current.album)
                ),
            }
        });
        Some(Modes { current, current_ids, series })
    };

    // ── E. Comfort or exploration ──
    let dots: Vec<&Row> = real
        .iter()
        .copied()
        .filter(|r| r.n >= 8 && r.deep_cut_index.is_some() && r.eff_artist.is_some())
        .collect();
    let scatter = if dots.len() < 30 {
        empty.scatter = Some("Appears after 30 sessions of 8 or more listens.".into());
        None
    } else {
        let mut xs: Vec<f64> =
            dots.iter().map(|r| (1.0 + r.deep_cut_index.unwrap_or(0.0)).log10()).collect();
        let mut ys: Vec<f64> = dots.iter().map(|r| r.eff_artist.unwrap_or(1.0)).collect();
        let xm = math::median(&mut xs).unwrap_or(0.0);
        let ym = math::median(&mut ys).unwrap_or(1.0);
        let last_dot =
            dots.iter().max_by_key(|r| (r.started_at, r.session_id)).map(|r| r.session_id);
        let points: Vec<Point> = dots
            .iter()
            .map(|r| {
                let (x, y) =
                    ((1.0 + r.deep_cut_index.unwrap_or(0.0)).log10(), r.eff_artist.unwrap_or(1.0));
                Point {
                    session_id: r.session_id,
                    x: r4(x),
                    y: r4(y),
                    wall_s: r.wall_time_s,
                    mode: r.mode.clone(),
                    quadrant: quad(x, y, xm, ym).into(),
                    latest: Some(r.session_id) == last_dot,
                }
            })
            .collect();
        let hours_all: f64 = dots.iter().map(|r| r.hours_weight()).sum::<f64>().max(1.0);
        let exploring: f64 = dots
            .iter()
            .zip(&points)
            .filter(|(_, p)| p.quadrant == "Exploring")
            .map(|(r, _)| r.hours_weight())
            .sum();
        let lp = points.iter().find(|p| p.latest);
        let lr = dots.iter().find(|r| Some(r.session_id) == last_dot);
        take.scatter = Some(match (lp, lr) {
            (Some(p), Some(r)) => {
                let what = match p.quadrant.as_str() {
                    "Greatest hits" => "a greatest-hits session",
                    "Exploring" => "an exploring session",
                    "Deep dive" => "a deep dive",
                    _ => "a comfort loop",
                };
                let dc = r.deep_cut_index.unwrap_or(0.0);
                let tracks = if dc < 1.0 {
                    "mostly tracks new to you".to_string()
                } else {
                    format!("mostly tracks you'd played {dc:.0}+ times")
                };
                format!(
                    "Your latest session was {what}: {:.0} artists, {tracks}. {} of your hours were spent exploring.",
                    r.eff_artist.unwrap_or(0.0),
                    pct(exploring / hours_all)
                )
            }
            _ => format!("{} of your hours were spent exploring.", pct(exploring / hours_all)),
        });
        Some(Scatter { points, x_mid: r4(xm), y_mid: r4(ym) })
    };

    // ── F. Kinds of sessions ──
    let total_hours: f64 = real.iter().map(|r| r.hours_weight()).sum::<f64>().max(1.0);
    let mut kinds: Vec<Kind> = clusters
        .iter()
        .filter_map(|c| {
            let members: Vec<&Row> =
                real.iter().copied().filter(|r| r.cluster_id == Some(c.cluster_id)).collect();
            if members.is_empty() {
                return None;
            }
            let hours: f64 = members.iter().map(|r| r.hours_weight()).sum();
            let mut walls: Vec<f64> = members.iter().map(|r| r.wall_time_s as f64).collect();
            let spark = (0..12)
                .map(|m| {
                    let hi = to - (11 - m) * 30 * 86_400;
                    members
                        .iter()
                        .filter(|r| r.started_at >= hi - 30 * 86_400 && r.started_at < hi)
                        .count() as u32
                })
                .collect();
            // Nearest the middle by length and size: the most ordinary member.
            let mw = math::median(&mut walls).unwrap_or(0.0);
            let exemplar = members
                .iter()
                .min_by(|a, b| {
                    let d = |r: &Row| (r.wall_time_s as f64 - mw).abs();
                    d(a).partial_cmp(&d(b))
                        .unwrap_or(std::cmp::Ordering::Equal)
                        .then(b.started_at.cmp(&a.started_at))
                })
                .map(|r| r.session_id);
            Some(Kind {
                cluster_id: c.cluster_id,
                label: c.label.clone(),
                sessions: members.len() as u32,
                hours: r4(hours / 3600.0),
                share: r4(hours / total_hours),
                typical_wall_s: r4(mw),
                sparkline: spark,
                exemplar_session_id: exemplar,
                first_seen: c.first_seen,
                session_ids: members.iter().rev().map(|r| r.session_id).collect(),
            })
        })
        .collect();
    kinds.sort_by(|a, b| {
        b.share
            .partial_cmp(&a.share)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.cluster_id.cmp(&b.cluster_id))
    });
    if kinds.is_empty() {
        empty.kinds = Some("Not enough distinct patterns yet: kinds need 60 sessions of 8 or more listens that fall into clear groups.".into());
    } else {
        let newest = kinds.iter().max_by_key(|k| (k.first_seen, k.cluster_id));
        take.kinds = newest.and_then(|k| {
            let m = local(k.first_seen)?;
            Some(format!(
                "Your newest kind of session: {}, first seen {}.",
                k.label,
                m.format("%B %Y")
            ))
        });
    }

    // ── G. Sessions worth remembering ──
    let entry = |r: &Row| {
        let mut hs = r.headlines.clone();
        hs.retain(|h| h.id != "H13");
        hs.sort_by_key(|h| PRIORITY.iter().position(|p| *p == h.id).unwrap_or(99));
        Remembered {
            session_id: r.session_id,
            started_at: r.started_at,
            wall_s: r.wall_time_s,
            n: r.n,
            headlines: hs.into_iter().take(2).map(|h| h.text).collect(),
        }
    };
    let top = |mut v: Vec<&Row>, key: &dyn Fn(&Row) -> f64| -> Vec<Remembered> {
        v.sort_by(|a, b| {
            key(b)
                .partial_cmp(&key(a))
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(b.started_at.cmp(&a.started_at))
        });
        v.into_iter().take(5).map(entry).collect()
    };
    let today = local(to);
    let remember = Remember {
        unusual: top(real.iter().copied().filter(|r| r.typicality_a.is_some()).collect(), &|r| {
            -r.typicality_a.unwrap_or(1.0)
        }),
        longest: top(real.clone(), &|r| r.wall_time_s as f64),
        discoveries: top(
            real.iter().copied().filter(|r| r.first_listen_share.unwrap_or(0.0) > 0.0).collect(),
            &|r| r.first_listen_share.unwrap_or(0.0) * r.n as f64,
        ),
        on_repeat: top(
            real.iter().copied().filter(|r| r.anchor_count.unwrap_or(0) >= 2).collect(),
            &|r| r.anchor_count.unwrap_or(0) as f64,
        ),
        on_this_day: match today {
            Some(d) => top(
                rows.iter()
                    .filter(|r| r.n >= 3)
                    .filter(|r| {
                        local(r.started_at).is_some_and(|t| {
                            t.month() == d.month() && t.day() == d.day() && t.year() < d.year()
                        })
                    })
                    .collect(),
                &|r| r.started_at as f64,
            ),
            None => Vec::new(),
        },
    };

    Overview {
        range: range.into(),
        from,
        to,
        sessions: in_range.len() as u32,
        drop_ins: drop_ins as u32,
        pending,
        typical,
        hours,
        rhythm,
        modes,
        scatter,
        kinds,
        remember,
        takeaways: take,
        empty,
        index: real
            .iter()
            .rev()
            .map(|r| SessionRef {
                session_id: r.session_id,
                started_at: r.started_at,
                wall_s: r.wall_time_s,
                n: r.n,
            })
            .collect(),
    }
}

/// Recurring slots: a weekday and two-hour window with a session start in
/// at least half of the last 12 weeks; weekdays sharing a window merge
/// ("Weeknights 21–23", "Weekends 14–16"). At most three, steadiest first.
fn rituals(real: &[&Row], tz: chrono_tz::Tz, to: i64) -> Vec<Ritual> {
    let since = to - 12 * WEEK;
    // weekday → start hour → (weeks hit, sessions)
    // Per weekday: (start hour, weeks hit, starts in its first hour, members).
    #[allow(clippy::type_complexity)]
    let mut best: Vec<Option<(usize, u32, usize, Vec<&Row>)>> = vec![None; 7];
    for (d, slot) in best.iter_mut().enumerate() {
        for h in 0..24usize {
            let mut weeks = std::collections::BTreeSet::new();
            let mut members = Vec::new();
            let mut first = 0usize;
            for r in real.iter().filter(|r| r.started_at >= since && r.started_at < to) {
                let Some(t) = tz.timestamp_opt(r.started_at, 0).single() else { continue };
                let hr = t.hour() as usize;
                let inside = hr == h || hr == (h + 1) % 24;
                if t.weekday().num_days_from_monday() as usize == d && inside {
                    weeks.insert((to - r.started_at) / WEEK);
                    members.push(*r);
                    first += usize::from(hr == h);
                }
            }
            let hit = weeks.len() as u32;
            // Ties go to the window that starts where the sittings do.
            if hit >= 6 && slot.as_ref().is_none_or(|s| (hit, first) > (s.1, s.2)) {
                *slot = Some((h, hit, first, members));
            }
        }
    }
    let mut groups: Vec<(usize, Vec<usize>)> = Vec::new();
    for (d, b) in best.iter().enumerate() {
        if let Some((h, _, _, _)) = b {
            match groups.iter_mut().find(|g| g.0 == *h) {
                Some(g) => g.1.push(d),
                None => groups.push((*h, vec![d])),
            }
        }
    }
    let mut out: Vec<Ritual> = groups
        .into_iter()
        .map(|(h, days)| {
            let window = format!("{:02}–{:02}", h, (h + 2) % 24);
            let name = if days == [0, 1, 2, 3, 4] {
                if h >= 17 {
                    "Weeknights".to_string()
                } else {
                    "Weekdays".to_string()
                }
            } else if days == [5, 6] {
                "Weekends".to_string()
            } else if days.len() == 1 {
                DAYS[days[0]].to_string()
            } else {
                days.iter().map(|d| &DAYS[*d][..3]).collect::<Vec<_>>().join(", ")
            };
            let mut members: Vec<&Row> = Vec::new();
            let mut hit = u32::MAX;
            for d in &days {
                if let Some((_, w, _, m)) = &best[*d] {
                    hit = hit.min(*w);
                    members.extend(m.iter().copied());
                }
            }
            let mut walls: Vec<f64> = members.iter().map(|r| r.wall_time_s as f64).collect();
            Ritual {
                label: format!("{name} {window}"),
                weeks_hit: hit,
                weeks: 12,
                median_wall_s: r4(math::median(&mut walls).unwrap_or(0.0)),
                session_ids: members.iter().map(|r| r.session_id).collect(),
            }
        })
        .collect();
    out.sort_by(|a, b| b.weeks_hit.cmp(&a.weeks_hit).then(a.label.cmp(&b.label)));
    out.truncate(3);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: i64, t: i64, n: i64, wall: i64) -> Row {
        Row {
            session_id: id,
            started_at: t,
            n,
            wall_time_s: wall,
            play_time_s: Some(wall),
            continuity: Some(1.0),
            mode: Some(if id % 4 == 0 { "album" } else { "mix" }.into()),
            eff_artist: Some(2.0 + (id % 5) as f64),
            deep_cut_index: Some((id % 7) as f64),
            typicality_a: Some(0.5 + (id % 10) as f64 / 20.0),
            first_listen_share: Some(0.1),
            anchor_count: Some(id % 3),
            ..Default::default()
        }
    }

    /// Weeknight sittings at 21:00 UTC for 26 weeks, plus some drop-ins.
    fn history(to: i64) -> Vec<Row> {
        let mut v = Vec::new();
        let mut id = 0;
        // 2026-12-14 is a Monday; step back whole weeks.
        let monday_21 = 1_797_282_000 - 26 * WEEK; // a Monday 21:00 UTC
        for w in 0..26 {
            for d in 0..5 {
                id += 1;
                let len = if id % 10 == 0 { 4 * 3600 } else { 40 * 60 };
                v.push(row(id, monday_21 + w * WEEK + d * 86_400, 12, len));
            }
            id += 1;
            v.push(row(id, monday_21 + w * WEEK + 5 * 86_400 + 3600, 1, 200));
        }
        v.retain(|r| r.started_at < to);
        v
    }

    #[test]
    fn the_overview_finds_the_typical_session_and_the_weeknight_ritual() {
        let to = 1_797_282_000 + 86_400;
        let rows = history(to);
        let o = build(&rows, &[], chrono_tz::Tz::UTC, "all", None, to, 0);
        let t = o.typical.as_ref().expect("typical");
        assert_eq!(t.median_wall_s, 2400.0);
        assert_eq!(t.start_hour_mean.map(|h| h.round()), Some(21.0));
        assert!(t.drop_in_share > 0.1 && t.drop_in_share < 0.2, "{}", t.drop_in_share);
        let r = o.rhythm.as_ref().unwrap();
        assert_eq!(r.rituals[0].label, "Weeknights 21–23", "{:?}", r.rituals);
        assert!(r.rituals[0].weeks_hit >= 11);
        let h = o.hours.as_ref().unwrap();
        // Long sittings are a tenth of the count and far more of the hours.
        let last = h.hours.iter().rposition(|x| *x > 0.0).unwrap();
        assert!(h.hours[last] > h.sessions[last], "{:?} {:?}", h.hours, h.sessions);
        assert!(o
            .takeaways
            .hours
            .as_ref()
            .unwrap()
            .starts_with("Half your sessions are under 40 min"));
        assert!(o.modes.is_some());
        assert!(o.scatter.is_some());
        assert!(o.kinds.is_empty() && o.empty.kinds.is_some());
        assert_eq!(o.remember.longest[0].wall_s, 4 * 3600);
        // The plain lengths hold the same sittings: 120 of 40 min, and ten of
        // exactly 4 hours, which is not under 4 hours.
        let got: Vec<(Option<i64>, u32, f64)> = h
            .by_length
            .iter()
            .filter(|l| l.sessions > 0)
            .map(|l| (l.under_min, l.sessions, l.hours))
            .collect();
        assert_eq!(got, vec![(Some(60), 120, 80.0), (Some(480), 10, 40.0)]);
        assert_eq!(h.by_length.len(), 7);
        // Every bin's ids add up to the sittings counted.
        let ids: usize = h.session_ids.iter().map(|v| v.len()).sum();
        assert_eq!(ids, rows.iter().filter(|r| r.n >= 3).count());
    }

    #[test]
    fn a_short_history_says_why_modules_are_empty() {
        let to = 1_797_282_000;
        let rows: Vec<Row> = (0..5).map(|i| row(i, to - (i + 1) * 86_400, 6, 1800)).collect();
        let o = build(&rows, &[], chrono_tz::Tz::UTC, "90d", Some(to - 90 * 86_400), to, 2);
        assert!(o.typical.is_none() && o.empty.typical.is_some());
        assert!(o.modes.as_ref().is_some_and(|m| m.series.is_empty()), "the split alone");
        assert!(o.scatter.is_none());
        assert!(o.hours.as_ref().unwrap().counts_only);
        assert_eq!(o.pending, 2);
    }

    #[test]
    fn kinds_carry_their_members() {
        let to = 1_797_282_000 + 86_400;
        let mut rows = history(to);
        for r in rows.iter_mut().filter(|r| r.n >= 3) {
            r.cluster_id = Some(if r.wall_time_s > 3600 { 2 } else { 1 });
        }
        let clusters = vec![
            Cluster {
                cluster_id: 1, label: "Evening · Mix".into(), first_seen: to - 200 * 86_400
            },
            Cluster {
                cluster_id: 2,
                label: "Late-night · albums".into(),
                first_seen: to - 30 * 86_400,
            },
        ];
        let o = build(&rows, &clusters, chrono_tz::Tz::UTC, "all", None, to, 0);
        assert_eq!(o.kinds.len(), 2);
        assert_eq!(
            o.kinds.iter().map(|k| k.sessions).sum::<u32>() as usize,
            rows.iter().filter(|r| r.n >= 3).count()
        );
        assert!(o.takeaways.kinds.as_ref().unwrap().contains("Late-night · albums"));
    }
}
