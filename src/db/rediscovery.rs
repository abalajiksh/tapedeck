//! Rediscovery — every collection is built from the user's **own** history.
//! Nothing here may suggest music they do not own; that is the Crate's job.

use super::*;

/// What a track resolved to on a server, last time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RememberedMatch {
    pub remote_id: String,
    /// The library it is in, where that is known.
    pub library_id: Option<String>,
    /// A person chose it.
    pub manual: bool,
}

impl Database {
    /// What this track resolved to, if a previous push found it.
    ///
    /// **A hand-picked match never expires.** Somebody looked at the candidates
    /// and said which one it was; re-asking a search that already got it wrong
    /// once would throw that away on a timer. An automatic one is only a
    /// remembered guess and gets `MATCH_TTL_SECS`.
    ///
    /// `library` is the one the push is limited to. What a track resolved to in
    /// one library is no answer about another, nor about the server as a whole,
    /// so each is remembered apart (#213).
    pub async fn playlist_match(
        &self,
        user_id: i64,
        source_id: i64,
        library: Option<&str>,
        artist: &str,
        title: &str,
    ) -> Result<Option<RememberedMatch>, sqlx::Error> {
        type Row = (String, String, i64, Option<String>);
        let (artist, title) = (normalise_artist(artist), normalise_artist(title));
        let row: Option<Row> = match library {
            None => {
                sqlx::query_as(&crate::sql!(
                    "SELECT remote_id, origin, resolved_at, library_id FROM playlist_matches
                      WHERE user_id = ? AND source_id = ? AND artist_key = ? AND title_key = ?"
                ))
                .bind(user_id)
                .bind(source_id)
                .bind(artist)
                .bind(title)
                .fetch_optional(&self.pool)
                .await?
            }
            Some(library) => {
                sqlx::query_as(&crate::sql!(
                    "SELECT remote_id, origin, resolved_at, library_id
                       FROM playlist_library_matches
                      WHERE user_id = ? AND source_id = ? AND library_id = ?
                        AND artist_key = ? AND title_key = ?"
                ))
                .bind(user_id)
                .bind(source_id)
                .bind(library)
                .bind(artist)
                .bind(title)
                .fetch_optional(&self.pool)
                .await?
            }
        };
        Ok(row.and_then(|(remote_id, origin, at, library_id)| {
            let manual = origin == "manual";
            let fresh = manual || Self::now_secs() - at < Self::MATCH_TTL_SECS;
            fresh.then_some(RememberedMatch { remote_id, library_id, manual })
        }))
    }
    /// The newest listen of each of these titles from one kind of server, as
    /// `(title, artist, source_name, source_id)`.
    ///
    /// A listen polled from a server carries that server's own id for the track,
    /// so a playlist of things somebody played there needs no search (#202). One
    /// pass over the history, not one per track, as `isrc_map` is.
    pub async fn listens_by_title(
        &self,
        user_id: i64,
        kind: &str,
        titles: &[String],
    ) -> Result<Vec<(String, String, String, String)>, sqlx::Error> {
        if titles.is_empty() {
            return Ok(Vec::new());
        }
        // Folded by the database on both sides: SQLite's LOWER leaves "É" alone
        // and Rust's does not.
        let marks = vec!["LOWER(TRIM(?))"; titles.len()].join(",");
        let sql = format!(
            "SELECT title, artist, source_name, source_id FROM scrobbles
              WHERE id IN (SELECT MAX(id) FROM scrobbles
                            WHERE user_id = ? AND skipped = FALSE AND LOWER(source_name) = ?
                              AND LOWER(TRIM(title)) IN ({marks})
                            GROUP BY LOWER(TRIM(title)), LOWER(TRIM(artist)))
                AND skipped = FALSE"
        );
        let stmt = crate::sql!(&sql);
        let mut q = sqlx::query_as(&stmt).bind(user_id).bind(kind.to_lowercase());
        for t in titles {
            q = q.bind(t);
        }
        q.fetch_all(&self.pool).await
    }
    /// Forget a mapping, so the next push searches for it again. The pick was
    /// wrong, or the far end has changed what it holds.
    pub async fn forget_playlist_match(
        &self,
        user_id: i64,
        source_id: i64,
        library: Option<&str>,
        artist: &str,
        title: &str,
    ) -> Result<(), sqlx::Error> {
        let (artist, title) = (normalise_artist(artist), normalise_artist(title));
        match library {
            None => {
                sqlx::query(&crate::sql!(
                    "DELETE FROM playlist_matches
                      WHERE user_id = ? AND source_id = ? AND artist_key = ? AND title_key = ?"
                ))
                .bind(user_id)
                .bind(source_id)
                .bind(artist)
                .bind(title)
                .execute(&self.pool)
                .await?
            }
            Some(library) => {
                sqlx::query(&crate::sql!(
                    "DELETE FROM playlist_library_matches
                      WHERE user_id = ? AND source_id = ? AND library_id = ?
                        AND artist_key = ? AND title_key = ?"
                ))
                .bind(user_id)
                .bind(source_id)
                .bind(library)
                .bind(artist)
                .bind(title)
                .execute(&self.pool)
                .await?
            }
        };
        Ok(())
    }
    /// Remember what this name resolved to. A manual pick replaces an automatic
    /// one; an automatic one **never** overwrites a manual one, or the next
    /// push would quietly undo the correction somebody just made.
    ///
    /// `library` is the one the push was limited to; the match's own
    /// `library_id` is where it was found, which a push of the whole server
    /// keeps where the server said.
    #[allow(clippy::too_many_arguments)]
    pub async fn remember_playlist_match(
        &self,
        user_id: i64,
        source_id: i64,
        library: Option<&str>,
        artist: &str,
        title: &str,
        remote_label: Option<&str>,
        found: &RememberedMatch,
    ) -> Result<(), sqlx::Error> {
        let origin = if found.manual { "manual" } else { "auto" };
        let (artist, title) = (normalise_artist(artist), normalise_artist(title));
        match library {
            None => {
                sqlx::query(&crate::sql!(
                    "INSERT INTO playlist_matches
                         (user_id, source_id, artist_key, title_key, remote_id, remote_label,
                          origin, resolved_at, library_id)
                     VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
                     ON CONFLICT(user_id, source_id, artist_key, title_key) DO UPDATE SET
                         remote_id    = excluded.remote_id,
                         remote_label = excluded.remote_label,
                         origin       = excluded.origin,
                         resolved_at  = excluded.resolved_at,
                         library_id   = excluded.library_id
                     WHERE excluded.origin = 'manual' OR playlist_matches.origin = 'auto'"
                ))
                .bind(user_id)
                .bind(source_id)
                .bind(artist)
                .bind(title)
                .bind(&found.remote_id)
                .bind(remote_label)
                .bind(origin)
                .bind(Self::now_secs())
                .bind(&found.library_id)
                .execute(&self.pool)
                .await?
            }
            Some(library) => {
                sqlx::query(&crate::sql!(
                    "INSERT INTO playlist_library_matches
                         (user_id, source_id, library_id, artist_key, title_key, remote_id,
                          remote_label, origin, resolved_at)
                     VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
                     ON CONFLICT(user_id, source_id, library_id, artist_key, title_key)
                     DO UPDATE SET
                         remote_id    = excluded.remote_id,
                         remote_label = excluded.remote_label,
                         origin       = excluded.origin,
                         resolved_at  = excluded.resolved_at
                     WHERE excluded.origin = 'manual' OR playlist_library_matches.origin = 'auto'"
                ))
                .bind(user_id)
                .bind(source_id)
                .bind(library)
                .bind(artist)
                .bind(title)
                .bind(&found.remote_id)
                .bind(remote_label)
                .bind(origin)
                .bind(Self::now_secs())
                .execute(&self.pool)
                .await?
            }
        };
        Ok(())
    }
    /// The remote playlist a previous push of this name created, if any.
    pub async fn pushed_playlist(
        &self,
        user_id: i64,
        source_id: i64,
        name: &str,
    ) -> Result<Option<String>, sqlx::Error> {
        let row: Option<(String,)> = sqlx::query_as(&crate::sql!(
            "SELECT remote_id FROM pushed_playlists
              WHERE user_id = ? AND source_id = ? AND name_key = ?"
        ))
        .bind(user_id)
        .bind(source_id)
        .bind(name.trim().to_lowercase())
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| r.0))
    }
    /// Remember which remote playlist this push owns, replacing whatever was
    /// remembered before — a stale id that the far end has deleted must not
    /// outlive the playlist that replaced it.
    pub async fn remember_pushed_playlist(
        &self,
        user_id: i64,
        source_id: i64,
        name: &str,
        remote_id: &str,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(&crate::sql!(
            "INSERT INTO pushed_playlists (user_id, source_id, name_key, remote_id, pushed_at)
             VALUES (?, ?, ?, ?, ?)
             ON CONFLICT(user_id, source_id, name_key)
             DO UPDATE SET remote_id = excluded.remote_id, pushed_at = excluded.pushed_at",
        ))
        .bind(user_id)
        .bind(source_id)
        .bind(name.trim().to_lowercase())
        .bind(remote_id)
        .bind(Self::now_secs())
        .execute(&self.pool)
        .await?;
        Ok(())
    }
    /// Case- and padding-insensitive key, so "Aphex Twin" and "aphex twin " are
    /// one artist rather than two rows that each learn half the metadata.
    ///
    /// The same fold `entity_key` uses and the same one the charts' bare
    /// `LOWER(TRIM(artist))` performs, which is what lets a chart row, a heart
    /// and a `scrobble_artists` row agree about who an artist is.
    ///
    /// Deliberately **not** `normalise_artist`. That one strips punctuation and
    /// accents to answer "are these two spellings the same performer?" for the
    /// sanitiser's review preview, where a false pairing costs one line in a
    /// preview. Here a wrong fold silently merges two artists' listening, so it
    /// stays conservative. Two normalisers exist; there is no third.
    pub fn artist_key(name: &str) -> String {
        name.trim().to_lowercase()
    }
    /// Record what we've learned about an artist. Existing values are kept
    /// unless the caller has something better — a later lookup that finds no
    /// image must not erase one we already had.
    pub async fn upsert_artist(
        &self,
        name: &str,
        image_url: Option<&str>,
        mbid: Option<&str>,
    ) -> Result<(), sqlx::Error> {
        let key = Self::artist_key(name);
        if key.is_empty() {
            return Ok(());
        }
        sqlx::query(&crate::sql!(
            "INSERT INTO artists (name, name_key, mbid, image_url, updated_at)
             VALUES (?, ?, ?, ?, ?)
             ON CONFLICT(name_key) DO UPDATE SET
                mbid = COALESCE(excluded.mbid, artists.mbid),
                image_url = COALESCE(excluded.image_url, artists.image_url),
                updated_at = excluded.updated_at"
        ))
        .bind(name.trim())
        .bind(&key)
        .bind(mbid)
        .bind(image_url)
        .bind(Self::now_secs())
        .execute(&self.pool)
        .await?;
        Ok(())
    }
    /// Played a lot once, not lately.
    ///
    /// The bar is relative rather than absolute: "a lot" means it is in the
    /// upper half of what you play at all, so a modest library still produces
    /// a list. `quiet_since` is the cutoff for "not lately".
    pub async fn forgotten_favourites(
        &self,
        user_id: i64,
        quiet_since: i64,
        limit: i64,
    ) -> Result<Vec<RediscoveryRow>, sqlx::Error> {
        let mut rows: Vec<RediscoveryRow> = sqlx::query_as(&crate::sql!(&format!(
            "SELECT MAX(title) AS name, MAX(artist) AS artist, MAX(album) AS album, COUNT(*) AS plays,
                    MAX(timestamp) AS last_played,
                    {COVER_PICK} AS cover_pick
               FROM scrobbles
              WHERE user_id = ? AND skipped = FALSE
              GROUP BY LOWER(TRIM(title)), LOWER(TRIM(artist))
             HAVING COUNT(*) >= 3 AND MAX(timestamp) < ?
              ORDER BY COUNT(*) DESC, MAX(timestamp) ASC, LOWER(TRIM(title)), LOWER(TRIM(artist))
              LIMIT ?"
        )))
        .bind(user_id)
        .bind(quiet_since)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        rows.iter_mut().for_each(|r| r.resolve_cover());
        Ok(rows)
    }
    /// Loved, but hardly ever played.
    ///
    /// A love is the strongest signal this app collects — you went out of your
    /// way — so a loved track with two plays is the sharpest "you meant to come
    /// back to this" it can produce.
    pub async fn loved_but_unplayed(
        &self,
        user_id: i64,
        limit: i64,
    ) -> Result<Vec<RediscoveryRow>, sqlx::Error> {
        // One pass over the history, joined — **not** three correlated
        // subqueries per love, which is what this was.
        //
        // That shape scanned `scrobbles` three times *for every loved
        // recording*, and `ORDER BY plays` meant every one had to be evaluated
        // before the `LIMIT` could apply, so it was quadratic in
        // (loves x listens) with no early exit. It looked fine in testing
        // because a fresh instance has no loves: the whole query returns
        // instantly at zero, and the cost only appears once someone has used
        // the feature for a while.
        //
        // Measured on a 49,143-listen history with 450 loves: **122 seconds**
        // on a Raspberry Pi 4, 7.6s on an M3 laptop. As one grouped scan it is
        // ~0.2s and ~30ms. Nothing errored at any point; the page just took two
        // minutes, which read as "SQLite is slow" rather than as one bad query.
        //
        // No index can rescue the old shape — `LOWER(TRIM(title))` is not a
        // column — so this is the fix rather than a tuning question.
        let mut rows: Vec<RediscoveryRow> = sqlx::query_as(&crate::sql!(&format!(
            "WITH played AS (
                 SELECT LOWER(TRIM(title)) AS k_title,
                        LOWER(TRIM(artist)) AS k_artist,
                        MAX(album) AS album,
                        COUNT(*) AS plays,
                        MAX(timestamp) AS last_played,
                        {COVER_PICK} AS cover_pick
                   FROM scrobbles
                  WHERE user_id = ? AND skipped = FALSE
                  GROUP BY 1, 2
             )
             SELECT e.name AS name, e.artist_name AS artist,
                    p.album AS album,
                    COALESCE(p.plays, 0) AS plays,
                    p.last_played AS last_played,
                    -- The pick, which `resolve_cover` unpacks. This read three
                    -- columns `played` does not have, so the query failed on
                    -- both backends and the card was always empty.
                    p.cover_pick AS cover_pick
               FROM loves l
               JOIN entities e ON e.id = l.entity_id
               -- LEFT, because a love whose track is not in the history at all
               -- is the sharpest row this list can produce, not one to drop.
               LEFT JOIN played p
                      ON p.k_title = LOWER(TRIM(e.name))
                     AND p.k_artist = LOWER(TRIM(e.artist_name))
              WHERE l.user_id = ? AND e.kind = 'recording'
              ORDER BY plays ASC, l.created_at DESC, l.entity_id
              LIMIT ?"
        )))
        .bind(user_id)
        .bind(user_id)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        rows.iter_mut().for_each(|r| r.resolve_cover());
        Ok(rows)
    }
    /// Played exactly once, and long enough ago to have been forgotten.
    ///
    /// A record you heard once and never returned to is either a miss or a
    /// thing you never got round to. This app can't tell which, which is the
    /// point of showing it to you.
    pub async fn heard_once(
        &self,
        user_id: i64,
        before: i64,
        limit: i64,
    ) -> Result<Vec<RediscoveryRow>, sqlx::Error> {
        let mut rows: Vec<RediscoveryRow> = sqlx::query_as(&crate::sql!(&format!(
            "SELECT MAX(title) AS name, MAX(artist) AS artist, MAX(album) AS album, COUNT(*) AS plays,
                    MAX(timestamp) AS last_played,
                    {COVER_PICK} AS cover_pick
               FROM scrobbles
              WHERE user_id = ? AND skipped = FALSE
              GROUP BY LOWER(TRIM(title)), LOWER(TRIM(artist))
             HAVING COUNT(*) = 1 AND MAX(timestamp) < ?
              ORDER BY MAX(timestamp) DESC, LOWER(TRIM(title)), LOWER(TRIM(artist))
              LIMIT ?"
        )))
        .bind(user_id)
        .bind(before)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        rows.iter_mut().for_each(|r| r.resolve_cover());
        Ok(rows)
    }
    /// What you were playing this time of year, in years gone by.
    ///
    /// Month-of-year in the *user's* timezone would be more correct, but the
    /// window is ±3 weeks wide, so an hour of offset cannot move anything
    /// across it — and doing it in SQL keeps this one query rather than a scan.
    /// Excludes the current year, or it would just be "recently played".
    pub async fn seasonal(
        &self,
        user_id: i64,
        limit: i64,
    ) -> Result<Vec<RediscoveryRow>, sqlx::Error> {
        let mut rows: Vec<RediscoveryRow> = sqlx::query_as(&crate::sql!(&format!(
            "SELECT MAX(title) AS name, MAX(artist) AS artist, MAX(album) AS album, COUNT(*) AS plays,
                    MAX(timestamp) AS last_played,
                    {COVER_PICK} AS cover_pick
               FROM scrobbles
              WHERE user_id = ? AND skipped = FALSE
                AND {SEASON}
              GROUP BY LOWER(TRIM(title)), LOWER(TRIM(artist))
              ORDER BY COUNT(*) DESC, LOWER(TRIM(title)), LOWER(TRIM(artist))
              LIMIT ?"
        )))
        .bind(user_id)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        rows.iter_mut().for_each(|r| r.resolve_cover());
        Ok(rows)
    }
    /// Records and tapes that haven't left the shelf.
    ///
    /// The one list here that isn't about listens at all — it reads
    /// `physical_plays`, so it only says something once the shelf is in use.
    /// A record never played is included: never is longer than 18 months.
    pub async fn dusty_shelf(
        &self,
        user_id: i64,
        quiet_since: i64,
        limit: i64,
    ) -> Result<Vec<RediscoveryRow>, sqlx::Error> {
        sqlx::query_as(&crate::sql!(
            "SELECT r.title AS name, r.artist AS artist, r.title AS album,
                    (SELECT COUNT(*) FROM physical_plays p WHERE p.release_id = r.id) AS plays,
                    (SELECT MAX(p.played_at) FROM physical_plays p WHERE p.release_id = r.id)
                      AS last_played,
                    r.artwork_url AS artwork_url, NULL AS caa_id,
                    r.mbid_release AS caa_release_mbid
               FROM physical_releases r
              WHERE r.user_id = ?
                AND COALESCE(
                      (SELECT MAX(p.played_at) FROM physical_plays p WHERE p.release_id = r.id), 0
                    ) < ?
              ORDER BY last_played ASC NULLS FIRST, r.added_at ASC, r.id
              LIMIT ?"
        ))
        .bind(user_id)
        .bind(quiet_since)
        .bind(limit)
        .fetch_all(&self.pool)
        .await
    }
    /// Tracks you only ever reach for after midnight.
    ///
    /// Hour-of-day in the user's timezone, because "after midnight" in UTC is
    /// the evening in one place and the afternoon in another — the same bug
    /// that made the dashboard's day start at 01:00. The offset is applied to
    /// the timestamp before the hour is taken.
    pub async fn late_night(
        &self,
        user_id: i64,
        tz_offset_secs: i64,
        limit: i64,
    ) -> Result<Vec<RediscoveryRow>, sqlx::Error> {
        let mut rows: Vec<RediscoveryRow> = sqlx::query_as(&crate::sql!(&format!(
            "SELECT MAX(title) AS name, MAX(artist) AS artist, MAX(album) AS album, COUNT(*) AS plays,
                    MAX(timestamp) AS last_played,
                    {COVER_PICK} AS cover_pick
               FROM scrobbles
              WHERE user_id = ? AND skipped = FALSE
              GROUP BY LOWER(TRIM(title)), LOWER(TRIM(artist))
             HAVING COUNT(*) >= 3
                AND SUM(
                      CASE WHEN {HOUR_SHIFTED} >= 0 AND {HOUR_SHIFTED} < 5
                           THEN 1 ELSE 0 END
                    ) * 1.0 / COUNT(*) >= 0.7
              ORDER BY COUNT(*) DESC, LOWER(TRIM(title)), LOWER(TRIM(artist))
              LIMIT ?"
        )))
        .bind(user_id)
        .bind(tz_offset_secs)
        .bind(tz_offset_secs)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        rows.iter_mut().for_each(|r| r.resolve_cover());
        Ok(rows)
    }
    /// Album tracks you play that are never the single.
    ///
    /// "Buried on side B" in the design. Approximated by track number, which is
    /// the only positional information a listen carries: a track from the back
    /// half of a record that you nonetheless keep returning to.
    pub async fn deep_cuts(
        &self,
        user_id: i64,
        limit: i64,
    ) -> Result<Vec<RediscoveryRow>, sqlx::Error> {
        let mut rows: Vec<RediscoveryRow> = sqlx::query_as(&crate::sql!(&format!(
            "SELECT MAX(title) AS name, MAX(artist) AS artist, MAX(album) AS album, COUNT(*) AS plays,
                    MAX(timestamp) AS last_played,
                    {COVER_PICK} AS cover_pick
               FROM scrobbles
              WHERE user_id = ? AND skipped = FALSE
                AND track_number IS NOT NULL AND track_number >= 6
                AND album IS NOT NULL AND TRIM(album) != ''
              GROUP BY LOWER(TRIM(title)), LOWER(TRIM(artist))
             HAVING COUNT(*) >= 3
              ORDER BY COUNT(*) DESC, LOWER(TRIM(title)), LOWER(TRIM(artist))
              LIMIT ?"
        )))
        .bind(user_id)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        rows.iter_mut().for_each(|r| r.resolve_cover());
        Ok(rows)
    }
    /// Things you like that have never been through a given piece of gear.
    ///
    /// The join is the reason `chain_id` on a listen matters: a chain names its
    /// components, so "never heard on the HD 600s" is answerable without any
    /// per-listen equipment field. Restricted to tracks you have played more
    /// than once, because the interesting question is what your *favourites*
    /// sound like on it, not your whole library.
    pub async fn never_on_gear(
        &self,
        user_id: i64,
        equipment_id: i64,
        limit: i64,
    ) -> Result<Vec<RediscoveryRow>, sqlx::Error> {
        // The chains this gear is a step of, among those the listens were
        // filed under. Read in Rust, as `equipment_seconds` does, rather than
        // walked in SQL: `json_each` + `json_extract` over the components is
        // SQLite's spelling only, and chains are tens of rows.
        let chains: Vec<(i64, String)> = sqlx::query_as(&crate::sql!(
            "SELECT id, components FROM signal_chains
              WHERE id IN (SELECT DISTINCT chain_id FROM scrobbles
                            WHERE user_id = ? AND skipped = FALSE AND chain_id IS NOT NULL)"
        ))
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;
        let on_gear: Vec<i64> = chains
            .into_iter()
            .filter(|(_, json)| {
                serde_json::from_str::<Vec<ChainComponent>>(json)
                    .unwrap_or_default()
                    .iter()
                    .any(|c| c.equipment_id == Some(equipment_id))
            })
            .map(|(id, _)| id)
            .collect();
        // A track heard on any of those chains is not "never on this gear".
        // No chain has it: nothing is excluded. Asked of each group, which is
        // a track already: looking every listen up in the others took a minute
        // on 17,000 of them.
        let not_on_it = if on_gear.is_empty() {
            String::new()
        } else {
            format!(
                "AND MAX(CASE WHEN s.chain_id IN ({}) THEN 1 ELSE 0 END) = 0",
                vec!["?"; on_gear.len()].join(", ")
            )
        };
        let raw = format!(
            "SELECT MAX(title) AS name, MAX(artist) AS artist, MAX(album) AS album,
                    COUNT(*) AS plays, MAX(timestamp) AS last_played,
                    {COVER_PICK} AS cover_pick
               FROM scrobbles s
              WHERE s.user_id = ? AND s.skipped = FALSE
              GROUP BY LOWER(TRIM(s.title)), LOWER(TRIM(s.artist))
             HAVING COUNT(*) > 1 {not_on_it}
              ORDER BY COUNT(*) DESC, LOWER(TRIM(s.title)), LOWER(TRIM(s.artist))
              LIMIT ?"
        );
        let stmt = crate::sql!(&raw);
        let mut q = sqlx::query_as::<_, RediscoveryRow>(&stmt).bind(user_id);
        for id in &on_gear {
            q = q.bind(id);
        }
        let mut rows = q.bind(limit).fetch_all(&self.pool).await?;
        rows.iter_mut().for_each(|r| r.resolve_cover());
        Ok(rows)
    }
    /// The `artists` row id for a name, creating the row if it's new.
    ///
    /// Needed because an artist portrait is served through a proxy keyed by
    /// that id — the image lives on the user's own media server and the browser
    /// can't reach it, the same problem `server/artwork.rs` solves for covers.
    /// An artist's cached genre tags. `Some(vec![])` is the tombstone for
    /// "asked MusicBrainz, it had none"; `None` means not looked up yet.
    pub async fn artist_genres(&self, name: &str) -> Result<Option<Vec<String>>, sqlx::Error> {
        let key = Self::artist_key(name);
        if key.is_empty() {
            return Ok(None);
        }
        let row: Option<(Option<String>,)> =
            sqlx::query_as(&crate::sql!("SELECT genres FROM artists WHERE name_key = ?"))
                .bind(&key)
                .fetch_optional(&self.pool)
                .await?;
        Ok(row
            .and_then(|r| r.0)
            .map(|j| serde_json::from_str::<Vec<String>>(&j).unwrap_or_default()))
    }
    pub async fn set_artist_genres(
        &self,
        name: &str,
        genres: &[String],
    ) -> Result<(), sqlx::Error> {
        let key = Self::artist_key(name);
        if key.is_empty() {
            return Ok(());
        }
        let json = serde_json::to_string(genres).unwrap_or_else(|_| "[]".into());
        sqlx::query(&crate::sql!(
            "INSERT INTO artists (name, name_key, genres, updated_at) VALUES (?, ?, ?, ?)
             ON CONFLICT(name_key) DO UPDATE SET genres = excluded.genres",
        ))
        .bind(name.trim())
        .bind(&key)
        .bind(&json)
        .bind(Self::now_secs())
        .execute(&self.pool)
        .await?;
        Ok(())
    }
    /// When the portrait pass may look for this artist's picture again.
    pub async fn set_artist_image_retry(&self, id: i64, at: i64) -> Result<(), sqlx::Error> {
        sqlx::query(&crate::sql!("UPDATE artists SET image_retry_after = ? WHERE id = ?"))
            .bind(at)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }
    pub async fn artist_row_id(&self, name: &str) -> Result<Option<i64>, sqlx::Error> {
        let key = Self::artist_key(name);
        if key.is_empty() {
            return Ok(None);
        }
        sqlx::query(&crate::sql!(
            "INSERT INTO artists (name, name_key, updated_at) VALUES (?, ?, ?) ON CONFLICT DO NOTHING",
        ))
        .bind(name.trim())
        .bind(&key)
        .bind(Self::now_secs())
        .execute(&self.pool)
        .await?;
        let row: Option<(i64,)> =
            sqlx::query_as(&crate::sql!("SELECT id FROM artists WHERE name_key = ?"))
                .bind(&key)
                .fetch_optional(&self.pool)
                .await?;
        Ok(row.map(|r| r.0))
    }
    pub async fn artist_by_id(
        &self,
        id: i64,
    ) -> Result<Option<(String, Option<String>)>, sqlx::Error> {
        let row: Option<(String, Option<String>)> =
            sqlx::query_as(&crate::sql!("SELECT name, image_url FROM artists WHERE id = ?"))
                .bind(id)
                .fetch_optional(&self.pool)
                .await?;
        Ok(row)
    }
    /// Both of an artist's pictures, for the upload path.
    ///
    /// `artist_by_id` returns the portrait beside the name and nothing else, so
    /// replacing the landscape had no way to learn what it was replacing —
    /// which is what deletes the file a new upload supersedes. Without it a
    /// user swapping a picture ten times leaves ten files on disk.
    pub async fn artist_picture_urls(
        &self,
        id: i64,
    ) -> Result<Option<(Option<String>, Option<String>)>, sqlx::Error> {
        sqlx::query_as(&crate::sql!("SELECT image_url, landscape_url FROM artists WHERE id = ?"))
            .bind(id)
            .fetch_optional(&self.pool)
            .await
    }
    /// Set or clear an artist portrait.
    ///
    /// Unlike `upsert_artist` this *overwrites*, including with NULL — it backs
    /// the manual override, and "I don't want that picture" has to be sayable.
    /// An empty string is the tombstone the backfill reads as "asked, nothing
    /// found", the same convention `artwork_url` uses.
    pub async fn set_artist_image(
        &self,
        id: i64,
        image_url: Option<&str>,
    ) -> Result<bool, sqlx::Error> {
        let res = sqlx::query(&crate::sql!(
            "UPDATE artists SET image_url = ?, updated_at = ? WHERE id = ?"
        ))
        .bind(image_url)
        .bind(Self::now_secs())
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }
    /// A wide image for each of these artists as this person sees it, keyed
    /// by `artist_key`.
    ///
    /// Reports asks for its chapters' top artists in one go rather than one
    /// request per card — there are twelve of them on a year page. The viewer's
    /// own pick wins; the shared column is read too, though nothing fills it
    /// automatically and v0.124.0 moved the hand-set ones onto their owner.
    ///
    /// Keyed by `artist_key` like `artist_images`, because that is what
    /// `name_key` holds. It used to fold with `normalise_artist`, which turns
    /// "Cœur" into "coeur" and so could never match the row it was asking for.
    pub async fn artist_landscapes(
        &self,
        user_id: i64,
        names: &[String],
    ) -> Result<HashMap<String, String>, sqlx::Error> {
        self.artist_pictures_for(user_id, names, "wide").await
    }
    /// The picture of `kind` this person sees for each of these artists: their
    /// own pick, else the shared one. Keyed by `artist_key`.
    async fn artist_pictures_for(
        &self,
        user_id: i64,
        names: &[String],
        kind: &str,
    ) -> Result<HashMap<String, String>, sqlx::Error> {
        if names.is_empty() {
            return Ok(HashMap::new());
        }
        let shared = if kind == "wide" { "a.landscape_url" } else { "a.image_url" };
        let placeholders = vec!["?"; names.len()].join(",");
        let sql = format!(
            "SELECT a.name_key, COALESCE(p.url, {shared}) FROM artists a
               LEFT JOIN artist_pictures p
                 ON p.artist_id = a.id AND p.user_id = ? AND p.kind = ?
              WHERE a.name_key IN ({placeholders})
                AND COALESCE(p.url, {shared}) IS NOT NULL
                AND TRIM(COALESCE(p.url, {shared})) != ''"
        );
        let stmt = crate::sql!(&sql);
        let mut q = sqlx::query_as::<_, (String, String)>(&stmt).bind(user_id).bind(kind);
        for n in names {
            q = q.bind(Self::artist_key(n));
        }
        Ok(q.fetch_all(&self.pool).await?.into_iter().collect())
    }
    /// A hand-set cover for a release entity, if there is one.
    ///
    /// Kept as its own query rather than a field on `EntityRow`: only the album
    /// page asks, and widening the row would mean touching every one of its
    /// column lists for a value nothing else reads.
    pub async fn entity_image(&self, id: i64) -> Result<Option<String>, sqlx::Error> {
        let row: Option<(Option<String>,)> =
            sqlx::query_as(&crate::sql!("SELECT image_url FROM entities WHERE id = ?"))
                .bind(id)
                .fetch_optional(&self.pool)
                .await?;
        Ok(row.and_then(|r| r.0).filter(|u| !u.is_empty()))
    }
    /// Set or clear a release's cover by hand.
    ///
    /// Restricted to `kind = 'release'` at the query. An artist's picture lives
    /// on the `artists` row — shared by name, and what the library proxy and the
    /// portrait backfill both address — so letting this write one too would give
    /// the same artist two places to be pictured from, and no rule about which
    /// wins. Returns false when the id is not a release, which the handler
    /// reports rather than silently succeeding.
    pub async fn set_entity_image(
        &self,
        id: i64,
        image_url: Option<&str>,
    ) -> Result<bool, sqlx::Error> {
        let res = sqlx::query(&crate::sql!(
            "UPDATE entities SET image_url = ? WHERE id = ? AND kind = 'release'",
        ))
        .bind(image_url)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }
    /// Artists this user has listened to that still have no portrait.
    ///
    /// Ordered by play count so the ones actually visible on the charts are
    /// resolved first — a backfill that starts alphabetically spends its first
    /// run on artists nobody sees.
    ///
    /// Leaves out an artist waiting out `image_retry_after` (#106): before
    /// it, a miss stayed NULL, so the same five were picked every pass and
    /// nobody below them was ever looked for.
    pub async fn artists_without_images(
        &self,
        user_id: i64,
        limit: i64,
        now: i64,
    ) -> Result<Vec<String>, sqlx::Error> {
        // Over the credits, so the artists the charts actually show — featured
        // artists and soloists included — are the ones that get a portrait.
        let rows: Vec<(String,)> = sqlx::query_as(&crate::sql!(&format!(
            "SELECT MAX(sa.name) FROM scrobble_artists sa
               JOIN scrobbles s ON s.id = sa.scrobble_id
              LEFT JOIN artists a ON a.name_key = sa.artist_key
              WHERE s.user_id = ? AND s.skipped = FALSE
                AND TRIM(sa.name) != ''
                AND sa.artist_key {NOT_VARIOUS}
                AND (a.image_url IS NULL)
                AND (a.image_retry_after IS NULL OR a.image_retry_after <= ?)
              GROUP BY sa.artist_key
              ORDER BY COUNT(*) DESC, sa.artist_key
              LIMIT ?"
        )))
        .bind(user_id)
        .bind(now)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(|r| r.0).collect())
    }
    /// The portrait this person sees for each of these artists — their own
    /// pick, else the shared one — keyed by `artist_key`.
    pub async fn artist_images(
        &self,
        user_id: i64,
        names: &[String],
    ) -> Result<HashMap<String, String>, sqlx::Error> {
        self.artist_pictures_for(user_id, names, "portrait").await
    }
    /// How many distinct artists in this user's history have an image yet.
    pub async fn artist_image_coverage(&self, user_id: i64) -> Result<(i64, i64), sqlx::Error> {
        let total: (i64,) = sqlx::query_as(&crate::sql!(
            "SELECT COUNT(DISTINCT artist) FROM scrobbles WHERE user_id = ? AND skipped = FALSE",
        ))
        .bind(user_id)
        .fetch_one(&self.pool)
        .await?;
        let with_image: (i64,) = sqlx::query_as(&crate::sql!(
            "SELECT COUNT(DISTINCT s.artist) FROM scrobbles s
             JOIN artists a ON a.name_key = LOWER(TRIM(s.artist))
             WHERE s.user_id = ? AND s.skipped = FALSE AND a.image_url IS NOT NULL"
        ))
        .bind(user_id)
        .fetch_one(&self.pool)
        .await?;
        Ok((total.0, with_image.0))
    }
}

// Spelled once per backend, like `physical::period_of`: SQLite's `strftime`
// does not exist on Postgres, and with it Rediscovery's seasonal and
// late-night shelves failed there (found with #147). Both in UTC, as before.

/// Played within three weeks of today's date, in an earlier year.
#[cfg(not(feature = "postgres"))]
const SEASON: &str = "STRFTIME('%Y', timestamp, 'unixepoch') <> STRFTIME('%Y', 'now')
                AND ABS(
                      CAST(STRFTIME('%j', timestamp, 'unixepoch') AS INTEGER)
                    - CAST(STRFTIME('%j', 'now') AS INTEGER)
                    ) <= 21";
#[cfg(feature = "postgres")]
const SEASON: &str = "EXTRACT(YEAR FROM to_timestamp(timestamp) AT TIME ZONE 'UTC')
                    <> EXTRACT(YEAR FROM now() AT TIME ZONE 'UTC')
                AND ABS(
                      EXTRACT(DOY FROM to_timestamp(timestamp) AT TIME ZONE 'UTC')
                    - EXTRACT(DOY FROM now() AT TIME ZONE 'UTC')
                    ) <= 21";

/// The hour of a listen moved by a bound offset in seconds: the listener's
/// zone, for "late at night".
#[cfg(not(feature = "postgres"))]
const HOUR_SHIFTED: &str = "CAST(STRFTIME('%H', timestamp + ?, 'unixepoch') AS INTEGER)";
#[cfg(feature = "postgres")]
const HOUR_SHIFTED: &str = "EXTRACT(HOUR FROM to_timestamp(timestamp + ?) AT TIME ZONE 'UTC')";
