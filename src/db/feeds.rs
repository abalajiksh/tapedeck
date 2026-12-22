//! What a person's feeds may carry, and the switches that decide it (#188).

use super::Database;

/// The feeds a person can publish. `journal` is all of theirs together and has
/// no switch of its own.
pub const STREAMS: &[&str] = &["notes", "reviews", "shelf", "concerts"];

/// Whose feeds, and which of them are on.
#[derive(Debug, Clone, Default, sqlx::FromRow)]
pub struct FeedOwner {
    pub user_id: i64,
    pub username: String,
    pub display_name: Option<String>,
    streams: Option<String>,
    /// Private feeds only: whether private notes are in them.
    pub include_private: bool,
    /// When the private address was made. `None`: there is none.
    pub token_created_at: Option<i64>,
}

impl FeedOwner {
    /// The published streams, in their own order. Anything unknown publishes
    /// nothing.
    pub fn streams(&self) -> Vec<&'static str> {
        let on: Vec<&str> = self.streams.as_deref().unwrap_or("").split(',').collect();
        STREAMS.iter().copied().filter(|s| on.contains(s)).collect()
    }
}

const OWNER: &str = "id AS user_id, username, display_name, feed_streams AS streams, \
     feed_include_private = 1 AS include_private, feed_token_created_at AS token_created_at";

/// A note that may be published, with what names it.
#[derive(Debug, Clone, Hash, sqlx::FromRow)]
pub struct FeedNote {
    pub id: i64,
    pub uuid: Option<String>,
    pub updated_at: i64,
    /// `artist`, `release` or `recording`, for a note about one of them.
    pub kind: Option<String>,
    /// Your rating in thousandths of its scale, from the last library that
    /// had one.
    pub rating: Option<i64>,
}

/// A concert as others may read it: no notes, no ticket.
#[derive(Debug, Clone, Hash)]
pub struct FeedShow {
    pub id: i64,
    pub uuid: String,
    pub festival: bool,
    pub title: Option<String>,
    pub date: String,
    pub venue: Option<String>,
    pub city: Option<String>,
    /// Who played, and what.
    pub acts: Vec<(String, Vec<String>)>,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Hash, sqlx::FromRow)]
pub struct FeedRelease {
    pub id: i64,
    pub uuid: Option<String>,
    pub kind: String,
    pub artist: String,
    pub title: String,
    pub year: Option<i64>,
    pub mbid_release: Option<String>,
    pub catalog_number: Option<String>,
    pub artwork_url: Option<String>,
    pub added_at: i64,
}

impl Database {
    /// The owner of published feeds. A name nobody has, a disabled account and
    /// one that publishes nothing are all `None`.
    pub async fn public_feed_owner(
        &self,
        username: &str,
    ) -> Result<Option<FeedOwner>, sqlx::Error> {
        let row: Option<FeedOwner> = sqlx::query_as(&crate::sql!(&format!(
            "SELECT {OWNER} FROM users WHERE LOWER(username) = LOWER(?) AND disabled = 0"
        )))
        .bind(username)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.filter(|o| !o.streams().is_empty()))
    }

    /// The owner of a private feed address.
    pub async fn private_feed_owner(&self, token: &str) -> Result<Option<FeedOwner>, sqlx::Error> {
        sqlx::query_as(&crate::sql!(&format!(
            "SELECT {OWNER} FROM users WHERE feed_token_hash = ? AND disabled = 0"
        )))
        .bind(Self::hash_token(token))
        .fetch_optional(&self.pool)
        .await
    }

    pub async fn feed_settings(&self, user_id: i64) -> Result<FeedOwner, sqlx::Error> {
        sqlx::query_as(&crate::sql!(&format!("SELECT {OWNER} FROM users WHERE id = ?")))
            .bind(user_id)
            .fetch_one(&self.pool)
            .await
    }

    pub async fn set_feed_settings(
        &self,
        user_id: i64,
        streams: &[&str],
        include_private: bool,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(&crate::sql!(
            "UPDATE users SET feed_streams = ?, feed_include_private = ? WHERE id = ?"
        ))
        .bind((!streams.is_empty()).then(|| streams.join(",")))
        .bind(i64::from(include_private))
        .bind(user_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Set or take away the private address. Only a hash of it is kept.
    pub async fn set_feed_token(
        &self,
        user_id: i64,
        token: Option<&str>,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(&crate::sql!(
            "UPDATE users SET feed_token_hash = ?, feed_token_created_at = ? WHERE id = ?"
        ))
        .bind(token.map(Self::hash_token))
        .bind(token.map(|_| Self::now_secs()))
        .bind(user_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Notes for a feed, the most recently written or published first.
    ///
    /// **`everything` is false for every public feed**, and then only a note its
    /// writer marked public can be returned. The rule is in the query so that
    /// no caller can forget it.
    pub async fn feed_notes(
        &self,
        user_id: i64,
        everything: bool,
        reviews_only: bool,
        limit: i64,
    ) -> Result<Vec<FeedNote>, sqlx::Error> {
        let seen = if everything { "" } else { "AND n.visibility = 'public'" };
        let about = if reviews_only { "AND e.kind IN ('release', 'recording')" } else { "" };
        sqlx::query_as(&crate::sql!(&format!(
            "SELECT n.id, n.uuid, n.updated_at, e.kind,
                    (SELECT CAST(ROUND(l.rating * 1000 / l.scale_max) AS BIGINT)
                       FROM library_ratings l
                      WHERE l.user_id = n.user_id AND l.entity_key = e.entity_key
                        AND l.rating > 0 AND l.scale_max > 0
                      ORDER BY l.fetched_at DESC, l.id DESC LIMIT 1) AS rating
               FROM notes n
               LEFT JOIN entities e ON e.id = n.entity_id
              WHERE n.user_id = ? {seen} {about}
              ORDER BY n.updated_at DESC, n.id DESC LIMIT ?"
        )))
        .bind(user_id)
        .bind(limit)
        .fetch_all(&self.pool)
        .await
    }

    /// Records for the shelf feed. What was paid, where it came from and the
    /// owner's own remarks are not selected at all.
    pub async fn feed_shelf(
        &self,
        user_id: i64,
        limit: i64,
    ) -> Result<Vec<FeedRelease>, sqlx::Error> {
        sqlx::query_as(&crate::sql!(
            "SELECT id, uuid, kind, artist, title, year, mbid_release, catalog_number,
                    artwork_url, added_at
               FROM physical_releases WHERE user_id = ?
              ORDER BY added_at DESC, id DESC LIMIT ?"
        ))
        .bind(user_id)
        .bind(limit)
        .fetch_all(&self.pool)
        .await
    }

    /// The shows somebody saw, most recently changed first.
    pub async fn feed_shows(&self, user_id: i64, limit: i64) -> Result<Vec<FeedShow>, sqlx::Error> {
        let now = Self::now_secs();
        let mut rows = self.concerts(user_id).await?;
        rows.retain(|c| c.plan == "going" && c.starts_at <= now);
        rows.sort_by_key(|c| std::cmp::Reverse(c.updated_at));
        rows.truncate(limit as usize);
        let mut acts = self.concert_acts(user_id, None).await?;
        let mut songs = self.concert_songs(user_id, None).await?;
        songs.retain(|s| !s.tape);
        Ok(rows
            .into_iter()
            .map(|c| FeedShow {
                acts: acts
                    .extract_if(.., |a| a.concert_id == c.id)
                    .map(|a| {
                        let titles = songs
                            .iter()
                            .filter(|s| s.concert_id == c.id && s.act == a.position)
                            .map(|s| s.title.clone())
                            .collect();
                        (a.name, titles)
                    })
                    .collect(),
                id: c.id,
                uuid: c.uuid,
                festival: c.kind == "festival",
                title: c.title,
                date: c.date,
                venue: c.venue,
                city: c.city,
                created_at: c.created_at,
                updated_at: c.updated_at,
            })
            .collect())
    }

    /// How many entries each stream has to publish, in the order of [`STREAMS`].
    pub async fn feed_counts(&self, user_id: i64) -> Result<Vec<i64>, sqlx::Error> {
        let row: (i64, i64, i64, i64) = sqlx::query_as(&crate::sql!(
            "SELECT (SELECT COUNT(*) FROM notes WHERE user_id = ? AND visibility = 'public'),
                    (SELECT COUNT(*) FROM notes n JOIN entities e ON e.id = n.entity_id
                      WHERE n.user_id = ? AND n.visibility = 'public'
                        AND e.kind IN ('release', 'recording')),
                    (SELECT COUNT(*) FROM physical_releases WHERE user_id = ?),
                    (SELECT COUNT(*) FROM concerts
                      WHERE user_id = ? AND plan = 'going' AND starts_at <= ?)"
        ))
        .bind(user_id)
        .bind(user_id)
        .bind(user_id)
        .bind(user_id)
        .bind(Self::now_secs())
        .fetch_one(&self.pool)
        .await?;
        Ok(vec![row.0, row.1, row.2, row.3])
    }
}
