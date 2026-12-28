//! Listen edit, delete, import and export.
//!
//! `delete_scrobble` and `clear_scrobbles` must clear listen-attached notes
//! and `scrobble_artists` first — the pool opens with `foreign_keys(true)`.

use super::*;

impl Database {
    /// PATCH a listen. Every field is optional; only provided (`Some`) fields
    /// change (COALESCE keeps the existing value on NULL). Scoped by user_id.
    /// Returns false if no row matched (wrong id or not owned by user).
    #[allow(clippy::too_many_arguments)]
    pub async fn update_scrobble(
        &self,
        user_id: i64,
        id: i64,
        title: Option<&str>,
        artist: Option<&str>,
        album: Option<&str>,
        mbid_recording: Option<&str>,
        mbid_release: Option<&str>,
        chain_id: Option<i64>,
        chain_variant_id: Option<i64>,
        listening_context: Option<&str>,
        format_type: Option<&str>,
        codec: Option<&str>,
    ) -> Result<bool, sqlx::Error> {
        // Changing the release means the artwork we resolved is for the wrong
        // record, so the tombstones are cleared and the backfill picks the row
        // up again. This is the whole point of being able to fix an MBID by
        // hand: the cover is what made the mistake visible in the first place.
        let clear_artwork = mbid_release.is_some();
        // Everything that names the artist moves with it, not the one column.
        if let Some(a) = artist {
            self.recredit_by_hand(user_id, id, a).await?;
        }

        let res = sqlx::query(&crate::sql!(
            "UPDATE scrobbles SET
                sent_title = CASE WHEN COALESCE(?, title) <> title
                                  THEN COALESCE(sent_title, title) ELSE sent_title END,
                title = COALESCE(?, title),
                album = NULLIF(COALESCE(?, album), ''),
                mbid_recording = COALESCE(?, mbid_recording),
                mbid_release = COALESCE(?, mbid_release),
                chain_id = COALESCE(?, chain_id),
                -- **Not `COALESCE`.** The variant is rewritten whenever the
                -- chain is set, including to nothing: a listen moved from chain
                -- A to chain B must not keep a variant belonging to A, which
                -- would pair it with components that were never fitted
                -- together. `equipment_seconds` ignores such a pairing, so the
                -- hours stayed right and only the displayed setup was wrong —
                -- which is the kind of wrongness nobody notices. Sessions have
                -- rewritten both together since v0.54.0; listens did not.
                chain_variant_id = CASE WHEN ? IS NOT NULL THEN ? ELSE chain_variant_id END,
                listening_context = COALESCE(?, listening_context),
                format_type = COALESCE(?, format_type),
                codec = COALESCE(?, codec),
                artwork_url = CASE WHEN ? THEN NULL ELSE artwork_url END,
                caa_id = CASE WHEN ? THEN NULL ELSE caa_id END,
                caa_release_mbid = CASE WHEN ? THEN NULL ELSE caa_release_mbid END
             WHERE id = ? AND user_id = ?"
        ))
        .bind(title)
        .bind(title)
        .bind(album)
        .bind(mbid_recording)
        .bind(mbid_release)
        .bind(chain_id)
        .bind(chain_id)
        .bind(chain_variant_id)
        .bind(listening_context)
        .bind(format_type)
        .bind(codec)
        .bind(clear_artwork)
        .bind(clear_artwork)
        .bind(clear_artwork)
        .bind(id)
        .bind(user_id)
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected() > 0)
    }
    /// A person's own correction of a listen's artist: split like a sent one,
    /// and written everywhere the artist is read from. `artist_display` is what
    /// gets forwarded and `scrobble_artists` what charts count, so correcting
    /// `artist` alone left both naming the old one. The name it had is kept in
    /// `sent_artist`, where the duplicate check still knows it by.
    async fn recredit_by_hand(
        &self,
        user_id: i64,
        id: i64,
        artist: &str,
    ) -> Result<(), sqlx::Error> {
        let row: Option<(String, Option<String>, String, String)> = sqlx::query_as(&crate::sql!(
            "SELECT artist, artist_display, source_id, source_name FROM scrobbles
              WHERE id = ? AND user_id = ?"
        ))
        .bind(id)
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await?;
        let Some((primary, joined, source_id, source_name)) = row else { return Ok(()) };
        let artist = artist.trim();
        // The same credit back, in either form: nothing was corrected.
        if artist.is_empty() || artist == primary || joined.as_deref() == Some(artist) {
            return Ok(());
        }
        let mut play =
            Play::new(String::new(), artist.into(), 0, source_id.clone(), source_name.clone());
        let joined = normalise_credit(&mut play);
        let credit = play.artists.as_ref().filter(|a| a.len() > 1).map(|a| a.join("; "));
        sqlx::query(&crate::sql!(
            "UPDATE scrobbles SET
                sent_artist = COALESCE(sent_artist, artist_display, artist),
                artist = ?, artist_display = ?, artist_credit = ?, mbid_artist = NULL
              WHERE id = ? AND user_id = ?"
        ))
        .bind(&play.artist)
        .bind(joined)
        .bind(credit)
        .bind(id)
        .bind(user_id)
        .execute(&self.pool)
        .await?;
        let mut conn = self.pool.acquire().await?;
        Self::delete_artists_for_scrobbles(&mut conn, user_id, Some(id)).await?;
        drop(conn);
        self.link_scrobble_artists(user_id, &source_id, &source_name, &play).await
    }
    /// Delete a single listen owned by the user. Returns false if not found.
    ///
    /// Foreign keys are on, so a note attached to this listen has to go first —
    /// otherwise the delete fails outright. The note is about *this playing* of
    /// the track, so it has nothing to survive onto; notes about the record
    /// itself hang off an entity and are untouched.
    ///
    /// One transaction: a delete that fails part way must not have taken the
    /// note and left the listen.
    pub async fn delete_scrobble(&self, user_id: i64, id: i64) -> Result<bool, sqlx::Error> {
        let mut tx = crate::db::begin_write(&self.pool).await?;
        Self::delete_notes_for_scrobbles(&mut tx, user_id, Some(id)).await?;
        Self::delete_artists_for_scrobbles(&mut tx, user_id, Some(id)).await?;
        let res = sqlx::query(&crate::sql!("DELETE FROM scrobbles WHERE id = ? AND user_id = ?"))
            .bind(id)
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(res.rows_affected() > 0)
    }
    /// Delete ALL listens for the user, or none. Returns the number removed.
    pub async fn clear_scrobbles(&self, user_id: i64) -> Result<u64, sqlx::Error> {
        let mut tx = crate::db::begin_write(&self.pool).await?;
        Self::delete_notes_for_scrobbles(&mut tx, user_id, None).await?;
        Self::delete_artists_for_scrobbles(&mut tx, user_id, None).await?;
        let res = sqlx::query(&crate::sql!("DELETE FROM scrobbles WHERE user_id = ?"))
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(res.rows_affected())
    }
    /// Clear the credit rows for one listen, or for every listen this user has.
    ///
    /// The pool opens with `foreign_keys(true)`, so `scrobble_artists.scrobble_id`
    /// makes this mandatory before any listen is deleted — exactly the rule
    /// listen-attached notes already follow. The `delete_user_cascades_their_data`
    /// test caught this the moment the table was added, which is what it is for.
    async fn delete_artists_for_scrobbles(
        conn: &mut <Db as sqlx::Database>::Connection,
        user_id: i64,
        id: Option<i64>,
    ) -> Result<(), sqlx::Error> {
        match id {
            Some(id) => {
                sqlx::query(&crate::sql!(
                    "DELETE FROM scrobble_artists WHERE scrobble_id IN
                         (SELECT id FROM scrobbles WHERE id = ? AND user_id = ?)"
                ))
                .bind(id)
                .bind(user_id)
                .execute(&mut *conn)
                .await?;
            }
            None => {
                sqlx::query(&crate::sql!(
                    "DELETE FROM scrobble_artists WHERE scrobble_id IN
                         (SELECT id FROM scrobbles WHERE user_id = ?)"
                ))
                .bind(user_id)
                .execute(&mut *conn)
                .await?;
            }
        }
        Ok(())
    }
    /// Clear listen-attached notes (and their revisions) for one listen, or for
    /// every listen this user has when `id` is None.
    async fn delete_notes_for_scrobbles(
        conn: &mut <Db as sqlx::Database>::Connection,
        user_id: i64,
        id: Option<i64>,
    ) -> Result<(), sqlx::Error> {
        let ids: Vec<(i64,)> = match id {
            Some(id) => {
                sqlx::query_as(&crate::sql!(
                    "SELECT id FROM notes WHERE user_id = ? AND scrobble_id = ?"
                ))
                .bind(user_id)
                .bind(id)
                .fetch_all(&mut *conn)
                .await?
            }
            None => {
                sqlx::query_as(&crate::sql!(
                    "SELECT id FROM notes WHERE user_id = ? AND scrobble_id IS NOT NULL",
                ))
                .bind(user_id)
                .fetch_all(&mut *conn)
                .await?
            }
        };
        for (note_id,) in ids {
            sqlx::query(&crate::sql!("DELETE FROM note_revisions WHERE note_id = ?"))
                .bind(note_id)
                .execute(&mut *conn)
                .await?;
            sqlx::query(&crate::sql!("DELETE FROM notes WHERE id = ?"))
                .bind(note_id)
                .execute(&mut *conn)
                .await?;
        }
        Ok(())
    }
    /// A single listen by id, scoped to the user.
    pub async fn get_scrobble(
        &self,
        user_id: i64,
        id: i64,
    ) -> Result<Option<ScrobbleRecord>, sqlx::Error> {
        sqlx::query_as::<_, ScrobbleRecord>(&crate::sql!(
            "SELECT * FROM scrobbles WHERE id = ? AND user_id = ?",
        ))
        .bind(id)
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await
    }
    /// One page of a user's whole history for the backup export, newest first:
    /// every stored listen, skips included (#133). The same order as the
    /// History page, so paging is stable while nothing is written.
    pub async fn export_page(
        &self,
        user_id: i64,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<ScrobbleRecord>, sqlx::Error> {
        sqlx::query_as::<_, ScrobbleRecord>(&crate::sql!(
            "SELECT * FROM scrobbles WHERE user_id = ?
             ORDER BY timestamp DESC, id DESC LIMIT ? OFFSET ?",
        ))
        .bind(user_id)
        .bind(limit)
        .bind(offset)
        .fetch_all(&self.pool)
        .await
    }
    /// Every listen for a user, newest first — for full-backup export.
    pub async fn get_all_scrobbles(
        &self,
        user_id: i64,
    ) -> Result<Vec<ScrobbleRecord>, sqlx::Error> {
        sqlx::query_as::<_, ScrobbleRecord>(&crate::sql!(
            "SELECT * FROM scrobbles WHERE user_id = ? ORDER BY timestamp DESC, id DESC",
        ))
        .bind(user_id)
        .fetch_all(&self.pool)
        .await
    }
    /// Insert a historical listen from an import. Deduped like `save_scrobble`,
    /// but inserted as `imported` (not `pending`) so the outbound sink engine
    /// never re-scrobbles a back-fill to Last.fm/ListenBrainz. Returns true if
    /// a new row was inserted.
    pub async fn import_listen(
        &self,
        user_id: i64,
        play: &Play,
    ) -> Result<ImportOutcome, sqlx::Error> {
        self.import_listen_flagged(user_id, play, false).await
    }
    /// Import a listen, optionally marking it a skip.
    ///
    /// Skips are stored but never counted: they are excluded from listen counts,
    /// analytics and the history listing, and because imports land as `imported`
    /// rather than `pending` they are never forwarded to Last.fm either — a
    /// forwarded skip would be a wrong scrobble on a permanent record.
    pub async fn import_listen_flagged(
        &self,
        user_id: i64,
        play: &Play,
        skipped: bool,
    ) -> Result<ImportOutcome, sqlx::Error> {
        self.import_listen_detailed(user_id, play, skipped, ImportProvenance::default()).await
    }
    /// Fill in what an already-held listen never knew, from a duplicate copy of
    /// it that knew more. See [`fill_blanks`].
    ///
    /// An import used to drop a duplicate whole, which threw away every field
    /// the incoming copy carried. A ListenBrainz archive holds a full
    /// `mbid_mapping`, so re-importing a history you already have discarded
    /// free, authoritative metadata — and the enrichment backfill then went and
    /// bought it again through a rate-limited MusicBrainz search whose ranking
    /// is, by this codebase's own measurement, not even stable. Measured on a
    /// bare listen: the export's recording id was dropped and enrichment
    /// resolved a *different* one.
    ///
    /// Returns whether anything actually changed, so the caller can report
    /// enrichment separately from a plain duplicate.
    async fn enrich_existing(
        &self,
        id: i64,
        play: &Play,
        provenance: &ImportProvenance,
    ) -> Result<bool, sqlx::Error> {
        // Nothing to give: skip the read entirely. A Rockbox log carries no
        // MBIDs at all, so on that path this costs one comparison per listen
        // rather than a query.
        let has_anything = play.album.as_deref().is_some_and(|a| !a.trim().is_empty())
            || play.duration.is_some()
            || play.mbid_recording.is_some()
            || play.mbid_release.is_some()
            || play.mbid_artist.as_ref().is_some_and(|a| !a.is_empty())
            || play.caa_id.is_some()
            || play.caa_release_mbid.is_some()
            || play.track_number.is_some()
            || play.isrc.is_some()
            || play.artists.as_ref().is_some_and(|a| a.len() > 1)
            || provenance.spotify_track_id.is_some()
            || provenance.listened_ms.is_some()
            || !provenance.client.is_empty();
        if !has_anything {
            return Ok(false);
        }
        let mut conn = self.pool.acquire().await?;
        fill_blanks(&mut conn, id, play, provenance).await
    }
    /// What a held Spotify row knows that decides how a second copy of its
    /// play merges in: how long was heard, its length, whether that length is
    /// Spotify's own figure, and its verdict. `None` for any other row.
    async fn spotify_held(
        &self,
        user_id: i64,
        id: i64,
    ) -> Result<Option<SpotifyHeld>, sqlx::Error> {
        let row: Option<(Option<i64>, Option<i64>, bool, Option<String>)> =
            sqlx::query_as(&crate::sql!(
                "SELECT listened_ms, duration, skipped, additional_info FROM scrobbles
                 WHERE id = ? AND user_id = ? AND spotify_track_id IS NOT NULL"
            ))
            .bind(id)
            .bind(user_id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.map(|(heard, duration, skipped, info)| SpotifyHeld {
            heard,
            duration,
            skipped,
            // A relayed copy keeps the archive's `additional_info`, and with
            // it Spotify's `duration_ms`: so does a row a relayed copy merged
            // into, which takes the bag onto its blank.
            reported_length: info
                .and_then(|i| serde_json::from_str::<serde_json::Value>(&i).ok())
                .and_then(|v| v["duration_ms"].as_u64())
                .is_some_and(|ms| ms > 0),
        }))
    }
    /// Settle a Spotify play once a second copy of it has merged in: its
    /// length and its verdict. Returns whether the row changed.
    ///
    /// The same play arrives through two doors — Spotify's own export, and a
    /// ListenBrainz archive it was relayed through — and each judged it when
    /// it arrived, on what *it* knew of the track's length. The export knows a
    /// length only by guessing it from plays that ran to the end, and has none
    /// for a track that never did; the relayed copy has Spotify's own figure.
    /// Merging kept the first copy's length and verdict, so the import order
    /// decided 428 plays of one history (#107), and after a first fix still
    /// 26 (a guess the relayed copy contradicts) plus 2 (re-judged on the
    /// whole seconds stored rather than the milliseconds the other order
    /// used). So, whichever copy came first:
    ///
    /// - Spotify's own length beats a guess, and replaces it. The one place a
    ///   merge overwrites: the guess is ours, not something a source said.
    /// - A length beats none.
    /// - The verdict follows the length that won, in its exact milliseconds.
    ///
    /// Otherwise the row stays as it was judged: a guess does not move a
    /// guess, and a row with Spotify's figure already has the best one.
    async fn settle_spotify_play(
        &self,
        user_id: i64,
        id: i64,
        held: &SpotifyHeld,
        play: &Play,
        provenance: &ImportProvenance,
    ) -> Result<bool, sqlx::Error> {
        let Some(length) = provenance.spotify_length else { return Ok(false) };
        let replaces = length.reported && !held.reported_length;
        if !replaces && held.duration.is_some() {
            return Ok(false);
        }
        let Some(heard) = held.heard.or(provenance.listened_ms) else { return Ok(false) };
        let skipped = !crate::spotify::counts_as_listen(heard.max(0) as u64, Some(length.ms));
        // The length that won, as this copy stores it: onto a blank that is
        // what `fill_blanks` already wrote, over a guess it replaces it.
        let duration = play.duration.map(|d| d as i64).or(held.duration);
        if skipped == held.skipped && duration == held.duration {
            return Ok(false);
        }
        sqlx::query(&crate::sql!(
            "UPDATE scrobbles SET skipped = ?, duration = ? WHERE id = ? AND user_id = ?"
        ))
        .bind(skipped)
        .bind(duration)
        .bind(id)
        .bind(user_id)
        .execute(&self.pool)
        .await?;
        Ok(true)
    }
    /// Import a listen, keeping what the export knew about *where* it happened.
    ///
    /// Additive over `import_listen_flagged`: every field here is something one
    /// export format carries and the others don't, so the plain call stays the
    /// one to use unless you have something to put in these.
    pub async fn import_listen_detailed(
        &self,
        user_id: i64,
        play: &Play,
        skipped: bool,
        provenance: ImportProvenance,
    ) -> Result<ImportOutcome, sqlx::Error> {
        self.import_listen_in_run(user_id, play, skipped, provenance, &mut HashSet::new()).await
    }
    /// [`import_listen_detailed`], as one listen of a longer import.
    ///
    /// `claimed` is the rows this run has already matched a Spotify play to,
    /// and the caller keeps it across the run. A Spotify play has one key and
    /// one copy, so a listen held from elsewhere can be the copy of one play
    /// only. That matters once the import looks at *both* ends of a play: on
    /// repeat, a live copy stamped at the end of the first play sits exactly at
    /// the start of the second, and without this the second play would take it
    /// too and be lost whenever the second live copy is missing.
    ///
    /// [`import_listen_detailed`]: Self::import_listen_detailed
    pub async fn import_listen_in_run(
        &self,
        user_id: i64,
        play: &Play,
        skipped: bool,
        provenance: ImportProvenance,
        claimed: &mut HashSet<i64>,
    ) -> Result<ImportOutcome, sqlx::Error> {
        // The same rule `save_scrobble` applies, with the fuzzy check again
        // given the play as sent.
        let sent = play;
        let client = provenance.submission_client.as_deref();
        let done = self.prepare_listen(user_id, sent, client).await?;
        let (mut play, artist_display) = (done.play, done.joined);
        let mut held = self.existing_id(user_id, &play.source_id, &play.source_name).await?;
        // Two plays of one track begun in the same second share a Spotify key.
        // The row under it is this play only if it heard as much; otherwise
        // this is the other play, under a key of its own, and the row under
        // the plain key is not a copy of it for the fuzzy match either.
        if let (Some(id), Some(track_id), Some(heard)) =
            (held, provenance.spotify_track_id.as_deref(), provenance.listened_ms)
        {
            let other_play = self
                .spotify_held(user_id, id)
                .await?
                .and_then(|h| h.heard)
                .is_some_and(|h| h != heard);
            if other_play {
                claimed.insert(id);
                play.source_id = crate::spotify::other_play_source_id(
                    track_id,
                    play.timestamp as i64,
                    heard.max(0) as u64,
                );
                held = self.existing_id(user_id, &play.source_id, &play.source_name).await?;
            }
        }
        let play = &play;
        // A duplicate is no longer the end of it. The incoming copy may know
        // things the stored one never did — a ListenBrainz archive carries a
        // full `mbid_mapping` — and dropping it whole meant the enrichment
        // backfill later bought the same facts through a rate-limited search.
        // Nothing is ever overwritten; see `enrich_existing`.
        if held.is_none() {
            if let Some(previous) = provenance.previous_source_id.as_deref() {
                // Every key an importer wrote before `ImportProvenance` existed
                // was filed under `import`.
                held = self.existing_id(user_id, previous, "import").await?;
            }
        }
        if held.is_none() {
            held = self.import_fuzzy_match(user_id, sent, skipped, &provenance, claimed).await?;
        }
        if let Some(id) = held {
            // The held copy of a Spotify play as it was before this one
            // merged in; see `settle_spotify_play`.
            let spotify = match provenance.spotify_length {
                Some(_) => self.spotify_held(user_id, id).await?,
                None => None,
            };
            let enriched = self.enrich_existing(id, play, &provenance).await?;
            // The format too, onto blanks only (#132).
            let formatted = match &provenance.quality {
                Some(q) => self.fill_quality_blanks(user_id, id, q).await?,
                None => false,
            };
            // A Spotify play met through its second door is settled on what
            // the two copies know together (#107).
            let rejudged = match &spotify {
                Some(h) => self.settle_spotify_play(user_id, id, h, play, &provenance).await?,
                None => false,
            };
            return Ok(if enriched || formatted || rejudged {
                ImportOutcome::Enriched
            } else {
                ImportOutcome::Duplicate
            });
        }
        let mbid_artist_json =
            play.mbid_artist.as_ref().map(|arr| serde_json::to_string(arr).unwrap());
        // The same column and meaning `save_scrobble` writes: everyone credited,
        // when there was more than one. An import never wrote it, so a
        // ListenBrainz listen with a structured credit lost all but its primary.
        let artist_credit = play.artists.as_ref().filter(|a| a.len() > 1).map(|a| a.join("; "));
        sqlx::query(&crate::sql!(
            "INSERT INTO scrobbles (
                user_id, title, artist, artist_credit, artist_display, album, timestamp, duration, source_id,
                source_name, status, mbid_recording, mbid_release, mbid_release_group, mbid_artist,
                mbid_release_track, mbid_work, mbid_album_artist, album_artist, album_filed_under,
                caa_id, caa_release_mbid, isrc, submission_client, track_number, skipped,
                spotify_track_id, listened_ms, music_service, music_service_name, origin_url,
                media_player, media_player_version, submission_client_version, additional_info,
                sent_title, sent_artist, sent_album
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'imported', ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?,
                      ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"
        ))
        .bind(user_id)
        .bind(&play.title)
        .bind(&play.artist)
        .bind(&artist_credit)
        .bind(&artist_display)
        .bind(&play.album)
        .bind(play.timestamp as i64)
        .bind(play.duration.map(|d| d as i64))
        .bind(&play.source_id)
        .bind(&play.source_name)
        .bind(&play.mbid_recording)
        .bind(&play.mbid_release)
        .bind(&play.mbid_release_group)
        .bind(&mbid_artist_json)
        .bind(&play.mbid_release_track)
        .bind(&play.mbid_work)
        .bind(play.mbid_album_artist.as_ref().map(|a| serde_json::to_string(a).unwrap_or_default()))
        .bind(&play.album_artist)
        .bind(play.album_artist.as_deref().map(str::trim).filter(|a| !a.is_empty()))
        .bind(play.caa_id)
        .bind(&play.caa_release_mbid)
        .bind(&play.isrc)
        .bind(provenance.submission_client.as_deref().unwrap_or("import"))
        .bind(play.track_number)
        .bind(skipped)
        .bind(&provenance.spotify_track_id)
        .bind(provenance.listened_ms)
        .bind(&provenance.client.music_service)
        .bind(&provenance.client.music_service_name)
        .bind(&provenance.client.origin_url)
        .bind(&provenance.client.media_player)
        .bind(&provenance.client.media_player_version)
        .bind(&provenance.client.submission_client_version)
        .bind(&provenance.client.additional_info)
        .bind(&done.sent.title)
        .bind(&done.sent.artist)
        .bind(&done.sent.album)
        .execute(&self.pool)
        .await?;

        // An import writes its own INSERT rather than going through
        // `save_scrobble`, so it has to link its credits itself. Missing this
        // does not degrade gracefully: a listen with no row in
        // `scrobble_artists` is invisible to every artist page and every chart,
        // because those fan out over that table now. The startup backfill only
        // covers what was already stored, so an import run *after* the upgrade
        // would produce listens that simply do not appear anywhere.
        self.link_scrobble_artists(user_id, &play.source_id, &play.source_name, play).await?;

        // The audio format a Tapedeck export restores (#132), through the
        // writer the live paths use for a late report: blanks only.
        if let Some(q) = &provenance.quality {
            if let Some(id) = self.existing_id(user_id, &play.source_id, &play.source_name).await? {
                self.fill_quality_blanks(user_id, id, q).await?;
            }
        }
        // Then what was declared, which only fills a listen with no format.
        if let Some(d) = &provenance.declared {
            self.declare_format(user_id, &play.source_id, &play.source_name, d).await?;
        }

        Ok(ImportOutcome::Inserted)
    }
    /// The fuzzy half of an import's duplicate check: is this play already
    /// held under another key?
    ///
    /// For most imports this is exactly `fuzzy_existing_id`. A play out of a
    /// service's own export ([`KEYED_PER_PLAY`]) differs in two ways, both
    /// because its key names one play. As found with Spotify:
    ///
    /// * **Other Spotify rows are never candidates.** Two different keys are
    ///   two different plays; the exact key match above already caught the
    ///   same one. Before this, distinct skips of one track a few seconds apart
    ///   were merged — about a hundred in one export, every one of them a row
    ///   the job summary could not account for.
    /// * **Both ends are looked at.** The listen is stamped at its start, but a
    ///   live client relaying Spotify's recently-played endpoint stamps the
    ///   same play at its *end*, one whole play later. Measured on one export:
    ///   39 such pairs over four days, the imported `ts` equal to the live
    ///   `listened_at` within a second in every one, and only the plays under a
    ///   minute caught by the window. The start is tried first — it is what
    ///   the ListenBrainz spec says `listened_at` is — and the end only when
    ///   nothing is there.
    ///
    /// Rows already claimed by an earlier play of this run are passed over;
    /// see [`import_listen_in_run`](Self::import_listen_in_run).
    async fn import_fuzzy_match(
        &self,
        user_id: i64,
        play: &Play,
        skipped: bool,
        provenance: &ImportProvenance,
        claimed: &mut HashSet<i64>,
    ) -> Result<Option<i64>, sqlx::Error> {
        if !KEYED_PER_PLAY.contains(&play.source_name.as_str()) {
            return self.fuzzy_existing_id(user_id, play, skipped).await;
        }
        // A handful is plenty: the window is at most two minutes of one
        // user's history, and only rows of the same title are in it.
        const CANDIDATES: i64 = 8;
        // At the end, the old importer's relayed copies are left alone: they
        // are `db::relayed`'s to remove, which keeps this play at its start.
        let mut probes = vec![(play.timestamp as i64, false)];
        if let Some(end) = provenance.ended_at.filter(|e| *e > play.timestamp as i64) {
            probes.push((end, true));
        }
        for (at, at_end) in probes {
            let mut probe = play.clone();
            probe.timestamp = at.max(0) as u64;
            let source = Some(play.source_name.as_str());
            let found =
                self.fuzzy_candidates(user_id, &probe, skipped, source, at_end, CANDIDATES).await?;
            if let Some(id) = found.into_iter().find(|id| !claimed.contains(id)) {
                claimed.insert(id);
                return Ok(Some(id));
            }
        }
        Ok(None)
    }
}

/// The sources whose `source_id` names one play and no other, so two keys are
/// two plays however close together: a song on repeat is not a duplicate.
const KEYED_PER_PLAY: [&str; 4] = [
    crate::spotify::SOURCE_NAME,
    crate::exports::apple::SOURCE,
    crate::exports::takeout::MUSIC_SOURCE,
    crate::exports::takeout::VIDEO_SOURCE,
];

/// A held Spotify row, as `Database::settle_spotify_play` needs it.
#[derive(Debug)]
struct SpotifyHeld {
    heard: Option<i64>,
    duration: Option<i64>,
    skipped: bool,
    reported_length: bool,
}

/// One column a duplicate may write onto the row already held.
#[derive(Debug, PartialEq)]
pub(super) enum Fill {
    Text(&'static str, String),
    Int(&'static str, i64),
}

/// The sparse columns of one stored listen, read on whatever connection the
/// caller holds — the repair runs this inside its transaction.
pub(super) async fn sparse_columns(
    conn: &mut <Db as sqlx::Database>::Connection,
    id: i64,
) -> Result<Option<SparseColumns>, sqlx::Error> {
    sqlx::query_as::<_, SparseColumns>(&crate::sql!(
        "SELECT artist, artist_credit, album, duration, mbid_recording, mbid_release,
                mbid_release_group, mbid_release_track, mbid_work, mbid_album_artist,
                album_artist, mbid_artist, caa_id, caa_release_mbid, track_number, isrc,
                spotify_track_id, listened_ms, music_service, music_service_name, origin_url,
                media_player, media_player_version, submission_client_version, additional_info
           FROM scrobbles WHERE id = ?",
    ))
    .bind(id)
    .fetch_optional(&mut *conn)
    .await
}

/// Merge what `play` knows into the held row `id`, without overwriting
/// anything. Returns whether anything changed.
pub(super) async fn fill_blanks(
    conn: &mut <Db as sqlx::Database>::Connection,
    id: i64,
    play: &Play,
    provenance: &ImportProvenance,
) -> Result<bool, sqlx::Error> {
    let Some(held) = sparse_columns(conn, id).await? else {
        return Ok(false);
    };
    let (fills, credits) = blanks_to_fill(&held, play, provenance);
    if fills.is_empty() {
        return Ok(false);
    }
    let sets: Vec<String> = fills
        .iter()
        .map(|f| match f {
            Fill::Text(c, _) | Fill::Int(c, _) => format!("{c} = ?"),
        })
        .collect();
    let sql = format!("UPDATE scrobbles SET {} WHERE id = ?", sets.join(", "));
    let stmt = crate::sql!(&sql);
    let mut q = sqlx::query(&stmt);
    for f in &fills {
        q = match f {
            Fill::Text(_, v) => q.bind(v.clone()),
            Fill::Int(_, v) => q.bind(*v),
        };
    }
    q.bind(id).execute(&mut *conn).await?;

    // The same rows `link_scrobble_artists` writes, for the credits the held
    // listen did not have. The primary is already there and is skipped by the
    // key.
    for (position, name, mbid) in credits {
        sqlx::query(&crate::sql!(
            "INSERT INTO scrobble_artists (scrobble_id, artist_key, name, position, mbid)
             VALUES (?, ?, ?, ?, ?) ON CONFLICT DO NOTHING",
        ))
        .bind(id)
        .bind(Database::artist_key(&name))
        .bind(&name)
        .bind(position as i64)
        .bind(mbid)
        .execute(&mut *conn)
        .await?;
    }
    Ok(true)
}

/// What a duplicate copy may fill on the row already held, and which credits it
/// adds — the one merge rule for an import that meets a listen it has, and for
/// the repair that removes a copy.
///
/// **Only ever fills a blank; never overwrites.** That is what keeps an import
/// from being able to rewrite history you already trust. Artist and title are
/// not touchable at all — they are the identity the row was matched on.
///
/// **A fact goes only where it is true.** Two copies of one play can disagree
/// about the record it was on: Spotify's export said *Sainte-Victoire* where
/// ListenBrainz mapped the same play to the compilation *25 Ans Ultratop*. What
/// describes the *recording* — its MBID, ISRC, length, artists, Spotify id — is
/// true of the play whichever record it came from and always fills a blank.
/// What describes the *release* — its MBID and group, cover art, track number
/// — is filled only when both copies name the same album (or the held one names
/// none, and takes the copy's; or neither names one). Filling them across albums would put a
/// compilation's cover on the studio album and a 31 on its track number.
///
/// **Credits merge when the copy credits the held artist.** The export names
/// the primary ("A.R. Rahman"), ListenBrainz everyone ("A.R. Rahman, Lady
/// Kash"); when the held artist is one of the copy's credited names, the held
/// listen gains the others. A copy crediting different people adds nothing.
///
/// `caa_id = -1` counts as blank: it is the tombstone for "asked the Cover Art
/// Archive, nothing there", and a real id is the answer it was standing in for.
pub(super) fn blanks_to_fill(
    held: &SparseColumns,
    play: &Play,
    provenance: &ImportProvenance,
) -> (Vec<Fill>, Vec<(usize, String, Option<String>)>) {
    let blank = |s: &Option<String>| s.as_deref().map(str::trim).unwrap_or("").is_empty();
    let given = |s: &Option<String>| {
        s.as_deref().map(str::trim).filter(|v| !v.is_empty()).map(str::to_string)
    };
    let mut fills = Vec::new();

    // ── The recording: true whichever record it was played from ──
    if blank(&held.mbid_recording) {
        if let Some(v) = given(&play.mbid_recording) {
            fills.push(Fill::Text("mbid_recording", v));
        }
    }
    if blank(&held.isrc) {
        if let Some(v) = given(&play.isrc) {
            fills.push(Fill::Text("isrc", v));
        }
    }
    // The work a recording performs is as true of it as its MBID.
    if blank(&held.mbid_work) {
        if let Some(v) = given(&play.mbid_work) {
            fills.push(Fill::Text("mbid_work", v));
        }
    }
    if held.duration.is_none() {
        if let Some(d) = play.duration {
            fills.push(Fill::Int("duration", d as i64));
        }
    }
    // Positional, like the credits it belongs to: element N is the Nth credited
    // artist. So it crosses only between rows naming the same artist — filled
    // from a copy credited "Boyz II Men, Mariah Carey", a "Mariah Carey"
    // listen would carry Boyz II Men's id as hers. "[]" is a stored empty
    // list, which knows no more than NULL does.
    let held_artists_blank = artist_matches(&play.artist, &held.artist)
        && held
            .mbid_artist
            .as_deref()
            .map(str::trim)
            .unwrap_or("")
            .trim_matches(['[', ']', ' '])
            .is_empty();
    if held_artists_blank {
        if let Some(a) = play.mbid_artist.as_ref().filter(|a| !a.is_empty()) {
            fills.push(Fill::Text(
                "mbid_artist",
                serde_json::to_string(a).unwrap_or_else(|_| "[]".into()),
            ));
        }
    }
    if blank(&held.spotify_track_id) {
        if let Some(v) = given(&provenance.spotify_track_id) {
            fills.push(Fill::Text("spotify_track_id", v));
        }
    }
    // How much of it was heard is a fact about this playing, and every copy
    // of one play heard the same amount. Filling it is what lets re-importing
    // an archive backfill a history imported before the field was read.
    if held.listened_ms.is_none() {
        if let Some(ms) = provenance.listened_ms.filter(|ms| *ms >= 0) {
            fills.push(Fill::Int("listened_ms", ms));
        }
    }
    // Where it was played and what played it: true of this playing whichever
    // record it was on, like the amount heard.
    let client = &provenance.client;
    for (column, held_value, given_value) in [
        ("music_service", &held.music_service, &client.music_service),
        ("music_service_name", &held.music_service_name, &client.music_service_name),
        ("origin_url", &held.origin_url, &client.origin_url),
        ("media_player", &held.media_player, &client.media_player),
        ("media_player_version", &held.media_player_version, &client.media_player_version),
        (
            "submission_client_version",
            &held.submission_client_version,
            &client.submission_client_version,
        ),
        ("additional_info", &held.additional_info, &client.additional_info),
    ] {
        if blank(held_value) {
            if let Some(v) = given(given_value) {
                fills.push(Fill::Text(column, v));
            }
        }
    }

    // ── The release: only with the album it describes ──
    let incoming_album = given(&play.album);
    // Neither naming an album leaves nothing for a release id to contradict;
    // a copy naming none against a held album does not say which it meant.
    let same_album = match (&incoming_album, given(&held.album)) {
        (Some(a), Some(h)) => normalise_artist(a) == normalise_artist(&h),
        (Some(_), None) | (None, None) => true,
        (None, Some(_)) => false,
    };
    if blank(&held.album) {
        if let Some(a) = incoming_album {
            fills.push(Fill::Text("album", a));
        }
    }
    if same_album {
        if blank(&held.mbid_release) {
            if let Some(v) = given(&play.mbid_release) {
                fills.push(Fill::Text("mbid_release", v));
            }
        }
        if blank(&held.mbid_release_group) {
            if let Some(v) = given(&play.mbid_release_group) {
                fills.push(Fill::Text("mbid_release_group", v));
            }
        }
        if blank(&held.mbid_release_track) {
            if let Some(v) = given(&play.mbid_release_track) {
                fills.push(Fill::Text("mbid_release_track", v));
            }
        }
        let held_album_artist_blank = held
            .mbid_album_artist
            .as_deref()
            .unwrap_or("")
            .trim_matches(['[', ']', ' '])
            .is_empty();
        if blank(&held.album_artist) {
            if let Some(v) = given(&play.album_artist) {
                // A known album artist is what files the record, so it
                // moves the album with it.
                fills.push(Fill::Text("album_filed_under", v.clone()));
                fills.push(Fill::Text("album_artist", v));
            }
        }
        if held_album_artist_blank {
            if let Some(a) = play.mbid_album_artist.as_ref().filter(|a| !a.is_empty()) {
                fills.push(Fill::Text(
                    "mbid_album_artist",
                    serde_json::to_string(a).unwrap_or_else(|_| "[]".into()),
                ));
            }
        }
        if held.caa_id.is_none_or(|c| c <= 0) {
            if let Some(c) = play.caa_id.filter(|c| *c > 0) {
                fills.push(Fill::Int("caa_id", c));
            }
        }
        if blank(&held.caa_release_mbid) {
            if let Some(v) = given(&play.caa_release_mbid) {
                fills.push(Fill::Text("caa_release_mbid", v));
            }
        }
        if held.track_number.is_none() {
            if let Some(n) = play.track_number {
                fills.push(Fill::Int("track_number", n as i64));
            }
        }
    }

    // ── Who else is credited ──
    let mut credits = Vec::new();
    if blank(&held.artist_credit) {
        if let Some(names) = play.artists.as_ref().filter(|a| a.len() > 1) {
            if names.iter().any(|n| artist_matches(n, &held.artist)) {
                fills.push(Fill::Text("artist_credit", names.join("; ")));
                let mbids = play.mbid_artist.as_deref().unwrap_or(&[]);
                credits = names
                    .iter()
                    .enumerate()
                    .map(|(i, n)| {
                        (i, n.clone(), mbids.get(i).filter(|m| !m.trim().is_empty()).cloned())
                    })
                    .collect();
            }
        }
    }
    (fills, credits)
}

/// A stored listen as a `Play`, carrying the columns a merge reads — so the
/// repair can hand a copy it is about to delete to the same rule an import
/// uses.
/// What a stored copy says about where it was played, so a repair that
/// removes the copy keeps it on the listen it keeps (blanks only, like
/// everything else `fill_blanks` merges).
pub(super) fn client_from_sparse(s: &SparseColumns) -> crate::models::ClientReport {
    crate::models::ClientReport {
        music_service: s.music_service.clone(),
        music_service_name: s.music_service_name.clone(),
        origin_url: s.origin_url.clone(),
        media_player: s.media_player.clone(),
        media_player_version: s.media_player_version.clone(),
        submission_client_version: s.submission_client_version.clone(),
        additional_info: s.additional_info.clone(),
    }
}

pub(super) fn play_from_sparse(title: &str, s: &SparseColumns) -> Play {
    let mut p = Play::new(title.into(), s.artist.clone(), 0, String::new(), String::new());
    p.album = s.album.clone();
    p.duration = s.duration.map(|d| d.max(0) as u64);
    p.mbid_recording = s.mbid_recording.clone();
    p.mbid_release = s.mbid_release.clone();
    p.mbid_release_group = s.mbid_release_group.clone();
    p.mbid_release_track = s.mbid_release_track.clone();
    p.mbid_work = s.mbid_work.clone();
    p.mbid_album_artist = s.mbid_album_artist.as_deref().and_then(|j| serde_json::from_str(j).ok());
    p.album_artist = s.album_artist.clone();
    p.mbid_artist = s.mbid_artist.as_deref().and_then(|j| serde_json::from_str(j).ok());
    p.caa_id = s.caa_id;
    p.caa_release_mbid = s.caa_release_mbid.clone();
    p.track_number = s.track_number.map(|n| n as i32);
    p.isrc = s.isrc.clone();
    p.artists = s
        .artist_credit
        .as_deref()
        .map(|c| {
            c.split(';').map(|n| n.trim().to_string()).filter(|n| !n.is_empty()).collect::<Vec<_>>()
        })
        .filter(|a| a.len() > 1);
    p
}

#[cfg(test)]
mod merge_tests {
    use super::*;

    /// The play as the Spotify export holds it: its own album, no MBIDs.
    fn held() -> SparseColumns {
        SparseColumns {
            artist: "Clara Luciani".into(),
            artist_credit: None,
            album: Some("Sainte-Victoire".into()),
            duration: Some(194),
            mbid_recording: None,
            mbid_release: None,
            mbid_release_group: None,
            mbid_release_track: None,
            mbid_work: None,
            mbid_album_artist: None,
            album_artist: None,
            mbid_artist: None,
            caa_id: None,
            caa_release_mbid: None,
            track_number: None,
            isrc: None,
            spotify_track_id: Some("7ixCRBD0FZMRBeOBhTu2KD".into()),
            listened_ms: None,
            music_service: None,
            music_service_name: None,
            origin_url: None,
            media_player: None,
            media_player_version: None,
            submission_client_version: None,
            additional_info: None,
        }
    }

    /// The same play as ListenBrainz mapped it — to a compilation.
    fn relayed() -> Play {
        let mut p =
            Play::new("La grenade".into(), "Clara Luciani".into(), 0, String::new(), String::new());
        p.album = Some("25 Ans Ultratop".into());
        p.duration = Some(194);
        p.mbid_recording = Some("68dfb551-6462-4f77-a2cb-71271f4733d2".into());
        p.mbid_release = Some("e653264c-420a-4116-8552-1f1f1f70c3d1".into());
        p.mbid_artist = Some(vec!["a6386935-e6ee-4aaa-aaa8-70f56b79bc29".into()]);
        p.caa_id = Some(25015720640);
        p.caa_release_mbid = Some("4aeeff6b-104c-41c7-9f96-854ea0718be0".into());
        p.track_number = Some(31);
        p
    }

    fn columns(fills: &[Fill]) -> Vec<&'static str> {
        fills
            .iter()
            .map(|f| match f {
                Fill::Text(c, _) | Fill::Int(c, _) => *c,
            })
            .collect()
    }

    /// The recording is the same whichever record it was played from; the
    /// compilation's release, cover and track 31 belong to the compilation.
    #[test]
    fn recording_facts_cross_albums_and_release_facts_do_not() {
        let (fills, credits) = blanks_to_fill(&held(), &relayed(), &ImportProvenance::default());
        assert_eq!(columns(&fills), vec!["mbid_recording", "mbid_artist"]);
        assert!(credits.is_empty());
    }

    /// A second copy of a listen brings what its client said about where it
    /// played only into blanks: what the held copy already says stands (#105).
    #[test]
    fn client_facts_fill_blanks_only() {
        let mut h = held();
        h.music_service = Some("spotify.com".into());
        let provenance = ImportProvenance {
            client: crate::models::ClientReport::from_additional_info(&serde_json::json!({
                "music_service": "youtube.com",
                "media_player": "Pano Scrobbler",
                "origin_url": "https://open.spotify.com/track/7ixCRBD0FZMRBeOBhTu2KD"
            })),
            ..Default::default()
        };
        let (fills, _) = blanks_to_fill(&h, &relayed(), &provenance);
        let cols = columns(&fills);
        assert!(!cols.contains(&"music_service"), "held: {cols:?}");
        assert!(fills.contains(&Fill::Text("media_player", "Pano Scrobbler".into())));
        assert!(cols.contains(&"origin_url") && cols.contains(&"additional_info"), "{cols:?}");
    }

    /// The same album however it is spelled, or none held at all: the release
    /// facts come too.
    #[test]
    fn release_facts_come_with_their_album() {
        let mut h = held();
        h.album = Some("25 ans ULTRATOP".into());
        let (fills, _) = blanks_to_fill(&h, &relayed(), &ImportProvenance::default());
        assert_eq!(
            columns(&fills),
            vec![
                "mbid_recording",
                "mbid_artist",
                "mbid_release",
                "caa_id",
                "caa_release_mbid",
                "track_number"
            ]
        );

        h.album = None;
        let (fills, _) = blanks_to_fill(&h, &relayed(), &ImportProvenance::default());
        assert!(fills.contains(&Fill::Text("album", "25 Ans Ultratop".into())));
        assert!(fills.contains(&Fill::Int("track_number", 31)));
    }

    /// The export names the primary, ListenBrainz everyone; the held listen
    /// gains the rest. A copy crediting other people gives nothing.
    #[test]
    fn credits_merge_only_onto_an_artist_they_include() {
        let mut h = held();
        h.artist = "A.R. Rahman".into();
        let mut p = relayed();
        p.artists = Some(vec!["A.R. Rahman".into(), "Lady Kash".into()]);
        p.mbid_artist = Some(vec!["rahman-mbid".into(), "kash-mbid".into()]);
        let (fills, credits) = blanks_to_fill(&h, &p, &ImportProvenance::default());
        assert!(fills.contains(&Fill::Text("artist_credit", "A.R. Rahman; Lady Kash".into())));
        assert_eq!(credits[1], (1, "Lady Kash".into(), Some("kash-mbid".into())));

        h.artist = "Mariah Carey".into();
        p.artists = Some(vec!["Boyz II Men".into(), "New York Symphonic Arts Ensemble".into()]);
        let (fills, credits) = blanks_to_fill(&h, &p, &ImportProvenance::default());
        assert!(!columns(&fills).contains(&"artist_credit") && credits.is_empty());
    }

    /// Artist ids are positional; a copy crediting someone else keeps them.
    #[test]
    fn artist_ids_cross_only_between_the_same_artist() {
        let mut h = held();
        h.artist = "Mariah Carey".into();
        let mut p = relayed();
        p.artist = "Boyz II Men, Mariah Carey".into();
        let (fills, _) = blanks_to_fill(&h, &p, &ImportProvenance::default());
        assert!(!columns(&fills).contains(&"mbid_artist"));
    }

    /// Nothing held is ever replaced, and a tombstoned cover is a blank.
    #[test]
    fn nothing_held_is_overwritten() {
        let mut h = held();
        h.album = Some("25 Ans Ultratop".into());
        h.mbid_recording = Some("other-recording".into());
        h.mbid_release = Some("other-release".into());
        h.mbid_artist = Some(r#"["someone"]"#.into());
        h.caa_id = Some(-1);
        h.caa_release_mbid = Some("x".into());
        h.track_number = Some(2);
        let (fills, _) = blanks_to_fill(&h, &relayed(), &ImportProvenance::default());
        assert_eq!(fills, vec![Fill::Int("caa_id", 25015720640)]);
    }
}
