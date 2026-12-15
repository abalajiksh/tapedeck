//! Album and artist pages — aggregation over `scrobbles` matched by *name*,
//! never by MBID, because most of a library is un-enriched and those are
//! exactly the records worth a page.

use super::*;

impl Database {
    /// Headline numbers for one album: plays, seconds, distinct tracks, first
    /// and last heard, and the newest release year seen.
    #[allow(clippy::type_complexity)]
    pub async fn album_summary(
        &self,
        user_id: i64,
        artist: &str,
        album: &str,
    ) -> Result<Option<AlbumSummary>, sqlx::Error> {
        let row: Option<AlbumSummary> = sqlx::query_as(&crate::sql!(
            "SELECT COUNT(*) AS plays,
                    CAST(COALESCE(SUM(duration), 0) AS BIGINT) AS seconds,
                    COUNT(DISTINCT LOWER(TRIM(title))) AS track_count,
                    MIN(timestamp) AS first_heard,
                    MAX(timestamp) AS last_heard,
                    MAX(release_year) AS year
             FROM scrobbles
             WHERE user_id = ? AND skipped = FALSE
               AND LOWER(TRIM(COALESCE(album_filed_under, artist))) = ? AND LOWER(TRIM(album)) = ?"
        ))
        .bind(user_id)
        .bind(artist.trim().to_lowercase())
        .bind(album.trim().to_lowercase())
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.filter(|r| r.plays > 0))
    }
    /// The tracklist beside the reader: every distinct track of one record, in
    /// the order the record plays.
    ///
    /// Deliberately *not* [`Self::album_tracks`], which answers a different
    /// question and pays for it — that one carries the whole quality record per
    /// track through a dozen correlated subqueries, and the reader wants a
    /// title, a running time and how often it has been played. One grouped scan.
    ///
    /// Ordered by track number where the tagger supplied one and alphabetically
    /// where it did not, because a reader's sidebar is a *place in a record*
    /// rather than a chart — sorting it by plays would move the row under the
    /// cursor as the listening changes.
    pub async fn album_track_list(
        &self,
        user_id: i64,
        artist: &str,
        album: &str,
    ) -> Result<Vec<(String, i64, Option<i64>, Option<i64>)>, sqlx::Error> {
        sqlx::query_as(&crate::sql!(
            // Aggregates throughout, not bare `title` / `track_number`: Postgres
            // refuses an ungrouped column (and an output alias inside an ORDER
            // BY expression) where SQLite picks a row.
            "SELECT MAX(title) AS title, COUNT(*) AS plays, MAX(duration) AS duration,
                    MIN(track_number) AS track_number
               FROM scrobbles
              WHERE user_id = ? AND skipped = FALSE
                AND LOWER(TRIM(COALESCE(album_filed_under, artist))) = ? AND LOWER(TRIM(COALESCE(album, ''))) = ?
              GROUP BY LOWER(TRIM(title))
              ORDER BY MIN(track_number) IS NULL, MIN(track_number) ASC, LOWER(TRIM(title)) ASC"
        ))
        .bind(user_id)
        .bind(artist.trim().to_lowercase())
        .bind(album.trim().to_lowercase())
        .fetch_all(&self.pool)
        .await
    }
    /// How many times this user has played one track, skips excluded as ever.
    pub async fn track_play_count(
        &self,
        user_id: i64,
        artist: &str,
        title: &str,
    ) -> Result<i64, sqlx::Error> {
        let row: (i64,) = sqlx::query_as(&crate::sql!(
            "SELECT COUNT(*) FROM scrobbles
              WHERE user_id = ? AND skipped = FALSE
                AND LOWER(TRIM(artist)) = ? AND LOWER(TRIM(title)) = ?"
        ))
        .bind(user_id)
        .bind(artist.trim().to_lowercase())
        .bind(title.trim().to_lowercase())
        .fetch_one(&self.pool)
        .await?;
        Ok(row.0)
    }
    /// One row per distinct track on the album, most played first.
    ///
    /// The quality columns come from the *most recent* listen of that track
    /// rather than an average: "what it sounds like when I play it now" is the
    /// useful answer, and averaging a codec is meaningless anyway.
    pub async fn album_tracks(
        &self,
        user_id: i64,
        artist: &str,
        album: &str,
    ) -> Result<Vec<TrackAggregate>, sqlx::Error> {
        // Grouped in a derived table, and the per-track subqueries compare
        // with its grouped key and with the binds. SQLite let them reach the
        // outer row's ungrouped `title`, `user_id` and album artist; Postgres
        // refuses an ungrouped outer column, and does not count
        // `LOWER(TRIM(s.title))` as grouped inside a subquery (e2e on
        // Postgres, v0.132.2). The `WHERE` pins the user and album artist to
        // the binds already, so the rows are the same.
        sqlx::query_as(&crate::sql!(
            "SELECT t.title, t.plays, t.duration, t.track_number, NULL AS album, t.artist_credit, t.origin_url,
                    (SELECT s2.format_type FROM scrobbles s2 WHERE s2.user_id = ?1
                       AND LOWER(TRIM(s2.title)) = t.title_key
                       AND LOWER(TRIM(COALESCE(s2.album_filed_under, s2.artist))) = ?2
                       AND s2.skipped = FALSE ORDER BY s2.timestamp DESC LIMIT 1) AS format_type,
                    (SELECT s2.codec FROM scrobbles s2 WHERE s2.user_id = ?1
                       AND LOWER(TRIM(s2.title)) = t.title_key
                       AND LOWER(TRIM(COALESCE(s2.album_filed_under, s2.artist))) = ?2
                       AND s2.skipped = FALSE ORDER BY s2.timestamp DESC LIMIT 1) AS codec,
                    (SELECT s2.bit_depth FROM scrobbles s2 WHERE s2.user_id = ?1
                       AND LOWER(TRIM(s2.title)) = t.title_key
                       AND LOWER(TRIM(COALESCE(s2.album_filed_under, s2.artist))) = ?2
                       AND s2.skipped = FALSE ORDER BY s2.timestamp DESC LIMIT 1) AS bit_depth,
                    (SELECT s2.sample_rate FROM scrobbles s2 WHERE s2.user_id = ?1
                       AND LOWER(TRIM(s2.title)) = t.title_key
                       AND LOWER(TRIM(COALESCE(s2.album_filed_under, s2.artist))) = ?2
                       AND s2.skipped = FALSE ORDER BY s2.timestamp DESC LIMIT 1) AS sample_rate,
                    (SELECT s2.dsd_multiplier FROM scrobbles s2 WHERE s2.user_id = ?1
                       AND LOWER(TRIM(s2.title)) = t.title_key
                       AND LOWER(TRIM(COALESCE(s2.album_filed_under, s2.artist))) = ?2
                       AND s2.skipped = FALSE ORDER BY s2.timestamp DESC LIMIT 1) AS dsd_multiplier,
                    (SELECT s2.delivery_codec FROM scrobbles s2 WHERE s2.user_id = ?1
                       AND LOWER(TRIM(s2.title)) = t.title_key
                       AND LOWER(TRIM(COALESCE(s2.album_filed_under, s2.artist))) = ?2
                       AND s2.skipped = FALSE ORDER BY s2.timestamp DESC LIMIT 1) AS delivery_codec,
                    (SELECT s2.is_lossless FROM scrobbles s2 WHERE s2.user_id = ?1
                       AND LOWER(TRIM(s2.title)) = t.title_key
                       AND LOWER(TRIM(COALESCE(s2.album_filed_under, s2.artist))) = ?2
                       AND s2.skipped = FALSE ORDER BY s2.timestamp DESC LIMIT 1) AS is_lossless
             FROM (SELECT LOWER(TRIM(title)) AS title_key, MAX(title) AS title,
                          COUNT(*) AS plays, MAX(duration) AS duration,
                          MIN(track_number) AS track_number, MAX(artist_credit) AS artist_credit,
                          MAX(origin_url) AS origin_url
                     FROM scrobbles
                    WHERE user_id = ?1 AND skipped = FALSE
                      AND LOWER(TRIM(COALESCE(album_filed_under, artist))) = ?2
                      AND LOWER(TRIM(album)) = ?3
                    GROUP BY LOWER(TRIM(title))) t
             ORDER BY t.plays DESC, t.track_number ASC"
        ))
        .bind(user_id)
        .bind(artist.trim().to_lowercase())
        .bind(album.trim().to_lowercase())
        .fetch_all(&self.pool)
        .await
    }
    /// Everyone credited on a record's listens, the record's own artist first,
    /// then by how many of its listens credit them.
    ///
    /// Over `scrobble_artists`, so a featured artist or a soloist on a concerto
    /// is named on the album rather than folded into the artist it is filed under.
    pub async fn album_credits(
        &self,
        user_id: i64,
        artist: &str,
        album: &str,
        limit: i64,
    ) -> Result<Vec<String>, sqlx::Error> {
        let rows: Vec<(String, i64)> = sqlx::query_as(&crate::sql!(
            "SELECT MAX(sa.name) AS name, COUNT(*) AS plays
             FROM scrobble_artists sa JOIN scrobbles s ON s.id = sa.scrobble_id
             WHERE s.user_id = ? AND s.skipped = FALSE
               AND LOWER(TRIM(COALESCE(s.album_filed_under, s.artist))) = ? AND LOWER(TRIM(s.album)) = ?
             GROUP BY sa.artist_key
             ORDER BY MAX(CASE WHEN sa.artist_key = ? THEN 1 ELSE 0 END) DESC, plays DESC
             LIMIT ?"
        ))
        .bind(user_id)
        .bind(artist.trim().to_lowercase())
        .bind(album.trim().to_lowercase())
        .bind(Database::artist_key(artist))
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(|(name, _)| name).collect())
    }
    /// This artist's albums, most played first. `exclude` drops the one you're
    /// already looking at, for the "More from …" strip.
    pub async fn artist_albums(
        &self,
        user_id: i64,
        artist: &str,
        exclude: Option<&str>,
        limit: i64,
    ) -> Result<Vec<AlbumAggregate>, sqlx::Error> {
        let mut rows: Vec<AlbumAggregate> = sqlx::query_as(&crate::sql!(&format!(
            "SELECT MAX(album) AS name, MAX(COALESCE(album_filed_under, artist)) AS artist,
                    COUNT(*) AS plays, MAX(release_year) AS year,
                    {COVER_PICK} AS cover_pick
             FROM scrobbles s
             WHERE user_id = ? AND skipped = FALSE AND {CREDITS_ARTIST}
               AND album IS NOT NULL AND TRIM(album) != ''
               AND (? IS NULL OR LOWER(TRIM(album)) != ?)
             GROUP BY LOWER(TRIM(album)), LOWER(TRIM(COALESCE(album_filed_under, artist)))
             ORDER BY plays DESC LIMIT ?"
        )))
        .bind(user_id)
        .bind(artist.trim().to_lowercase())
        .bind(exclude.map(|e| e.trim().to_lowercase()))
        .bind(exclude.map(|e| e.trim().to_lowercase()))
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        rows.iter_mut().for_each(|r| r.resolve_cover());
        Ok(rows)
    }
    /// What an artist page's history section walks: the newest `cap`
    /// skip-free listens in time order, each marked for whether it credits
    /// `artist`, and every credit over the same window for "number one". The
    /// flag says the history is longer than the cap.
    ///
    /// The whole sequence rather than only this artist's listens, because a
    /// run is broken by somebody else and a share needs everybody — over the
    /// same listens, skip-free on both sides.
    pub async fn artist_dossier_rows(
        &self,
        user_id: i64,
        artist: &str,
        cap: i64,
    ) -> Result<(Vec<crate::dossier::Listen>, Vec<crate::dossier::Credit>, bool), sqlx::Error> {
        let key = artist.trim().to_lowercase();
        let mut rows: Vec<(i64, i32, Option<String>, super::dialect::Int32)> =
            sqlx::query_as(&crate::sql!(&format!(
                "SELECT s.timestamp, CASE WHEN {CREDITS_ARTIST} THEN 1 ELSE 0 END,
                        s.album, s.track_number
                   FROM scrobbles s
                  WHERE s.user_id = ? AND s.skipped = FALSE
                  ORDER BY s.timestamp DESC LIMIT ?"
            )))
            .bind(&key)
            .bind(user_id)
            .bind(cap + 1)
            .fetch_all(&self.pool)
            .await?;
        let capped = rows.len() as i64 > cap;
        rows.truncate(cap.max(0) as usize);
        rows.reverse();
        let since = rows.first().map(|r| r.0).unwrap_or(0);

        let credits: Vec<(i64, String, String)> = sqlx::query_as(&crate::sql!(
            "SELECT s.timestamp, sa.artist_key, sa.name
               FROM scrobbles s JOIN scrobble_artists sa ON sa.scrobble_id = s.id
              WHERE s.user_id = ? AND s.skipped = FALSE AND s.timestamp >= ?"
        ))
        .bind(user_id)
        .bind(since)
        .fetch_all(&self.pool)
        .await?;

        Ok((
            rows.into_iter()
                .map(|(ts, mine, album, track_number)| crate::dossier::Listen {
                    ts,
                    mine: mine != 0,
                    album,
                    track_number: track_number.0,
                })
                .collect(),
            credits
                .into_iter()
                .map(|(ts, artist_key, name)| crate::dossier::Credit { ts, artist_key, name })
                .collect(),
            capped,
        ))
    }
    /// Headline numbers for one artist, plus their share of everything.
    pub async fn artist_summary(
        &self,
        user_id: i64,
        artist: &str,
    ) -> Result<Option<ArtistSummary>, sqlx::Error> {
        let row: Option<ArtistSummary> = sqlx::query_as(&crate::sql!(&format!(
            "SELECT COUNT(*) AS plays,
                    CAST(COALESCE(SUM(duration), 0) AS BIGINT) AS seconds,
                    COUNT(DISTINCT LOWER(TRIM(title))) AS track_count,
                    COUNT(DISTINCT CASE WHEN album IS NOT NULL AND TRIM(album) != ''
                          THEN LOWER(TRIM(album)) END) AS album_count,
                    MIN(timestamp) AS first_heard,
                    MAX(timestamp) AS last_heard
             FROM scrobbles s
             WHERE user_id = ? AND skipped = FALSE AND {CREDITS_ARTIST}"
        )))
        .bind(user_id)
        .bind(artist.trim().to_lowercase())
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.filter(|r| r.plays > 0))
    }
    /// Where this artist sits in the user's all-time ranking, and how many
    /// artists they've heard at all (so the UI can say "#3 of 412").
    pub async fn artist_rank(&self, user_id: i64, artist: &str) -> Result<(i64, i64), sqlx::Error> {
        // Ranking groups case-insensitively on purpose: "LINKIN PARK" and
        // "Linkin Park" are one artist to the charts, so they must be one here.
        // Over the credits, not over `scrobbles.artist` — a performer who is
        // never the primary would otherwise have no rank at all, and the total
        // would be a count of record artists rather than of artists heard.
        let rows: Vec<(String, i64)> = sqlx::query_as(&crate::sql!(
            "SELECT sa.artist_key, COUNT(*) AS plays
               FROM scrobble_artists sa
               JOIN scrobbles s ON s.id = sa.scrobble_id
              WHERE s.user_id = ? AND s.skipped = FALSE
              GROUP BY sa.artist_key ORDER BY plays DESC"
        ))
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;
        let needle = artist.trim().to_lowercase();
        let rank = rows
            .iter()
            .position(|(a, _)| a.trim().to_lowercase() == needle)
            .map(|i| i as i64 + 1)
            .unwrap_or(0);
        Ok((rank, rows.len() as i64))
    }
    /// This artist's most played tracks, with the album each was heard on.
    pub async fn artist_top_tracks(
        &self,
        user_id: i64,
        artist: &str,
        limit: i64,
    ) -> Result<Vec<TrackAggregate>, sqlx::Error> {
        sqlx::query_as(&crate::sql!(&format!(
            "SELECT MAX(title) AS title,
                    COUNT(*) AS plays,
                    MAX(duration) AS duration,
                    MIN(track_number) AS track_number,
                    MAX(album) AS album,
                    MAX(artist_credit) AS artist_credit,
                    MAX(COALESCE(album_filed_under, artist)) AS artist,
                    MAX(origin_url) AS origin_url,
                    MAX(format_type) AS format_type,
                    MAX(codec) AS codec,
                    MAX(bit_depth) AS bit_depth,
                    MAX(sample_rate) AS sample_rate,
                    MAX(dsd_multiplier) AS dsd_multiplier,
                    MAX(delivery_codec) AS delivery_codec,
                    {LOSSLESS_ANY} AS is_lossless
             FROM scrobbles s
             WHERE user_id = ? AND skipped = FALSE AND {CREDITS_ARTIST}
             GROUP BY LOWER(TRIM(title))
             ORDER BY plays DESC LIMIT ?"
        )))
        .bind(user_id)
        .bind(artist.trim().to_lowercase())
        .bind(limit)
        .fetch_all(&self.pool)
        .await
    }
    /// Plays per calendar year for the artist trend bars, in the listener's
    /// own timezone.
    ///
    /// It used to be SQLite's `strftime('%Y', timestamp, 'unixepoch')`, which
    /// was wrong twice (2026-11-15). The year was UTC's, so a listen at 00:30
    /// on New Year's Day in Berlin went to the year before — against the rule
    /// that timestamps bucket in the user's IANA zone. And `strftime` is one of
    /// the functions `dialect.rs` deliberately does not translate, so on a
    /// Postgres build the query failed and the artist page, which reads this
    /// with `unwrap_or_default()`, showed no trend and logged nothing.
    ///
    /// Bucketed here instead, the way reports and graphs already do it: SQLite
    /// has no zone database, so this is the one place both backends agree. One
    /// artist's timestamps — a column of integers — not their listens.
    pub async fn artist_trend(
        &self,
        user_id: i64,
        artist: &str,
        tz: chrono_tz::Tz,
    ) -> Result<Vec<(String, i64)>, sqlx::Error> {
        use chrono::{Datelike, TimeZone};
        let stamps: Vec<i64> = sqlx::query_scalar(&crate::sql!(&format!(
            "SELECT timestamp FROM scrobbles s
             WHERE user_id = ? AND skipped = FALSE AND {CREDITS_ARTIST}"
        )))
        .bind(user_id)
        .bind(artist.trim().to_lowercase())
        .fetch_all(&self.pool)
        .await?;
        let mut years: std::collections::BTreeMap<i32, i64> = std::collections::BTreeMap::new();
        for ts in stamps {
            if let Some(local) = tz.timestamp_opt(ts, 0).single() {
                *years.entry(local.year()).or_default() += 1;
            }
        }
        Ok(years.into_iter().map(|(y, n)| (y.to_string(), n)).collect())
    }
    /// Total non-skipped listens, for "share of your listening".
    /// How many times this user has played anything by one artist.
    ///
    /// Grouped case-insensitively for the same reason `artist_rank` is: "LINKIN
    /// PARK" and "Linkin Park" are one artist to every chart, so a share
    /// computed against one spelling would be wrong for the other.
    pub async fn artist_plays(&self, user_id: i64, artist: &str) -> Result<i64, sqlx::Error> {
        let (n,): (i64,) = sqlx::query_as(&crate::sql!(&format!(
            "SELECT COUNT(*) FROM scrobbles s
              WHERE user_id = ? AND skipped = FALSE AND {CREDITS_ARTIST}"
        )))
        .bind(user_id)
        .bind(artist.trim().to_lowercase())
        .fetch_one(&self.pool)
        .await?;
        Ok(n)
    }
    pub async fn total_plays(&self, user_id: i64) -> Result<i64, sqlx::Error> {
        let (n,): (i64,) = sqlx::query_as(&crate::sql!(
            "SELECT COUNT(*) FROM scrobbles WHERE user_id = ? AND skipped = FALSE",
        ))
        .bind(user_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(n)
    }
    /// Best artwork known for an album — used by the album hero and the cards.
    /// Does this album already have a cover, from any source?
    ///
    /// The question a client asks **before** reading a megabyte off disk and
    /// offering it, so the common case costs one small `GET` instead.
    ///
    /// **Deliberately not `album_artwork(..).is_some()`**, which is the obvious
    /// reuse and is subtly wrong here. That one picks a cover to *display* and
    /// therefore excludes skips — so an album whose only listens are skips
    /// would answer "nothing held" for ever, and a client that trusts the
    /// answer re-uploads the same sleeve on every run. The two questions differ:
    /// one is "what should I show", this is "do you need this from me", and a
    /// skipped listen carrying a cover is a fact either way.
    ///
    /// A hand-set cover counts. `entities.image_url` is what the album page
    /// prefers over everything the listens carry, so answering `false` while
    /// one is set would invite a client to send a picture that would never be
    /// shown. Matched on `entity_key` rather than folded columns, so it is an
    /// indexed lookup — and **nothing is created**: a client asking a question
    /// must not mint an entity as a side effect, which is why `resolve` is no
    /// use here.
    pub async fn album_art_held(
        &self,
        user_id: i64,
        artist: &str,
        album: &str,
    ) -> Result<bool, sqlx::Error> {
        let (a, al) = (artist.trim().to_lowercase(), album.trim().to_lowercase());
        let held: (i64,) = sqlx::query_as(&crate::sql!(
            // Cast for Postgres, where a bare CASE is INT4 and is not read as
            // an i64 (the #127 shape).
            "SELECT
               CAST(CASE WHEN EXISTS(
                 SELECT 1 FROM scrobbles
                  WHERE user_id = ? AND LOWER(TRIM(COALESCE(album_filed_under, artist))) = ? AND LOWER(TRIM(album)) = ?
                    AND (artwork_url IS NOT NULL AND artwork_url != '' OR caa_id > 0)
               ) OR EXISTS(
                 SELECT 1 FROM entities
                  WHERE entity_key = ? AND image_url IS NOT NULL AND image_url != ''
               ) THEN 1 ELSE 0 END AS BIGINT)"
        ))
        .bind(user_id)
        .bind(&a)
        .bind(&al)
        .bind(Self::entity_key("release", artist, album))
        .fetch_one(&self.pool)
        .await?;
        Ok(held.0 == 1)
    }

    /// Stamp a cover a client read off its own files onto that album's listens.
    ///
    /// Writes `artwork_url` and nothing else, because that column **is** the
    /// artwork backfill's queue and `album_artwork` reads it back — so a cover
    /// that arrived with the listens is exactly what a Plex-sourced listen
    /// carries, and it is served by the path that already exists. A
    /// `cover_override` would say somebody set this by hand, and nobody did.
    ///
    /// **Only rows that have none**, which includes the `artwork_url = ''`
    /// tombstone — and overwriting that one is the point rather than an
    /// oversight. It means "asked every provider, nobody had a picture", and
    /// the whole premise here is that the listener's own file does.
    ///
    /// Skips are filled too. Artwork is not a count, and a skipped listen
    /// showing a lettered tile beside its neighbours would be the odd one out
    /// for no reason anybody could see.
    pub async fn set_album_artwork_from_library(
        &self,
        user_id: i64,
        artist: &str,
        album: &str,
        url: &str,
    ) -> Result<u64, sqlx::Error> {
        let r = sqlx::query(&crate::sql!(
            "UPDATE scrobbles SET artwork_url = ?
              WHERE user_id = ? AND LOWER(TRIM(COALESCE(album_filed_under, artist))) = ? AND LOWER(TRIM(album)) = ?
                AND COALESCE(artwork_url, '') = ''",
        ))
        .bind(url)
        .bind(user_id)
        .bind(artist.trim().to_lowercase())
        .bind(album.trim().to_lowercase())
        .execute(&self.pool)
        .await?;
        Ok(r.rows_affected())
    }

    pub async fn album_artwork(
        &self,
        user_id: i64,
        artist: &str,
        album: &str,
    ) -> Result<Option<(Option<String>, Option<i64>, Option<String>)>, sqlx::Error> {
        sqlx::query_as(&crate::sql!(
            "SELECT artwork_url, caa_id, caa_release_mbid FROM scrobbles
             WHERE user_id = ? AND skipped = FALSE
               AND LOWER(TRIM(COALESCE(album_filed_under, artist))) = ? AND LOWER(TRIM(album)) = ?
               AND (artwork_url IS NOT NULL AND artwork_url != '' OR caa_id > 0)
             ORDER BY timestamp DESC LIMIT 1"
        ))
        .bind(user_id)
        .bind(artist.trim().to_lowercase())
        .bind(album.trim().to_lowercase())
        .fetch_optional(&self.pool)
        .await
    }

    /// The record a track is *from*: the artist's own album it was played
    /// from most, and never a compilation it also turned up on.
    ///
    /// For the one place that names a track without naming its album (a
    /// report's track of the period), so that the track can wear **its
    /// album's cover** — resolved the way the album page resolves it — rather
    /// than whichever sleeve its latest listen happened to carry. A track
    /// heard on its album and on "100 Hits" has two covers in the himixdown,
    /// and one listen's release ids can name a compilation even under the
    /// album's own title.
    ///
    /// Only listens **filed under the track's own artist** count — the album
    /// expression every album query uses — which leaves out anything filed
    /// under Various Artists or another name. `None` when the track was only
    /// ever heard on such a record, or with no album named at all.
    ///
    /// The kind of a release is not stored, so a best-of under the artist's
    /// own name still counts as theirs.
    pub async fn track_album(
        &self,
        user_id: i64,
        artist: &str,
        title: &str,
    ) -> Result<Option<String>, sqlx::Error> {
        let artist = artist.trim().to_lowercase();
        sqlx::query_scalar(&crate::sql!(
            "SELECT MAX(album) FROM scrobbles
              WHERE user_id = ? AND skipped = FALSE
                AND LOWER(TRIM(artist)) = ? AND LOWER(TRIM(title)) = ?
                AND LOWER(TRIM(COALESCE(album_filed_under, artist))) = ?
                AND TRIM(COALESCE(album, '')) != ''
              GROUP BY LOWER(TRIM(album))
              ORDER BY COUNT(*) DESC, MAX(timestamp) DESC LIMIT 1"
        ))
        .bind(user_id)
        .bind(&artist)
        .bind(title.trim().to_lowercase())
        .bind(&artist)
        .fetch_optional(&self.pool)
        .await
    }
}
