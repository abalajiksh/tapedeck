//! Custom scoring's storage (#181): each member's script, what it may read,
//! and what it said.
//!
//! `scrobbles.quality_score` stays the standard score. A script's answer goes
//! in the `custom_*` columns beside it, and [`SCORE`] picks between the two
//! wherever a score is read.

use super::*;
use crate::luau::engine::{Scores, Verdict};
use crate::luau::world::{self, Chain, Listen, Sitting, Thing, World};
use crate::models::AudioQuality;

/// The score to show: the script's, where it has had its say (which may be
/// "not scored"), or else the standard one.
pub(crate) const SCORE: &str =
    "(CASE WHEN custom_version IS NULL THEN quality_score ELSE custom_score END)";

/// A member's script.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ScriptRow {
    pub user_id: i64,
    pub source: String,
    /// The start of the source's SHA-256.
    pub version: String,
    pub api_version: i64,
    /// It reads `ctx.now`, so everything is scored again each night.
    pub drifting: bool,
    /// `active`, or `paused` after too many failures in a row.
    pub status: String,
    /// Which of the four it scores, comma separated.
    pub scores: String,
    /// Counts the nightly passes: part of the tag stored on what they scored.
    pub run: i64,
    /// The member's day of the last nightly pass.
    pub run_on: Option<String>,
    /// The tag of the last pass that got to the end.
    pub done: Option<String>,
    /// The newest listen that pass saw.
    pub seen: i64,
    /// Failures in a row.
    pub failures: i64,
    pub last_error: Option<String>,
    pub updated_at: i64,
    /// An admin has allowed this member (for `scoring.scripts "chosen"`).
    pub allowed: bool,
}

impl ScriptRow {
    pub fn tag(&self) -> String {
        format!("{}.{}", self.version, self.run)
    }
    pub fn scores(&self) -> Scores {
        let has = |k: &str| self.scores.split(',').any(|s| s == k);
        Scores {
            listen: has("listen"),
            session: has("session"),
            album: has("album"),
            artist: has("artist"),
        }
    }
}

pub fn scores_text(s: Scores) -> String {
    [(s.listen, "listen"), (s.session, "session"), (s.album, "album"), (s.artist, "artist")]
        .into_iter()
        .filter_map(|(on, k)| on.then_some(k))
        .collect::<Vec<_>>()
        .join(",")
}

/// What a script said about a sitting, an album or an artist.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow, serde::Serialize, utoipa::ToSchema)]
pub struct CustomScore {
    /// 0–100; null when the script leaves it unscored.
    pub score: Option<f64>,
    pub badge: Option<String>,
    pub reason: Option<String>,
}

/// One of those, to be stored.
#[derive(Debug, Clone)]
pub struct Scored {
    pub kind: &'static str,
    pub key: String,
    /// The sitting's `updated_at` when it was read; 0 for the others.
    pub item_updated: i64,
    pub verdict: Verdict,
}

/// One listen's answer: a verdict, or `None` to leave the last one standing.
#[derive(Debug, Clone)]
pub struct ListenScore {
    pub id: i64,
    pub verdict: Option<Verdict>,
    /// The script failed on it, and this is the standard score instead.
    pub fallback: bool,
}

#[derive(sqlx::FromRow)]
struct WorldRow {
    id: i64,
    timestamp: i64,
    skipped: bool,
    title: String,
    artist: String,
    album: Option<String>,
    album_filed_under: Option<String>,
    track_number: Option<i64>,
    duration: Option<i64>,
    listened_ms: Option<i64>,
    is_shuffle: Option<bool>,
    format_type: Option<String>,
    codec: Option<String>,
    bitrate: Option<i64>,
    sample_rate: Option<i64>,
    bit_depth: Option<i64>,
    channels: Option<i64>,
    container: Option<String>,
    is_lossless: Option<bool>,
    dsd_multiplier: Option<i64>,
    is_transcoded: Option<bool>,
    transcode_reason: Option<String>,
    delivery_codec: Option<String>,
    delivery_bitrate: Option<i64>,
    medium: String,
    quality_score: Option<f64>,
    source_name: String,
    submission_client: Option<String>,
    service: Option<String>,
    media_player: Option<String>,
    chain_id: Option<i64>,
    chain_variant_id: Option<i64>,
    listening_context: Option<String>,
    company: Option<String>,
    genres: Option<String>,
    release_year: Option<i64>,
    language: Option<String>,
    language_source: Option<String>,
    isrc: Option<String>,
    mbid_recording: Option<String>,
    mbid_release: Option<String>,
    mbid_release_group: Option<String>,
    mbid_work: Option<String>,
    session_id: Option<i64>,
    custom_version: Option<String>,
    custom_score: Option<f64>,
}

fn said(s: Option<String>) -> Option<String> {
    s.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

impl Database {
    pub async fn user_script(&self, user_id: i64) -> Result<Option<ScriptRow>, sqlx::Error> {
        Ok(self.scripts_of(Some(user_id)).await?.pop())
    }

    /// Every script of an account that isn't disabled.
    pub async fn user_scripts(&self) -> Result<Vec<ScriptRow>, sqlx::Error> {
        self.scripts_of(None).await
    }

    async fn scripts_of(&self, user_id: Option<i64>) -> Result<Vec<ScriptRow>, sqlx::Error> {
        sqlx::query_as(&crate::sql!(
            "SELECT s.user_id, s.source, s.version, s.api_version, (s.drifting <> 0) AS drifting,
                    s.status, s.scores, s.run, s.run_on, s.done, s.seen, s.failures, s.last_error,
                    s.updated_at, (u.scripting_allowed <> 0) AS allowed
               FROM user_scripts s JOIN users u ON u.id = s.user_id
              WHERE (? IS NULL OR s.user_id = ?) AND u.disabled = 0
              ORDER BY s.user_id"
        ))
        .bind(user_id)
        .bind(user_id)
        .fetch_all(&self.pool)
        .await
    }

    pub async fn scripting_allowed(&self, user_id: i64) -> Result<bool, sqlx::Error> {
        let row: Option<i64> =
            sqlx::query_scalar(&crate::sql!("SELECT scripting_allowed FROM users WHERE id = ?"))
                .bind(user_id)
                .fetch_optional(&self.pool)
                .await?;
        Ok(row.is_some_and(|n| n != 0))
    }

    pub async fn set_scripting_allowed(&self, user_id: i64, on: bool) -> Result<(), sqlx::Error> {
        sqlx::query(&crate::sql!("UPDATE users SET scripting_allowed = ? WHERE id = ?"))
            .bind(on as i64)
            .bind(user_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Put a script in use. What the last one scored stands until this one has
    /// been over it.
    pub async fn save_user_script(
        &self,
        user_id: i64,
        source: &str,
        version: &str,
        drifting: bool,
        scores: Scores,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(&crate::sql!(
            "INSERT INTO user_scripts (user_id, kind, source, version, api_version, drifting,
                    status, scores, run, run_on, done, seen, failures, last_error, updated_at)
             VALUES (?, 'scoring', ?, ?, ?, ?, 'active', ?, 0, NULL, NULL, 0, 0, NULL, ?)
             ON CONFLICT (user_id) DO UPDATE SET source = excluded.source,
                    version = excluded.version, api_version = excluded.api_version,
                    drifting = excluded.drifting, status = 'active', scores = excluded.scores,
                    run = user_scripts.run + 1, run_on = NULL, done = NULL, failures = 0,
                    last_error = NULL, updated_at = excluded.updated_at"
        ))
        .bind(user_id)
        .bind(source)
        .bind(version)
        .bind(crate::luau::engine::API_VERSION)
        .bind(drifting as i64)
        .bind(scores_text(scores))
        .bind(Self::now_secs())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Take a script out of use for good, and everything it said with it.
    pub async fn delete_user_script(&self, user_id: i64) -> Result<bool, sqlx::Error> {
        let gone = sqlx::query(&crate::sql!("DELETE FROM user_scripts WHERE user_id = ?"))
            .bind(user_id)
            .execute(&self.pool)
            .await?;
        // Clearing rewrites the whole history with the write lock held, so not
        // for somebody who had nothing of a script's. Asked apart from `gone`:
        // a removal cut short leaves scores with no script.
        if gone.rows_affected() > 0 || self.has_custom_scores(user_id).await? {
            self.clear_custom_scores(user_id).await?;
        }
        Ok(gone.rows_affected() > 0)
    }

    /// Whether anything a script said of this member's history is still stored.
    async fn has_custom_scores(&self, user_id: i64) -> Result<bool, sqlx::Error> {
        let found: Option<i64> = sqlx::query_scalar(&crate::sql!(
            "SELECT id FROM scrobbles WHERE user_id = ? AND custom_version IS NOT NULL
             UNION ALL
             SELECT user_id FROM custom_scores WHERE user_id = ?
             LIMIT 1"
        ))
        .bind(user_id)
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(found.is_some())
    }

    /// Back to the standard score everywhere.
    pub async fn clear_custom_scores(&self, user_id: i64) -> Result<(), sqlx::Error> {
        let mut tx = super::begin_write(&self.pool).await?;
        sqlx::query(&crate::sql!(
            "UPDATE scrobbles SET custom_score = NULL, custom_badge = NULL, custom_reason = NULL,
                    custom_version = NULL
              WHERE user_id = ? AND custom_version IS NOT NULL"
        ))
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
        sqlx::query(&crate::sql!("DELETE FROM custom_scores WHERE user_id = ?"))
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query(&crate::sql!(
            "UPDATE user_scripts SET done = NULL, seen = 0 WHERE user_id = ?"
        ))
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        self.refresh_session_scores(user_id, None).await
    }

    /// Bring the sittings' averages in step with their listens' scores, and
    /// have their statistics worked out again. All of them, or the ones named.
    pub async fn refresh_session_scores(
        &self,
        user_id: i64,
        only: Option<&[i64]>,
    ) -> Result<(), sqlx::Error> {
        let one = format!(
            "UPDATE sessions SET avg_quality_score =
                    (SELECT AVG({SCORE}) FROM scrobbles WHERE scrobbles.session_id = sessions.id)
              WHERE user_id = ? AND (? IS NULL OR id = ?)"
        );
        let mut tx = super::begin_write(&self.pool).await?;
        let ids: Vec<Option<i64>> = match only {
            None => vec![None],
            Some(ids) => ids.iter().copied().map(Some).collect(),
        };
        for id in ids {
            sqlx::query(&crate::sql!(&one))
                .bind(user_id)
                .bind(id)
                .bind(id)
                .execute(&mut *tx)
                .await?;
            sqlx::query(&crate::sql!(
                "UPDATE session_stats SET stats_version = 0
                  WHERE user_id = ? AND (? IS NULL OR session_id = ?)"
            ))
            .bind(user_id)
            .bind(id)
            .bind(id)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await
    }

    /// Start a drifting script's next nightly pass.
    pub async fn begin_script_night(&self, user_id: i64, day: &str) -> Result<(), sqlx::Error> {
        sqlx::query(&crate::sql!(
            "UPDATE user_scripts SET run = run + 1, run_on = ? WHERE user_id = ?"
        ))
        .bind(day)
        .bind(user_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    /// Record how a pass went. Only while the script is still the one that ran.
    pub async fn end_script_pass(
        &self,
        row: &ScriptRow,
        finished: bool,
        seen: i64,
        drifting: bool,
        failures: i64,
        last_error: Option<&str>,
        status: &str,
    ) -> Result<bool, sqlx::Error> {
        let done = sqlx::query(&crate::sql!(
            "UPDATE user_scripts SET done = CASE WHEN ? THEN ? ELSE done END, seen = ?,
                    drifting = ?, failures = ?, last_error = ?, status = ?
              WHERE user_id = ? AND version = ? AND run = ?"
        ))
        .bind(finished)
        .bind(row.tag())
        .bind(seen)
        .bind((row.drifting || drifting) as i64)
        .bind(failures)
        .bind(last_error)
        .bind(status)
        .bind(row.user_id)
        .bind(&row.version)
        .bind(row.run)
        .execute(&self.pool)
        .await?;
        Ok(done.rows_affected() > 0)
    }

    /// Has anything come in, or changed, since the last pass?
    pub async fn script_has_work(&self, row: &ScriptRow) -> Result<bool, sqlx::Error> {
        if row.done.as_deref() != Some(&row.tag()) {
            return Ok(true);
        }
        let newest: Option<i64> =
            sqlx::query_scalar(&crate::sql!("SELECT MAX(id) FROM scrobbles WHERE user_id = ?"))
                .bind(row.user_id)
                .fetch_one(&self.pool)
                .await?;
        if newest.unwrap_or(0) > row.seen {
            return Ok(true);
        }
        let scores = row.scores();
        if scores.listen {
            let left: Option<i64> = sqlx::query_scalar(&crate::sql!(
                "SELECT id FROM scrobbles WHERE user_id = ? AND custom_version IS NULL LIMIT 1"
            ))
            .bind(row.user_id)
            .fetch_optional(&self.pool)
            .await?;
            if left.is_some() {
                return Ok(true);
            }
        }
        if scores.session {
            let left: Option<i64> = sqlx::query_scalar(&crate::sql!(
                "SELECT s.id FROM sessions s
                   LEFT JOIN custom_scores c ON c.user_id = s.user_id AND c.kind = 'session'
                                            AND c.key = CAST(s.id AS TEXT)
                  WHERE s.user_id = ?
                    AND (c.key IS NULL OR c.item_updated <> COALESCE(s.updated_at, 0))
                  LIMIT 1"
            ))
            .bind(row.user_id)
            .fetch_optional(&self.pool)
            .await?;
            return Ok(left.is_some());
        }
        Ok(false)
    }

    pub async fn save_listen_scores(
        &self,
        user_id: i64,
        tag: &str,
        scores: &[ListenScore],
    ) -> Result<(), sqlx::Error> {
        let mut tx = super::begin_write(&self.pool).await?;
        for s in scores {
            // A script put in use meanwhile starts over, so a late write of
            // the old one's is replaced, not mixed in.
            let Some(v) = &s.verdict else {
                sqlx::query(&crate::sql!(
                    "UPDATE scrobbles SET custom_version = ? WHERE id = ? AND user_id = ?"
                ))
                .bind(tag)
                .bind(s.id)
                .bind(user_id)
                .execute(&mut *tx)
                .await?;
                continue;
            };
            sqlx::query(&crate::sql!(
                "UPDATE scrobbles SET custom_score = ?, custom_badge = ?, custom_reason = ?,
                        custom_version = ?
                  WHERE id = ? AND user_id = ?"
            ))
            .bind(v.score)
            .bind(&v.badge)
            .bind(&v.reason)
            .bind(if s.fallback { format!("{tag}!") } else { tag.to_string() })
            .bind(s.id)
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await
    }

    pub async fn save_custom_scores(
        &self,
        user_id: i64,
        tag: &str,
        scores: &[Scored],
    ) -> Result<(), sqlx::Error> {
        let mut tx = super::begin_write(&self.pool).await?;
        for s in scores {
            sqlx::query(&crate::sql!(
                "INSERT INTO custom_scores
                        (user_id, kind, key, score, badge, reason, version, item_updated)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?)
                 ON CONFLICT (user_id, kind, key) DO UPDATE SET score = excluded.score,
                        badge = excluded.badge, reason = excluded.reason,
                        version = excluded.version, item_updated = excluded.item_updated"
            ))
            .bind(user_id)
            .bind(s.kind)
            .bind(&s.key)
            .bind(s.verdict.score)
            .bind(&s.verdict.badge)
            .bind(&s.verdict.reason)
            .bind(tag)
            .bind(s.item_updated)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await
    }

    /// Forget what an earlier script said of things this one leaves alone, and
    /// of sittings that are gone.
    pub async fn prune_custom_scores(
        &self,
        user_id: i64,
        tag: &str,
        scores: Scores,
    ) -> Result<(), sqlx::Error> {
        if !scores.listen {
            sqlx::query(&crate::sql!(
                "UPDATE scrobbles SET custom_score = NULL, custom_badge = NULL,
                        custom_reason = NULL, custom_version = NULL
                  WHERE user_id = ? AND custom_version IS NOT NULL"
            ))
            .bind(user_id)
            .execute(&self.pool)
            .await?;
        }
        sqlx::query(&crate::sql!("DELETE FROM custom_scores WHERE user_id = ? AND version <> ?"))
            .bind(user_id)
            .bind(tag)
            .execute(&self.pool)
            .await?;
        sqlx::query(&crate::sql!(
            "DELETE FROM custom_scores WHERE user_id = ? AND kind = 'session'
                AND key NOT IN (SELECT CAST(id AS TEXT) FROM sessions WHERE user_id = ?)"
        ))
        .bind(user_id)
        .bind(user_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// What the member's script said of a sitting, an album or an artist.
    pub async fn custom_score(
        &self,
        user_id: i64,
        kind: &str,
        key: &str,
    ) -> Result<Option<CustomScore>, sqlx::Error> {
        sqlx::query_as(&crate::sql!(
            "SELECT score, badge, reason FROM custom_scores
              WHERE user_id = ? AND kind = ? AND key = ?"
        ))
        .bind(user_id)
        .bind(kind)
        .bind(key)
        .fetch_optional(&self.pool)
        .await
    }

    /// Everything of a member's that a script may read.
    pub async fn script_world(
        &self,
        user_id: i64,
        zone: chrono_tz::Tz,
    ) -> Result<World, sqlx::Error> {
        let rows: Vec<WorldRow> = sqlx::query_as(&crate::sql!(
            "SELECT id, timestamp, skipped, title, artist, album, album_filed_under, track_number,
                    duration, listened_ms, is_shuffle, format_type, codec, bitrate, sample_rate,
                    bit_depth, channels, container, is_lossless, dsd_multiplier, is_transcoded,
                    transcode_reason, delivery_codec, delivery_bitrate, medium, quality_score,
                    source_name, submission_client,
                    COALESCE(music_service_name, music_service) AS service, media_player,
                    chain_id, chain_variant_id, listening_context, company, genres, release_year,
                    language, language_source, isrc, mbid_recording, mbid_release,
                    mbid_release_group, mbid_work, session_id, custom_version, custom_score
               FROM scrobbles WHERE user_id = ?"
        ))
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;
        let credited: Vec<(i64, String)> = sqlx::query_as(&crate::sql!(
            "SELECT sa.scrobble_id, sa.name
               FROM scrobble_artists sa JOIN scrobbles s ON s.id = sa.scrobble_id
              WHERE s.user_id = ?
              ORDER BY sa.scrobble_id, sa.position"
        ))
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;
        let mut artists: HashMap<i64, Vec<String>> = HashMap::new();
        for (id, name) in credited {
            artists.entry(id).or_default().push(name);
        }
        let small = |n: Option<i64>| n.and_then(|n| i16::try_from(n).ok());
        let int = |n: Option<i64>| n.and_then(|n| i32::try_from(n).ok());
        let listens = rows
            .into_iter()
            .map(|r| Listen {
                id: r.id,
                at: r.timestamp,
                skipped: r.skipped,
                title: r.title,
                artists: artists.remove(&r.id).unwrap_or_default(),
                artist: r.artist,
                album: said(r.album),
                album_artist: said(r.album_filed_under),
                track_number: r.track_number,
                duration: r.duration.filter(|d| *d > 0),
                listened_ms: r.listened_ms,
                shuffle: r.is_shuffle,
                quality: AudioQuality {
                    format_type: r.format_type,
                    codec: r.codec,
                    bitrate: int(r.bitrate),
                    sample_rate: int(r.sample_rate),
                    bit_depth: small(r.bit_depth),
                    channels: small(r.channels),
                    container: r.container,
                    is_lossless: r.is_lossless,
                    dsd_multiplier: small(r.dsd_multiplier),
                    is_transcoded: r.is_transcoded,
                    transcode_reason: r.transcode_reason,
                    delivery_codec: r.delivery_codec,
                    delivery_bitrate: int(r.delivery_bitrate),
                    ..Default::default()
                },
                medium: r.medium,
                standard: r.quality_score,
                source: r.source_name,
                client: said(r.submission_client),
                service: said(r.service),
                player: said(r.media_player),
                chain_id: r.chain_id,
                variant_id: r.chain_variant_id,
                context: said(r.listening_context),
                company: said(r.company),
                genres: super::session_stats::parse_genres(r.genres),
                year: r.release_year,
                language: match r.language_source.as_deref() {
                    Some("default") => None,
                    _ => said(r.language),
                },
                isrc: said(r.isrc),
                mbid_recording: said(r.mbid_recording),
                mbid_release: said(r.mbid_release),
                mbid_release_group: said(r.mbid_release_group),
                mbid_work: said(r.mbid_work),
                session_id: r.session_id,
                scored: r.custom_version,
                custom: r.custom_score,
            })
            .collect();

        type SittingRow = (
            i64,
            i64,
            Option<i64>,
            Option<String>,
            Option<String>,
            Option<i64>,
            Option<String>,
            Option<i64>,
            Option<i64>,
        );
        let sittings: Vec<SittingRow> = sqlx::query_as(&crate::sql!(
            "SELECT id, started_at, ended_at, title, notes, total_duration, listening_context,
                    chain_id, updated_at
               FROM sessions WHERE user_id = ? AND track_count > 0"
        ))
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;
        let sittings = sittings
            .into_iter()
            .map(|s| Sitting {
                id: s.0,
                at: s.1,
                end: s.2.unwrap_or(s.1),
                title: said(s.3),
                notes: said(s.4),
                duration: s.5.unwrap_or(0),
                context: said(s.6),
                chain_id: s.7,
                updated_at: s.8.unwrap_or(0),
            })
            .collect();

        let key = |kind: &str, artist: &str, name: &str| match kind {
            "recording" => world::track_key(artist, name),
            "release" => world::album_key(artist, name),
            _ => world::artist_key(name),
        };
        let mut loves: Vec<Thing> = self
            .list_loves(user_id)
            .await?
            .into_iter()
            .map(|(e, at)| Thing {
                at,
                fields: serde_json::json!({
                    "key": key(&e.kind, &e.artist_name, &e.name), "kind": e.kind,
                    "name": e.name, "artist": e.artist_name, "at": at,
                }),
            })
            .collect();
        loves.reverse();
        let not_for_me = self
            .not_for_me(user_id)
            .await?
            .into_iter()
            .map(|n| Thing {
                at: n.marked_at,
                fields: serde_json::json!({
                    "key": key(&n.kind, &n.artist_name, &n.name), "kind": n.kind,
                    "name": n.name, "artist": n.artist_name, "at": n.marked_at,
                }),
            })
            .collect();
        type NoteRow = (
            i64,
            String,
            String,
            Option<i64>,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
        );
        let notes: Vec<NoteRow> = sqlx::query_as(&crate::sql!(
            "SELECT n.created_at, n.body_md, n.visibility, n.scrobble_id, n.period_key,
                    e.kind, e.name, e.artist_name
               FROM notes n LEFT JOIN entities e ON e.id = n.entity_id
              WHERE n.user_id = ? ORDER BY n.created_at, n.id"
        ))
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;
        let notes = notes
            .into_iter()
            .map(|n| {
                let about = n.5.as_deref().zip(n.6.as_deref());
                let k = about.map(|(k, name)| key(k, n.7.as_deref().unwrap_or(""), name));
                Thing {
                    at: n.0,
                    fields: serde_json::json!({
                        "at": n.0, "body": n.1, "visibility": n.2, "listen_id": n.3,
                        "period": n.4, "kind": n.5, "name": n.6, "artist": n.7, "key": k,
                    }),
                }
            })
            .collect();
        let gear: Vec<Thing> = self
            .get_equipment(user_id)
            .await?
            .into_iter()
            .map(|g| Thing {
                // Owned since it was bought, or since it was first heard.
                at: g.purchased_at.or(g.first_used).unwrap_or(0),
                fields: serde_json::json!({
                    "id": g.id, "name": g.name, "category": g.equipment_type, "brand": g.brand,
                    "model": g.model, "status": g.status, "notes": g.notes,
                    "purchased_at": g.purchased_at,
                }),
            })
            .collect();
        let shelf = self
            .list_physical(user_id, None)
            .await?
            .into_iter()
            .map(|p| Thing {
                at: p.added_at,
                fields: serde_json::json!({
                    "id": p.id, "kind": p.kind, "artist": p.artist, "title": p.title,
                    "year": p.year, "notes": p.notes, "acquired_as": p.acquired_as,
                    "purchased_at": p.purchased_at, "added_at": p.added_at,
                    "key": world::album_key(&p.artist, &p.title),
                }),
            })
            .collect();
        let crate_ = self
            .list_crate(user_id)
            .await?
            .into_iter()
            .map(|c| Thing {
                at: c.rec.created_at,
                fields: serde_json::json!({
                    "kind": c.rec.kind, "artist": c.rec.artist, "name": c.rec.name,
                    "reason": c.rec.reason, "status": c.rec.status, "at": c.rec.created_at,
                }),
            })
            .collect();

        let mut chains: HashMap<(i64, Option<i64>), Chain> = HashMap::new();
        let variants = self.list_variants(user_id).await?;
        for c in self.get_chains(user_id).await? {
            let Some(id) = c.id else { continue };
            let wired: Vec<Option<i64>> = c.components.iter().map(|x| x.equipment_id).collect();
            let base = Chain {
                id,
                name: c.name.clone(),
                variant: None,
                context: c.listening_context.as_str().to_string(),
                gear: wired.iter().flatten().copied().collect(),
            };
            for v in variants.iter().filter(|v| v.chain_id == id) {
                let mut path = wired.clone();
                for o in &v.overrides {
                    let at = usize::try_from(o.position).unwrap_or(usize::MAX);
                    if at < path.len() {
                        path[at] = o.equipment_id;
                    } else if at == path.len() {
                        path.push(o.equipment_id);
                    }
                }
                chains.insert(
                    (id, Some(v.id)),
                    Chain {
                        variant: (!v.auto).then(|| v.name.clone()),
                        gear: path.into_iter().flatten().collect(),
                        ..base.clone()
                    },
                );
            }
            chains.insert((id, None), base);
        }
        let scored: Vec<(String, String, String, i64)> = sqlx::query_as(&crate::sql!(
            "SELECT kind, key, version, item_updated FROM custom_scores WHERE user_id = ?"
        ))
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(World {
            zone: Some(zone),
            listens,
            sittings,
            loves,
            not_for_me,
            notes,
            gear,
            shelf,
            crate_,
            chains,
            scored: scored.into_iter().map(|(k, key, v, u)| ((k, key), (v, u))).collect(),
            ..Default::default()
        }
        .index())
    }

    /// The zone a member's days are counted in.
    pub async fn zone_of(&self, user_id: i64) -> chrono_tz::Tz {
        let p = self.get_preferences(user_id).await.ok();
        let name = p.as_ref().and_then(|p| p.get("timezone")).and_then(|v| v.as_str());
        crate::analytics::parse_tz(name.unwrap_or_default())
    }
}

/// Everything the worker does, over a real database: `db::tests` runs it on
/// SQLite and `db::pg_live` on Postgres.
#[cfg(test)]
pub(crate) async fn check(db: Database) {
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;

    use crate::luau::engine::Limits;
    use crate::luau::preview::{PreviewState, Previews};
    use crate::luau::worker::{tick, MAX_FAILURES};
    use crate::models::{AudioQuality, Play};

    let db = Arc::new(db);
    let uid = db.setup_admin("tester", None, "h").await.unwrap();
    // Debug builds of Luau are slow, and this is not what times them.
    let limits = Limits { score_time: Duration::from_millis(100), ..Limits::for_host() };
    let stop = Arc::new(AtomicBool::new(false));
    let listen = |n: u32, artist: &str, title: &str| {
        let mut p = Play::new(
            title.into(),
            artist.into(),
            (1_700_000_000 + n * 300) as _,
            format!("t-{n}"),
            "test".into(),
        );
        p.album = Some("Harbour".into());
        p.duration = Some(200);
        p
    };
    let flac = AudioQuality {
        codec: Some("flac".into()),
        is_lossless: Some(true),
        sample_rate: Some(44_100),
        ..Default::default()
    };
    let save = |p: Play, q: Option<AudioQuality>| {
        let db = db.clone();
        async move {
            let d = Default::default();
            db.save_scrobble(uid, &p, q.as_ref(), None, None, None, None, None, None, d)
                .await
                .unwrap()
        }
    };
    save(listen(0, "Low Water", "One"), Some(flac.clone())).await;
    save(listen(1, "Low Water", "Two"), None).await;
    save(listen(2, "Ilse Varga", "Three"), Some(flac.clone())).await;
    db.settle_sessions_now(uid).await.unwrap();
    let e = db.upsert_entity("recording", "One", "Low Water", None).await.unwrap();
    db.set_love(uid, e, true).await.unwrap();

    type Row = (String, Option<f64>, Option<String>, Option<String>);
    let scores = || async {
        let rows: Vec<Row> = sqlx::query_as(&crate::sql!(
            "SELECT title, custom_score, custom_badge, custom_version FROM scrobbles
              WHERE skipped = FALSE ORDER BY timestamp, id"
        ))
        .fetch_all(&db.pool)
        .await
        .unwrap();
        rows
    };
    let previews = Previews::default();
    let put = |source: &'static str| {
        let (db, previews) = (db.clone(), previews.clone());
        async move {
            let id = previews.start(db.clone(), uid, source.into()).id;
            loop {
                let p = previews.get(uid, &id).unwrap();
                match p.state {
                    PreviewState::Queued | PreviewState::Running => {
                        tokio::time::sleep(Duration::from_millis(20)).await
                    }
                    PreviewState::Ready => {
                        let r = p.result.unwrap();
                        db.save_user_script(uid, &p.source, &p.version, r.drifting, p.scores)
                            .await
                            .unwrap();
                        return r;
                    }
                    _ => panic!("{:?}", p.result),
                }
            }
        }
    };

    // A script that fails on one listen says which, and is not usable.
    let bad = "return { score_listen = function(l)
        if l.title == 'Two' then error('no') end
        return 1 end }";
    let bad = previews.start(db.clone(), uid, bad.into());
    loop {
        let p = previews.get(uid, &bad.id).unwrap();
        if p.state == PreviewState::Failed {
            let r = p.result.unwrap();
            assert_eq!((r.failed, r.listens, r.failures[0].line), (1, 3, Some(2)), "{r:?}");
            assert!(r.failures[0].item.contains("Two"));
            break;
        }
        assert!(matches!(p.state, PreviewState::Queued | PreviewState::Running), "{:?}", p.result);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // The starter is the standard score.
    let r = put(crate::server::scoring::STARTER).await;
    assert_eq!((r.movers.len(), r.standard == r.custom, r.custom_unscored), (0, true, 1));
    assert!(!r.drifting);

    let r = put(
        "local M = {}
         function M.prepare(ctx)
           local t = {}
           for _, l in ctx.now.loves{ kind = 'recording' } do t[l.key] = true end
           return t
         end
         function M.score_listen(l, loved)
           if l.title == 'Bad' then error('cannot') end
           if loved[l.track.key] then return { score = 42, badge = 'Loved' } end
           return l.standard_score and l.standard_score - 10
         end
         function M.score_session(s) return { score = s.average + 1, reason = s.plays .. ' plays' } end
         function M.score_album(a) return a.plays end
         function M.score_artist(a) return a.plays * 10 end
         return M",
    )
    .await;
    assert!(r.drifting, "it read ctx.now");
    assert_eq!((r.listens, r.sessions, r.albums, r.artists), (3, 1, 2, 2));
    assert_eq!((r.movers[0].title.as_str(), r.movers.len()), ("One", 2));
    // Nobody allowed it yet, so nothing runs.
    tick(&db, limits, &stop).await.unwrap();
    assert!(scores().await.iter().all(|s| s.3.is_none()));
    db.set_scripting_allowed(uid, true).await.unwrap();
    tick(&db, limits, &stop).await.unwrap();
    let got: Vec<_> = scores().await.into_iter().map(|s| (s.1, s.2, s.3.is_some())).collect();
    assert_eq!(
        got,
        [(Some(42.0), Some("Loved".into()), true), (None, None, true), (Some(90.0), None, true)]
    );
    let sitting = &db.list_sessions(uid, 10, 0).await.unwrap()[0];
    assert_eq!((sitting.avg_quality_score, sitting.custom_score), (Some(66.0), Some(67.0)));
    assert_eq!(sitting.custom_reason.as_deref(), Some("3 plays"));
    let key = world::artist_key("low water");
    assert_eq!(db.custom_score(uid, "artist", &key).await.unwrap().unwrap().score, Some(20.0));
    let row = db.user_script(uid).await.unwrap().unwrap();
    assert!(!db.script_has_work(&row).await.unwrap(), "nothing is left to do");

    // A new listen it fails on gets the standard score, and the failure shows.
    save(listen(3, "Low Water", "Bad"), Some(flac.clone())).await;
    let row = db.user_script(uid).await.unwrap().unwrap();
    assert!(db.script_has_work(&row).await.unwrap());
    tick(&db, limits, &stop).await.unwrap();
    let last = scores().await.pop().unwrap();
    assert_eq!(last.1, Some(100.0));
    assert!(last.3.unwrap().ends_with('!'));
    let row = db.user_script(uid).await.unwrap().unwrap();
    assert!(row.last_error.as_deref().unwrap().contains("“Bad” by Low Water: line"), "{row:?}");
    assert_eq!(db.custom_score(uid, "artist", &key).await.unwrap().unwrap().score, Some(30.0));

    // A night: everything again under a new tag, and what fails keeps its score.
    let before = row.tag();
    db.begin_script_night(uid, "2026-01-01").await.unwrap();
    tick(&db, limits, &stop).await.unwrap();
    let row = db.user_script(uid).await.unwrap().unwrap();
    assert_ne!(row.tag(), before);
    assert_eq!(row.done.as_deref(), Some(&*row.tag()));
    assert!(scores().await.iter().all(|s| s.3.as_deref().unwrap().starts_with(&row.tag())));
    assert_eq!(scores().await.pop().unwrap().1, Some(100.0));

    // Failing on and on pauses it, and the standard score is back.
    sqlx::query(&crate::sql!("UPDATE user_scripts SET failures = ?"))
        .bind(MAX_FAILURES - 1)
        .execute(&db.pool)
        .await
        .unwrap();
    save(listen(4, "Low Water", "Bad"), Some(flac)).await;
    tick(&db, limits, &stop).await.unwrap();
    assert_eq!(db.user_script(uid).await.unwrap().unwrap().status, "paused");
    assert!(scores().await.iter().all(|s| s.3.is_none()));
    let sitting = &db.list_sessions(uid, 10, 0).await.unwrap()[0];
    assert_eq!((sitting.avg_quality_score, sitting.custom_score), (Some(100.0), None));

    // Applied again it runs again; disallowed, it is out of use; removed, gone.
    put("return { score_listen = function() return 7 end }").await;
    tick(&db, limits, &stop).await.unwrap();
    assert!(scores().await.iter().all(|s| s.1 == Some(7.0)));
    db.set_scripting_allowed(uid, false).await.unwrap();
    tick(&db, limits, &stop).await.unwrap();
    assert!(scores().await.iter().all(|s| s.3.is_none()));
    db.set_scripting_allowed(uid, true).await.unwrap();
    tick(&db, limits, &stop).await.unwrap();
    assert!(scores().await.iter().all(|s| s.1 == Some(7.0)));
    assert!(db.delete_user_script(uid).await.unwrap());
    assert!(scores().await.iter().all(|s| s.3.is_none()));
    assert!(db.user_script(uid).await.unwrap().is_none());
}
