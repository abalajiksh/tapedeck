//! The Artist Map's per-user cache (#160): where each artist sits, and who
//! is similar to whom. Written whole by the background pass in
//! `crate::artist_map_worker`, read by the map and the artist page.

use super::Database;
use crate::artist_map::{HistoryArtist, Link, Placed};

/// One artist on the map, as stored.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct MapNodeRow {
    pub artist_key: String,
    pub name: String,
    pub plays: i64,
    pub x: f64,
    pub y: f64,
}

/// One similarity link, as stored.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct SimilarRow {
    pub artist_key: String,
    pub other_key: String,
    pub other_name: String,
    pub in_history: bool,
    pub score: f64,
    /// JSON array of genre names.
    pub shared: String,
    pub x: f64,
    pub y: f64,
}

/// What the last pass found, for the page to explain an empty map.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct MapState {
    pub fingerprint: String,
    pub computed_at: i64,
    /// Artists in the history.
    pub artists: i64,
    /// Of those, placed on the map.
    pub placed: i64,
}

impl Database {
    /// Every artist in the history with their counted plays, and the tags on
    /// those listens. Artists are counted over `scrobble_artists`, so everyone
    /// credited is someone; skips never count.
    pub async fn artist_map_history(
        &self,
        user_id: i64,
    ) -> Result<Vec<HistoryArtist>, sqlx::Error> {
        let totals: Vec<(String, String, i64)> = sqlx::query_as(&crate::sql!(
            "SELECT sa.artist_key, MAX(sa.name), COUNT(*)
               FROM scrobbles s JOIN scrobble_artists sa ON sa.scrobble_id = s.id
              WHERE s.user_id = ? AND s.skipped = FALSE
              GROUP BY sa.artist_key"
        ))
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;
        let tags: Vec<(String, String, i64)> = sqlx::query_as(&crate::sql!(
            "SELECT sa.artist_key, MAX(g.value), COUNT(*)
               FROM scrobbles s JOIN scrobble_artists sa ON sa.scrobble_id = s.id,
                    json_each(s.genres) g
              WHERE s.user_id = ? AND s.skipped = FALSE AND s.genres IS NOT NULL
              GROUP BY sa.artist_key, LOWER(g.value)"
        ))
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;
        let mut by_key: std::collections::HashMap<String, Vec<(String, i64)>> = Default::default();
        for (k, tag, plays) in tags {
            by_key.entry(k).or_default().push((tag, plays));
        }
        Ok(totals
            .into_iter()
            .map(|(key, name, plays)| HistoryArtist {
                tags: by_key.remove(&key).unwrap_or_default(),
                key,
                name,
                plays,
            })
            .collect())
    }

    /// Seconds heard and the first listen, per artist key.
    pub async fn artist_times(&self, user_id: i64) -> Result<Vec<(String, i64, i64)>, sqlx::Error> {
        sqlx::query_as(&crate::sql!(
            "SELECT sa.artist_key, CAST(COALESCE(SUM(s.duration), 0) AS BIGINT), MIN(s.timestamp)
               FROM scrobbles s JOIN scrobble_artists sa ON sa.scrobble_id = s.id
              WHERE s.user_id = ? AND s.skipped = FALSE
              GROUP BY sa.artist_key"
        ))
        .bind(user_id)
        .fetch_all(&self.pool)
        .await
    }

    /// What the map was computed from: counted listens, tagged listens, and
    /// the newest listen. A change in any of them is a reason to recompute.
    pub async fn artist_map_fingerprint(&self, user_id: i64) -> Result<String, sqlx::Error> {
        let (n, tagged, newest): (i64, i64, Option<i64>) = sqlx::query_as(&crate::sql!(
            "SELECT COUNT(*),
                    COALESCE(SUM(CASE WHEN genres IS NOT NULL THEN 1 ELSE 0 END), 0),
                    MAX(id)
               FROM scrobbles WHERE user_id = ? AND skipped = FALSE"
        ))
        .bind(user_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(format!("{n}:{tagged}:{}", newest.unwrap_or(0)))
    }

    pub async fn artist_map_state(&self, user_id: i64) -> Result<Option<MapState>, sqlx::Error> {
        sqlx::query_as(&crate::sql!(
            "SELECT fingerprint, computed_at, artists, placed FROM artist_map_state WHERE user_id = ?"
        ))
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await
    }

    /// Replace a user's map in one transaction, so a reader sees the old map
    /// or the new one and never half of each.
    pub async fn put_artist_map(
        &self,
        user_id: i64,
        fingerprint: &str,
        artists: i64,
        placed: &[Placed],
        links: &[Link],
    ) -> Result<(), sqlx::Error> {
        let now = chrono::Utc::now().timestamp();
        let mut tx = super::begin_write(&self.pool).await?;
        sqlx::query(&crate::sql!("DELETE FROM artist_similar WHERE user_id = ?"))
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query(&crate::sql!("DELETE FROM artist_map_nodes WHERE user_id = ?"))
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        for p in placed {
            sqlx::query(&crate::sql!(
                "INSERT INTO artist_map_nodes (user_id, artist_key, name, plays, x, y, genres)
                 VALUES (?, ?, ?, ?, ?, ?, ?)"
            ))
            .bind(user_id)
            .bind(&p.key)
            .bind(&p.name)
            .bind(p.plays)
            .bind(p.x)
            .bind(p.y)
            .bind(serde_json::to_string(&p.genres).unwrap_or_else(|_| "[]".into()))
            .execute(&mut *tx)
            .await?;
        }
        for l in links {
            sqlx::query(&crate::sql!(
                "INSERT INTO artist_similar
                    (user_id, artist_key, other_key, other_name, in_history, score, shared, x, y, source)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 'genre')
                 ON CONFLICT (user_id, artist_key, other_key) DO NOTHING"
            ))
            .bind(user_id)
            .bind(&l.from)
            .bind(&l.to)
            .bind(&l.to_name)
            .bind(l.in_history)
            .bind(l.score)
            .bind(serde_json::to_string(&l.shared).unwrap_or_else(|_| "[]".into()))
            .bind(l.x)
            .bind(l.y)
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query(&crate::sql!(
            "INSERT INTO artist_map_state (user_id, fingerprint, computed_at, artists, placed)
             VALUES (?, ?, ?, ?, ?)
             ON CONFLICT (user_id) DO UPDATE SET fingerprint = excluded.fingerprint,
                 computed_at = excluded.computed_at, artists = excluded.artists,
                 placed = excluded.placed"
        ))
        .bind(user_id)
        .bind(fingerprint)
        .bind(now)
        .bind(artists)
        .bind(placed.len() as i64)
        .execute(&mut *tx)
        .await?;
        tx.commit().await
    }

    /// The most-played placed artists, biggest first.
    pub async fn artist_map_top(
        &self,
        user_id: i64,
        limit: i64,
    ) -> Result<Vec<MapNodeRow>, sqlx::Error> {
        sqlx::query_as(&crate::sql!(
            "SELECT artist_key, name, plays, x, y FROM artist_map_nodes
              WHERE user_id = ? ORDER BY plays DESC, artist_key LIMIT ?"
        ))
        .bind(user_id)
        .bind(limit)
        .fetch_all(&self.pool)
        .await
    }

    /// Placed artists by key.
    pub async fn artist_map_nodes(
        &self,
        user_id: i64,
        keys: &[String],
    ) -> Result<Vec<MapNodeRow>, sqlx::Error> {
        let mut out = Vec::new();
        for chunk in keys.chunks(400) {
            let placeholders = vec!["?"; chunk.len()].join(",");
            let sql = format!(
                "SELECT artist_key, name, plays, x, y FROM artist_map_nodes
                  WHERE user_id = ? AND artist_key IN ({placeholders})"
            );
            let stmt = crate::sql!(&sql);
            let mut q = sqlx::query_as::<_, MapNodeRow>(&stmt).bind(user_id);
            for k in chunk {
                q = q.bind(k);
            }
            out.extend(q.fetch_all(&self.pool).await?);
        }
        Ok(out)
    }

    /// The links out of a set of artists, best first per artist.
    pub async fn artist_similar_from(
        &self,
        user_id: i64,
        keys: &[String],
    ) -> Result<Vec<SimilarRow>, sqlx::Error> {
        let mut out = Vec::new();
        for chunk in keys.chunks(400) {
            let placeholders = vec!["?"; chunk.len()].join(",");
            let sql = format!(
                "SELECT artist_key, other_key, other_name, in_history, score, shared, x, y
                   FROM artist_similar
                  WHERE user_id = ? AND artist_key IN ({placeholders})
                  ORDER BY artist_key, score DESC, other_name"
            );
            let stmt = crate::sql!(&sql);
            let mut q = sqlx::query_as::<_, SimilarRow>(&stmt).bind(user_id);
            for k in chunk {
                q = q.bind(k);
            }
            out.extend(q.fetch_all(&self.pool).await?);
        }
        Ok(out)
    }

    /// Users whose map is missing or older than their history, oldest first.
    pub async fn artist_map_users(&self) -> Result<Vec<i64>, sqlx::Error> {
        sqlx::query_scalar(&crate::sql!(
            "SELECT u.id FROM users u LEFT JOIN artist_map_state m ON m.user_id = u.id
              ORDER BY COALESCE(m.computed_at, 0), u.id"
        ))
        .fetch_all(&self.pool)
        .await
    }
}
