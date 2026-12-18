//! Re-scoring (#162): `scrobbles.quality_score` is a cache of
//! [`crate::scoring::score`], kept in step by a background worker.
//!
//! Each history records the `SCORING_VERSION` it was last scored by, in
//! `scoring_versions`. A history behind the current version, or one whose
//! owner changed their analog weights (which sets it back to 0), is re-scored
//! from the raw fields every listen already stores. Only the rows whose score
//! actually changes are written; the sittings' averages follow, and their
//! statistics are marked for the worker that recomputes them.

use super::dialect::Int32;
use super::*;
use crate::models::AudioQuality;
use crate::scoring::{Medium, Prefs, SCORING_VERSION};

/// The preference key holding a listener's scoring weights:
/// `{"count_analog": bool, "vinyl": 0.5–1.0, "cassette": 0.5–1.0}`.
pub const SCORING_PREF: &str = "scoring";

/// How many listens one pass reads and writes.
const RESCORE_BATCH: i64 = 2_000;

/// How often the worker looks for a history to re-score. A change of weights
/// is picked up within this.
const RESCORE_TICK: std::time::Duration = std::time::Duration::from_secs(30);

/// One listen's scoring inputs, as stored. The audio columns are `BIGINT`
/// on Postgres, so they decode through [`Int32`], never a bare `i32` (#184).
type Raw = (
    i64,
    Option<String>,
    Option<String>,
    Int32,
    Int32,
    Int32,
    Option<bool>,
    Int32,
    Option<bool>,
    Option<String>,
    Int32,
    Option<String>,
    Option<f64>,
);

/// A weight from the stored preferences, kept to the range Settings offers.
fn weight(v: Option<&serde_json::Value>, default: f64) -> f64 {
    v.and_then(|v| v.as_f64()).filter(|w| w.is_finite()).map_or(default, |w| w.clamp(0.5, 1.0))
}

/// Read the weights out of a preferences object.
pub fn prefs_from(v: Option<&serde_json::Value>) -> Prefs {
    let d = Prefs::default();
    let Some(o) = v.and_then(|v| v.as_object()) else {
        return d;
    };
    Prefs {
        count_analog: o.get("count_analog").and_then(|v| v.as_bool()).unwrap_or(d.count_analog),
        vinyl: weight(o.get("vinyl"), d.vinyl),
        cassette: weight(o.get("cassette"), d.cassette),
    }
}

impl Database {
    /// File every existing Shelf listen under its medium, and give a Shelf CD
    /// or SACD the format it has by definition: Red Book 16/44.1 PCM, DSD64.
    /// Blanks only, never an overwrite. Run once, by the migration that adds
    /// `scrobbles.medium`; the re-scorer then scores them.
    pub(super) async fn backfill_listen_mediums(&self) -> Result<(), sqlx::Error> {
        sqlx::query(&crate::sql!(
            "UPDATE scrobbles SET medium = CASE LOWER(COALESCE(submission_client, ''))
                    WHEN 'vinyl' THEN 'vinyl' WHEN 'cassette' THEN 'cassette'
                    WHEN 'cd' THEN 'cd' WHEN 'sacd' THEN 'sacd' ELSE 'digital' END
              WHERE source_name = 'physical'"
        ))
        .execute(&self.pool)
        .await?;
        sqlx::query(&crate::sql!(
            "UPDATE scrobbles SET format_type = COALESCE(format_type, 'pcm'),
                    is_lossless = COALESCE(is_lossless, TRUE),
                    bit_depth = COALESCE(bit_depth, 16),
                    sample_rate = COALESCE(sample_rate, 44100),
                    channels = COALESCE(channels, 2)
              WHERE source_name = 'physical' AND medium = 'cd'"
        ))
        .execute(&self.pool)
        .await?;
        sqlx::query(&crate::sql!(
            "UPDATE scrobbles SET format_type = COALESCE(format_type, 'dsd'),
                    is_lossless = COALESCE(is_lossless, TRUE),
                    dsd_multiplier = COALESCE(dsd_multiplier, 64),
                    dsd_rate = COALESCE(dsd_rate, 2822400),
                    sample_rate = COALESCE(sample_rate, 2822400)
              WHERE source_name = 'physical' AND medium = 'sacd'"
        ))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// A listener's scoring weights, defaults where unset.
    pub async fn scoring_prefs(&self, user_id: i64) -> Prefs {
        let p = self.get_preferences(user_id).await.ok();
        prefs_from(p.as_ref().and_then(|p| p.get(SCORING_PREF)))
    }

    /// The histories scored by an older version than this binary's, or set
    /// back by a change of weights.
    pub async fn stale_scoring_users(&self) -> Result<Vec<i64>, sqlx::Error> {
        let rows: Vec<(i64,)> = sqlx::query_as(&crate::sql!(
            "SELECT u.id FROM users u
               LEFT JOIN scoring_versions v ON v.user_id = u.id
              WHERE v.version IS NULL OR v.version < ?
              ORDER BY u.id"
        ))
        .bind(SCORING_VERSION)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(|r| r.0).collect())
    }

    /// Ask for this history to be re-scored: after a change of weights.
    pub async fn mark_scoring_stale(&self, user_id: i64) -> Result<(), sqlx::Error> {
        self.set_scoring_version(user_id, 0).await
    }

    async fn set_scoring_version(&self, user_id: i64, version: i64) -> Result<(), sqlx::Error> {
        sqlx::query(&crate::sql!(
            "INSERT INTO scoring_versions (user_id, version, updated_at) VALUES (?, ?, ?)
             ON CONFLICT (user_id) DO UPDATE SET version = excluded.version,
                                                updated_at = excluded.updated_at"
        ))
        .bind(user_id)
        .bind(version)
        .bind(Self::now_secs())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Re-score one history with the current rules and the owner's weights.
    /// Returns how many listens changed score.
    ///
    /// Skips are re-scored too: they are stored, and a skip's fidelity is a
    /// fact like any other, even though no count ever includes it.
    pub async fn rescore_user(&self, user_id: i64) -> Result<u64, sqlx::Error> {
        let prefs = self.scoring_prefs(user_id).await;
        let mut after = 0i64;
        let mut changed = 0u64;
        loop {
            let rows: Vec<Raw> = sqlx::query_as(&crate::sql!(
                "SELECT id, format_type, codec, bitrate, sample_rate, bit_depth, is_lossless,
                        dsd_multiplier, is_transcoded, delivery_codec, delivery_bitrate, medium,
                        quality_score
                   FROM scrobbles WHERE user_id = ? AND id > ? ORDER BY id LIMIT ?"
            ))
            .bind(user_id)
            .bind(after)
            .bind(RESCORE_BATCH)
            .fetch_all(&self.pool)
            .await?;
            let Some(last) = rows.last() else { break };
            after = last.0;
            let updates: Vec<(i64, Option<f64>)> = rows
                .into_iter()
                .filter_map(|r| {
                    let q = AudioQuality {
                        format_type: r.1,
                        codec: r.2,
                        bitrate: r.3 .0,
                        sample_rate: r.4 .0,
                        bit_depth: r.5 .0.map(|v| v as i16),
                        is_lossless: r.6,
                        dsd_multiplier: r.7 .0.map(|v| v as i16),
                        is_transcoded: r.8,
                        delivery_codec: r.9,
                        delivery_bitrate: r.10 .0,
                        ..Default::default()
                    };
                    let new = crate::scoring::score(&q, Medium::parse(r.11.as_deref()), &prefs);
                    let same = match (new, r.12) {
                        (Some(a), Some(b)) => (a - b).abs() < 1e-9,
                        (None, None) => true,
                        _ => false,
                    };
                    (!same).then_some((r.0, new))
                })
                .collect();
            if !updates.is_empty() {
                let mut tx = crate::db::begin_write(&self.pool).await?;
                for (id, score) in &updates {
                    sqlx::query(&crate::sql!(
                        "UPDATE scrobbles SET quality_score = ? WHERE id = ?"
                    ))
                    .bind(score)
                    .bind(id)
                    .execute(&mut *tx)
                    .await?;
                }
                tx.commit().await?;
                changed += updates.len() as u64;
            }
        }
        if changed > 0 {
            // The sittings' averages are the settler's `AVG(quality_score)`
            // over the same listens, refreshed in one statement rather than by
            // resettling every sitting.
            sqlx::query(&crate::sql!(
                "UPDATE sessions SET avg_quality_score =
                        (SELECT AVG(s.quality_score) FROM scrobbles s WHERE s.session_id = sessions.id)
                  WHERE user_id = ?"
            ))
            .bind(user_id)
            .execute(&self.pool)
            .await?;
            sqlx::query(&crate::sql!(
                "UPDATE session_stats SET stats_version = 0 WHERE user_id = ?"
            ))
            .bind(user_id)
            .execute(&self.pool)
            .await?;
        }
        self.set_scoring_version(user_id, SCORING_VERSION).await?;
        Ok(changed)
    }
}

/// The background re-scorer: every history behind the current rules, then
/// any whose owner changes their weights. Not on a replica, which must stay
/// a copy of what it was given (#177).
pub fn spawn_rescorer(
    db: Arc<Database>,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        if crate::replica::is_replica() {
            return;
        }
        loop {
            match db.stale_scoring_users().await {
                Ok(users) => {
                    for uid in users {
                        if *shutdown.borrow() {
                            return;
                        }
                        match db.rescore_user(uid).await {
                            Ok(0) => {}
                            Ok(n) => info!("🎚️ Re-scored {n} listens for user {uid}"),
                            Err(e) => warn!("🎚️ Could not re-score user {uid}: {e}"),
                        }
                    }
                }
                Err(e) => warn!("🎚️ Could not read the histories to re-score: {e}"),
            }
            tokio::select! {
                _ = tokio::time::sleep(RESCORE_TICK) => {}
                _ = shutdown.changed() => return,
            }
        }
    })
}
