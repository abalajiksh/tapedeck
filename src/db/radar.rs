//! The radar's storage (#189): what MusicBrainz said, once per artist for the
//! whole instance; whom each person has watched; and what they put away.

use super::*;
use crate::radar::{Event, Prefs, Queued, Release, Tracked};

/// An artist on somebody's radar, with what is known about them.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct RadarArtistRow {
    pub mbid: String,
    pub name: String,
    pub why: String,
    pub checked_at: Option<i64>,
    pub releases: Option<String>,
    pub events: Option<String>,
}

/// Something put away.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct RadarItemRow {
    pub mbid: String,
    /// `dismissed` or `snoozed`.
    pub state: String,
    /// A snoozed one comes back on this day, `YYYY-MM-DD`.
    pub until: Option<String>,
}

impl Database {
    pub async fn radar_prefs(&self, user_id: i64) -> Result<Prefs, sqlx::Error> {
        let row: Option<(String,)> =
            sqlx::query_as(&crate::sql!("SELECT prefs FROM radar_prefs WHERE user_id = ?"))
                .bind(user_id)
                .fetch_optional(&self.pool)
                .await?;
        Ok(row.and_then(|(p,)| serde_json::from_str(&p).ok()).unwrap_or_default())
    }

    /// Saved, and due to be worked out afresh.
    pub async fn set_radar_prefs(&self, user_id: i64, prefs: &Prefs) -> Result<(), sqlx::Error> {
        sqlx::query(&crate::sql!(
            "INSERT INTO radar_prefs (user_id, prefs, tracked_at) VALUES (?, ?, 0)
             ON CONFLICT (user_id) DO UPDATE SET prefs = excluded.prefs, tracked_at = 0"
        ))
        .bind(user_id)
        .bind(serde_json::to_string(prefs).unwrap_or_else(|_| "{}".into()))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// People whose watched artists were last worked out before `before`.
    pub async fn radar_stale_users(&self, before: i64) -> Result<Vec<i64>, sqlx::Error> {
        sqlx::query_scalar(&crate::sql!(
            "SELECT user_id FROM radar_prefs WHERE tracked_at < ? ORDER BY tracked_at, user_id"
        ))
        .bind(before)
        .fetch_all(&self.pool)
        .await
    }

    pub async fn set_radar_tracked(
        &self,
        user_id: i64,
        tracked: &[Tracked],
    ) -> Result<(), sqlx::Error> {
        let mut tx = super::begin_write(&self.pool).await?;
        sqlx::query(&crate::sql!("DELETE FROM radar_tracked WHERE user_id = ?"))
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        for t in tracked {
            sqlx::query(&crate::sql!(
                "INSERT INTO radar_tracked (user_id, artist_mbid, name, why) VALUES (?, ?, ?, ?)"
            ))
            .bind(user_id)
            .bind(&t.mbid)
            .bind(&t.name)
            .bind(&t.why)
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query(&crate::sql!("UPDATE radar_prefs SET tracked_at = ? WHERE user_id = ?"))
            .bind(Self::now_secs())
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        // What was kept about an artist nobody watches any more.
        sqlx::query(&crate::sql!(
            "DELETE FROM radar_artists
              WHERE mbid NOT IN (SELECT artist_mbid FROM radar_tracked)"
        ))
        .execute(&mut *tx)
        .await?;
        tx.commit().await
    }

    pub async fn radar_artists(&self, user_id: i64) -> Result<Vec<RadarArtistRow>, sqlx::Error> {
        sqlx::query_as(&crate::sql!(
            "SELECT t.artist_mbid AS mbid, t.name, t.why, a.checked_at, a.releases, a.events
               FROM radar_tracked t LEFT JOIN radar_artists a ON a.mbid = t.artist_mbid
              WHERE t.user_id = ? ORDER BY LOWER(t.name), t.artist_mbid"
        ))
        .bind(user_id)
        .fetch_all(&self.pool)
        .await
    }

    /// Every watched artist, once.
    pub async fn radar_queue(&self) -> Result<Vec<Queued>, sqlx::Error> {
        sqlx::query_as(&crate::sql!(
            "SELECT t.artist_mbid AS mbid, MAX(t.name) AS name,
                    CAST(MAX(CASE WHEN t.why = 'followed' THEN 1 ELSE 0 END) AS BIGINT) AS followed,
                    MAX(a.checked_at) AS checked_at, MAX(a.tried_at) AS tried_at
               FROM radar_tracked t LEFT JOIN radar_artists a ON a.mbid = t.artist_mbid
              GROUP BY t.artist_mbid ORDER BY t.artist_mbid"
        ))
        .fetch_all(&self.pool)
        .await
    }

    pub async fn radar_tried(&self, mbid: &str, name: &str, at: i64) -> Result<(), sqlx::Error> {
        sqlx::query(&crate::sql!(
            "INSERT INTO radar_artists (mbid, name, tried_at) VALUES (?, ?, ?)
             ON CONFLICT (mbid) DO UPDATE SET name = excluded.name, tried_at = excluded.tried_at"
        ))
        .bind(mbid)
        .bind(name)
        .bind(at)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Ask about this artist again at the next chance.
    pub async fn radar_due(&self, mbid: &str) -> Result<(), sqlx::Error> {
        sqlx::query(&crate::sql!(
            "UPDATE radar_artists SET checked_at = NULL, tried_at = NULL WHERE mbid = ?"
        ))
        .bind(mbid)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn radar_known(
        &self,
        mbid: &str,
    ) -> Result<Option<(Vec<Release>, Vec<Event>)>, sqlx::Error> {
        let row: Option<(Option<String>, Option<String>)> = sqlx::query_as(&crate::sql!(
            "SELECT releases, events FROM radar_artists WHERE mbid = ?"
        ))
        .bind(mbid)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|(r, e)| (listed(r.as_deref()), listed(e.as_deref()))))
    }

    pub async fn radar_keep(
        &self,
        mbid: &str,
        releases: &[Release],
        events: &[Event],
        at: i64,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(&crate::sql!(
            "UPDATE radar_artists SET releases = ?, events = ?, checked_at = ? WHERE mbid = ?"
        ))
        .bind(serde_json::to_string(releases).unwrap_or_else(|_| "[]".into()))
        .bind(serde_json::to_string(events).unwrap_or_else(|_| "[]".into()))
        .bind(at)
        .bind(mbid)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn radar_items(&self, user_id: i64) -> Result<Vec<RadarItemRow>, sqlx::Error> {
        sqlx::query_as(&crate::sql!("SELECT mbid, state, until FROM radar_items WHERE user_id = ?"))
            .bind(user_id)
            .fetch_all(&self.pool)
            .await
    }

    /// Put something away, or with no state bring it back.
    pub async fn set_radar_item(
        &self,
        user_id: i64,
        mbid: &str,
        state: Option<(&str, Option<&str>)>,
    ) -> Result<(), sqlx::Error> {
        let Some((state, until)) = state else {
            sqlx::query(&crate::sql!("DELETE FROM radar_items WHERE user_id = ? AND mbid = ?"))
                .bind(user_id)
                .bind(mbid)
                .execute(&self.pool)
                .await?;
            return Ok(());
        };
        sqlx::query(&crate::sql!(
            "INSERT INTO radar_items (user_id, mbid, state, until, acted_at)
             VALUES (?, ?, ?, ?, ?)
             ON CONFLICT (user_id, mbid) DO UPDATE SET
                state = excluded.state, until = excluded.until, acted_at = excluded.acted_at"
        ))
        .bind(user_id)
        .bind(mbid)
        .bind(state)
        .bind(until)
        .bind(Self::now_secs())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    // ── Whom to watch ──

    pub async fn most_played_artists(
        &self,
        user_id: i64,
        since: i64,
        min_plays: i64,
        limit: i64,
    ) -> Result<Vec<String>, sqlx::Error> {
        let rows: Vec<(String, i64)> = sqlx::query_as(&crate::sql!(
            "SELECT MAX(sa.name), COUNT(*) AS plays
               FROM scrobbles s JOIN scrobble_artists sa ON sa.scrobble_id = s.id
              WHERE s.user_id = ? AND s.skipped = FALSE AND s.timestamp >= ?
              GROUP BY sa.artist_key HAVING COUNT(*) >= ?
              ORDER BY plays DESC, sa.artist_key LIMIT ?"
        ))
        .bind(user_id)
        .bind(since)
        .bind(min_plays)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(|(n, _)| n).collect())
    }

    pub async fn loved_artist_names(&self, user_id: i64) -> Result<Vec<String>, sqlx::Error> {
        sqlx::query_scalar(&crate::sql!(
            "SELECT e.name FROM loves l JOIN entities e ON e.id = l.entity_id
              WHERE l.user_id = ? AND e.kind = 'artist' ORDER BY l.created_at DESC, l.id DESC"
        ))
        .bind(user_id)
        .fetch_all(&self.pool)
        .await
    }

    pub async fn shelf_artist_names(&self, user_id: i64) -> Result<Vec<String>, sqlx::Error> {
        sqlx::query_scalar(&crate::sql!(
            "SELECT MAX(artist) FROM physical_releases WHERE user_id = ?
              GROUP BY LOWER(TRIM(artist)) ORDER BY COUNT(*) DESC, MAX(artist), LOWER(TRIM(artist))"
        ))
        .bind(user_id)
        .fetch_all(&self.pool)
        .await
    }

    // ── What they have already ──

    /// `(artist, album, title, release group)` of what was heard since `since`.
    /// A record that came out after it can only have been heard after it.
    #[allow(clippy::type_complexity)]
    pub async fn heard_since(
        &self,
        user_id: i64,
        since: i64,
    ) -> Result<Vec<(String, Option<String>, String, Option<String>)>, sqlx::Error> {
        sqlx::query_as(&crate::sql!(
            "SELECT DISTINCT COALESCE(album_filed_under, artist), album, title, mbid_release_group
               FROM scrobbles WHERE user_id = ? AND skipped = FALSE AND timestamp >= ?"
        ))
        .bind(user_id)
        .bind(since)
        .fetch_all(&self.pool)
        .await
    }

    pub async fn shelf_titles(&self, user_id: i64) -> Result<Vec<(String, String)>, sqlx::Error> {
        sqlx::query_as(&crate::sql!(
            "SELECT DISTINCT artist, title FROM physical_releases WHERE user_id = ?"
        ))
        .bind(user_id)
        .fetch_all(&self.pool)
        .await
    }
}

/// A stored list; one this version can't read is asked for again in a week.
pub fn listed<T: serde::de::DeserializeOwned>(doc: Option<&str>) -> Vec<T> {
    doc.and_then(|d| serde_json::from_str(d).ok()).unwrap_or_default()
}
