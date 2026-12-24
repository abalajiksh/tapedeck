//! Storage and the background worker for per-session statistics
//! (`crate::session_stats`).
//!
//! No write path calls into this. The settler bumps `sessions.updated_at`
//! whenever it changes a sitting; a sitting is due for statistics when it has
//! none, or they are older than that, or from an older `STATS_VERSION` — and
//! its last listen is a gap in the past, so it has settled. The worker walks
//! each user's due sittings oldest first over their whole history held in
//! memory, so every baseline is strictly prior. That makes the first run the
//! chronological backfill, and every later run the same code.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use base64::Engine as _;
use serde::Serialize;
use tracing::{debug, info, warn};
use utoipa::ToSchema;

use super::Database;
use crate::session_stats::{
    self as ss, clusters, overview, Baseline, Computed, HeadlinePrefs, Listen, PastVec, Positions,
    SessionCtx, SessionStats, Skip, Standing,
};

/// How often the worker looks for sittings that have settled.
const STATS_TICK: std::time::Duration = std::time::Duration::from_secs(300);
/// Wait this long after startup before the first pass: the settler and the
/// engine come first.
const STATS_START_DELAY: std::time::Duration = std::time::Duration::from_secs(45);
/// Sittings computed, then written in one transaction, before the next are
/// started. A pass reads the user's history once however many are due (#195);
/// this bounds the results it holds, and how soon it stops when asked to.
const WRITE_CHUNK: usize = 100;
pub const BASELINE_DAYS_PREF: &str = "session_baseline_days";
pub const HEADLINES_PREF: &str = "session_headlines";
/// Whether Shared Spool listens count in the baselines (#164). Unset is
/// false: a friend's picks in a Spool are not the reader's own drift.
pub const BASELINE_JOINT_PREF: &str = "session_baseline_joint";

/// A fixable flag on a sitting, as stored.
#[derive(Debug, Clone, Serialize, ToSchema, PartialEq)]
pub struct HygieneRow {
    #[schema(example = "split_artist")]
    pub kind: String,
    #[schema(value_type = Object)]
    pub subject: serde_json::Value,
    /// Unix seconds; null while open.
    pub resolved_at: Option<i64>,
}

/// One sitting's stored statistics.
pub struct StoredStats {
    pub stats: SessionStats,
    pub computed_at: i64,
    pub started_at: i64,
}

/// A sitting due for statistics: id, started_at, ended_at, updated_at.
pub type Due = (i64, i64, i64, i64);

/// One user's history, as the statistics read it.
pub struct History {
    pub listens: Vec<Listen>,
    pub skips: Vec<Skip>,
}

pub(super) fn parse_genres(s: Option<String>) -> Vec<String> {
    let Some(s) = s.filter(|s| !s.trim().is_empty()) else { return Vec::new() };
    let v: Vec<String> = serde_json::from_str::<Vec<String>>(&s).unwrap_or_else(|_| {
        s.split([';', ',']).map(|g| g.trim().to_string()).filter(|g| !g.is_empty()).collect()
    });
    let mut out: Vec<String> = v.into_iter().map(|g| g.trim().to_lowercase()).collect();
    out.dedup();
    out
}

fn nonempty(s: Option<String>) -> Option<String> {
    s.map(|x| x.trim().to_string()).filter(|x| !x.is_empty())
}

impl Database {
    /// The trailing window, in days, the user's sittings are compared with.
    pub async fn session_baseline_days(&self, user_id: i64) -> i64 {
        self.get_preferences(user_id)
            .await
            .ok()
            .and_then(|p| p.get(BASELINE_DAYS_PREF).and_then(|v| v.as_i64()))
            .filter(|d| (1..=3650).contains(d))
            .unwrap_or(30)
    }

    /// Whether Shared Spool listens count in the baselines (#164).
    pub async fn session_baseline_joint(&self, user_id: i64) -> bool {
        self.get_preferences(user_id)
            .await
            .ok()
            .and_then(|p| p.get(BASELINE_JOINT_PREF).and_then(|v| v.as_bool()))
            .unwrap_or(false)
    }

    /// The reader's headline pins and hides (item 25).
    pub async fn headline_prefs(&self, user_id: i64) -> HeadlinePrefs {
        self.get_preferences(user_id)
            .await
            .ok()
            .and_then(|p| p.get(HEADLINES_PREF).cloned())
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default()
    }

    /// Users with a sitting whose statistics are missing or out of date.
    /// Settledness is checked per user afterwards, against their own gap.
    pub async fn users_with_stale_session_stats(&self) -> Result<Vec<i64>, sqlx::Error> {
        let rows: Vec<(i64,)> = sqlx::query_as(&crate::sql!(
            "SELECT DISTINCT s.user_id FROM sessions s
               LEFT JOIN session_stats st ON st.session_id = s.id
              WHERE st.session_id IS NULL
                 OR st.session_updated_at <> COALESCE(s.updated_at, 0)
                 OR st.stats_version < ?
              ORDER BY s.user_id"
        ))
        .bind(ss::STATS_VERSION)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(|r| r.0).collect())
    }

    /// This user's settled sittings due for statistics, oldest first:
    /// `(id, started_at, ended_at, updated_at)`.
    pub async fn stale_sessions(
        &self,
        user_id: i64,
        settled_before: i64,
    ) -> Result<Vec<Due>, sqlx::Error> {
        sqlx::query_as(&crate::sql!(
            "SELECT s.id, s.started_at, COALESCE(s.ended_at, s.started_at), COALESCE(s.updated_at, 0)
               FROM sessions s
               LEFT JOIN session_stats st ON st.session_id = s.id
              WHERE s.user_id = ?
                AND COALESCE(s.ended_at, s.started_at) < ?
                AND (st.session_id IS NULL
                     OR st.session_updated_at <> COALESCE(s.updated_at, 0)
                     OR st.stats_version < ?)
              ORDER BY s.started_at, s.id"
        ))
        .bind(user_id)
        .bind(settled_before)
        .bind(ss::STATS_VERSION)
        .fetch_all(&self.pool)
        .await
    }

    /// Every listen and skip this user has, oldest first, with what the
    /// statistics read. Listens and skips come apart: skips are never
    /// counted, and only the skip statistics read them.
    pub async fn session_stats_history(&self, user_id: i64) -> Result<History, sqlx::Error> {
        type Row = (
            i64,
            i64,
            Option<i64>,
            String,
            String,
            Option<String>,
            Option<i64>,
            Option<i64>,
            Option<i64>,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<i64>,
            Option<String>,
            Option<String>,
        );
        let rows: Vec<Row> = sqlx::query_as(&crate::sql!(
            "SELECT id, timestamp, session_id, artist, title, album, duration, listened_ms,
                    track_number, language, language_source, genres, release_year,
                    mbid_recording, mbid_release
               FROM scrobbles
              WHERE user_id = ? AND skipped = FALSE
              ORDER BY timestamp, id"
        ))
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;
        type Gear = (
            i64,
            Option<String>,
            Option<i64>,
            Option<i64>,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<i64>,
            Option<i64>,
            Option<bool>,
            Option<bool>,
            Option<String>,
            Option<f64>,
            Option<String>,
            Option<String>,
        );
        let gear: Vec<Gear> = sqlx::query_as(&crate::sql!(&format!(
            "SELECT id, isrc, chain_id, chain_variant_id, submission_client, music_service,
                    codec, bit_depth, sample_rate, is_lossless, is_transcoded,
                    transcode_reason, {score}, joint_session_id, company
               FROM scrobbles
              WHERE user_id = ? AND skipped = FALSE",
            score = super::scripts::SCORE
        )))
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;
        let mut gear: HashMap<i64, Gear> = gear.into_iter().map(|g| (g.0, g)).collect();
        let credited: Vec<(i64, String, String)> = sqlx::query_as(&crate::sql!(
            "SELECT sa.scrobble_id, sa.artist_key, sa.name
               FROM scrobble_artists sa JOIN scrobbles s ON s.id = sa.scrobble_id
              WHERE s.user_id = ? AND s.skipped = FALSE
              ORDER BY sa.scrobble_id, sa.position"
        ))
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;
        let mut artists: HashMap<i64, Vec<(String, String)>> = HashMap::new();
        for (id, k, name) in credited {
            artists.entry(id).or_default().push((k, name));
        }
        let listens = rows
            .into_iter()
            .map(|r| {
                let g = gear.remove(&r.0);
                let language = match r.10.as_deref() {
                    Some("default") => None,
                    _ => nonempty(r.9).map(|l| l.to_lowercase()),
                };
                let mut l = Listen {
                    id: r.0,
                    ts: r.1,
                    session_id: r.2,
                    artists: artists.remove(&r.0).unwrap_or_default(),
                    artist: r.3,
                    title: r.4,
                    album: nonempty(r.5),
                    duration: r.6.filter(|d| *d > 0),
                    listened_ms: r.7.filter(|m| *m > 0),
                    track_number: r.8.filter(|t| *t > 0),
                    language,
                    genres: parse_genres(r.11),
                    year: r.12,
                    mbid_recording: nonempty(r.13),
                    mbid_release: nonempty(r.14),
                    ..Default::default()
                };
                if let Some(g) = g {
                    l.isrc = nonempty(g.1);
                    l.chain_id = g.2;
                    l.chain_variant_id = g.3;
                    l.client = nonempty(g.4);
                    l.service = nonempty(g.5);
                    l.codec = nonempty(g.6);
                    l.bit_depth = g.7;
                    l.sample_rate = g.8;
                    l.is_lossless = g.9;
                    l.is_transcoded = g.10;
                    l.transcode_reason = nonempty(g.11);
                    l.quality_score = g.12;
                    l.joint = g.13.as_deref().is_some_and(|j| !j.is_empty());
                    l.spool = nonempty(g.13);
                    l.company = nonempty(g.14);
                }
                if l.artists.is_empty() {
                    l.artists = vec![(super::normalise_artist(&l.artist), l.artist.clone())];
                }
                l
            })
            .collect();
        let skips: Vec<(i64, Option<i64>, String, Option<String>)> = sqlx::query_as(&crate::sql!(
            "SELECT timestamp, listened_ms, title, album FROM scrobbles
              WHERE user_id = ? AND skipped = TRUE
              ORDER BY timestamp, id"
        ))
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;
        let skips = skips
            .into_iter()
            .map(|(ts, ms, title, album)| Skip {
                ts,
                listened_ms: ms,
                title,
                release: nonempty(album),
            })
            .collect();
        Ok(History { listens, skips })
    }

    /// The vectors of sittings already computed (n ≥ 8), oldest first.
    async fn past_vectors(&self, user_id: i64) -> Result<Vec<PastVec>, sqlx::Error> {
        let rows: Vec<(i64, i64, Option<String>)> = sqlx::query_as(&crate::sql!(
            "SELECT session_id, started_at, feature_vec FROM session_stats
              WHERE user_id = ? AND n >= 8 AND stats_version = ?
              ORDER BY started_at, session_id"
        ))
        .bind(user_id)
        .bind(ss::STATS_VERSION)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(|(id, t, v)| {
                Some(PastVec { started_at: t, session_id: id, vec: decode_vec(&v?)? })
            })
            .collect())
    }

    /// Write computed statistics and their hygiene flags. A flag someone
    /// resolved stays resolved.
    pub async fn store_session_stats(
        &self,
        user_id: i64,
        rows: &[(Due, Computed)],
    ) -> Result<(), sqlx::Error> {
        let now = chrono::Utc::now().timestamp();
        for chunk in rows.chunks(WRITE_CHUNK) {
            let mut tx = super::begin_write(&self.pool).await?;
            for ((sid, started_at, _, updated_at), c) in chunk {
                // The sitting may have been merged away since it was read.
                let alive: Option<(i64,)> = sqlx::query_as(&crate::sql!(
                    "SELECT id FROM sessions WHERE id = ? AND user_id = ?"
                ))
                .bind(sid)
                .bind(user_id)
                .fetch_optional(&mut *tx)
                .await?;
                if alive.is_none() {
                    continue;
                }
                let s = &c.stats;
                let eff_artist = s
                    .flow
                    .entropy
                    .iter()
                    .find(|e| e.feature == "artist")
                    .and_then(|e| e.effective.get());
                let stats = serde_json::to_string(s).unwrap_or_else(|_| "{}".into());
                let heads = serde_json::to_string(&s.headlines).unwrap_or_else(|_| "[]".into());
                let vec = encode_vec(&c.feature_vec);
                sqlx::query(&crate::sql!(
                    "INSERT INTO session_stats (session_id, user_id, stats_version, computed_at,
                         session_updated_at, started_at, n, wall_time_s, play_time_s, continuity, typicality_a,
                         hour_typicality, skip_rate, album_mode, mode, eff_artist,
                         deep_cut_index, first_listen_share, anchor_count, stats, headlines,
                         feature_vec)
                     VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                     ON CONFLICT (session_id) DO UPDATE SET
                         stats_version = excluded.stats_version,
                         computed_at = excluded.computed_at,
                         session_updated_at = excluded.session_updated_at,
                         started_at = excluded.started_at,
                         n = excluded.n,
                         wall_time_s = excluded.wall_time_s,
                         play_time_s = excluded.play_time_s,
                         continuity = excluded.continuity,
                         typicality_a = excluded.typicality_a,
                         hour_typicality = excluded.hour_typicality,
                         skip_rate = excluded.skip_rate,
                         album_mode = excluded.album_mode,
                         mode = excluded.mode,
                         eff_artist = excluded.eff_artist,
                         deep_cut_index = excluded.deep_cut_index,
                         first_listen_share = excluded.first_listen_share,
                         anchor_count = excluded.anchor_count,
                         stats = excluded.stats,
                         headlines = excluded.headlines,
                         feature_vec = excluded.feature_vec"
                ))
                .bind(sid)
                .bind(user_id)
                .bind(ss::STATS_VERSION)
                .bind(now)
                .bind(updated_at)
                .bind(started_at)
                .bind(s.n as i64)
                .bind(s.shape.wall_time_s)
                .bind(s.shape.play_time_s.get().map(|v| v as i64))
                .bind(s.shape.continuity.get())
                .bind(s.contrast.typicality_a.get())
                .bind(s.shape.hour_typicality.get())
                .bind(s.attention.skip_rate.get())
                .bind(s.attention.album_mode.as_deref())
                .bind(s.mode.as_deref())
                .bind(eff_artist)
                .bind(s.contrast.deep_cut_index.get())
                .bind(s.contrast.first_listen_share.get())
                .bind(s.attention.anchor.as_ref().map(|a| a.count as i64))
                .bind(stats)
                .bind(heads)
                .bind(vec)
                .execute(&mut *tx)
                .await?;
                sqlx::query(&crate::sql!(
                    "DELETE FROM session_hygiene WHERE session_id = ? AND resolved_at IS NULL"
                ))
                .bind(sid)
                .execute(&mut *tx)
                .await?;
                for f in &s.hygiene.flags {
                    sqlx::query(&crate::sql!(
                        "INSERT INTO session_hygiene (session_id, kind, subject) VALUES (?, ?, ?)
                         ON CONFLICT (session_id, kind, subject) DO NOTHING"
                    ))
                    .bind(sid)
                    .bind(&f.kind)
                    .bind(f.subject.to_string())
                    .execute(&mut *tx)
                    .await?;
                }
            }
            tx.commit().await?;
        }
        Ok(())
    }

    /// Statistics are stale for every sitting of this user: the next pass
    /// recomputes them (after a change of trailing window).
    pub async fn mark_session_stats_stale(&self, user_id: i64) -> Result<(), sqlx::Error> {
        sqlx::query(&crate::sql!("UPDATE session_stats SET stats_version = 0 WHERE user_id = ?"))
            .bind(user_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// One sitting's statistics, if computed and current.
    pub async fn session_stats_of(
        &self,
        user_id: i64,
        session_id: i64,
    ) -> Result<Option<StoredStats>, sqlx::Error> {
        let row: Option<(String, i64, i64)> = sqlx::query_as(&crate::sql!(
            "SELECT stats, computed_at, started_at FROM session_stats
              WHERE session_id = ? AND user_id = ? AND stats_version = ?"
        ))
        .bind(session_id)
        .bind(user_id)
        .bind(ss::STATS_VERSION)
        .fetch_optional(&self.pool)
        .await?;
        let Some((raw, computed_at, started_at)) = row else { return Ok(None) };
        match serde_json::from_str::<SessionStats>(&raw) {
            Ok(stats) => Ok(Some(StoredStats { stats, computed_at, started_at })),
            Err(e) => {
                // A shape this build cannot read: due again, so the worker
                // writes it afresh rather than the page waiting forever.
                warn!("📐 Statistics for session {session_id} are unreadable ({e}); recomputing");
                sqlx::query(&crate::sql!(
                    "UPDATE session_stats SET stats_version = 0 WHERE session_id = ? AND user_id = ?"
                ))
                .bind(session_id)
                .bind(user_id)
                .execute(&self.pool)
                .await?;
                Ok(None)
            }
        }
    }

    /// The hygiene flags on one sitting, open ones first.
    pub async fn session_hygiene_of(
        &self,
        user_id: i64,
        session_id: i64,
    ) -> Result<Vec<HygieneRow>, sqlx::Error> {
        let rows: Vec<(String, String, Option<i64>)> = sqlx::query_as(&crate::sql!(
            "SELECT h.kind, h.subject, h.resolved_at FROM session_hygiene h
               JOIN sessions s ON s.id = h.session_id
              WHERE h.session_id = ? AND s.user_id = ?
              ORDER BY h.resolved_at IS NOT NULL, h.kind, h.subject"
        ))
        .bind(session_id)
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(kind, subject, resolved_at)| HygieneRow {
                kind,
                subject: serde_json::from_str(&subject).unwrap_or(serde_json::Value::Null),
                resolved_at,
            })
            .collect())
    }

    /// Where a sitting stands among the user's others: how unusual, and how
    /// long for its year. Read live, so a percentile never goes stale.
    pub async fn session_standing(
        &self,
        user_id: i64,
        stored: &StoredStats,
        tz: chrono_tz::Tz,
    ) -> Result<Standing, sqlx::Error> {
        use chrono::{Datelike, TimeZone};
        let s = &stored.stats;
        let mut st = Standing::default();
        if let Some(t) = s.contrast.typicality_a.get() {
            let (more, total): (i64, i64) = sqlx::query_as(&crate::sql!(
                "SELECT COALESCE(SUM(CASE WHEN typicality_a > ? THEN 1 ELSE 0 END), 0), COUNT(*)
                   FROM session_stats
                  WHERE user_id = ? AND typicality_a IS NOT NULL AND stats_version = ?"
            ))
            .bind(t)
            .bind(user_id)
            .bind(ss::STATS_VERSION)
            .fetch_one(&self.pool)
            .await?;
            if total >= 30 {
                st.typicality_pct =
                    Some(((more as f64 / total as f64) * 10_000.0).round() / 10_000.0);
            }
        }
        let Some(start) = tz.timestamp_opt(stored.started_at, 0).single() else { return Ok(st) };
        let y = start.year();
        let bound =
            |y: i32| tz.with_ymd_and_hms(y, 1, 1, 0, 0, 0).earliest().map(|d| d.timestamp());
        let (Some(y0), Some(y1)) = (bound(y), bound(y + 1)) else { return Ok(st) };
        let (in_year, longer, more_tracks, shorter, all): (i64, i64, i64, i64, i64) = sqlx::query_as(&crate::sql!(
            "SELECT COALESCE(SUM(CASE WHEN started_at >= ? AND started_at < ? THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN started_at >= ? AND started_at < ? AND wall_time_s > ? THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN started_at >= ? AND started_at < ? AND n > ? THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN wall_time_s < ? THEN 1 ELSE 0 END), 0),
                    COUNT(*)
               FROM session_stats WHERE user_id = ? AND stats_version = ?"
        ))
        .bind(y0)
        .bind(y1)
        .bind(y0)
        .bind(y1)
        .bind(s.shape.wall_time_s)
        .bind(y0)
        .bind(y1)
        .bind(s.n as i64)
        .bind(s.shape.wall_time_s)
        .bind(user_id)
        .bind(ss::STATS_VERSION)
        .fetch_one(&self.pool)
        .await?;
        st.year = Some(y);
        st.sessions_in_year = Some(in_year as u32);
        st.rank_length_year = Some(longer as u32 + 1);
        st.rank_tracks_year = Some(more_tracks as u32 + 1);
        if all > 0 {
            st.rank_length_pct =
                Some(((shorter as f64 / all as f64) * 10_000.0).round() / 10_000.0);
        }
        Ok(st)
    }

    /// One pass for one user: compute every due sitting. Returns how many were
    /// computed and whether more are due.
    #[cfg(test)]
    pub async fn compute_session_stats(
        &self,
        user_id: i64,
        everynoise: Option<&crate::everynoise::store::EveryNoiseStore>,
    ) -> Result<(usize, bool), sqlx::Error> {
        let (_keep, never) = tokio::sync::watch::channel(false);
        self.session_stats_pass(user_id, everynoise, &never).await
    }

    /// The pass itself. Stops early, with more still due, on `shutdown` or when
    /// an import starts writing.
    pub(super) async fn session_stats_pass(
        &self,
        user_id: i64,
        everynoise: Option<&crate::everynoise::store::EveryNoiseStore>,
        shutdown: &tokio::sync::watch::Receiver<bool>,
    ) -> Result<(usize, bool), sqlx::Error> {
        let gap = self.session_gap(user_id).await?;
        let now = chrono::Utc::now().timestamp();
        // Read before the history: a sitting that changes after this keeps the
        // `updated_at` read here, so it is due again next time.
        let due = self.stale_sessions(user_id, now - gap).await?;
        if due.is_empty() {
            return Ok((0, false));
        }
        let tz = crate::analytics::parse_tz(
            &self
                .get_preferences(user_id)
                .await?
                .get("timezone")
                .and_then(|v| v.as_str().map(str::to_string))
                .unwrap_or_default(),
        );
        let window = self.session_baseline_days(user_id).await;
        let keep_joint = self.session_baseline_joint(user_id).await;
        let history = self.session_stats_history(user_id).await?;
        let mut past = self.past_vectors(user_id).await?;
        let due_ids: HashSet<i64> = due.iter().map(|d| d.0).collect();
        // A sitting about to be recomputed must not be its own neighbour.
        past.retain(|p| !due_ids.contains(&p.session_id));
        let loved: HashSet<String> = self.loved_keys(user_id).await?.into_iter().collect();
        let mut split = HashMap::new();
        for s in self.artist_alias_suggestions(user_id).await.unwrap_or_default() {
            let v = (s.alias.clone(), s.alias_listens, s.canonical.clone(), s.canonical_listens);
            split.insert(super::normalise_artist(&s.alias), v.clone());
            split.insert(super::normalise_artist(&s.canonical), v);
        }
        let mut positions = Positions::default();
        if let Some(en) = everynoise {
            let names: Vec<String> = history
                .listens
                .iter()
                .flat_map(|l| l.genres.iter().cloned())
                .collect::<HashSet<_>>()
                .into_iter()
                .collect();
            if let Ok(c) = en.coordinates_for(&names).await {
                positions.by_genre = c.into_iter().map(|(k, (x, y, _))| (k, (x, y))).collect();
            }
            if let Ok((w, h)) = en.extent().await {
                positions.span = w.max(h);
            }
        }
        let total = due.len();
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let walker = tokio::task::spawn_blocking(move || {
            walk(&history, &due, tz, window, keep_joint, &positions, &loved, &split, past, |c| {
                tx.blocking_send(c).is_ok()
            })
        });
        let (mut seen, mut stored) = (0usize, 0usize);
        while let Some((looked_at, computed)) = rx.recv().await {
            self.store_session_stats(user_id, &computed).await?;
            seen += looked_at;
            stored += computed.len();
            if seen < total && (*shutdown.borrow() || self.import_writing().await) {
                // The walk ends at its next chunk, with nobody to take it.
                return Ok((stored, true));
            }
        }
        walker.await.map_err(|e| sqlx::Error::Protocol(format!("session stats worker: {e}")))?;
        Ok((stored, false))
    }
}

/// Walk the user's history once, computing each due sitting against
/// everything before it. Results go to `emit` a [`WRITE_CHUNK`] at a time, with
/// how many due sittings they came from (one merged away since has none);
/// `false` back ends the walk.
#[allow(clippy::too_many_arguments)]
fn walk(
    h: &History,
    due: &[Due],
    tz: chrono_tz::Tz,
    window_days: i64,
    keep_joint: bool,
    positions: &Positions,
    loved: &HashSet<String>,
    split: &HashMap<String, (String, i64, String, i64)>,
    mut past: Vec<PastVec>,
    mut emit: impl FnMut((usize, Vec<(Due, Computed)>)) -> bool,
) {
    let mut by_session: HashMap<i64, Vec<usize>> = HashMap::new();
    let due_ids: HashSet<i64> = due.iter().map(|d| d.0).collect();
    for (i, l) in h.listens.iter().enumerate() {
        if let Some(s) = l.session_id.filter(|s| due_ids.contains(s)) {
            by_session.entry(s).or_default().push(i);
        }
    }
    // What the baselines are built from: every listen, or (the default)
    // every listen but the Shared Spool ones (#164). The sitting itself is
    // always read whole.
    let mut base = Baseline::new(tz, window_days, keep_joint);
    for chunk in due.chunks(WRITE_CHUNK) {
        let mut out = Vec::with_capacity(chunk.len());
        for &d in chunk {
            let (sid, started_at, ended_at, _) = d;
            let Some(idx) = by_session.get(&sid) else { continue };
            let listens: Vec<Listen> = idx.iter().map(|i| h.listens[*i].clone()).collect();
            let t0 = listens.first().map(|l| l.ts).unwrap_or(started_at).min(started_at);
            base.advance(&h.listens, &h.skips, positions, t0);
            let cut = past.partition_point(|p| p.started_at < started_at);
            let ctx = SessionCtx {
                listens: &listens,
                skips: &h.skips,
                started_at,
                ended_at,
                base: &base,
                positions,
                loved,
                split,
                past: &past[..cut],
            };
            let c = ss::compute(&ctx);
            if c.stats.n >= 8 {
                past.insert(
                    cut,
                    PastVec { started_at, session_id: sid, vec: c.feature_vec.clone() },
                );
            }
            out.push((d, c));
        }
        if !emit((chunk.len(), out)) {
            return;
        }
    }
}

/// Recluster when the eligible sittings grew by a tenth, or a week passed.
const RECLUSTER_GROWTH: f64 = 0.1;
const RECLUSTER_AFTER: i64 = 7 * 86_400;

impl Database {
    async fn user_tz(&self, user_id: i64) -> Result<chrono_tz::Tz, sqlx::Error> {
        Ok(crate::analytics::parse_tz(
            &self
                .get_preferences(user_id)
                .await?
                .get("timezone")
                .and_then(|v| v.as_str().map(str::to_string))
                .unwrap_or_default(),
        ))
    }

    async fn stored_kinds(&self, user_id: i64) -> Result<Vec<clusters::Kind>, sqlx::Error> {
        let rows: Vec<(i64, String, String, i64, i64)> = sqlx::query_as(&crate::sql!(
            "SELECT cluster_id, label, centroid, first_seen, size FROM session_clusters
              WHERE user_id = ? ORDER BY cluster_id"
        ))
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(|(id, label, c, first_seen, size)| {
                Some(clusters::Kind {
                    cluster_id: id,
                    label,
                    centroid: decode_vec(&c)?,
                    first_seen,
                    size: size.max(0) as usize,
                })
            })
            .collect())
    }

    /// Group this user's sittings into kinds when enough has changed since
    /// the last run; between runs a new sitting joins the nearest kind if
    /// it is close enough. Returns whether a full run happened.
    pub async fn recluster_sessions(&self, user_id: i64, force: bool) -> Result<bool, sqlx::Error> {
        type Member = (i64, i64, Option<String>, Option<String>, String, Option<i64>);
        let rows: Vec<Member> = sqlx::query_as(&crate::sql!(
            "SELECT session_id, started_at, feature_vec, mode, stats, cluster_id FROM session_stats
                  WHERE user_id = ? AND n >= 8 AND stats_version = ?
                  ORDER BY started_at, session_id"
        ))
        .bind(user_id)
        .bind(ss::STATS_VERSION)
        .fetch_all(&self.pool)
        .await?;
        let mut members = Vec::with_capacity(rows.len());
        let mut unassigned = Vec::new();
        for (id, t, v, mode, stats, cluster) in rows {
            let Some(vec) = v.as_deref().and_then(decode_vec) else { continue };
            let parsed = serde_json::from_str::<SessionStats>(&stats).ok();
            let main_language = parsed.as_ref().and_then(|s| s.main_language.clone());
            let main_artist = parsed.and_then(|s| s.main_artist);
            if cluster.is_none() {
                unassigned.push(members.len());
            }
            members.push(clusters::Member {
                session_id: id,
                started_at: t,
                vec,
                mode,
                main_language,
                main_artist,
            });
        }
        let last: Option<(i64, i64)> = sqlx::query_as(&crate::sql!(
            "SELECT ran_at, sessions FROM session_cluster_runs WHERE user_id = ?"
        ))
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await?;
        let now = chrono::Utc::now().timestamp();
        let due = force
            || match last {
                None => members.len() >= clusters::MIN_SESSIONS,
                Some((ran, n)) => {
                    members.len() as f64 >= n as f64 * (1.0 + RECLUSTER_GROWTH)
                        || (now - ran >= RECLUSTER_AFTER && !unassigned.is_empty())
                        || (members.len() as i64) < n
                }
            };
        let previous = self.stored_kinds(user_id).await?;
        if !due {
            // Between runs: the nearest kind, when it is near.
            if previous.is_empty() || unassigned.is_empty() {
                return Ok(false);
            }
            let mut tx = super::begin_write(&self.pool).await?;
            for i in unassigned {
                let m = &members[i];
                let best = previous
                    .iter()
                    .map(|k| (k.cluster_id, ss::math::cosine(&m.vec, &k.centroid)))
                    .max_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
                if let Some((cid, _)) = best.filter(|b| b.1 >= 0.6) {
                    sqlx::query(&crate::sql!(
                        "UPDATE session_stats SET cluster_id = ? WHERE session_id = ? AND user_id = ?"
                    ))
                    .bind(cid)
                    .bind(m.session_id)
                    .bind(user_id)
                    .execute(&mut *tx)
                    .await?;
                }
            }
            tx.commit().await?;
            return Ok(false);
        }
        let tz = self.user_tz(user_id).await?;
        let run = clusters::run(&members, &previous, tz);
        let mut tx = super::begin_write(&self.pool).await?;
        sqlx::query(&crate::sql!("DELETE FROM session_clusters WHERE user_id = ?"))
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query(&crate::sql!("UPDATE session_stats SET cluster_id = NULL WHERE user_id = ?"))
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        let sil = run.as_ref().map(|r| r.silhouette);
        if let Some(run) = &run {
            for k in &run.kinds {
                sqlx::query(&crate::sql!(
                    "INSERT INTO session_clusters (user_id, cluster_id, label, centroid, first_seen, size)
                     VALUES (?, ?, ?, ?, ?, ?)"
                ))
                .bind(user_id)
                .bind(k.cluster_id)
                .bind(&k.label)
                .bind(encode_vec(&k.centroid))
                .bind(k.first_seen)
                .bind(k.size as i64)
                .execute(&mut *tx)
                .await?;
            }
            for (sid, cid) in &run.assign {
                sqlx::query(&crate::sql!(
                    "UPDATE session_stats SET cluster_id = ? WHERE session_id = ? AND user_id = ?"
                ))
                .bind(*cid)
                .bind(*sid)
                .bind(user_id)
                .execute(&mut *tx)
                .await?;
            }
        }
        sqlx::query(&crate::sql!(
            "INSERT INTO session_cluster_runs (user_id, ran_at, sessions, silhouette) VALUES (?, ?, ?, ?)
             ON CONFLICT (user_id) DO UPDATE SET ran_at = excluded.ran_at,
                 sessions = excluded.sessions, silhouette = excluded.silhouette"
        ))
        .bind(user_id)
        .bind(now)
        .bind(members.len() as i64)
        .bind(sil)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        match &run {
            Some(r) => debug!(
                "📐 User {user_id}: {} kinds of session (silhouette {:.2})",
                r.kinds.len(),
                r.silhouette
            ),
            None => debug!(
                "📐 User {user_id}: no clear kinds of session among {} sittings",
                members.len()
            ),
        }
        Ok(true)
    }

    /// The Sessions overview for `range`: `90d`, `1y`, `all`, or a report
    /// period's key (`2026`, `2026-08`, `2026-W31`). None for a key that
    /// names nothing.
    pub async fn sessions_overview(
        &self,
        user_id: i64,
        range: &str,
    ) -> Result<Option<overview::Overview>, sqlx::Error> {
        let tz = self.user_tz(user_id).await?;
        let now = chrono::Utc::now().timestamp();
        let (from, to) = match range {
            "90d" => (Some(now - 90 * 86_400), now),
            "1y" => (Some(now - 365 * 86_400), now),
            "all" => (None, now),
            key => match crate::graphs::period_bounds(key, tz) {
                Some((a, b)) => (Some(a), b.min(now)),
                None => return Ok(None),
            },
        };
        type R = (
            i64,
            i64,
            i64,
            i64,
            Option<i64>,
            Option<f64>,
            Option<String>,
            Option<f64>,
            Option<f64>,
            Option<f64>,
            Option<f64>,
            Option<i64>,
            Option<i64>,
            String,
        );
        // Every computed sitting up to the range's end: the modes' year-ago
        // comparison and "on this day" look before the range.
        let rows: Vec<R> = sqlx::query_as(&crate::sql!(
            "SELECT session_id, started_at, n, wall_time_s, play_time_s, continuity, mode, eff_artist,
                    deep_cut_index, typicality_a, first_listen_share, anchor_count, cluster_id, headlines
               FROM session_stats WHERE user_id = ? AND stats_version = ? AND started_at < ?
              ORDER BY started_at, session_id"
        ))
        .bind(user_id)
        .bind(ss::STATS_VERSION)
        .bind(to)
        .fetch_all(&self.pool)
        .await?;
        let rows: Vec<overview::Row> = rows
            .into_iter()
            .map(|r| overview::Row {
                session_id: r.0,
                started_at: r.1,
                n: r.2,
                wall_time_s: r.3,
                play_time_s: r.4,
                continuity: r.5,
                mode: r.6,
                eff_artist: r.7,
                deep_cut_index: r.8,
                typicality_a: r.9,
                first_listen_share: r.10,
                anchor_count: r.11,
                cluster_id: r.12,
                headlines: serde_json::from_str(&r.13).unwrap_or_default(),
            })
            .collect();
        let (pending,): (i64,) = sqlx::query_as(&crate::sql!(
            "SELECT COUNT(*) FROM sessions s
               LEFT JOIN session_stats st ON st.session_id = s.id AND st.stats_version = ?
              WHERE s.user_id = ? AND st.session_id IS NULL AND s.started_at >= ? AND s.started_at < ?"
        ))
        .bind(ss::STATS_VERSION)
        .bind(user_id)
        .bind(from.unwrap_or(i64::MIN))
        .bind(to)
        .fetch_one(&self.pool)
        .await?;
        let kinds: Vec<overview::Cluster> = self
            .stored_kinds(user_id)
            .await?
            .into_iter()
            .map(|k| overview::Cluster {
                cluster_id: k.cluster_id,
                label: k.label,
                first_seen: k.first_seen,
            })
            .collect();
        Ok(Some(overview::build(&rows, &kinds, tz, range, from, to, pending.max(0) as u32)))
    }
}

fn encode_vec(v: &[f32]) -> String {
    let bytes: Vec<u8> = v.iter().flat_map(|x| x.to_le_bytes()).collect();
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn decode_vec(s: &str) -> Option<Vec<f32>> {
    let b = base64::engine::general_purpose::STANDARD.decode(s).ok()?;
    if b.len() != ss::VEC_DIM * 4 {
        return None;
    }
    Some(b.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect())
}

impl Database {
    /// Everyone's due statistics, one user after another. Returns how many
    /// sittings were computed.
    pub(super) async fn session_stats_round(
        &self,
        everynoise: Option<&crate::everynoise::store::EveryNoiseStore>,
        shutdown: &tokio::sync::watch::Receiver<bool>,
    ) -> usize {
        // Statistics can wait out an import (#177): they're derived, nothing is
        // lost by computing them a few minutes later, and each pass writes per
        // sitting while the import writes per listen.
        if self.import_writing().await {
            return 0;
        }
        let users = self.users_with_stale_session_stats().await.unwrap_or_else(|e| {
            warn!("📐 Could not read the sittings due for statistics: {e}");
            Vec::new()
        });
        let mut total = 0usize;
        for uid in users {
            if *shutdown.borrow() {
                break;
            }
            match self.session_stats_pass(uid, everynoise, shutdown).await {
                Ok((n, true)) => return total + n,
                Ok((n, false)) => {
                    total += n;
                    if let Err(e) = self.recluster_sessions(uid, false).await {
                        warn!("📐 Kinds of session for user {uid} failed: {e}");
                    }
                }
                Err(e) => warn!("📐 Session statistics for user {uid} failed: {e}"),
            }
        }
        total
    }
}

/// Run the statistics worker until `shutdown` turns true.
pub fn spawn_stats_worker(
    db: Arc<Database>,
    everynoise: Option<crate::everynoise::store::EveryNoiseStore>,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        tokio::select! {
            _ = tokio::time::sleep(STATS_START_DELAY) => {}
            _ = shutdown.changed() => return,
        }
        info!("📐 Session statistics worker running");
        loop {
            let total = db.session_stats_round(everynoise.as_ref(), &shutdown).await;
            if total > 0 {
                debug!("📐 Computed statistics for {total} sittings");
            }
            tokio::select! {
                _ = tokio::time::sleep(STATS_TICK) => {}
                _ = shutdown.changed() => return,
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn joint(id: i64, session: i64, ts: i64) -> Listen {
        Listen {
            id,
            ts,
            session_id: Some(session),
            artist: "Talk Talk".into(),
            title: "Ascension Day".into(),
            artists: vec![("talk talk".into(), "Talk Talk".into())],
            joint: true,
            spool: Some("sp".into()),
            ..Default::default()
        }
    }

    /// #164: Spool listens stay out of later baselines unless kept.
    #[test]
    fn joint_listens_leave_the_baseline_unless_kept() {
        let h = History { listens: vec![joint(1, 1, 1_000), joint(2, 2, 90_000)], skips: vec![] };
        let due: Vec<Due> = vec![(2, 90_000, 90_000, 0)];
        let first = |keep: bool| {
            let mut out = Vec::new();
            walk(
                &h,
                &due,
                chrono_tz::Tz::UTC,
                30,
                keep,
                &Positions::default(),
                &HashSet::new(),
                &HashMap::new(),
                Vec::new(),
                |(_, c)| {
                    out.extend(c);
                    true
                },
            );
            out[0].1.stats.spool.as_ref().unwrap().together.first_listens
        };
        assert_eq!(first(false), 1, "last Spool's play is not your history to compare with");
        assert_eq!(first(true), 0, "unless you keep it in");
    }
}
