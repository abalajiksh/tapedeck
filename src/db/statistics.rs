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
    pub artwork_url: Option<String>,
    pub caa_id: Option<i64>,
    pub caa_release_mbid: Option<String>,
}

/// Listens alike in format, language, service and chain, added up.
#[derive(Debug, Clone, Default, sqlx::FromRow)]
pub struct SoundRow {
    /// `Concert`, `Analog`, `Declared`, `Unknown`, `DSD`, `Lossless` or `Lossy`.
    pub tier: String,
    pub language: Option<String>,
    pub service: Option<String>,
    pub player: Option<String>,
    pub chain: Option<String>,
    pub plays: i64,
    pub secs: i64,
}

/// What a stretch holds that a play count does not show.
#[derive(Debug, Clone, Default)]
pub struct WindowExtras {
    pub skipped: i64,
    /// Listens whose format is known (`FIDELITY_KNOWN`).
    pub format_known: i64,
    /// Of `format_known`, lossless or DSD.
    pub lossless: i64,
    /// All time: a love has no window.
    pub loves: i64,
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
                    mbid_release, artwork_url,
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

    /// Formats, languages, services, players and chains in `[from, to)`, in one scan:
    /// the combinations are few, and the caller adds them up each way.
    pub async fn sound_rows(
        &self,
        user_id: i64,
        from: Option<i64>,
        to: Option<i64>,
        src: &ChartSource,
    ) -> Result<Vec<SoundRow>, sqlx::Error> {
        // The tiers are `get_ranged_stats`' own. A service is grouped by its
        // domain when the client sent one, as `where_listened` groups it.
        sqlx::query_as(&crate::sql!(&format!(
            "SELECT CASE
                    WHEN s.medium = 'live' THEN 'Concert'
                    WHEN s.medium IN ('vinyl', 'cassette') THEN 'Analog'
                    WHEN NOT {FIDELITY_KNOWN} AND s.declared_format IS NOT NULL THEN 'Declared'
                    WHEN NOT {FIDELITY_KNOWN} THEN 'Unknown'
                    WHEN s.format_type = 'dsd' THEN 'DSD'
                    WHEN s.is_lossless = TRUE THEN 'Lossless'
                    ELSE 'Lossy'
                END AS tier,
                s.language AS language,
                COALESCE(MAX(NULLIF(s.music_service_name, '')), MAX(NULLIF(s.music_service, '')))
                    AS service,
                NULLIF(TRIM(s.media_player), '') AS player,
                MAX(c.name) AS chain,
                COUNT(*) AS plays,
                CAST(COALESCE(SUM(s.duration), 0) AS BIGINT) AS secs
               FROM scrobbles s
               LEFT JOIN signal_chains c ON c.id = s.chain_id AND c.user_id = s.user_id
              WHERE s.user_id = ? AND s.skipped = FALSE
                AND (? IS NULL OR s.timestamp >= ?) AND (? IS NULL OR s.timestamp < ?)
                AND (? IS NULL OR COALESCE(s.music_service_name, s.music_service) = ?)
                AND (? IS NULL OR s.media_player = ?)
                AND COALESCE(?, s.medium) = s.medium AND COALESCE(?, '') <> s.medium
              GROUP BY tier, s.language, s.chain_id, NULLIF(TRIM(s.media_player), ''),
                       LOWER(TRIM(COALESCE(s.music_service, s.music_service_name, '')))"
        )))
        .bind(user_id)
        .bind(from)
        .bind(from)
        .bind(to)
        .bind(to)
        .bind(&src.music_service)
        .bind(&src.music_service)
        .bind(&src.media_player)
        .bind(&src.media_player)
        .bind(&src.medium)
        .bind(&src.without_medium)
        .fetch_all(&self.pool)
        .await
    }

    pub async fn window_extras(
        &self,
        user_id: i64,
        from: Option<i64>,
        to: Option<i64>,
        src: &ChartSource,
    ) -> Result<WindowExtras, sqlx::Error> {
        let (format_known, lossless): (i64, i64) = sqlx::query_as(&crate::sql!(&format!(
            "SELECT COUNT(*),
                    CAST(COALESCE(SUM(CASE WHEN is_lossless = TRUE OR format_type = 'dsd'
                                           THEN 1 ELSE 0 END), 0) AS BIGINT)
               FROM scrobbles
              WHERE user_id = ? AND skipped = FALSE AND {FIDELITY_KNOWN}
                AND (? IS NULL OR timestamp >= ?) AND (? IS NULL OR timestamp < ?)
                AND (? IS NULL OR COALESCE(music_service_name, music_service) = ?)
                AND (? IS NULL OR media_player = ?)
                AND COALESCE(?, medium) = medium AND COALESCE(?, '') <> medium"
        )))
        .bind(user_id)
        .bind(from)
        .bind(from)
        .bind(to)
        .bind(to)
        .bind(&src.music_service)
        .bind(&src.music_service)
        .bind(&src.media_player)
        .bind(&src.media_player)
        .bind(&src.medium)
        .bind(&src.without_medium)
        .fetch_one(&self.pool)
        .await?;
        let (skipped,): (i64,) = sqlx::query_as(&crate::sql!(
            "SELECT COUNT(*) FROM scrobbles
              WHERE user_id = ? AND skipped = TRUE
                AND (? IS NULL OR timestamp >= ?) AND (? IS NULL OR timestamp < ?)
                AND (? IS NULL OR COALESCE(music_service_name, music_service) = ?)
                AND (? IS NULL OR media_player = ?)
                AND COALESCE(?, medium) = medium AND COALESCE(?, '') <> medium"
        ))
        .bind(user_id)
        .bind(from)
        .bind(from)
        .bind(to)
        .bind(to)
        .bind(&src.music_service)
        .bind(&src.music_service)
        .bind(&src.media_player)
        .bind(&src.media_player)
        .bind(&src.medium)
        .bind(&src.without_medium)
        .fetch_one(&self.pool)
        .await?;
        let (loves,): (i64,) =
            sqlx::query_as(&crate::sql!("SELECT COUNT(*) FROM loves WHERE user_id = ?"))
                .bind(user_id)
                .fetch_one(&self.pool)
                .await?;
        Ok(WindowExtras { skipped, format_known, lossless, loves })
    }
}
