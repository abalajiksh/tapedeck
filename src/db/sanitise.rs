//! Preview-then-apply metadata repair. **Never automatic at ingest** — a
//! 15-way split with a 4-play plurality is a weak signal the operator should
//! see before it is applied.

use super::*;

impl Database {
    /// Albums where the listens disagree about which release they are.
    ///
    /// Returns (artist, album, total plays, distinct release MBIDs, the winning
    /// The release MBID the most listens of this album claim, if any do.
    ///
    /// A plurality rather than a lookup because a tagger works per *track*, so
    /// one listen out of twelve routinely carries a compilation's MBID — the
    /// exact split `albums_with_mixed_releases` exists to clean up. Anything
    /// wanting "which record is this" should ask the listens, not the first row
    /// it happens to find.
    pub async fn album_release_mbid(
        &self,
        user_id: i64,
        artist: &str,
        album: &str,
    ) -> Result<Option<String>, sqlx::Error> {
        let row: Option<(String,)> = sqlx::query_as(&crate::sql!(
            "SELECT mbid_release
               FROM scrobbles
              WHERE user_id = ? AND LOWER(TRIM(COALESCE(album_filed_under, artist))) = LOWER(TRIM(?))
                AND LOWER(TRIM(album)) = LOWER(TRIM(?))
                AND mbid_release IS NOT NULL AND TRIM(mbid_release) != ''
              GROUP BY mbid_release
              ORDER BY COUNT(*) DESC, mbid_release
              LIMIT 1"
        ))
        .bind(user_id)
        .bind(artist)
        .bind(album)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|(m,)| m))
    }
    /// MBID, how many rows carry it).
    pub async fn albums_with_mixed_releases(
        &self,
        user_id: i64,
    ) -> Result<Vec<MixedAlbum>, sqlx::Error> {
        // One flat query, grouped in Rust. The previous version did the
        // majority vote in SQL with correlated subqueries and could only report
        // the winner; per-edit review needs every candidate and its play count,
        // because deciding whether a 4-of-29 plurality is trustworthy is
        // exactly the judgement being handed to the operator.
        let rows: Vec<(String, String, Option<String>, i64)> = sqlx::query_as(&crate::sql!(
            "SELECT MAX(COALESCE(album_filed_under, artist)), MAX(album), mbid_release, COUNT(*) AS n
               FROM scrobbles
              WHERE user_id = ? AND skipped = FALSE
                AND album IS NOT NULL AND TRIM(album) != ''
              GROUP BY LOWER(TRIM(COALESCE(album_filed_under, artist))), LOWER(TRIM(album)), mbid_release
              ORDER BY n DESC, LOWER(TRIM(COALESCE(album_filed_under, artist))), LOWER(TRIM(album)),
                       mbid_release NULLS FIRST"
        ))
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;

        // Key on the case-folded pair; keep the first spelling seen for display.
        let mut groups: HashMap<(String, String), MixedAlbum> = HashMap::new();
        for (artist, album, mbid, n) in rows {
            let key = (artist.trim().to_lowercase(), album.trim().to_lowercase());
            let entry = groups.entry(key).or_insert_with(|| MixedAlbum {
                artist: artist.clone(),
                album: album.clone(),
                plays: 0,
                variants: 0,
                winner: None,
                winner_plays: 0,
                untagged: 0,
                candidates: Vec::new(),
            });
            entry.plays += n;
            match mbid.filter(|m| !m.trim().is_empty()) {
                // One release can come twice: SQLite folds the case of plain
                // letters only, so "Électriques" and "électriques" are two rows.
                Some(m) => match entry.candidates.iter_mut().find(|c| c.mbid == m) {
                    Some(c) => c.plays += n,
                    None => entry.candidates.push(ReleaseCandidate { mbid: m, plays: n }),
                },
                // Listens with no release at all. Unifying stamps these too,
                // which is worth showing rather than burying in the total.
                None => entry.untagged += n,
            }
        }

        let mut out: Vec<MixedAlbum> =
            groups.into_values().filter(|g| g.candidates.len() > 1).collect();
        for g in &mut out {
            g.candidates.sort_by(|a, b| b.plays.cmp(&a.plays).then_with(|| a.mbid.cmp(&b.mbid)));
            g.variants = g.candidates.len() as i64;
            g.winner = g.candidates.first().map(|c| c.mbid.clone());
            g.winner_plays = g.candidates.first().map_or(0, |c| c.plays);
        }
        out.sort_by(|a, b| {
            let by = |g: &MixedAlbum| (g.artist.to_lowercase(), g.album.to_lowercase());
            b.plays.cmp(&a.plays).then_with(|| by(a).cmp(&by(b)))
        });
        Ok(out)
    }
    /// Force every listen of each album onto a single release MBID, given as
    /// `(artist, album, release)`. Returns how many albums and listens changed.
    ///
    /// Artwork is cleared alongside it — the resolved cover belongs to the
    /// release being replaced, and `artwork_url`/`caa_id` are the queue keys for
    /// the backfill, so nulling them is what re-fetches the right one.
    ///
    /// The history is read once however many albums there are, and before the
    /// write lock is asked for. Names are compared here rather than in SQL: the
    /// preview folds accented letters too, and SQLite doesn't, so some of what
    /// it offered was never reached.
    pub async fn unify_album_releases(
        &self,
        user_id: i64,
        albums: &[(&str, &str, &str)],
    ) -> Result<(u64, u64), sqlx::Error> {
        let fold = |s: &str| s.trim().to_lowercase();
        let release: HashMap<(String, String), &str> =
            albums.iter().map(|(a, b, r)| ((fold(a), fold(b)), *r)).collect();
        if release.is_empty() {
            return Ok((0, 0));
        }
        let stored: Vec<(i64, String, String, Option<String>)> = sqlx::query_as(&crate::sql!(
            "SELECT id, COALESCE(album_filed_under, artist), album, mbid_release FROM scrobbles
              WHERE user_id = ? AND album IS NOT NULL"
        ))
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;
        let mut moving: HashMap<(String, String), Vec<i64>> = HashMap::new();
        for (id, artist, album, now) in stored {
            let key = (fold(&artist), fold(&album));
            if release.get(&key).is_some_and(|r| now.as_deref() != Some(*r)) {
                moving.entry(key).or_default().push(id);
            }
        }
        if moving.is_empty() {
            return Ok((0, 0));
        }

        let mut changed = 0;
        let mut tx = crate::db::begin_write(&self.pool).await?;
        for (key, ids) in &moving {
            let to = release[key];
            for ids in ids.chunks(500) {
                let marks = vec!["?"; ids.len()].join(",");
                let sql = format!(
                    "UPDATE scrobbles
                        SET mbid_release = ?, artwork_url = NULL, caa_id = NULL,
                            caa_release_mbid = NULL
                      WHERE (mbid_release IS NULL OR mbid_release != ?) AND id IN ({marks})"
                );
                changed += run_for(&mut tx, &sql, &[to, to], ids).await?;
            }
        }
        tx.commit().await?;
        Ok((moving.len() as u64, changed))
    }

    /// Change every listen of one user that matches, holding the write lock
    /// only for the rows that do. Returns how many changed.
    ///
    /// None of the sanitiser's conditions has an index, so an `UPDATE` with one
    /// reads the whole history, and SQLite takes the write lock before that
    /// read. An apply runs dozens in a row, which left nobody else a turn: a
    /// single delete waited out the ten-second `busy_timeout` and answered 500.
    /// So the rows are found by a plain read first, and nothing is written, or
    /// locked, when there are none. The condition is asked again in the
    /// `UPDATE`, for a listen that changed in between.
    pub(super) async fn update_listens_where(
        &self,
        user_id: i64,
        set: &str,
        to: &[&str],
        matching: &str,
        values: &[&str],
    ) -> Result<u64, sqlx::Error> {
        let sql = format!("SELECT id FROM scrobbles WHERE user_id = ? AND {matching}");
        let stmt = crate::sql!(&sql);
        let mut q = sqlx::query_scalar::<_, i64>(&stmt).bind(user_id);
        for v in values {
            q = q.bind(*v);
        }
        let ids = q.fetch_all(&self.pool).await?;
        if ids.is_empty() {
            return Ok(0);
        }

        let mut changed = 0;
        let mut tx = crate::db::begin_write(&self.pool).await?;
        for chunk in ids.chunks(500) {
            let marks = vec!["?"; chunk.len()].join(",");
            let sql = format!(
                "UPDATE scrobbles SET {set} WHERE user_id = ? AND id IN ({marks}) AND {matching}"
            );
            let stmt = crate::sql!(&sql);
            let mut q = sqlx::query(&stmt);
            for v in to {
                q = q.bind(*v);
            }
            q = q.bind(user_id);
            for id in chunk {
                q = q.bind(id);
            }
            for v in values {
                q = q.bind(*v);
            }
            changed += q.execute(&mut *tx).await?.rows_affected();
        }
        tx.commit().await?;
        Ok(changed)
    }
    /// Artist strings that carry a featured credit, with the primary artist they
    /// would fold into and how many listens are affected.
    ///
    /// `Cœur de pirate feat. Loud` is a *different artist* to every query in the
    /// app, so one track drops out of its own album and off its own artist page.
    /// Only the explicit `feat.` / `ft.` / `featuring` / `with` forms are
    /// matched — `&` and `,` are left alone, because "Simon & Garfunkel" and
    /// "Earth, Wind & Fire" are names, not credits.
    pub async fn artists_with_featured_credits(
        &self,
        user_id: i64,
    ) -> Result<Vec<FeaturedArtist>, sqlx::Error> {
        let rows: Vec<(String, i64)> = sqlx::query_as(&crate::sql!(
            "SELECT MAX(artist), COUNT(*) AS plays FROM scrobbles
             WHERE user_id = ? AND skipped = FALSE
             GROUP BY LOWER(TRIM(artist)) ORDER BY plays DESC, LOWER(TRIM(artist))"
        ))
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;

        Ok(rows
            .into_iter()
            .filter_map(|(artist, plays)| {
                let primary = split_featured(&artist)?;
                Some(FeaturedArtist { artist, primary, plays })
            })
            .collect())
    }
    /// Artist names that differ only in punctuation or spacing.
    ///
    /// "A.R. Rahman" and "A. R. Rahman" are one person but two rows in every
    /// grouping query, so they appear twice in the same top-50 and split their
    /// own play count. Grouped by a key with all punctuation and whitespace
    /// removed; the spelling with the most plays wins, on the theory that the
    /// one you've scrobbled most is the one your library actually uses.
    ///
    /// Only *variants of one name* are matched — this can't merge two artists
    /// who are genuinely different, because the normalised forms would differ.
    pub async fn artists_with_spelling_variants(
        &self,
        user_id: i64,
    ) -> Result<Vec<VariantArtist>, sqlx::Error> {
        // Grouped by the **exact** string, not by `LOWER(TRIM(artist))`.
        //
        // That was the bug: the Rust grouping below also lowercases, so
        // anything it would merge on case alone, the SQL had already merged —
        // SQLite returned one arbitrarily-chosen spelling per lowercased name
        // and the group came back with a single member. Case-only variants
        // were therefore invisible *by construction*: on a 21k-listen history
        // this reported nothing while thirteen real groups sat in the data.
        // The half that worked — punctuation and spacing, "A.R. Rahman"
        // against "A R Rahman" — survives the collapse, which is why it
        // looked correct.
        let rows: Vec<(String, i64)> = sqlx::query_as(&crate::sql!(
            "SELECT artist, COUNT(*) AS plays FROM scrobbles
             WHERE user_id = ? AND skipped = FALSE
             GROUP BY artist ORDER BY plays DESC, artist"
        ))
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;

        let mut groups: HashMap<String, Vec<(String, i64)>> = HashMap::new();
        for (artist, plays) in rows {
            groups.entry(normalise_artist(&artist)).or_default().push((artist, plays));
        }

        let mut out: Vec<VariantArtist> = groups
            .into_values()
            .filter(|g| g.len() > 1)
            .map(|mut g| {
                // Already ordered by plays from the query; be explicit anyway.
                g.sort_by(|a, b| b.1.cmp(&a.1));
                let (primary, primary_plays) = g[0].clone();
                // Whether these differ by anything a reader would notice.
                // Most read paths already lowercase — `chart()` groups on
                // `LOWER(TRIM(artist))`, `entity_key` lowercases — so a
                // case-only group has correct counts and merely displays
                // inconsistently. Flagged rather than hidden: it is a real
                // variant, just a cosmetic one, and burying it with the
                // count-splitting kind would make the list unreadable.
                let case_only = g.iter().all(|(n, _)| n.to_lowercase() == primary.to_lowercase());
                VariantArtist {
                    primary,
                    primary_plays,
                    variants: g[1..].iter().map(|(n, p)| (n.clone(), *p)).collect(),
                    case_only,
                }
            })
            .collect();
        // The ones that actually split a play count first; cosmetic ones last.
        out.sort_by(|a, b| {
            a.case_only
                .cmp(&b.case_only)
                .then(b.primary_plays.cmp(&a.primary_plays))
                .then_with(|| a.primary.cmp(&b.primary))
        });
        Ok(out)
    }
    /// Merge one spelling of an artist into another, wherever the listen names
    /// them: `artist`, `artist_credit` and `scrobble_artists`.
    ///
    /// All three, because the charts count `scrobble_artists` and the
    /// joined-credit pass reads `artist_credit`. A rename of `artist` alone left
    /// the counts split, and that pass then put the old spelling back.
    ///
    /// Reversible in the way [`Self::split_artist_credit`] is. Returns how many
    /// listens changed.
    pub async fn rename_artist(
        &self,
        user_id: i64,
        from: &str,
        to: &str,
    ) -> Result<u64, sqlx::Error> {
        let (from_key, to_key) = (Self::artist_key(from), Self::artist_key(to));
        // A plain read first, so that nothing is locked when nothing matches.
        let rows: Vec<(i64, String, Option<String>)> = sqlx::query_as(&crate::sql!(
            "SELECT id, artist, artist_credit FROM scrobbles
              WHERE user_id = ? AND LOWER(TRIM(artist)) = LOWER(TRIM(?))"
        ))
        .bind(user_id)
        .bind(from)
        .fetch_all(&self.pool)
        .await?;
        let moves =
            Recredit::grouped(rows, to, |_, credit| credit.map(|c| respell(c, &from_key, to)));
        if moves.is_empty() {
            return Ok(0);
        }

        let mut changed = 0;
        let mut tx = crate::db::begin_write(&self.pool).await?;
        for m in &moves {
            for ids in m.ids.chunks(500) {
                changed += m.write(&mut tx, user_id, ids, "").await?;
                let marks = vec!["?"; ids.len()].join(",");
                if from_key != to_key {
                    // Credited under both spellings already: one row stays, with
                    // the better place and whichever MBID there is.
                    let sql = format!(
                        "UPDATE scrobble_artists
                            SET position = (SELECT MIN(o.position) FROM scrobble_artists o
                                             WHERE o.scrobble_id = scrobble_artists.scrobble_id
                                               AND o.artist_key IN (?, ?)),
                                mbid = COALESCE(mbid,
                                        (SELECT o.mbid FROM scrobble_artists o
                                          WHERE o.scrobble_id = scrobble_artists.scrobble_id
                                            AND o.artist_key = ?))
                          WHERE artist_key = ? AND scrobble_id IN ({marks})"
                    );
                    let binds = [&*from_key, &to_key, &from_key, &to_key];
                    run_for(&mut tx, &sql, &binds, ids).await?;
                    let sql = format!(
                        "DELETE FROM scrobble_artists
                          WHERE EXISTS (SELECT 1 FROM scrobble_artists o
                                         WHERE o.scrobble_id = scrobble_artists.scrobble_id
                                           AND o.artist_key = ?)
                            AND artist_key = ? AND scrobble_id IN ({marks})"
                    );
                    run_for(&mut tx, &sql, &[&to_key, &from_key], ids).await?;
                }
                let sql = format!(
                    "UPDATE scrobble_artists SET artist_key = ?, name = ?
                      WHERE artist_key = ? AND scrobble_id IN ({marks})"
                );
                run_for(&mut tx, &sql, &[&to_key, to, &from_key], ids).await?;
            }
        }
        tx.commit().await?;
        Ok(changed)
    }

    /// Move every listen of one track from a stray artist onto the record's own.
    ///
    /// The record's artist joins the credit, first, in `artist_credit` and in
    /// `scrobble_artists`; whoever was credited stays. Without that the listen
    /// counted for everybody but the artist it was filed under, and the
    /// joined-credit pass, finding an artist the credit doesn't name, moved it
    /// back.
    ///
    /// Clears `mbid_recording` and the artwork: the recording was resolved for
    /// the wrong artist, and nulling those columns re-queues both. Reversible in
    /// the way [`Self::split_artist_credit`] is.
    pub async fn merge_track_attribution(
        &self,
        user_id: i64,
        title: &str,
        album: &str,
        from_artist: &str,
        to_artist: &str,
    ) -> Result<u64, sqlx::Error> {
        let to_key = Self::artist_key(to_artist);
        // Title and album are compared here: the preview folds accented letters
        // too, and SQLite doesn't.
        let rows: Vec<(i64, String, Option<String>, String, String)> =
            sqlx::query_as(&crate::sql!(
                "SELECT id, artist, artist_credit, title, album FROM scrobbles
                  WHERE user_id = ? AND album IS NOT NULL
                    AND LOWER(TRIM(artist)) = LOWER(TRIM(?))"
            ))
            .bind(user_id)
            .bind(from_artist)
            .fetch_all(&self.pool)
            .await?;
        let rows = rows
            .into_iter()
            .filter(|(.., t, a)| same_folded(t, title) && same_folded(a, album))
            .map(|(id, artist, credit, ..)| (id, artist, credit))
            .collect();
        let moves = Recredit::grouped(rows, to_artist, |artist, credit| {
            let mut names = split_stored_credit(credit.unwrap_or(artist));
            names.retain(|n| Self::artist_key(n) != to_key);
            names.insert(0, to_artist.to_string());
            Some(names.join("; "))
        });
        if moves.is_empty() {
            return Ok(0);
        }

        let mut changed = 0;
        let mut tx = crate::db::begin_write(&self.pool).await?;
        for m in &moves {
            for ids in m.ids.chunks(500) {
                changed += m
                    .write(
                        &mut tx,
                        user_id,
                        ids,
                        ", mbid_recording = NULL, artwork_url = NULL, caa_id = NULL",
                    )
                    .await?;
                let marks = vec!["?"; ids.len()].join(",");
                let sql = format!(
                    "UPDATE scrobble_artists SET position = position + 1
                      WHERE artist_key <> ? AND scrobble_id IN ({marks})"
                );
                run_for(&mut tx, &sql, &[&to_key], ids).await?;
                let sql = format!(
                    "INSERT INTO scrobble_artists (artist_key, name, scrobble_id, position)
                     SELECT ?, ?, id, 0 FROM scrobbles WHERE id IN ({marks})
                     ON CONFLICT (scrobble_id, artist_key) DO UPDATE SET position = 0"
                );
                run_for(&mut tx, &sql, &[&to_key, to_artist], ids).await?;
            }
        }
        tx.commit().await?;
        Ok(changed)
    }
    /// Joined artist strings in the history, and how each would split.
    ///
    /// Runs `normalise_credit` — the rule every new listen gets at insert — over
    /// what is already stored, so an old listen ends up exactly as it would
    /// have if it arrived today. Strings it cannot split but which *look*
    /// joined (a `,`, `&`, ` x `, ` and ` or ` + `) are returned with no
    /// names, for a hand split; "Simon & Garfunkel" is among them and simply
    /// stays unticked. So are splits that would leave a part still looking
    /// joined, and stored credits that already hold such a part.
    pub async fn joined_artist_credits(
        &self,
        user_id: i64,
    ) -> Result<Vec<JoinedCredit>, sqlx::Error> {
        let rows: Vec<(String, Option<String>, i64)> = sqlx::query_as(&crate::sql!(
            "SELECT artist, artist_credit, COUNT(*) AS plays FROM scrobbles
             WHERE user_id = ? AND skipped = FALSE
             GROUP BY artist, artist_credit ORDER BY plays DESC, artist, artist_credit NULLS FIRST"
        ))
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;

        let mut out = Vec::new();
        for (artist, credit, plays) in rows {
            let mut play =
                Play::new(String::new(), artist.clone(), 0, String::new(), String::new());
            // The stored list — or, when that is one entry, the string the older
            // featured-credit fold kept there ("Daft Punk feat. Romanthony",
            // with "Daft Punk" already in `artist`), cut the same way a new
            // listen's would be.
            play.artists = credit.as_deref().map(|c| {
                let listed = split_stored_credit(c);
                let mut names = if listed.len() > 1 { listed } else { split_credit(c) };
                // The listen's own spelling of its artist, not the credit's:
                // an older rename changed only `artist`, and this pass would
                // undo it.
                if let Some(n) = names.iter_mut().find(|n| artist_matches(n, &artist)) {
                    *n = artist.trim().to_string();
                }
                names
            });
            let renamed = normalise_credit(&mut play).is_some();
            let names = play.artists.clone().unwrap_or_default();
            // A rewrite of the credit alone counts too: that is the fold's
            // leftover, still credited in `scrobble_artists` as one phantom.
            let recredited =
                names.len() > 1 && credit.as_deref() != Some(names.join("; ").as_str());
            // A part that still looks joined means the cut was in the wrong
            // place. "Yuja Wang; Kapustin, Schumann, Tchaikovsky, Prokofiev"
            // splits on `;` into a second "artist" who is four composers, and
            // once applied the row no longer counted as joined at all, so it
            // could never be fixed from here. Such a split is not proposed.
            let still_joined = names.iter().any(|n| looks_joined(n));
            if (renamed || recredited) && !still_joined {
                out.push(JoinedCredit { artist, credit, names, plays });
            } else if is_various_artists(&artist) {
                continue;
            } else if renamed
                || recredited
                || still_joined
                || (credit.is_none() && looks_joined(&artist))
            {
                // By hand, against `JoinedCredit::subject` — the stored credit
                // when there is one, since that names everyone the listen does.
                out.push(JoinedCredit { artist, credit, names: Vec::new(), plays });
            }
        }
        Ok(out)
    }

    /// Split every listen stored as exactly `(artist, credit)` onto `names`,
    /// primary first, and re-credit them in `scrobble_artists`.
    ///
    /// The original string goes into `artist_display` (unless one is already
    /// there), which is what `get_pending_scrobbles` forwards — so a listen
    /// still waiting to go out reaches Last.fm as it always would have. The
    /// caller has already checked `names` (derived, or `credit_covers`).
    ///
    /// **Reversible.** The credit it replaces goes into `previous_artist_credit`
    /// the first time a split touches the row — `''` when there was none, so
    /// "never split" (NULL) and "had no credit" stay distinct. Undoing is
    /// `artist = artist_display, artist_credit = NULLIF(previous_artist_credit,
    /// '')` and rebuilding that row's `scrobble_artists`.
    pub async fn split_artist_credit(
        &self,
        user_id: i64,
        artist: &str,
        credit: Option<&str>,
        names: &[String],
    ) -> Result<u64, sqlx::Error> {
        let Some(primary) = names.first() else { return Ok(0) };
        let mut tx = crate::db::begin_write(&self.pool).await?;
        let ids: Vec<(i64, Option<String>)> = sqlx::query_as(&crate::sql!(
            "SELECT id, mbid_artist FROM scrobbles
             WHERE user_id = ? AND artist = ? AND COALESCE(artist_credit, '') = ?"
        ))
        .bind(user_id)
        .bind(artist)
        .bind(credit.unwrap_or(""))
        .fetch_all(&mut *tx)
        .await?;

        for (id, mbid_artist) in &ids {
            sqlx::query(&crate::sql!(
                "UPDATE scrobbles
                    SET artist_display = COALESCE(artist_display, artist),
                        previous_artist_credit =
                            COALESCE(previous_artist_credit, COALESCE(artist_credit, '')),
                        artist = ?, artist_credit = ?
                  WHERE id = ?"
            ))
            .bind(primary)
            .bind(names.join("; "))
            .bind(id)
            .execute(&mut *tx)
            .await?;

            // Rebuilt rather than patched: the old rows credit the joined
            // string itself, which is the phantom artist this removes.
            sqlx::query(&crate::sql!("DELETE FROM scrobble_artists WHERE scrobble_id = ?"))
                .bind(id)
                .execute(&mut *tx)
                .await?;
            let mut play =
                Play::new(String::new(), primary.clone(), 0, String::new(), String::new());
            play.artists = Some(names.to_vec());
            play.mbid_artist = mbid_artist.as_deref().and_then(|m| serde_json::from_str(m).ok());
            for (position, (name, mbid)) in credited_artists(&play).into_iter().enumerate() {
                sqlx::query(&crate::sql!(
                    "INSERT INTO scrobble_artists (scrobble_id, artist_key, name, position, mbid)
                     VALUES (?, ?, ?, ?, ?) ON CONFLICT DO NOTHING"
                ))
                .bind(id)
                .bind(Database::artist_key(&name))
                .bind(&name)
                .bind(position as i64)
                .bind(mbid)
                .execute(&mut *tx)
                .await?;
            }
        }
        tx.commit().await?;
        Ok(ids.len() as u64)
    }
}

/// One name in two cases, accented letters included.
fn same_folded(a: &str, b: &str) -> bool {
    a.trim().to_lowercase() == b.trim().to_lowercase()
}

/// Listens stored with the same artist and credit, and what both become.
struct Recredit {
    artist: String,
    credit: Option<String>,
    to: String,
    to_credit: Option<String>,
    ids: Vec<i64>,
}

impl Recredit {
    /// `rows` by what they store, less those that stay as they are.
    fn grouped(
        rows: Vec<(i64, String, Option<String>)>,
        to: &str,
        credit_for: impl Fn(&str, Option<&str>) -> Option<String>,
    ) -> Vec<Self> {
        let mut alike: HashMap<(String, Option<String>), Vec<i64>> = HashMap::new();
        for (id, artist, credit) in rows {
            alike.entry((artist, credit)).or_default().push(id);
        }
        alike
            .into_iter()
            .map(|((artist, credit), ids)| Self {
                to_credit: credit_for(&artist, credit.as_deref()),
                to: to.to_string(),
                artist,
                credit,
                ids,
            })
            .filter(|r| r.artist != r.to || r.credit != r.to_credit)
            .collect()
    }

    /// Write both columns, keeping what they held. What was read is asked for
    /// again, for a listen that changed in between.
    async fn write(
        &self,
        tx: &mut sqlx::Transaction<'static, Db>,
        user_id: i64,
        ids: &[i64],
        also: &str,
    ) -> Result<u64, sqlx::Error> {
        let marks = vec!["?"; ids.len()].join(",");
        let previous = if self.credit == self.to_credit {
            ""
        } else {
            "previous_artist_credit = COALESCE(previous_artist_credit, COALESCE(artist_credit, '')),"
        };
        let sql = format!(
            "UPDATE scrobbles
                SET artist_display = COALESCE(artist_display, artist), {previous}
                    artist = ?, artist_credit = ?{also}
              WHERE artist = ? AND COALESCE(artist_credit, '') = ? AND user_id = ?
                AND id IN ({marks})"
        );
        let stmt = crate::sql!(&sql);
        let mut q = sqlx::query(&stmt)
            .bind(&self.to)
            .bind(&self.to_credit)
            .bind(&self.artist)
            .bind(self.credit.as_deref().unwrap_or(""))
            .bind(user_id);
        for id in ids {
            q = q.bind(id);
        }
        Ok(q.execute(&mut **tx).await?.rows_affected())
    }
}

/// Run a statement whose last binds are `ids`. Returns how many rows changed.
async fn run_for(
    tx: &mut sqlx::Transaction<'static, Db>,
    sql: &str,
    binds: &[&str],
    ids: &[i64],
) -> Result<u64, sqlx::Error> {
    let stmt = crate::sql!(sql);
    let mut q = sqlx::query(&stmt);
    for b in binds {
        q = q.bind(*b);
    }
    for id in ids {
        q = q.bind(id);
    }
    Ok(q.execute(&mut **tx).await?.rows_affected())
}

/// A stored credit with one name spelt `to`, once.
fn respell(credit: &str, from_key: &str, to: &str) -> String {
    let to_key = Database::artist_key(to);
    let mut names: Vec<String> = Vec::new();
    for n in split_stored_credit(credit) {
        let key = Database::artist_key(&n);
        let n = if key == from_key || key == to_key { to.to_string() } else { n };
        if !names.contains(&n) {
            names.push(n);
        }
    }
    names.join("; ")
}

/// `artist_credit` as stored: everyone, joined with `"; "`.
fn split_stored_credit(c: &str) -> Vec<String> {
    c.split(';').map(|n| n.trim().to_string()).filter(|n| !n.is_empty()).collect()
}

/// A string a person might have to split by hand. Deliberately loose — it only
/// decides what is *shown*, never what is changed.
fn looks_joined(artist: &str) -> bool {
    let a = artist.to_lowercase();
    [", ", " & ", " x ", " and ", " avec ", " + ", " vs. ", " vs "].iter().any(|j| a.contains(j))
}

/// One artist under two spellings, and a track under a stray artist: each merge
/// reaches everywhere the listen names them, and no pass afterwards moves it
/// back. Held to on both backends.
#[cfg(test)]
pub(crate) async fn steps_agree_case(db: &Database, uid: i64) {
    let save = |n: u64, artist: &str, others: &[&str]| {
        let mut p = Play::new(
            format!("Song {n}"),
            artist.into(),
            1_700_000_000 + n * 1_000,
            format!("s{n}"),
            "test".into(),
        );
        if !others.is_empty() {
            let mut all = vec![artist.to_string()];
            all.extend(others.iter().map(|o| o.to_string()));
            p.artists = Some(all);
        }
        p
    };
    for p in [
        save(1, "A.R. Rahman", &[]),
        save(2, "A.R. Rahman", &[]),
        save(3, "A.R. Rahman", &[]),
        save(4, "A. R. Rahman", &[]),
        save(5, "A. R. Rahman", &["Sid Sriram"]),
        // Credited under both spellings at once.
        save(6, "A. R. Rahman", &["Sid Sriram", "A.R. Rahman"]),
    ] {
        db.save_scrobble(uid, &p, None, None, None, None, None, None, None, Default::default())
            .await
            .unwrap();
    }
    // What an older rename left: the new spelling over the old credit.
    let old = save(7, "A. R. Rahman", &["Karky"]);
    db.save_scrobble(uid, &old, None, None, None, None, None, None, None, Default::default())
        .await
        .unwrap();
    sqlx::query(&crate::sql!("UPDATE scrobbles SET artist = 'A.R. Rahman' WHERE source_id = 's7'"))
        .execute(&db.pool)
        .await
        .unwrap();

    async fn sanitise(db: &Database, uid: i64) -> u64 {
        let mut changed = 0;
        for c in db.joined_artist_credits(uid).await.unwrap() {
            if c.names.len() > 1 {
                changed += db
                    .split_artist_credit(uid, &c.artist, c.credit.as_deref(), &c.names)
                    .await
                    .unwrap();
            }
        }
        for v in db.artists_with_spelling_variants(uid).await.unwrap() {
            for (from, _) in &v.variants {
                changed += db.rename_artist(uid, from, &v.primary).await.unwrap();
            }
        }
        for t in db.tracks_with_split_attribution(uid).await.unwrap() {
            for (from, _) in &t.folding {
                changed += db
                    .merge_track_attribution(uid, &t.title, &t.album, from, &t.primary)
                    .await
                    .unwrap();
            }
        }
        changed
    }
    assert_eq!(sanitise(db, uid).await, 4, "songs 4 to 7");
    assert_eq!(sanitise(db, uid).await, 0, "and nothing is left to do, or undone");

    type Stored = (String, Option<String>, Option<String>, Option<String>);
    let stored: Vec<Stored> = sqlx::query_as(&crate::sql!(
        "SELECT artist, artist_credit, artist_display, previous_artist_credit
           FROM scrobbles WHERE skipped = FALSE ORDER BY timestamp, id"
    ))
    .fetch_all(&db.pool)
    .await
    .unwrap();
    assert!(stored.iter().all(|r| r.0 == "A.R. Rahman"), "{stored:?}");
    assert_eq!(stored[4].1.as_deref(), Some("A.R. Rahman; Sid Sriram"));
    assert_eq!(stored[5].1.as_deref(), Some("A.R. Rahman; Sid Sriram"), "named once");
    assert_eq!(stored[6].1.as_deref(), Some("A.R. Rahman; Karky"));
    // What it was is kept.
    assert_eq!(stored[3].2.as_deref(), Some("A. R. Rahman"));
    assert_eq!(stored[4].2.as_deref(), Some("A. R. Rahman"));
    assert_eq!(stored[4].3.as_deref(), Some("A. R. Rahman; Sid Sriram"));
    assert_eq!(stored[0].2, None, "a listen already spelt so is left alone");

    // The charts count these rows: one artist, first on every listen.
    let credits: Vec<(String, String, i64, i64)> = sqlx::query_as(&crate::sql!(
        "SELECT artist_key, MAX(name), COUNT(*), CAST(MAX(position) AS BIGINT)
           FROM scrobble_artists WHERE artist_key LIKE 'a%' GROUP BY artist_key"
    ))
    .fetch_all(&db.pool)
    .await
    .unwrap();
    assert_eq!(credits, [("a.r. rahman".into(), "A.R. Rahman".into(), 7, 0)]);

    // One track of a score filed under its singer, who is credited with a
    // guest: the composer joins them, and the credit pass leaves it so.
    for (n, title, artist, others) in [
        (11, "Theme", "Mira Sen", &[][..]),
        (12, "Rain", "Mira Sen", &[]),
        (13, "Song", "Mira Sen", &[]),
        (14, "Song", "Asha Rao", &["Guest"]),
        // Accented letters in two cases, which SQLite's LOWER tells apart.
        (15, "Émue", "Mira Sen", &[]),
        (16, "émue", "Asha Rao", &[]),
        (17, "ÉMUE", "Mira Sen", &[]),
    ] {
        let mut p = save(n, artist, others);
        (p.title, p.album) = (title.into(), Some("The Score".into()));
        db.save_scrobble(uid, &p, None, None, None, None, None, None, None, Default::default())
            .await
            .unwrap();
    }
    assert_eq!(sanitise(db, uid).await, 2, "songs 14 and 16");
    assert_eq!(sanitise(db, uid).await, 0);
    assert!(db.tracks_with_split_attribution(uid).await.unwrap().is_empty());
    let song: (String, Option<String>, Option<String>) = sqlx::query_as(&crate::sql!(
        "SELECT artist, artist_credit, artist_display FROM scrobbles
          WHERE source_id = 's14' AND skipped = FALSE"
    ))
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(
        song,
        ("Mira Sen".into(), Some("Mira Sen; Asha Rao; Guest".into()), Some("Asha Rao".into()))
    );
    let credited: Vec<(String,)> = sqlx::query_as(&crate::sql!(
        "SELECT name FROM scrobble_artists
          WHERE scrobble_id = (SELECT id FROM scrobbles WHERE source_id = 's14' AND skipped = FALSE)
          ORDER BY position"
    ))
    .fetch_all(&db.pool)
    .await
    .unwrap();
    assert_eq!(credited, [("Mira Sen".into(),), ("Asha Rao".into(),), ("Guest".into(),)]);

    // One album under two releases, its name in two cases.
    for (n, album, release) in [(21, "Été", "r1"), (22, "Été", "r1"), (23, "été", "r2")] {
        let mut p = save(n, "Mira Sen", &[]);
        (p.album, p.mbid_release) = (Some(album.into()), Some(release.into()));
        db.save_scrobble(uid, &p, None, None, None, None, None, None, None, Default::default())
            .await
            .unwrap();
    }
    let mixed = db.albums_with_mixed_releases(uid).await.unwrap();
    assert_eq!((mixed.len(), mixed[0].winner.as_deref()), (1, Some("r1")));
    let fix = [("Mira Sen", mixed[0].album.as_str(), "r1")];
    assert_eq!(db.unify_album_releases(uid, &fix).await.unwrap(), (1, 1));
    assert!(db.albums_with_mixed_releases(uid).await.unwrap().is_empty());
}
