//! Writing and reading listens.
//!
//! `exists` and `fuzzy_exists` deliberately carry **no** `skipped = FALSE`
//! filter: a skipped listen still occupies its `source_id` and must still
//! dedup. Everything that *counts* listens must filter; these two must not.

use super::*;

/// The History filter, shared by the page query and its count so the total can
/// never disagree with the rows. Binds: user, then each filter twice.
const HISTORY_WHERE: &str = "WHERE user_id = ? AND skipped = FALSE
               AND (? IS NULL OR LOWER(artist || ' ' || COALESCE(artist_credit, '')) LIKE '%' || LOWER(?) || '%')
               AND (? IS NULL OR LOWER(album) LIKE '%' || LOWER(?) || '%')
               AND (? IS NULL OR LOWER(title) LIKE '%' || LOWER(?) || '%')
               AND (? IS NULL OR LOWER(artist) = LOWER(?)) AND (? IS NULL OR LOWER(title) = LOWER(?))
               AND (? IS NULL OR timestamp >= ?)
               AND (? IS NULL OR timestamp <= ?)
               AND (? IS NULL OR (company IS NOT NULL) = ?)
               AND (? IS NULL OR COALESCE(music_service_name, music_service) = ?)
               AND (? IS NULL OR media_player = ?)
                AND COALESCE(?, medium) = medium AND COALESCE(?, '') <> medium
               AND (? IS NULL OR submission_client = ?)
               AND (? IS NULL OR LOWER(title || ' ' || COALESCE(album, '') || ' ' || artist || ' '
                        || COALESCE(artist_credit, '') || ' ' || COALESCE(artist_display, ''))
                      LIKE '%' || LOWER(?) || '%')";

/// What History is narrowed to (#155). Every field is optional; the same
/// filter drives the page, its total and "assign all N matching to a
/// chain", so the three can never disagree. Text fields match as substrings,
/// case-insensitively; the three source fields match exactly, as the facet
/// list gives them.
#[derive(Debug, Default, Clone)]
pub struct HistoryFilter {
    pub artist: Option<String>,
    pub album: Option<String>,
    pub track: Option<String>,
    /// Those two whole: the listens of one track and no other.
    pub is_artist: Option<String>,
    pub is_track: Option<String>,
    pub after: Option<i64>,
    pub before: Option<i64>,
    pub social: Option<bool>,
    /// The service's name as the client sent it (`music_service_name`),
    /// else its domain (`music_service`).
    pub music_service: Option<String>,
    pub media_player: Option<String>,
    /// What it was heard on, exactly: `live` is a concert.
    pub medium: Option<String>,
    pub without_medium: Option<String>,
    pub submission_client: Option<String>,
    /// Anywhere in the title, release or anyone credited.
    pub q: Option<String>,
}

/// Bind a [`HistoryFilter`] after the user id, each value twice, in
/// `HISTORY_WHERE`'s order.
macro_rules! bind_history {
    ($q:expr, $user:expr, $f:expr) => {{
        let f: &HistoryFilter = $f;
        let blank = |v: &Option<String>| {
            v.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned)
        };
        let (artist, album, track) = (blank(&f.artist), blank(&f.album), blank(&f.track));
        let (medium, without) = (blank(&f.medium), blank(&f.without_medium));
        let (svc, player, client, q) = (
            blank(&f.music_service),
            blank(&f.media_player),
            blank(&f.submission_client),
            blank(&f.q),
        );
        $q.bind($user)
            .bind(artist.clone())
            .bind(artist)
            .bind(album.clone())
            .bind(album)
            .bind(track.clone())
            .bind(track)
            .bind(f.is_artist.clone())
            .bind(f.is_artist.clone())
            .bind(f.is_track.clone())
            .bind(f.is_track.clone())
            .bind(f.after)
            .bind(f.after)
            .bind(f.before)
            .bind(f.before)
            .bind(f.social)
            .bind(f.social)
            .bind(svc.clone())
            .bind(svc)
            .bind(player.clone())
            .bind(player)
            .bind(medium)
            .bind(without)
            .bind(client.clone())
            .bind(client)
            .bind(q.clone())
            .bind(q)
    }};
}

impl Database {
    /// Should this listen be kept from forwarding because the track is short?
    /// See [`ListenDisposition::short`]. The dry run asks the same question.
    pub async fn holds_back_short(
        &self,
        user_id: i64,
        duration_secs: Option<u64>,
    ) -> Result<bool, sqlx::Error> {
        if !ListenDisposition::is_short(duration_secs) {
            return Ok(false);
        }
        let prefs = self.get_preferences(user_id).await?;
        Ok(!ListenDisposition::forwards_short_tracks(&prefs))
    }

    /// Store one listen.
    ///
    /// `disposition` decides whether the row is ever forwarded. It used to be
    /// hardcoded to `'pending'`, which meant an ingest-path backfill
    /// (`listen_type: "import"`) was indistinguishable from a live listen and
    /// got scrobbled onward — rewriting the user's real Last.fm history. Pass
    /// `ListenDisposition::LIVE` only for something that just played.
    #[allow(clippy::too_many_arguments)]
    pub async fn save_scrobble(
        &self,
        user_id: i64,
        play: &Play,
        quality: Option<&AudioQuality>,
        device_id: Option<i64>,
        chain_id: Option<i64>,
        // Which variant of that chain was fitted. Sits immediately beside
        // `chain_id` because the two only mean anything together: a variant
        // belongs to exactly one chain, and pairing one with a different chain
        // resolves to components that were never fitted at the same time.
        //
        // Almost always `None` at write time, and that is correct — a scrobble
        // client has no idea which stylus is in the headshell. The paths that
        // legitimately know are the shelf (you told it) and retagging a sitting
        // afterwards.
        chain_variant_id: Option<i64>,
        listening_context: Option<&str>,
        submission_client: Option<&str>,
        source_ref: Option<i64>,
        disposition: ListenDisposition,
    ) -> Result<bool, sqlx::Error> {
        // A short track is a listen but stays here unless the listener asked
        // for those to be forwarded (#135). Only asked of a listen that would
        // otherwise go out, and only a short one costs the preferences read.
        let disposition = if disposition.status() == "pending" {
            ListenDisposition {
                short: self.holds_back_short(user_id, play.duration).await?,
                ..disposition
            }
        } else {
            disposition
        };
        // One primary in `artist`, everyone in `artists`. The fuzzy check gets
        // the play as sent, so it can compare both spellings (see
        // `fuzzy_existing_id`); normalising first would leave it only the primary.
        // Their own rules (#207) run in the same step.
        let sent = play;
        let done = self.prepare_listen(user_id, sent, submission_client).await?;
        let (play, artist_display) = (&done.play, done.joined);
        // Held for a look: stored as any listen, and not forwarded until its
        // owner lets it go.
        let hold = done.review.filter(|_| !disposition.imported && !disposition.skipped);
        let status = if hold.is_some() { "imported" } else { disposition.status() };
        // The same listen again, from the same source: a client retrying, or
        // resending once it knows the format. Its blanks are filled too (#66).
        if let Some(existing) =
            self.existing_id(user_id, &play.source_id, &play.source_name).await?
        {
            self.fill_from_copy(user_id, existing, quality, play).await;
            return Ok(false);
        }
        if let Some(existing) = self.fuzzy_existing_id(user_id, sent, disposition.skipped).await? {
            debug!("Skipping duplicate play (fuzzy match): {} - {}", play.artist, play.title);
            // The same play from a second path: a scrobbling app and the
            // server it streams from both counting it. Whichever arrives first
            // is kept, which used to mean the second copy's format was thrown
            // away with it whenever the app won the race.
            self.fill_from_copy(user_id, existing, quality, play).await;
            return Ok(false);
        }
        let mbid_artist_json =
            play.mbid_artist.as_ref().map(|arr| serde_json::to_string(arr).unwrap());
        let mbid_album_artist_json =
            play.mbid_album_artist.as_ref().map(|arr| serde_json::to_string(arr).unwrap());
        let mut q = quality.cloned().unwrap_or_default();
        // **One format is one spelling**, folded here because this is the one
        // place every write path goes through: ingest, Plex, Jellyfin/Emby,
        // Navidrome, Roon, the shelf and the importers. Each of those quoted
        // whatever its upstream called the format and stored it raw, so `FLAC`
        // and `flac` were two grouping keys. Doing it per source is six places
        // to remember and one to forget.
        q.normalise();
        // Scored here, where both the medium and the owner are known: ingest
        // scored it as a digital listen with the default weights, and only an
        // analog listen's score depends on the owner's (#162).
        let medium = crate::scoring::Medium::for_listen(
            &play.source_name,
            &play.source_id,
            submission_client,
        );
        let prefs = if medium.is_analog() {
            self.scoring_prefs(user_id).await
        } else {
            crate::scoring::Prefs::default()
        };
        q.quality_score = crate::scoring::score(&q, medium, &prefs);

        // Everyone credited, when the source named more than one. `artist` is
        // the primary — for a film soundtrack the music director, which is how
        // the record is filed and what gets forwarded — and this keeps the
        // performers rather than discarding them. Same column and same meaning
        // as `fold_artist_credit`: the fuller form of the credit.
        let artist_credit = play.artists.as_ref().filter(|a| a.len() > 1).map(|a| a.join("; "));

        // What was on at the chain's slots when this was played, unless the
        // caller named it (an output that picks the earbuds by itself, the
        // shelf). Here rather than at each caller for the reason the format
        // fold above is: every write path comes through this one.
        let chain_variant_id = match (chain_id, chain_variant_id) {
            (Some(c), None) => self.fitted_variant(user_id, c, play.timestamp as i64).await?,
            (_, v) => v,
        };

        sqlx::query(&crate::sql!(
            "INSERT INTO scrobbles (
                user_id, title, artist, artist_credit, artist_display, album, timestamp, duration,
                source_id, source_name, status, skipped,
                mbid_recording, mbid_release, mbid_artist,
                mbid_release_group, mbid_release_track, mbid_work, mbid_album_artist,
                album_artist, album_filed_under, caa_id, caa_release_mbid, isrc,
                format_type, codec, bitrate, sample_rate, bit_depth, channels,
                container, source_quality, is_lossless,
                dsd_rate, dsd_multiplier, dsd_to_pcm_converted,
                delivery_codec, delivery_bitrate, delivery_sample_rate, delivery_bit_depth,
                is_transcoded, transcode_reason, quality_score,
                device_id, chain_id, chain_variant_id, listening_context, submission_client,
                track_number, source_ref, medium, sent_title, sent_artist, sent_album
            ) VALUES (
                ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?,
                ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?,
                ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?,
                ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?,
                ?, ?, ?, ?, ?, ?, ?, ?, ?, ?
            )"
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
        .bind(status)
        .bind(disposition.skipped)
        .bind(&play.mbid_recording)
        .bind(&play.mbid_release)
        .bind(&mbid_artist_json)
        .bind(&play.mbid_release_group)
        .bind(&play.mbid_release_track)
        .bind(&play.mbid_work)
        .bind(&mbid_album_artist_json)
        .bind(&play.album_artist)
        .bind(play.album_artist.as_deref().map(str::trim).filter(|a| !a.is_empty()))
        .bind(play.caa_id)
        .bind(&play.caa_release_mbid)
        .bind(&play.isrc)
        .bind(&q.format_type)
        .bind(&q.codec)
        .bind(q.bitrate)
        .bind(q.sample_rate)
        .bind(q.bit_depth.map(|v| v as i32))
        .bind(q.channels.map(|v| v as i32))
        .bind(&q.container)
        .bind(&q.source_quality)
        .bind(q.is_lossless)
        .bind(q.dsd_rate)
        .bind(q.dsd_multiplier.map(|v| v as i32))
        .bind(q.dsd_to_pcm_converted)
        .bind(&q.delivery_codec)
        .bind(q.delivery_bitrate)
        .bind(q.delivery_sample_rate)
        .bind(q.delivery_bit_depth)
        .bind(q.is_transcoded)
        .bind(&q.transcode_reason)
        .bind(q.quality_score)
        .bind(device_id)
        .bind(chain_id)
        .bind(chain_variant_id)
        .bind(listening_context)
        .bind(submission_client)
        .bind(play.track_number)
        .bind(source_ref)
        .bind(medium.as_str())
        .bind(&done.sent.title)
        .bind(&done.sent.artist)
        .bind(&done.sent.album)
        .execute(&self.pool)
        .await?;
        if let Some(rule) = &hold {
            let forwards = disposition.status() == "pending";
            self.hold_for_review(user_id, &play.source_id, &play.source_name, rule, forwards)
                .await?;
        }

        // Who actually played it. Written here rather than at each source,
        // because there are six write paths and a source that forgot would
        // produce a listen whose performers are simply absent from every chart
        // — with nothing erroring to say so, which is how the credit was lost
        // in the first place.
        self.link_scrobble_artists(user_id, &play.source_id, &play.source_name, play).await?;

        // The listening profile that was on, for a listen nothing reported a
        // format for (#155). Here so a polled source without one (Roon) gets
        // it too; ingest adds the rules, which need what the client named.
        // A concert has no format to declare.
        if quality.is_none_or(|q| q.is_blank())
            && !disposition.imported
            && !disposition.skipped
            && medium != crate::scoring::Medium::Live
        {
            let at = play.timestamp as i64;
            if let Some(d) = self.format_to_declare(user_id, at, None).await? {
                self.declare_format(user_id, &play.source_id, &play.source_name, &d).await?;
            }
        }

        // Offer it to anyone else in the sitting, if there is one.
        //
        // **Live and unskipped only**, and the guard is here rather than inside
        // `capture_into_spool` so the cost is visible at the call site: an
        // import must not fan out, or twenty thousand backfilled rows become
        // twenty thousand offers in somebody's inbox — a backfill is not a
        // sitting. A skip is not offered either, for the reason a skip is never
        // counted anywhere else.
        //
        // Costs one indexed lookup returning no rows when nothing is running,
        // which is almost always. That is affordable per *live* listen — a
        // handful an hour — and would not be per imported one.
        if !disposition.imported && !disposition.skipped {
            self.capture_into_spool(user_id, play).await?;
        }

        // Its owner's own script, if they have one (#181). An import waits for
        // the worker's next look rather than waking it for every row.
        if !disposition.imported {
            crate::luau::worker::wake();
        }

        Ok(true)
    }
    /// Record what a pushing client observed about how the track played.
    ///
    /// A follow-up write rather than three more arguments on `save_scrobble`,
    /// and both halves of that are deliberate.
    ///
    /// `save_scrobble` has 53 call sites. Threading positional `Option`s
    /// through all of them is the edit this codebase has already got wrong
    /// once — a variant id landed in `source_ref`'s slot, compiled cleanly
    /// because both are `Option<i64>`, and silently did nothing. Three more
    /// nullable parameters of three different types is the same trap with more
    /// surface.
    ///
    /// The usual objection to insert-then-update is the one `physical.rs` hit:
    /// a row that is briefly `'pending'` can be caught mid-flight by a flush
    /// tick and forwarded. That objection does not reach here, and the reason
    /// is exactly why these fields live apart from [`ListenDisposition`] —
    /// nothing reads them, nothing forwards on them, and no tick is racing for
    /// them. They are a note about the listen, not a decision about it.
    ///
    /// Keyed on `(user_id, source_id, source_name)`, the unique key
    /// `link_scrobble_artists` already uses, rather than a
    /// `last_insert_rowid()`.
    pub async fn set_listen_playback(
        &self,
        user_id: i64,
        source_id: &str,
        source_name: &str,
        report: &PlaybackReport,
    ) -> Result<(), sqlx::Error> {
        Self::playback_on(&self.pool, user_id, source_id, source_name, report).await
    }

    async fn playback_on<'e, E: sqlx::Executor<'e, Database = Db>>(
        ex: E,
        user_id: i64,
        source_id: &str,
        source_name: &str,
        report: &PlaybackReport,
    ) -> Result<(), sqlx::Error> {
        if report.is_empty() {
            return Ok(());
        }
        // COALESCE so a client that sends one field does not blank the others.
        let stmt = crate::sql!(
            "UPDATE scrobbles SET
                listened_ms  = COALESCE(?, listened_ms),
                is_shuffle   = COALESCE(?, is_shuffle),
                queue_source = COALESCE(?, queue_source)
             WHERE user_id = ? AND source_id = ? AND source_name = ?"
        );
        sqlx::query(&stmt)
            .bind(report.listened_ms)
            .bind(report.is_shuffle)
            .bind(report.queue_source.as_deref())
            .bind(user_id)
            .bind(source_id)
            .bind(source_name)
            .execute(ex)
            .await?;
        Ok(())
    }
    /// Record what the client said about where a listen was played
    /// ([`crate::models::ClientReport`]), beside the listen `save_scrobble`
    /// just stored.
    ///
    /// Written apart from `save_scrobble` for the reason `set_listen_playback`
    /// is: a note about the listen, read by nothing that decides anything, and
    /// skipped entirely when the client said none of it. **Fills blanks only**
    /// (`COALESCE(column, ?)`), the rule every merge of one listen follows, so
    /// a resend can never rewrite what the first copy said.
    pub async fn set_listen_client(
        &self,
        user_id: i64,
        source_id: &str,
        source_name: &str,
        report: &crate::models::ClientReport,
    ) -> Result<(), sqlx::Error> {
        Self::client_on(&self.pool, user_id, source_id, source_name, report).await
    }

    /// Every note ingest writes about a listen it just saved, in **one write
    /// transaction** (#177): where it came from, what the client saw of the
    /// playing, and what it said about where it was played. They were three
    /// statements, each waiting for SQLite's one write lock again, behind an
    /// import's next insert.
    pub async fn set_listen_notes(
        &self,
        user_id: i64,
        source_id: &str,
        source_name: &str,
        origin: &crate::db::ListenOrigin<'_>,
        playback: &PlaybackReport,
        client: Option<&crate::models::ClientReport>,
    ) -> Result<(), sqlx::Error> {
        let mut tx = crate::db::begin_write(&self.pool).await?;
        Self::origin_on(&mut *tx, user_id, source_id, source_name, origin).await?;
        Self::playback_on(&mut *tx, user_id, source_id, source_name, playback).await?;
        if let Some(client) = client {
            Self::client_on(&mut *tx, user_id, source_id, source_name, client).await?;
        }
        tx.commit().await
    }

    async fn client_on<'e, E: sqlx::Executor<'e, Database = Db>>(
        ex: E,
        user_id: i64,
        source_id: &str,
        source_name: &str,
        report: &crate::models::ClientReport,
    ) -> Result<(), sqlx::Error> {
        if report.is_empty() {
            return Ok(());
        }
        let stmt = crate::sql!(
            "UPDATE scrobbles SET
                music_service             = COALESCE(music_service, ?),
                music_service_name        = COALESCE(music_service_name, ?),
                origin_url                = COALESCE(origin_url, ?),
                media_player              = COALESCE(media_player, ?),
                media_player_version      = COALESCE(media_player_version, ?),
                submission_client_version = COALESCE(submission_client_version, ?),
                additional_info           = COALESCE(additional_info, ?)
             WHERE user_id = ? AND source_id = ? AND source_name = ?"
        );
        sqlx::query(&stmt)
            .bind(report.music_service.as_deref())
            .bind(report.music_service_name.as_deref())
            .bind(report.origin_url.as_deref())
            .bind(report.media_player.as_deref())
            .bind(report.media_player_version.as_deref())
            .bind(report.submission_client_version.as_deref())
            .bind(report.additional_info.as_deref())
            .bind(user_id)
            .bind(source_id)
            .bind(source_name)
            .execute(ex)
            .await?;
        Ok(())
    }
    /// Record every artist credited on a listen, primary first.
    ///
    /// Looks the row back up by its `(user_id, source_id, source_name)` unique
    /// key rather than taking a `last_insert_rowid()`: the insert above is
    /// `INSERT OR IGNORE`-shaped in effect (dedup has already run), and reading
    /// the key that is guaranteed unique is what keeps this correct if the
    /// insert ever becomes an upsert.
    pub(super) async fn link_scrobble_artists(
        &self,
        user_id: i64,
        source_id: &str,
        source_name: &str,
        play: &Play,
    ) -> Result<(), sqlx::Error> {
        let row: Option<(i64,)> = sqlx::query_as(&crate::sql!(
            "SELECT id FROM scrobbles WHERE user_id = ? AND source_id = ? AND source_name = ?",
        ))
        .bind(user_id)
        .bind(source_id)
        .bind(source_name)
        .fetch_optional(&self.pool)
        .await?;
        let Some((scrobble_id,)) = row else {
            return Ok(());
        };

        for (position, (name, mbid)) in credited_artists(play).into_iter().enumerate() {
            // A spelling folded onto another (#154) lands where it is counted.
            let (key, name) =
                match self.canonical_artist(user_id, &Database::artist_key(&name)).await? {
                    Some(c) => c,
                    None => (Database::artist_key(&name), name),
                };
            // `OR IGNORE` rather than a check: the primary key already says one
            // row per artist per listen, and a tag crediting somebody twice is
            // a real thing rather than an error worth failing a listen over.
            sqlx::query(&crate::sql!(
                "INSERT INTO scrobble_artists (scrobble_id, artist_key, name, position, mbid)
                 VALUES (?, ?, ?, ?, ?) ON CONFLICT DO NOTHING",
            ))
            .bind(scrobble_id)
            .bind(&key)
            .bind(&name)
            .bind(position as i64)
            .bind(mbid)
            .execute(&self.pool)
            .await?;
        }
        Ok(())
    }
    pub async fn exists(
        &self,
        user_id: i64,
        source_id: &str,
        source_name: &str,
    ) -> Result<bool, sqlx::Error> {
        Ok(self.existing_id(user_id, source_id, source_name).await?.is_some())
    }
    /// The same question, answered with the row so a caller can do something
    /// with what is already there. `exists` is the bool form.
    pub async fn existing_id(
        &self,
        user_id: i64,
        source_id: &str,
        source_name: &str,
    ) -> Result<Option<i64>, sqlx::Error> {
        let hit: Option<(i64,)> = sqlx::query_as(&crate::sql!(
            "SELECT id FROM scrobbles WHERE user_id = ? AND source_id = ? AND source_name = ?",
        ))
        .bind(user_id)
        .bind(source_id)
        .bind(source_name)
        .fetch_optional(&self.pool)
        .await?;
        Ok(hit.map(|(id,)| id))
    }
    /// Has this play already been recorded under a different `source_id`?
    ///
    /// The window is the track's own length rather than a flat ten minutes,
    /// because those are two different questions. A duplicate — the same play
    /// arriving from a second code path, such as Plex's history endpoint
    /// re-reporting what the live session already banked — lands within
    /// seconds. A track *on repeat* is a genuinely separate listen and cannot
    /// arrive sooner than one track length later. A fixed ten-minute window
    /// can't tell them apart and silently swallowed every repeat of anything
    /// shorter than ten minutes, which is nearly everything.
    ///
    /// Unknown duration falls back to a conservative minute: better a rare
    /// duplicate than a silently dropped listen.
    /// `skipped` is the **incoming** row's disposition, and a candidate only
    /// matches one of the same kind.
    ///
    /// Skips used to be rare and historical — Rockbox and Spotify imports, and
    /// the shelf — so "no skip filter here" was right and is recorded as a rule
    /// above `exists`. Live sources write them now, which introduces a pair
    /// that must not be confused: a skip and a real play of the same track,
    /// close together. Matching across the two breaks in both directions.
    ///
    /// Dropping the filter entirely would let a stored skip swallow a genuine
    /// listen — skip a two-minute track ten seconds in, start it again and let
    /// it run, and the real listen lands inside the same 60-second window and
    /// is silently discarded off a permanent record. Filtering skips out
    /// entirely breaks the other way: re-running a Spotify import relies on
    /// this to dedup its skips, and that history carried 5,630 of them.
    ///
    /// So it matches like for like. An incoming skip sees stored skips, an
    /// incoming listen sees stored listens, and neither can erase the other.
    pub async fn fuzzy_existing_id(
        &self,
        user_id: i64,
        play: &Play,
        skipped: bool,
    ) -> Result<Option<i64>, sqlx::Error> {
        Ok(self.fuzzy_candidates(user_id, play, skipped, None, false, 1).await?.into_iter().next())
    }
    /// The rows [`fuzzy_existing_id`] would choose from, nearest first, at most
    /// `limit` of them.
    ///
    /// `exclude_source` leaves out every row filed under that `source_name`.
    /// An import whose keys identify one play each (Spotify: track + start)
    /// passes its own source: a row under that source with a *different* key is
    /// by construction a different play, and the exact `source_id` match has
    /// already made re-runs idempotent. Without it, two skips of one track a
    /// few seconds apart — back, back, next — were merged into one row.
    ///
    /// `spare_relayed_copies` leaves out the rows `db::relayed` repairs: an
    /// `import` row with no client and no Spotify id, which is what the old
    /// importer wrote for a Spotify play relayed through ListenBrainz, stamped
    /// at its end. The repair keeps the Spotify play at its start and removes
    /// the copy; matched here instead, the copy would be kept at the wrong time
    /// and the repair would never see the pair.
    ///
    /// [`fuzzy_existing_id`]: Self::fuzzy_existing_id
    pub(super) async fn fuzzy_candidates(
        &self,
        user_id: i64,
        play: &Play,
        skipped: bool,
        exclude_source: Option<&str>,
        spare_relayed_copies: bool,
        limit: i64,
    ) -> Result<Vec<i64>, sqlx::Error> {
        // A duplicate is a *reporting lag* phenomenon and is therefore roughly
        // constant: the same play arriving from a second code path lands within
        // seconds (measured across a 21k-listen export: 0-51s, median 3s). A
        // repeat is one full track later. So the window is a constant, capped
        // below one track length so a short track's repeat still escapes it.
        //
        // It used to be the duration itself, which put a back-to-back repeat
        // *exactly* on the boundary — and `BETWEEN` is inclusive, so whether a
        // second play survived came down to poll jitter. That is why a track
        // played twice showed up once, intermittently.
        let window = play
            .duration
            .map(|d| (d as i64 * 4 / 5).clamp(20, DUPLICATE_WINDOW_SECS))
            .unwrap_or(DUPLICATE_WINDOW_SECS);
        let timestamp = play.timestamp as i64;
        // **A Plex history row is stamped partway through its play**, at
        // `viewedAt`, where every other source stamps the start. So it is the
        // same listen as a stored row whose *span* — its start to its start
        // plus its length, plus the window — contains it, not only one within
        // the window of it. Measured on the Pi 4B on 2026-12-01: 228 of 333
        // live Plex listens since 2026-11-21 had a history copy beside them,
        // half a track later on average, every one forwarded twice.
        //
        // A repeat is safe: its own history row is half *its* length past its
        // start, so past the end of the play before it by more than the
        // window whenever the track is longer than twice the window.
        let mid_play = play.source_id.starts_with(super::PLEX_HISTORY_PREFIX);
        // A renderer that found the song under way is late by as much as had
        // been played. See `found_under_way`; a stored one is looked for within
        // this play's own length.
        let under_way = super::found_under_way(&play.source_id);
        let lookback = if mid_play || under_way { super::LONGEST_PLAY_SECS } else { 0 };
        let ahead = play.duration.map_or(0, |d| (d as i64).min(super::LONGEST_PLAY_SECS));
        // **The artist is not a reliable join key, and requiring it to match
        // exactly is what let Plex double-scrobble compilations.**
        //
        // Plex has two paths into this function and they identify the performer
        // differently: the live path takes the *track* artist (`originalTitle`)
        // and the history walk takes the *album* artist. On a normal record
        // those agree. On a compilation the album artist is "Various Artists",
        // so the same listen arrived one second apart as "Jon Pardi" and as
        // "Various Artists", neither row could see the other, and both were
        // banked. Measured on a real history: "Close To Me" from one OST stood
        // at 75 plays under its singer and 21 under the placeholder, which is
        // also why Various Artists read as the nominal top artist.
        //
        // So a row in the window is the same listen when the titles match and
        // the artists are not *known* to be different. Three ways to be sure:
        //
        //   1. the artists fold to the same key — `LOWER(TRIM(…))`, the same
        //      fold `artist_key` and the charts use, so "System of a Down" and
        //      "System of A Down" stop being two listens as well;
        //   2. either side is a Various Artists placeholder, which per
        //      `is_various_artists` means *look at the track* and carries no
        //      performer information at all — comparing it to a real name is
        //      comparing against a null;
        //   3. both carry the same recording MBID, which settles it outright
        //      whatever the two servers chose to call the performer.
        //
        // **Each side is compared in both of its spellings.** `normalise_credit`
        // stores "Lady Gaga, Bruno Mars" as "Lady Gaga" only when the source
        // sent a list (Navidrome, ListenBrainz `artist_names`); the same play
        // without one, and every listen stored before the split existed, keeps
        // the joined string. So the incoming listen is offered as sent *and* as
        // its primary, against the stored `artist` *and* `artist_display`.
        // Without it, a copy arriving with a list never met the unsplit copy
        // already held and was banked twice. Callers may pass the play raw or
        // already normalised; normalising here gives the same pair either way
        // whenever the source string survives in `play.artist`.
        //
        // **The nearest row wins, not the oldest.** A window can hold two
        // plays of the same track — a repeat lands one track length after the
        // first, and a copy stamped at a play's *end* lands on the next play's
        // start — and `ORDER BY id` handed the incoming listen whichever was
        // inserted first. Measured on a Spotify history relayed through
        // ListenBrainz: 3,399 copies attached to the following repeat instead
        // of their own play.
        //
        // **One name can lead the other.** An app that sends a list is stored
        // under its first artist, while a renderer sends "Epik High, Younha" as
        // one string that is not cut. So either may be the start of the other.
        //
        // What this deliberately does **not** do is drop the artist entirely.
        // Two different songs sharing a title within the same minute is rare
        // but real (two covers back to back), and silently swallowing the
        // second is a listen lost off a permanent record.
        //
        // `LOWER(TRIM(...))` in a `WHERE` normally means an unindexable scan —
        // the shape that made Rediscovery quadratic. It is safe here because
        // `user_id` and the timestamp range are tested first and
        // `idx_scrobbles_user_time` serves them, so the fold only ever runs
        // over the handful of rows inside a two-minute slice of one user's
        // history.
        // Folded in SQL, not here: SQLite's `LOWER` touches ASCII only, and
        // Rust's `to_lowercase` would fold "Ólafur" where the column never is.
        let sent = &play.artist;
        // As sent, and as this listener's rules record it: a rule must never
        // turn one play into two (#207).
        let done = self.prepare_listen(user_id, play, None).await?;
        let primary = done.play.artist;
        let joined = done.joined.unwrap_or_else(|| primary.clone());
        let placeholders = VARIOUS_ARTISTS_KEYS.iter().map(|_| "?").collect::<Vec<_>>().join(", ");
        let heads: Vec<String> =
            super::leading_artists(sent).into_iter().map(str::to_string).collect();
        let escaped =
            |a: &str| a.trim().replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
        let mut whole = vec![escaped(sent)];
        if !primary.trim().eq_ignore_ascii_case(sent.trim()) {
            whole.push(escaped(&primary));
        }
        let led_by: Vec<String> = whole
            .iter()
            .filter(|w| !w.is_empty())
            .flat_map(|w| super::JOINED_BY.iter().map(move |by| format!("{w}{by}%")))
            .collect();
        let mut leads = String::new();
        for _ in &heads {
            leads.push_str(" OR LOWER(TRIM(artist)) = LOWER(?)");
        }
        for _ in &led_by {
            leads.push_str(" OR LOWER(TRIM(artist)) LIKE LOWER(?) ESCAPE '\\'");
        }
        let sql = format!(
            "SELECT id FROM scrobbles
              WHERE user_id = ?
                AND skipped = ?
                AND timestamp BETWEEN ? - ? - ? AND ? + ? + ?
                AND (? = FALSE OR timestamp + COALESCE(duration, 0) + ? >= ?)
                AND (? = FALSE OR timestamp >= ? - ?
                  OR (source_name <> ? AND timestamp + COALESCE(duration, 0) >= ?))
                AND (timestamp <= ? + ?
                  OR (source_name <> ? AND source_id LIKE '%-joined-%'))
                AND (LOWER(TRIM(title)) IN (LOWER(TRIM(?)), LOWER(TRIM(?)))
                  OR LOWER(TRIM(sent_title)) IN (LOWER(TRIM(?)), LOWER(TRIM(?))))
                AND (
                      LOWER(TRIM(artist)) IN ({names})
                   OR LOWER(TRIM(artist_display)) IN ({names})
                   OR LOWER(TRIM(sent_artist)) IN ({names})
                   OR LOWER(TRIM(artist)) IN ({ph})
                   OR ? IN ({ph})
                   OR (? IS NOT NULL AND mbid_recording = ?)
                   {leads}
                )
                AND (? IS NULL OR source_name <> ?)
                AND (? = FALSE OR NOT (source_name = 'import'
                                       AND spotify_track_id IS NULL
                                       AND COALESCE(submission_client, 'import') = 'import'))
              ORDER BY ABS(timestamp - ?), id LIMIT ?",
            ph = placeholders,
            names = "LOWER(TRIM(?)), LOWER(TRIM(?)), LOWER(TRIM(?))"
        );
        let stmt = crate::sql!(&sql);
        let mut q = sqlx::query_as::<_, (i64,)>(&stmt)
            .bind(user_id)
            .bind(skipped)
            .bind(timestamp)
            .bind(window)
            .bind(lookback)
            .bind(timestamp)
            .bind(window)
            .bind(ahead)
            .bind(mid_play)
            .bind(window)
            .bind(timestamp)
            .bind(under_way)
            .bind(timestamp)
            .bind(window)
            .bind(&play.source_name)
            .bind(timestamp)
            .bind(timestamp)
            .bind(window)
            .bind(&play.source_name)
            .bind(&play.title)
            .bind(&done.play.title)
            .bind(&play.title)
            .bind(&done.play.title);
        for _ in 0..3 {
            q = q.bind(sent).bind(&primary).bind(&joined);
        }
        for k in VARIOUS_ARTISTS_KEYS {
            q = q.bind(*k);
        }
        q = q.bind(sent.trim().to_lowercase());
        for k in VARIOUS_ARTISTS_KEYS {
            q = q.bind(*k);
        }
        q = q.bind(&play.mbid_recording).bind(&play.mbid_recording);
        for a in heads.iter().chain(&led_by) {
            q = q.bind(a);
        }
        let hits: Vec<(i64,)> = q
            .bind(exclude_source)
            .bind(exclude_source)
            .bind(spare_relayed_copies)
            .bind(timestamp)
            .bind(limit)
            .fetch_all(&self.pool)
            .await?;
        Ok(hits.into_iter().map(|(id,)| id).collect())
    }
    /// The bool form, for the callers that only need to know *whether*.
    pub async fn fuzzy_exists(
        &self,
        user_id: i64,
        play: &Play,
        skipped: bool,
    ) -> Result<bool, sqlx::Error> {
        Ok(self.fuzzy_existing_id(user_id, play, skipped).await?.is_some())
    }
    /// A duplicate's format, given to the listen already stored: its blanks
    /// filled, never an overwrite, and a failure to do so costs the format, not
    /// the duplicate verdict.
    async fn fill_from_copy(
        &self,
        user_id: i64,
        existing: i64,
        quality: Option<&AudioQuality>,
        play: &Play,
    ) {
        let Some(q) = quality.filter(|q| q.has_data()) else { return };
        match self.fill_quality_blanks(user_id, existing, q).await {
            Ok(true) => info!(
                "🎚️ Format for {} - {} filled from its {} copy",
                play.artist, play.title, play.source_name
            ),
            Ok(false) => {}
            Err(e) => warn!("Could not fill a duplicate's format: {}", e),
        }
    }

    /// Tell a stored listen where it was heard, from a copy of the same play
    /// that a player reported: its device, and its chain. Blanks only, and a
    /// chain is never put beside another chain's setup.
    pub async fn fill_where_blanks(
        &self,
        user_id: i64,
        play: &Play,
        device_id: Option<i64>,
        chain_id: Option<i64>,
        variant_id: Option<i64>,
    ) -> Result<bool, sqlx::Error> {
        let Some(id) = self.fuzzy_existing_id(user_id, play, false).await? else {
            return Ok(false);
        };
        let done = sqlx::query(&crate::sql!(
            "UPDATE scrobbles SET device_id = COALESCE(device_id, ?),
                    chain_variant_id = CASE WHEN chain_id IS NULL THEN ? ELSE chain_variant_id END,
                    chain_id = COALESCE(chain_id, ?)
              WHERE id = ? AND user_id = ? AND (device_id IS NULL OR chain_id IS NULL)"
        ))
        .bind(device_id)
        .bind(variant_id)
        .bind(chain_id)
        .bind(id)
        .bind(user_id)
        .execute(&self.pool)
        .await?;
        Ok(done.rows_affected() > 0)
    }

    /// Give a stored listen the format a second copy of the same play carried,
    /// when the stored one has none at all.
    ///
    /// All or nothing, on purpose. A row with even part of a format keeps it
    /// untouched: one source's codec beside another's sample rate describes a
    /// file nobody played. "None at all" is every column this writes (#66):
    /// it used to check six, so a row holding only, say, a channel count or a
    /// delivery codec had it replaced. Returns whether anything was written;
    /// when it was, the listen's session average is brought up to date.
    pub async fn fill_quality_blanks(
        &self,
        user_id: i64,
        id: i64,
        quality: &AudioQuality,
    ) -> Result<bool, sqlx::Error> {
        let mut q = quality.clone();
        q.normalise();
        let done = sqlx::query(&crate::sql!(
            "UPDATE scrobbles SET
                format_type = ?, codec = ?, bitrate = ?, sample_rate = ?, bit_depth = ?,
                channels = ?, container = ?, source_quality = ?, is_lossless = ?,
                dsd_rate = ?, dsd_multiplier = ?, dsd_to_pcm_converted = ?,
                delivery_codec = ?, delivery_bitrate = ?, delivery_sample_rate = ?,
                delivery_bit_depth = ?, is_transcoded = ?, transcode_reason = ?,
                quality_score = ?, custom_version = NULL, declared_format = NULL, declared_by = NULL
             WHERE id = ? AND user_id = ?
               AND format_type IS NULL AND codec IS NULL AND bitrate IS NULL
               AND sample_rate IS NULL AND bit_depth IS NULL AND channels IS NULL
               AND container IS NULL AND source_quality IS NULL AND is_lossless IS NULL
               AND dsd_rate IS NULL AND dsd_multiplier IS NULL
               AND dsd_to_pcm_converted IS NULL AND delivery_codec IS NULL
               AND delivery_bitrate IS NULL AND delivery_sample_rate IS NULL
               AND delivery_bit_depth IS NULL AND is_transcoded IS NULL
               AND transcode_reason IS NULL AND quality_score IS NULL"
        ))
        .bind(&q.format_type)
        .bind(&q.codec)
        .bind(q.bitrate)
        .bind(q.sample_rate)
        .bind(q.bit_depth.map(|v| v as i32))
        .bind(q.channels.map(|v| v as i32))
        .bind(&q.container)
        .bind(&q.source_quality)
        .bind(q.is_lossless)
        .bind(q.dsd_rate)
        .bind(q.dsd_multiplier.map(|v| v as i32))
        .bind(q.dsd_to_pcm_converted)
        .bind(&q.delivery_codec)
        .bind(q.delivery_bitrate)
        .bind(q.delivery_sample_rate)
        .bind(q.delivery_bit_depth)
        .bind(q.is_transcoded)
        .bind(&q.transcode_reason)
        .bind(q.quality_score)
        .bind(id)
        .bind(user_id)
        .execute(&self.pool)
        .await?;
        if done.rows_affected() == 0 {
            return Ok(false);
        }
        // The session's average quality counted this listen as unknown.
        let session: Option<(Option<i64>,)> = sqlx::query_as(&crate::sql!(
            "SELECT session_id FROM scrobbles WHERE id = ? AND user_id = ?"
        ))
        .bind(id)
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await?;
        if let Some((Some(sid),)) = session {
            self.recompute_session(sid).await?;
        }
        Ok(true)
    }
    pub async fn get_pending_scrobbles(&self) -> Result<Vec<PendingScrobble>, sqlx::Error> {
        let records: Vec<ScrobbleRecord> = sqlx::query_as::<_, ScrobbleRecord>(&crate::sql!(
            "SELECT * FROM scrobbles WHERE status = 'pending' ORDER BY timestamp ASC, id",
        ))
        .fetch_all(&self.pool)
        .await?;
        // Forwarded as the client named it: `artist` holds only the primary
        // once `normalise_credit` has split a credit, and sending Last.fm the
        // primary alone would rewrite a public record nobody asked to change.
        let displays: std::collections::HashMap<i64, String> =
            sqlx::query_as::<_, (i64, String)>(&crate::sql!(
                "SELECT id, artist_display FROM scrobbles
                 WHERE status = 'pending' AND artist_display IS NOT NULL",
            ))
            .fetch_all(&self.pool)
            .await?
            .into_iter()
            .collect();

        Ok(records
            .into_iter()
            .map(|r| {
                let forward = forwarded_info(&r);
                let mbid_artist =
                    r.mbid_artist.and_then(|s| serde_json::from_str::<Vec<String>>(&s).ok());
                let delivered = r
                    .delivered_sinks
                    .as_deref()
                    .and_then(|s| serde_json::from_str::<Vec<String>>(s).ok())
                    .unwrap_or_default();
                let refused = r
                    .refused_sinks
                    .as_deref()
                    .and_then(|s| {
                        serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(s).ok()
                    })
                    .map(|m| m.keys().cloned().collect())
                    .unwrap_or_default();
                PendingScrobble {
                    id: r.id,
                    user_id: r.user_id,
                    delivered,
                    refused,
                    forward,
                    play: Play {
                        title: r.title,
                        artist: displays.get(&r.id).cloned().unwrap_or(r.artist),
                        album: r.album,
                        timestamp: r.timestamp as u64,
                        duration: r.duration.map(|d| d as u64),
                        track_number: None,
                        source_id: r.source_id,
                        source_name: r.source_name,
                        mbid_recording: r.mbid_recording,
                        mbid_release: r.mbid_release,
                        mbid_artist,
                        // Left empty on purpose: the Last.fm sink reads the
                        // first entry as the *album* artist, so filling it from
                        // the credit would change what gets forwarded.
                        artists: None,
                        mbid_release_group: None,
                        mbid_release_track: None,
                        mbid_work: None,
                        mbid_album_artist: None,
                        album_artist: None,
                        caa_id: r.caa_id,
                        caa_release_mbid: r.caa_release_mbid,
                        isrc: r.isrc,
                        heard: Default::default(),
                    },
                }
            })
            .collect())
    }
    /// Append a sink to a scrobble's delivered set (idempotent). Prevents a
    /// retry from re-sending to a sink that already accepted the listen.
    pub async fn mark_sink_delivered(&self, id: i64, sink_name: &str) -> Result<(), sqlx::Error> {
        let row: Option<(Option<String>,)> =
            sqlx::query_as(&crate::sql!("SELECT delivered_sinks FROM scrobbles WHERE id = ?"))
                .bind(id)
                .fetch_optional(&self.pool)
                .await?;
        let mut set: Vec<String> =
            row.and_then(|(s,)| s).and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
        if !set.iter().any(|s| s == sink_name) {
            set.push(sink_name.to_string());
            sqlx::query(&crate::sql!("UPDATE scrobbles SET delivered_sinks = ? WHERE id = ?"))
                .bind(serde_json::to_string(&set).unwrap_or_else(|_| "[]".into()))
                .bind(id)
                .execute(&self.pool)
                .await?;
        }
        Ok(())
    }
    /// A sink took this listen and declined it for good: keep its reason, so
    /// the listen settles instead of being sent again every tick (#85).
    pub async fn mark_sink_refused(
        &self,
        id: i64,
        sink_name: &str,
        reason: &str,
    ) -> Result<(), sqlx::Error> {
        let row: Option<(Option<String>,)> =
            sqlx::query_as(&crate::sql!("SELECT refused_sinks FROM scrobbles WHERE id = ?"))
                .bind(id)
                .fetch_optional(&self.pool)
                .await?;
        let mut map: serde_json::Map<String, serde_json::Value> =
            row.and_then(|(s,)| s).and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
        map.insert(sink_name.to_string(), serde_json::Value::String(reason.to_string()));
        sqlx::query(&crate::sql!("UPDATE scrobbles SET refused_sinks = ? WHERE id = ?"))
            .bind(serde_json::Value::Object(map).to_string())
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }
    /// Persist MusicBrainz IDs onto a stored listen after the engine enriches it
    /// (enrichment moved off the ingest request path — see server/ingest.rs).
    pub async fn update_scrobble_enrichment(
        &self,
        id: i64,
        play: &Play,
    ) -> Result<(), sqlx::Error> {
        let mbid_artist_json =
            play.mbid_artist.as_ref().map(|a| serde_json::to_string(a).unwrap_or_default());
        sqlx::query(&crate::sql!("UPDATE scrobbles SET mbid_recording = ?, mbid_release = ?, mbid_artist = ?, caa_id = ?, caa_release_mbid = ?
             WHERE id = ?"))
        .bind(&play.mbid_recording).bind(&play.mbid_release).bind(&mbid_artist_json)
        .bind(play.caa_id).bind(&play.caa_release_mbid).bind(id)
        .execute(&self.pool).await?;
        Ok(())
    }
    /// Mark a scrobble fully synced (delivered to every enabled sink).
    pub async fn mark_scrobble_synced(&self, id: i64) -> Result<(), sqlx::Error> {
        sqlx::query(&crate::sql!("UPDATE scrobbles SET status = 'synced' WHERE id = ?"))
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }
    /// Lightweight liveness check for the DB connection (used by /health).
    pub async fn ping(&self) -> Result<(), sqlx::Error> {
        sqlx::query(&crate::sql!("SELECT 1")).execute(&self.pool).await?;
        Ok(())
    }
    /// Write a consistent, compacted snapshot of the whole database to `path`
    /// (`VACUUM INTO`), safe to run while the server is live — including under
    /// WAL. The path must be server-controlled; single quotes are escaped since
    /// VACUUM INTO takes a string literal, not a bound parameter.
    /// SQLite: a `VACUUM INTO` snapshot at `path`.
    #[cfg(not(feature = "postgres"))]
    pub async fn backup_to(&self, path: &str) -> Result<(), BackupError> {
        let safe = path.replace('\'', "''");
        sqlx::query(&crate::sql!(&format!("VACUUM INTO '{}'", safe)))
            .execute(&self.pool)
            .await
            .map_err(|e| BackupError::Failed(e.to_string()))?;
        Ok(())
    }

    /// Postgres has no `VACUUM INTO` (#152): `pg_dump -Fc` writes a custom-format
    /// archive at `path`, restored with `pg_restore`. The connection goes to it
    /// through libpq's `PG*` variables, so the password is never on a command
    /// line where `ps` would show it. Without `pg_dump` on `PATH` the answer is
    /// [`BackupError::NoPgDump`], which the endpoint turns into a 501.
    #[cfg(feature = "postgres")]
    pub async fn backup_to(&self, path: &str) -> Result<(), BackupError> {
        let Some(pg_dump) = find_on_path("pg_dump") else { return Err(BackupError::NoPgDump) };
        let mut cmd = tokio::process::Command::new(pg_dump);
        cmd.args(["--format=custom", "--no-owner", "--file", path]);
        for (k, v) in pg_env(&self.url).map_err(BackupError::Failed)? {
            cmd.env(k, v);
        }
        let out = cmd.output().await.map_err(|e| BackupError::Failed(format!("pg_dump: {e}")))?;
        let stderr = String::from_utf8_lossy(&out.stderr);
        if out.status.success() {
            Ok(())
        } else if let Some(detail) = version_mismatch(&stderr) {
            Err(BackupError::PgDumpTooOld(detail))
        } else {
            Err(BackupError::Failed(format!(
                "pg_dump exited with {}: {}",
                out.status,
                stderr.trim()
            )))
        }
    }
    pub async fn get_recent_scrobbles(
        &self,
        user_id: i64,
        limit: i64,
        offset: i64,
        artist_filter: Option<&str>,
        album_filter: Option<&str>,
        track_filter: Option<&str>,
        after: Option<i64>,
        before: Option<i64>,
        social: Option<bool>,
    ) -> Result<Vec<ScrobbleRecord>, sqlx::Error> {
        let f = HistoryFilter {
            artist: artist_filter.map(str::to_owned),
            album: album_filter.map(str::to_owned),
            track: track_filter.map(str::to_owned),
            after,
            before,
            social,
            ..Default::default()
        };
        self.history_page(user_id, &f, limit, offset).await
    }

    /// A page of History under `f`, newest first.
    pub async fn history_page(
        &self,
        user_id: i64,
        f: &HistoryFilter,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<ScrobbleRecord>, sqlx::Error> {
        let sql = format!(
            "SELECT * FROM scrobbles {}
             ORDER BY timestamp DESC, id DESC LIMIT ? OFFSET ?",
            HISTORY_WHERE
        );
        let stmt = crate::sql!(&sql);
        bind_history!(sqlx::query_as::<_, ScrobbleRecord>(&stmt), user_id, f)
            .bind(limit)
            .bind(offset)
            .fetch_all(&self.pool)
            .await
    }

    /// How many listens [`Self::history_page`] would page through with the
    /// same filter — the History page's total and its jump-to-date.
    pub async fn history_count(&self, user_id: i64, f: &HistoryFilter) -> Result<i64, sqlx::Error> {
        let sql = format!("SELECT COUNT(*) FROM scrobbles {}", HISTORY_WHERE);
        let stmt = crate::sql!(&sql);
        bind_history!(sqlx::query_scalar(&stmt), user_id, f).fetch_one(&self.pool).await
    }

    /// [`Self::history_count`] with the old positional filters, for tests.
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub async fn count_scrobbles(
        &self,
        user_id: i64,
        artist_filter: Option<&str>,
        album_filter: Option<&str>,
        track_filter: Option<&str>,
        after: Option<i64>,
        before: Option<i64>,
        social: Option<bool>,
    ) -> Result<i64, sqlx::Error> {
        let f = HistoryFilter {
            artist: artist_filter.map(str::to_owned),
            album: album_filter.map(str::to_owned),
            track: track_filter.map(str::to_owned),
            after,
            before,
            social,
            ..Default::default()
        };
        self.history_count(user_id, &f).await
    }

    /// File every listen matching `f` under one chain (or none), in one
    /// statement — "assign all N matching" on History (#155). Returns how
    /// many changed.
    pub async fn history_set_chain(
        &self,
        user_id: i64,
        f: &HistoryFilter,
        chain_id: Option<i64>,
        variant_id: Option<i64>,
    ) -> Result<u64, sqlx::Error> {
        // The filter runs as a subquery over the same rows, so its binds
        // come after the chain's and the outer user id.
        let sql = format!(
            "UPDATE scrobbles SET chain_id = ?, chain_variant_id = ?
              WHERE user_id = ? AND id IN (SELECT id FROM scrobbles {})",
            HISTORY_WHERE
        );
        let stmt = crate::sql!(&sql);
        let q = sqlx::query(&stmt).bind(chain_id).bind(variant_id).bind(user_id);
        Ok(bind_history!(q, user_id, f).execute(&self.pool).await?.rows_affected())
    }

    /// The values History can be narrowed to by source, with how many
    /// listens each has, most first: `(field, value, listens)` where field
    /// is `music_service`, `media_player` or `submission_client`.
    pub async fn history_facets(
        &self,
        user_id: i64,
    ) -> Result<Vec<(String, String, i64)>, sqlx::Error> {
        sqlx::query_as(&crate::sql!(
            "SELECT field, value, n FROM (
                SELECT 'music_service' AS field, COALESCE(music_service_name, music_service) AS value, COUNT(*) AS n
                  FROM scrobbles WHERE user_id = ? AND skipped = FALSE
                   AND COALESCE(music_service_name, music_service) IS NOT NULL
                 GROUP BY COALESCE(music_service_name, music_service)
                UNION ALL
                SELECT 'media_player', media_player, COUNT(*)
                  FROM scrobbles WHERE user_id = ? AND skipped = FALSE AND media_player IS NOT NULL
                 GROUP BY media_player
                UNION ALL
                SELECT 'submission_client', submission_client, COUNT(*)
                  FROM scrobbles WHERE user_id = ? AND skipped = FALSE AND submission_client IS NOT NULL
                 GROUP BY submission_client
             ) f ORDER BY field, n DESC, value"
        ))
        .bind(user_id)
        .bind(user_id)
        .bind(user_id)
        .fetch_all(&self.pool)
        .await
    }

    /// Search a user's own listening history by name.
    ///
    /// Deliberately over `scrobbles` rather than `entities`: entities only exist
    /// for things already annotated or loved, so searching them would find only
    /// what you've already been to. Grouped rather than a flat row list because
    /// "that Radiohead album" is an album, not fifty listens of it.
    ///
    /// Albums and tracks match on their own name **or on anyone credited**, so
    /// searching a soloist finds the concerto filed under its composer. Each
    /// album comes back with everyone credited on it, and each track with its
    /// credit, so no line reads as if the record's artist were the one asked for.
    #[allow(clippy::type_complexity)]
    pub async fn search_library(
        &self,
        user_id: i64,
        q: &str,
        limit: i64,
    ) -> Result<
        (
            Vec<(String, i64)>,
            Vec<(String, String, i64, Vec<String>)>,
            Vec<(String, String, Option<String>, Option<String>, Option<String>, i64)>,
        ),
        sqlx::Error,
    > {
        let needle = q.trim().to_lowercase();
        if needle.is_empty() {
            return Ok((Vec::new(), Vec::new(), Vec::new()));
        }

        // Over the credits, as the charts are, so a featured artist is
        // findable and a joined credit string is never offered as one.
        // `scrobble_artists` never holds the Various Artists placeholder.
        let artists: Vec<(String, i64)> = sqlx::query_as(&crate::sql!(
            "SELECT MAX(sa.name) AS artist, COUNT(*) AS plays
             FROM scrobble_artists sa JOIN scrobbles s ON s.id = sa.scrobble_id
             WHERE s.user_id = ? AND s.skipped = FALSE AND sa.artist_key LIKE '%' || ? || '%'
             GROUP BY sa.artist_key ORDER BY plays DESC, sa.artist_key LIMIT ?"
        ))
        .bind(user_id)
        .bind(&needle)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;

        // The credit match is one pass over `scrobble_artists` into a set, not
        // a probe per listen: `LIKE '%…%'` cannot use an index either way, and
        // the table is one row per credit, a little over one per listen.
        let found: Vec<(String, String, i64)> = sqlx::query_as(&crate::sql!(
            "SELECT MAX(album) AS album, MAX(COALESCE(album_filed_under, artist)) AS artist,
                    COUNT(*) AS plays FROM scrobbles
             WHERE user_id = ? AND skipped = FALSE AND album IS NOT NULL AND album != ''
               AND (LOWER(album) LIKE '%' || LOWER(?) || '%'
                    OR LOWER(album) LIKE '%' || ? || '%'
                    OR id IN (SELECT scrobble_id FROM scrobble_artists
                               WHERE artist_key LIKE '%' || ? || '%'))
             GROUP BY LOWER(TRIM(album)), LOWER(TRIM(COALESCE(album_filed_under, artist)))
             ORDER BY plays DESC, LOWER(TRIM(album)), LOWER(TRIM(COALESCE(album_filed_under, artist))) LIMIT ?"
        ))
        .bind(user_id)
        .bind(q.trim())
        .bind(&needle)
        .bind(&needle)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        let mut albums = Vec::with_capacity(found.len());
        for (album, artist, plays) in found {
            let credited = self.album_credits(user_id, &artist, &album, 6).await?;
            albums.push((album, artist, plays, credited));
        }

        let tracks: Vec<(String, String, Option<String>, Option<String>, Option<String>, i64)> =
            sqlx::query_as(&crate::sql!(
                "SELECT MAX(title) AS title, MAX(artist) AS artist, MAX(album) AS album,
                        MAX(artist_credit) AS artist_credit,
                        MAX(COALESCE(album_filed_under, artist)) AS album_artist,
                        COUNT(*) AS plays FROM scrobbles
                 WHERE user_id = ? AND skipped = FALSE
                   AND (LOWER(title) LIKE '%' || LOWER(?) || '%'
                        OR LOWER(title) LIKE '%' || ? || '%'
                        OR id IN (SELECT scrobble_id FROM scrobble_artists
                                   WHERE artist_key LIKE '%' || ? || '%'))
                 GROUP BY LOWER(title), LOWER(artist) ORDER BY plays DESC, LOWER(title), LOWER(artist) LIMIT ?"
            ))
            .bind(user_id)
            .bind(q.trim())
            .bind(&needle)
            .bind(&needle)
            .bind(limit)
            .fetch_all(&self.pool)
            .await?;

        Ok((artists, albums, tracks))
    }

    /// Move listens in time.
    ///
    /// **An offset over a selection is the shape that matters**, and the
    /// reason is that it is the shape of the actual failure. A timestamp is
    /// almost never wrong on its own: a phone's clock was an hour out, an
    /// evening was reconstructed from a session whose times were laid out by
    /// arithmetic, or a capture arrived carrying the host's clock rather than
    /// yours. Every one of those moves a *run* of listens by a *constant*, and
    /// an offset cannot scramble an ordering the way a set of hand-typed
    /// absolute times can. A single listen is the same operation over one row.
    ///
    /// Four things it takes care of, in the order they bite:
    ///
    /// * **`timestamp_original` is written once**, so a second correction does
    ///   not overwrite the observation the first one replaced. What is worth
    ///   keeping is what the clock said, not the previous guess at what it
    ///   should have said.
    /// * **Nothing is moved onto another listen of the same track.** The unique
    ///   key is `(user_id, source_id, source_name)`, so the database will
    ///   happily hold two rows a second apart that `fuzzy_exists` would have
    ///   collapsed on the way in. Dedup runs at ingest and never again, so a
    ///   duplicate created here is one nothing will ever reconcile.
    /// * **Sessions regroup.** The listens' old and new hours are settled before
    ///   this returns, so a listen moved out of its sitting lands in the right one.
    /// * **Already-forwarded rows are counted and reported**, not refused.
    ///
    /// One transaction, because a half-applied shift leaves an ordering that
    /// was never true at any point.
    pub async fn shift_listen_times(
        &self,
        user_id: i64,
        ids: &[i64],
        offset: i64,
    ) -> Result<TimeEdit, sqlx::Error> {
        if ids.is_empty() || offset == 0 {
            return Ok(TimeEdit::default());
        }
        let marks = std::iter::repeat("?").take(ids.len()).collect::<Vec<_>>().join(",");

        let sql = format!(
            "SELECT id, timestamp, session_id, status, title, artist
               FROM scrobbles WHERE user_id = ? AND id IN ({marks})"
        );
        let stmt = crate::sql!(&sql);
        #[allow(clippy::type_complexity)]
        let mut q = sqlx::query_as::<_, (i64, i64, Option<i64>, String, String, String)>(&stmt)
            .bind(user_id);
        for id in ids {
            q = q.bind(id);
        }
        let rows = q.fetch_all(&self.pool).await?;
        if rows.is_empty() {
            return Ok(TimeEdit::default());
        }

        let mut edit = TimeEdit::default();
        let mut sessions: Vec<i64> = Vec::new();
        let mut tx = crate::db::begin_write(&self.pool).await?;

        for (id, timestamp, session_id, status, title, artist) in &rows {
            let moved_to = timestamp.saturating_add(offset);
            if !crate::db::is_listen_time(moved_to) {
                continue;
            }

            // Would this land on top of another listen of the same track? The
            // window is the one `fuzzy_exists` uses, and this is the only place
            // that question gets asked after ingest.
            let clash: i64 = sqlx::query_scalar(&crate::sql!(
                "SELECT COUNT(*) FROM scrobbles
                  WHERE user_id = ? AND id != ?
                    AND LOWER(TRIM(title)) = LOWER(TRIM(?))
                    AND LOWER(TRIM(artist)) = LOWER(TRIM(?))
                    AND timestamp BETWEEN ? AND ?"
            ))
            .bind(user_id)
            .bind(id)
            .bind(title)
            .bind(artist)
            .bind(moved_to - DUPLICATE_WINDOW_SECS)
            .bind(moved_to + DUPLICATE_WINDOW_SECS)
            .fetch_one(&mut *tx)
            .await?;
            if clash > 0 {
                continue;
            }

            sqlx::query(&crate::sql!(
                "UPDATE scrobbles
                    SET timestamp = ?, timestamp_original = COALESCE(timestamp_original, ?)
                  WHERE id = ? AND user_id = ?"
            ))
            .bind(moved_to)
            .bind(timestamp)
            .bind(id)
            .bind(user_id)
            .execute(&mut *tx)
            .await?;

            edit.moved += 1;
            if status == "synced" {
                edit.already_forwarded += 1;
            }
            if let Some(sid) = session_id {
                if !sessions.contains(sid) {
                    sessions.push(*sid);
                }
            }
        }
        tx.commit().await?;

        // The triggers marked the hours each listen left and arrived in; the
        // settler regroups both (#102). Settled here rather than left to the
        // background, so the History page reloads onto the new grouping.
        edit.sessions_touched = sessions.len() as i64;
        let mut stamps: Vec<i64> = rows.iter().map(|r| r.1).collect();
        stamps.extend(rows.iter().map(|r| r.1 + offset));
        self.settle_session_hours(user_id, &stamps).await?;
        Ok(edit)
    }
    /// Every distinct track of a user's history, most played first, each
    /// carrying one of its own listens' media-server references.
    ///
    /// **One scan, and the totals come out of it rather than out of a second
    /// query.** The caller wants three things — how much listening there is,
    /// how many distinct tracks that is, and the tracks themselves in
    /// play order — and a grouped pass over `scrobbles` already knows all
    /// three. The fold-over-a-scan-you-are-doing-anyway rule from
    /// `rebuild_sessions`, applied to a read.
    ///
    /// It is deliberately **not** limited in SQL, so the totals are exact
    /// rather than extrapolated from a window. This is an admin-triggered
    /// diagnostic rather than a page load: the grouping is the same shape
    /// `chart()` runs, measured at 0.334 s over 77k listens on the real host,
    /// and the only extra cost is transferring one small row per distinct
    /// track. If a history ever grows large enough for that to matter, the
    /// answer is a `LIMIT` plus a separate count — not a window function, whose
    /// `SUM(COUNT(*))` comes back as `numeric` under Postgres and as an integer
    /// under SQLite, which is a decode that works on exactly one backend.
    ///
    /// Skips are excluded, as everywhere that counts listening.
    pub async fn tracks_by_plays(
        &self,
        user_id: i64,
    ) -> Result<Vec<crate::db::TrackByPlays>, sqlx::Error> {
        // CHAR(31) is the ASCII unit separator, which cannot occur in a source
        // name or a provider id. `crate::sql!` rewrites it to CHR( for
        // Postgres. Same packing `COVER_PICK` uses, for the same reason.
        let rows: Vec<(String, String, i64, String)> = sqlx::query_as(&crate::sql!(
            "SELECT MAX(artist) AS artist,
                    MAX(title) AS title,
                    COUNT(*) AS plays,
                    MAX(source_name || CHAR(31) || source_id) AS pick
               FROM scrobbles
              WHERE user_id = ? AND skipped = FALSE
              GROUP BY LOWER(TRIM(artist)), LOWER(TRIM(title))
              ORDER BY plays DESC, LOWER(TRIM(artist)), LOWER(TRIM(title))"
        ))
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;

        Ok(rows
            .into_iter()
            .map(|(artist, title, plays, pick)| {
                let (source_name, source_id) =
                    pick.split_once('\u{1f}').unwrap_or(("", pick.as_str()));
                crate::db::TrackByPlays {
                    artist,
                    title,
                    plays,
                    source_name: source_name.to_string(),
                    source_id: source_id.to_string(),
                }
            })
            .collect())
    }
}

/// The `additional_info` keys a ListenBrainz sink passes on, as the client
/// sent them: read from the stored bag, and from the columns for a listen
/// whose bag was too large to keep.
fn forwarded_info(r: &ScrobbleRecord) -> serde_json::Map<String, serde_json::Value> {
    use crate::models::ClientReport;
    let mut out = serde_json::Map::new();
    let sent = r
        .additional_info
        .as_deref()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok())
        .and_then(|v| match v {
            serde_json::Value::Object(m) => Some(m),
            _ => None,
        })
        .unwrap_or_default();
    // `origin_url` comes from its column, which holds only an http(s) link.
    for key in ClientReport::FORWARDED.iter().filter(|k| **k != "origin_url") {
        if let Some(v) = sent.get(*key).filter(|v| v.is_string()) {
            out.insert((*key).to_string(), v.clone());
        }
    }
    for (key, column) in [
        ("music_service", &r.music_service),
        ("music_service_name", &r.music_service_name),
        ("origin_url", &r.origin_url),
        ("media_player", &r.media_player),
        ("media_player_version", &r.media_player_version),
    ] {
        if let Some(v) = column.as_deref() {
            out.entry(key).or_insert_with(|| serde_json::Value::String(v.to_string()));
        }
    }
    out
}

/// Why a backup was not made.
#[derive(Debug)]
pub enum BackupError {
    /// Postgres build, and no `pg_dump` on this host's `PATH`.
    NoPgDump,
    /// `pg_dump` is older than the server, which it refuses to dump. Carries
    /// pg_dump's own line naming both versions.
    PgDumpTooOld(String),
    Failed(String),
}

impl std::fmt::Display for BackupError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BackupError::NoPgDump => f.write_str("pg_dump is not installed on this host"),
            BackupError::PgDumpTooOld(d) => write!(f, "pg_dump is older than the server ({d})"),
            BackupError::Failed(e) => f.write_str(e),
        }
    }
}

/// pg_dump's refusal to dump a newer server, as the line naming both
/// versions ("server version: 16.15 …; pg_dump version: 15.20 …"), or the
/// whole message when that line is missing. None for any other failure.
#[cfg(feature = "postgres")]
pub fn version_mismatch(stderr: &str) -> Option<String> {
    if !stderr.contains("server version mismatch") {
        return None;
    }
    let detail = stderr
        .lines()
        .find(|l| l.contains("server version:"))
        .map(|l| l.trim().trim_start_matches("pg_dump: detail:").trim())
        .unwrap_or(stderr.trim());
    Some(detail.to_string())
}

/// The first executable called `name` on `PATH`.
#[cfg(feature = "postgres")]
fn find_on_path(name: &str) -> Option<std::path::PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|d| d.join(name)).find(|p| p.is_file())
}

/// A `postgres://` URL as libpq's environment variables. Percent-escapes in
/// the user and password are decoded, as libpq would decode them in a URI.
#[cfg(feature = "postgres")]
pub(crate) fn pg_env(url: &str) -> Result<Vec<(&'static str, String)>, String> {
    let u = reqwest::Url::parse(url).map_err(|e| format!("database URL: {e}"))?;
    let dec =
        |s: &str| urlencoding::decode(s).map(|c| c.into_owned()).unwrap_or_else(|_| s.to_string());
    let mut env = Vec::new();
    if let Some(h) = u.host_str() {
        env.push(("PGHOST", h.trim_matches(['[', ']']).to_string()));
    }
    if let Some(p) = u.port() {
        env.push(("PGPORT", p.to_string()));
    }
    if !u.username().is_empty() {
        env.push(("PGUSER", dec(u.username())));
    }
    if let Some(p) = u.password() {
        env.push(("PGPASSWORD", dec(p)));
    }
    let db = u.path().trim_start_matches('/');
    if !db.is_empty() {
        env.push(("PGDATABASE", dec(db)));
    }
    for (k, v) in u.query_pairs() {
        match k.as_ref() {
            "sslmode" => env.push(("PGSSLMODE", v.into_owned())),
            "host" => env.push(("PGHOST", v.into_owned())),
            "port" => env.push(("PGPORT", v.into_owned())),
            "user" => env.push(("PGUSER", v.into_owned())),
            "password" => env.push(("PGPASSWORD", v.into_owned())),
            "dbname" => env.push(("PGDATABASE", v.into_owned())),
            "options" => env.push(("PGOPTIONS", v.into_owned())),
            _ => {}
        }
    }
    Ok(env)
}

#[cfg(all(test, feature = "postgres"))]
mod pg_env_tests {
    /// #152: the URL reaches pg_dump as libpq variables, decoded, with the
    /// password in the environment and never in an argument.
    #[test]
    fn a_postgres_url_becomes_libpq_variables() {
        let env = super::pg_env(
            "postgres://td%40home:p%3Ass%2Fw@db.lan:5433/tapedeck?sslmode=require&options=-c%20search_path%3Dx",
        )
        .unwrap();
        let get = |k: &str| env.iter().find(|(n, _)| *n == k).map(|(_, v)| v.as_str());
        assert_eq!(get("PGHOST"), Some("db.lan"));
        assert_eq!(get("PGPORT"), Some("5433"));
        assert_eq!(get("PGUSER"), Some("td@home"));
        assert_eq!(get("PGPASSWORD"), Some("p:ss/w"));
        assert_eq!(get("PGDATABASE"), Some("tapedeck"));
        assert_eq!(get("PGSSLMODE"), Some("require"));
        assert_eq!(get("PGOPTIONS"), Some("-c search_path=x"));
        assert!(super::pg_env("not a url").is_err());
    }

    /// The PR guard's pod met exactly this: Debian 12's pg_dump 15 against a
    /// Postgres 16 server. It is a 501 naming both versions, not a 500.
    #[test]
    fn an_older_pg_dump_is_named_with_both_versions() {
        let stderr = "pg_dump: error: aborting because of server version mismatch\n\
                      pg_dump: detail: server version: 16.15 (Debian 16.15-1.pgdg13+2); \
                      pg_dump version: 15.20 (Debian 15.20-0+deb12u1)\n";
        assert_eq!(
            super::version_mismatch(stderr).as_deref(),
            Some("server version: 16.15 (Debian 16.15-1.pgdg13+2); pg_dump version: 15.20 (Debian 15.20-0+deb12u1)")
        );
        assert_eq!(super::version_mismatch("pg_dump: error: connection refused"), None);
    }
}
