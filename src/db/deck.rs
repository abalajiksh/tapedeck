//! A chain picked for the track on the deck (#153).
//!
//! The listen usually does not exist yet when somebody re-tags what is
//! playing: it is saved when the track ends, or when the source decides it
//! counts. So the choice is kept here, one per person, and the engine
//! applies it to the listen once it lands — then drops it, or drops it
//! unused once the track is long over.

use super::Database;

/// A re-tag waiting for its listen.
pub struct DeckRetag<'a> {
    pub artist: &'a str,
    pub title: &'a str,
    pub chain_id: i64,
    pub chain_variant_id: Option<i64>,
    /// When the track started, near enough: listens from before it are not it.
    pub since: i64,
    /// When to give up waiting.
    pub expires_at: i64,
}

impl Database {
    /// Keep (or replace) this person's re-tag of what is playing, and apply
    /// it straight away if the listen is already saved.
    pub async fn set_deck_retag(
        &self,
        user_id: i64,
        r: &DeckRetag<'_>,
    ) -> Result<u64, sqlx::Error> {
        sqlx::query(&crate::sql!(
            "INSERT INTO deck_retags (user_id, artist, title, chain_id, chain_variant_id, since, expires_at)
             VALUES (?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT(user_id) DO UPDATE SET
                artist = excluded.artist, title = excluded.title, chain_id = excluded.chain_id,
                chain_variant_id = excluded.chain_variant_id, since = excluded.since,
                expires_at = excluded.expires_at"
        ))
        .bind(user_id)
        .bind(r.artist)
        .bind(r.title)
        .bind(r.chain_id)
        .bind(r.chain_variant_id)
        .bind(r.since)
        .bind(r.expires_at)
        .execute(&self.pool)
        .await?;
        self.apply_deck_retags_for(Some(user_id)).await
    }

    /// Apply every waiting re-tag whose listen has landed, and drop the
    /// expired ones. Returns how many listens changed chain.
    pub async fn apply_deck_retags(&self) -> Result<u64, sqlx::Error> {
        self.apply_deck_retags_for(None).await
    }

    async fn apply_deck_retags_for(&self, only: Option<i64>) -> Result<u64, sqlx::Error> {
        let now = Self::now_secs();
        type Row = (i64, String, String, i64, Option<i64>, i64, i64);
        // Two statements rather than `? IS NULL OR user_id = ?`: Postgres cannot
        // type a parameter that appears only beside IS NULL.
        let rows: Vec<Row> = match only {
            Some(uid) => {
                sqlx::query_as(&crate::sql!(
                    "SELECT user_id, artist, title, chain_id, chain_variant_id, since, expires_at
                       FROM deck_retags WHERE user_id = ?"
                ))
                .bind(uid)
                .fetch_all(&self.pool)
                .await?
            }
            None => {
                sqlx::query_as(&crate::sql!(
                    "SELECT user_id, artist, title, chain_id, chain_variant_id, since, expires_at
                       FROM deck_retags"
                ))
                .fetch_all(&self.pool)
                .await?
            }
        };
        let mut changed = 0;
        for (user_id, artist, title, chain, variant, since, expires_at) in rows {
            // `(user_id, timestamp)` is indexed, and the window is one track
            // long, so this reads a handful of rows. The artist is matched as
            // stored or as the source sent it, since credit normalisation may
            // have changed it on the way in.
            let ids: Vec<(i64,)> = sqlx::query_as(&crate::sql!(
                "SELECT id FROM scrobbles
                  WHERE user_id = ? AND timestamp >= ? AND timestamp <= ?
                    AND (LOWER(title) = LOWER(?) OR LOWER(sent_title) = LOWER(?))
                    AND (LOWER(artist) = LOWER(?) OR LOWER(artist_display) = LOWER(?)
                         OR LOWER(sent_artist) = LOWER(?))"
            ))
            .bind(user_id)
            .bind(since)
            .bind(expires_at)
            .bind(&title)
            .bind(&title)
            .bind(&artist)
            .bind(&artist)
            .bind(&artist)
            .fetch_all(&self.pool)
            .await?;
            let ids: Vec<i64> = ids.into_iter().map(|(id,)| id).collect();
            if !ids.is_empty() {
                changed +=
                    self.bulk_set_scrobble_chain(user_id, &ids, Some(chain), variant).await?;
            }
            if !ids.is_empty() || expires_at < now {
                sqlx::query(&crate::sql!(
                    "DELETE FROM deck_retags WHERE user_id = ? AND since = ?"
                ))
                .bind(user_id)
                .bind(since)
                .execute(&self.pool)
                .await?;
            }
        }
        Ok(changed)
    }

    /// The `n` most recent listens, newest first: what "delete my last N"
    /// would remove. Skips are not listens and are not offered.
    pub async fn latest_listens(
        &self,
        user_id: i64,
        n: i64,
    ) -> Result<Vec<(i64, String, String, Option<String>, i64)>, sqlx::Error> {
        sqlx::query_as(&crate::sql!(
            "SELECT id, title, artist, album, timestamp FROM scrobbles
              WHERE user_id = ? AND skipped = FALSE
              ORDER BY timestamp DESC, id DESC LIMIT ?"
        ))
        .bind(user_id)
        .bind(n)
        .fetch_all(&self.pool)
        .await
    }
}
