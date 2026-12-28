//! Recording feedback (#153): love, clear, hate.
//!
//! A score of **1 is a love** and lives in `loves`, so a love from a
//! ListenBrainz client, from the deck and from a heart in History are one
//! thing. **-1 is a hate**: stored in `recording_feedback` and, by decision,
//! nothing else — no ranking, no hiding, no forwarding. **0 clears** both.
//!
//! Feedback can name a recording Tapedeck cannot yet tie to an entity: a
//! ListenBrainz client sends only a recording MBID, and the track may never
//! have been listened to here, or not enriched yet. Such feedback is kept
//! with its MBID and tied up by [`Database::reconcile_feedback`] once a
//! listen carries that recording. An MSID never resolves — ListenBrainz
//! assigns those to listens it received, and Tapedeck has no equivalent — but
//! it is stored rather than refused, so the client's request still succeeds.
//!
//! Since #171 an **album** can be marked "not for me" too: the same row,
//! with `entity_id` naming a release entity and no recording MBID ever. A
//! love of the album clears it the way it clears a track's. Since #184 an
//! **artist** can as well, on the same terms.

use super::Database;

/// What applying a score did.
#[derive(Debug, Default, PartialEq)]
pub struct Applied {
    /// The recording it attached to, when one could be found or made.
    pub entity_id: Option<i64>,
    /// The love now stands (`Some(true)`) or was withdrawn (`Some(false)`):
    /// what to mirror outward. `None` when the love did not change.
    pub love_changed: Option<bool>,
    /// Kept against its MBID or MSID until a listen names the recording.
    pub pending: bool,
}

/// A track, album or artist marked "not for me".
#[derive(Debug, Clone, sqlx::FromRow, serde::Serialize, utoipa::ToSchema)]
pub struct NotForMe {
    /// The entity: open it, or take the mark back, by this id.
    pub id: i64,
    /// `recording`, `release` or `artist`.
    pub kind: String,
    pub name: String,
    pub artist_name: String,
    /// Unix seconds.
    pub marked_at: i64,
}

impl Database {
    /// The recording entity a recording MBID names for this user: an entity
    /// already holding the MBID, else one made from the newest listen that
    /// carries it. `None` when nothing here names it yet.
    pub async fn recording_entity_for_mbid(
        &self,
        user_id: i64,
        mbid: &str,
    ) -> Result<Option<i64>, sqlx::Error> {
        let mbid = mbid.trim().to_lowercase();
        let known: Option<(i64,)> = sqlx::query_as(&crate::sql!(
            "SELECT id FROM entities WHERE kind = 'recording' AND LOWER(mbid) = ? ORDER BY id LIMIT 1"
        ))
        .bind(&mbid)
        .fetch_optional(&self.pool)
        .await?;
        if let Some((id,)) = known {
            return Ok(Some(id));
        }
        let listen: Option<(String, String)> = sqlx::query_as(&crate::sql!(
            "SELECT title, artist FROM scrobbles
              WHERE user_id = ? AND LOWER(mbid_recording) = ?
              ORDER BY timestamp DESC, id DESC LIMIT 1"
        ))
        .bind(user_id)
        .bind(&mbid)
        .fetch_optional(&self.pool)
        .await?;
        match listen {
            Some((title, artist)) => {
                Ok(Some(self.upsert_entity("recording", &title, &artist, Some(&mbid)).await?))
            }
            None => Ok(None),
        }
    }

    /// Store a score of 1, 0 or -1 for a recording, replacing whatever this
    /// user said about it before. `entity_id` when the recording is known;
    /// otherwise its MBID (resolved here if a listen names it) or MSID.
    pub async fn apply_feedback(
        &self,
        user_id: i64,
        entity_id: Option<i64>,
        mbid: Option<&str>,
        msid: Option<&str>,
        score: i8,
        source: &str,
    ) -> Result<Applied, sqlx::Error> {
        let mbid = mbid.map(|m| m.trim().to_lowercase()).filter(|m| !m.is_empty());
        let msid = msid.map(|m| m.trim().to_lowercase()).filter(|m| !m.is_empty());
        let entity_id = match (entity_id, mbid.as_deref()) {
            (Some(id), _) => Some(id),
            (None, Some(m)) => self.recording_entity_for_mbid(user_id, m).await?,
            (None, None) => None,
        };

        // One standing answer per recording: whatever was said before goes.
        sqlx::query(&crate::sql!(
            "DELETE FROM recording_feedback
              WHERE user_id = ? AND (entity_id = ? OR recording_mbid = ? OR recording_msid = ?)"
        ))
        .bind(user_id)
        .bind(entity_id)
        .bind(mbid.as_deref())
        .bind(msid.as_deref())
        .execute(&self.pool)
        .await?;

        let was_loved = match entity_id {
            Some(id) => self.is_loved(user_id, id).await?,
            None => false,
        };
        let mut out = Applied { entity_id, ..Default::default() };
        match (score, entity_id) {
            (1, Some(id)) => {
                self.set_love(user_id, id, true).await?;
                if !was_loved {
                    out.love_changed = Some(true);
                }
            }
            (0 | -1, Some(id)) if was_loved => {
                self.set_love(user_id, id, false).await?;
                out.love_changed = Some(false);
            }
            _ => {}
        }
        // A hate is always a row; a love only while it has nothing to attach to.
        if score == -1 || (score == 1 && entity_id.is_none()) {
            out.pending = entity_id.is_none();
            sqlx::query(&crate::sql!(
                "INSERT INTO recording_feedback
                    (user_id, score, recording_mbid, recording_msid, entity_id, source, created_at)
                 VALUES (?, ?, ?, ?, ?, ?, ?)"
            ))
            .bind(user_id)
            .bind(score as i64)
            .bind(mbid.as_deref())
            .bind(msid.as_deref())
            .bind(entity_id)
            .bind(source)
            .bind(Self::now_secs())
            .execute(&self.pool)
            .await?;
        }
        Ok(out)
    }

    /// Every track, album and artist this user marked "not for me", newest first
    /// (#171). Only marks tied to an entity: one a ListenBrainz client sent
    /// for a recording never listened to here has nothing to show yet.
    pub async fn not_for_me(&self, user_id: i64) -> Result<Vec<NotForMe>, sqlx::Error> {
        sqlx::query_as(&crate::sql!(
            "SELECT e.id, e.kind, e.name, e.artist_name, MAX(f.created_at) AS marked_at
               FROM recording_feedback f JOIN entities e ON e.id = f.entity_id
              WHERE f.user_id = ? AND f.score = -1
              GROUP BY e.id, e.kind, e.name, e.artist_name
              ORDER BY marked_at DESC, e.id DESC"
        ))
        .bind(user_id)
        .fetch_all(&self.pool)
        .await
    }

    /// 1 loved, -1 hated, 0 neither.
    pub async fn feedback_score(&self, user_id: i64, entity_id: i64) -> Result<i8, sqlx::Error> {
        if self.is_loved(user_id, entity_id).await? {
            return Ok(1);
        }
        // `i32`: a bare `1` is INT4 on Postgres, and sqlx will not widen it.
        let hated: Option<(i32,)> = sqlx::query_as(&crate::sql!(
            "SELECT 1 FROM recording_feedback WHERE user_id = ? AND entity_id = ? AND score = -1"
        ))
        .bind(user_id)
        .bind(entity_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(if hated.is_some() { -1 } else { 0 })
    }

    /// Tie up feedback that could not be placed when it was given, as listens
    /// get enriched. Two directions:
    /// * an MBID with no entity yet: once a listen carries that recording,
    ///   the entity is made from it — a love moves to `loves`, a hate keeps
    ///   its row with the entity filled in;
    /// * an entity with no MBID yet (feedback from the deck, which knows only
    ///   names): once a listen of it has a recording MBID, the row and the
    ///   entity both get it, so the feedback names the recording outright.
    ///
    /// At most 25 rows a call, each retried at most hourly: there is no index
    /// on `mbid_recording`, and these are rare enough not to earn one.
    /// Returns the loves it placed, as `(user_id, entity_id)`, to mirror out.
    pub async fn reconcile_feedback(&self) -> Result<Vec<(i64, i64)>, sqlx::Error> {
        let now = Self::now_secs();
        let due = now - 3_600;
        type Row = (i64, i64, i64, Option<String>, Option<i64>);
        let rows: Vec<Row> = sqlx::query_as(&crate::sql!(
            "SELECT id, user_id, score, recording_mbid, entity_id FROM recording_feedback
              WHERE ((entity_id IS NULL AND recording_mbid IS NOT NULL)
                     OR (entity_id IS NOT NULL AND recording_mbid IS NULL
                         -- An album marked not-for-me (#171) has no
                         -- recording MBID to find, and must not be given one.
                         AND entity_id IN (SELECT id FROM entities WHERE kind = 'recording')))
                AND (checked_at IS NULL OR checked_at < ?)
              ORDER BY id LIMIT 25"
        ))
        .bind(due)
        .fetch_all(&self.pool)
        .await?;

        let mut loved = Vec::new();
        for (id, user_id, score, mbid, entity_id) in rows {
            match (mbid, entity_id) {
                (Some(mbid), None) => {
                    if let Some(entity) = self.recording_entity_for_mbid(user_id, &mbid).await? {
                        if score == 1 {
                            if !self.is_loved(user_id, entity).await? {
                                self.set_love(user_id, entity, true).await?;
                                loved.push((user_id, entity));
                            }
                            sqlx::query(&crate::sql!(
                                "DELETE FROM recording_feedback WHERE id = ?"
                            ))
                            .bind(id)
                            .execute(&self.pool)
                            .await?;
                        } else {
                            sqlx::query(&crate::sql!(
                                "UPDATE recording_feedback SET entity_id = ? WHERE id = ?"
                            ))
                            .bind(entity)
                            .bind(id)
                            .execute(&self.pool)
                            .await?;
                        }
                        continue;
                    }
                }
                (None, Some(entity)) => {
                    let found = self.recording_mbid_of_entity(user_id, entity).await?;
                    if let Some(m) = found {
                        sqlx::query(&crate::sql!(
                            "UPDATE recording_feedback SET recording_mbid = ? WHERE id = ?"
                        ))
                        .bind(&m)
                        .bind(id)
                        .execute(&self.pool)
                        .await?;
                        continue;
                    }
                }
                _ => {}
            }
            sqlx::query(&crate::sql!("UPDATE recording_feedback SET checked_at = ? WHERE id = ?"))
                .bind(now)
                .bind(id)
                .execute(&self.pool)
                .await?;
        }
        Ok(loved)
    }

    /// The recording MBID an entity names: its own, else one a listen of it
    /// carries — which is then written to the entity too (filled, never
    /// overwritten).
    async fn recording_mbid_of_entity(
        &self,
        user_id: i64,
        entity_id: i64,
    ) -> Result<Option<String>, sqlx::Error> {
        let Some(e) = self.get_entity(entity_id).await? else { return Ok(None) };
        if let Some(m) = e.mbid.filter(|m| !m.trim().is_empty()) {
            return Ok(Some(m));
        }
        let hit: Option<(String,)> = sqlx::query_as(&crate::sql!(
            "SELECT mbid_recording FROM scrobbles
              WHERE user_id = ? AND artist = ? AND LOWER(title) = LOWER(?)
                AND mbid_recording IS NOT NULL AND mbid_recording != ''
              ORDER BY timestamp DESC, id DESC LIMIT 1"
        ))
        .bind(user_id)
        .bind(&e.artist_name)
        .bind(&e.name)
        .fetch_optional(&self.pool)
        .await?;
        let Some((m,)) = hit else { return Ok(None) };
        sqlx::query(&crate::sql!(
            "UPDATE entities SET mbid = ? WHERE id = ? AND (mbid IS NULL OR mbid = '')"
        ))
        .bind(&m)
        .bind(entity_id)
        .execute(&self.pool)
        .await?;
        Ok(Some(m))
    }
}
