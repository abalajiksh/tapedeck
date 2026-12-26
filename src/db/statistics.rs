//! The one read behind the Statistics tabs. What it is folded into is
//! `crate::statistics`.

use super::*;

/// One listen as the Statistics tabs need it.
#[derive(Debug, Clone, Default, sqlx::FromRow)]
pub struct StatRow {
    pub timestamp: i64,
    pub artist: String,
    /// Everyone credited, `"; "`-joined and primary first.
    pub artist_credit: Option<String>,
    pub title: String,
    pub album: Option<String>,
    /// `COALESCE(album_filed_under, artist)`: who the album is filed under.
    pub album_filed_under: Option<String>,
    pub duration: Option<i64>,
    /// A JSON array of tag names. NULL until enriched.
    pub genres: Option<String>,
    /// 0 is "looked up, nobody knows".
    pub release_year: Option<i64>,
    pub mbid_release: Option<String>,
    pub mbid_release_group: Option<String>,
    pub artwork_url: Option<String>,
    pub caa_id: Option<i64>,
    pub caa_release_mbid: Option<String>,
}

impl Database {
    /// The newest `limit` listens, **oldest first**, skips left out. Newest
    /// first in SQL and turned round here, so what a cap drops is the oldest
    /// (as `graph_rows`).
    pub async fn stat_rows(
        &self,
        user_id: i64,
        limit: i64,
        src: &ChartSource,
    ) -> Result<Vec<StatRow>, sqlx::Error> {
        let mut rows: Vec<StatRow> = sqlx::query_as(&crate::sql!(
            "SELECT timestamp, artist, artist_credit, title, album,
                    COALESCE(album_filed_under, artist) AS album_filed_under,
                    duration, genres, CAST(release_year AS BIGINT) AS release_year,
                    mbid_release, mbid_release_group, artwork_url,
                    CAST(caa_id AS BIGINT) AS caa_id, caa_release_mbid
               FROM scrobbles
              WHERE user_id = ? AND skipped = FALSE
                AND (? IS NULL OR COALESCE(music_service_name, music_service) = ?)
                AND (? IS NULL OR media_player = ?)
                AND COALESCE(?, medium) = medium AND COALESCE(?, '') <> medium
              ORDER BY timestamp DESC, id DESC LIMIT ?"
        ))
        .bind(user_id)
        .bind(&src.music_service)
        .bind(&src.music_service)
        .bind(&src.media_player)
        .bind(&src.media_player)
        .bind(&src.medium)
        .bind(&src.without_medium)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        rows.reverse();
        Ok(rows)
    }

    /// Every artist's portrait as this person sees it (their own pick, else
    /// the shared one), by `artist_key`. All of them in one read rather than
    /// by name: a tab names a few hundred, picked by the fold.
    pub async fn artist_portraits(
        &self,
        user_id: i64,
    ) -> Result<HashMap<String, String>, sqlx::Error> {
        let rows: Vec<(String, String)> = sqlx::query_as(&crate::sql!(
            "SELECT a.name_key, COALESCE(p.url, a.image_url) FROM artists a
               LEFT JOIN artist_pictures p
                 ON p.artist_id = a.id AND p.user_id = ? AND p.kind = 'portrait'
              WHERE TRIM(COALESCE(p.url, a.image_url, '')) != ''"
        ))
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().collect())
    }

    /// What a cached history is checked against: how many listens there are,
    /// and the newest one's id.
    pub async fn listens_mark(&self, user_id: i64) -> Result<(i64, i64), sqlx::Error> {
        sqlx::query_as(&crate::sql!(
            "SELECT COUNT(*), COALESCE(MAX(id), 0) FROM scrobbles
              WHERE user_id = ? AND skipped = FALSE"
        ))
        .bind(user_id)
        .fetch_one(&self.pool)
        .await
    }
}
