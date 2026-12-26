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
}
