//! Plex plays held twice: once from the live session, and once more from
//! Plex's play history, half a track later.
//!
//! The live path stamps a play's start; a history row is stamped with
//! `viewedAt`, which Plex sets partway through the play (measured on the Pi 4B
//! on 2026-12-01 at about half its length). So the history walk's copy of a
//! play the live path had banked landed outside the duplicate window, was
//! stored, and was forwarded a second time. `fuzzy_candidates` now matches a
//! history row against the whole span of a stored play (see
//! `db::PLEX_HISTORY_PREFIX`); this removes what was stored before that.
//! Preview-then-apply like `relayed`, and never automatic: it deletes listens.
//!
//! **What a copy looks like.** A history row (`plex-hist-…`) of the same
//! title, not known to be by someone else, stamped inside a live Plex row's
//! play: no earlier than its start, no later than its start plus its length
//! and [`OVERRUN_SECS`]. The live row is the one kept — it carries the audio
//! quality and the track artist, which a history row never has.

use super::import::{client_from_sparse, fill_blanks, play_from_sparse, sparse_columns};
use super::*;
use std::collections::{BTreeMap, BTreeSet, HashSet};

/// Slack past the end of the play: a pause or a seek runs a play longer than
/// its track, and Plex's clock is not ours. The same as the live window.
const OVERRUN_SECS: i64 = DUPLICATE_WINDOW_SECS;

/// One Plex listen as the pairing reads it.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct PlexRow {
    pub id: i64,
    pub timestamp: i64,
    pub title: String,
    pub artist: String,
    pub duration: Option<i64>,
    pub source_id: String,
    pub status: String,
    pub mbid_recording: Option<String>,
    pub session_id: Option<i64>,
}

impl PlexRow {
    fn is_history(&self) -> bool {
        self.source_id.starts_with(PLEX_HISTORY_PREFIX)
    }
}

/// The same track and not known to be by different people: the folded titles
/// agree, and the artists contain one another, or one is a Various Artists
/// placeholder, or both carry the same recording.
fn same_play(copy: &PlexRow, kept: &PlexRow) -> bool {
    let same_recording = match (copy.mbid_recording.as_deref(), kept.mbid_recording.as_deref()) {
        (Some(a), Some(b)) => !a.trim().is_empty() && a.trim().eq_ignore_ascii_case(b.trim()),
        _ => false,
    };
    let (ta, tb) = (normalise_artist(&copy.title), normalise_artist(&kept.title));
    if ta.is_empty() || ta != tb {
        return false;
    }
    let (a, b) = (normalise_artist(&copy.artist), normalise_artist(&kept.artist));
    same_recording
        || (!a.is_empty() && !b.is_empty() && (a.contains(&b) || b.contains(&a)))
        || is_various_artists(&copy.artist)
        || is_various_artists(&kept.artist)
}

/// Which history rows are copies of which live plays, as `(copy, kept)`
/// indices into `rows`. `rows` must be in timestamp order.
///
/// Each live play is claimed once, by the copy inside its span; where a copy
/// sits inside two (a short track played back to back), it is the later
/// start's — the play it was marked during. A history row with no live play
/// around it is a play the live path missed, and stays.
pub fn pair_plex_doubles(rows: &[PlexRow]) -> Vec<(usize, usize)> {
    let mut claimed = vec![false; rows.len()];
    let mut pairs = Vec::new();
    for ci in (0..rows.len()).filter(|&i| rows[i].is_history()) {
        let copy = &rows[ci];
        let kept = (0..ci)
            .rev()
            .take_while(|&k| copy.timestamp - rows[k].timestamp <= LONGEST_PLAY_SECS)
            .filter(|&k| !claimed[k] && !rows[k].is_history())
            .find(|&k| {
                let live = &rows[k];
                let len = live.duration.filter(|d| *d > 0).unwrap_or(0);
                live.timestamp <= copy.timestamp
                    && copy.timestamp <= live.timestamp + len + OVERRUN_SECS
                    && same_play(copy, live)
            });
        if let Some(k) = kept {
            claimed[k] = true;
            pairs.push((ci, k));
        }
    }
    pairs
}

/// One copy and the live play it duplicates.
#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
pub struct PlexDouble {
    /// The history row that would be removed.
    pub copy_id: i64,
    /// The live listen it duplicates, which stays.
    pub kept_id: i64,
    pub title: String,
    pub artist: String,
    /// When the history row says the play happened — partway through it.
    /// Unix seconds.
    pub copy_at: i64,
    /// When the play started. Unix seconds.
    pub kept_at: i64,
    /// Whether the copy was already sent on to Last.fm, Libre.fm or
    /// ListenBrainz. Removing it here does not reach them.
    pub forwarded: bool,
}

/// Copies per day, by the live play's day in UTC.
#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
pub struct PlexDoublesDay {
    /// `YYYY-MM-DD`.
    pub day: String,
    pub copies: usize,
}

/// What the repair would remove. Nothing has been changed.
#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
pub struct PlexDoublesPreview {
    /// History rows that duplicate a live listen. Pass this back to apply.
    pub copies: usize,
    /// Of those, how many were already forwarded to a scrobbling service.
    pub forwarded: usize,
    pub by_day: Vec<PlexDoublesDay>,
    /// Every copy, oldest first: the forwarded ones are what has to be
    /// removed from the services by hand.
    pub sample: Vec<PlexDouble>,
}

/// What the repair did.
#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
pub struct PlexDoublesApplied {
    /// Copies deleted.
    pub removed: usize,
    /// Copies left in place because both they and the play they duplicate
    /// carry a liner note, and a note cannot be merged.
    pub kept_for_notes: usize,
    /// Liner notes moved from a copy onto the play it duplicated.
    pub notes_moved: usize,
}

impl Database {
    /// Every Plex listen, oldest first. Skips are left out: Plex's history
    /// lists only what it counted as played, so a copy is never a skip, and a
    /// skip is not the listen a copy would be kept in favour of.
    async fn plex_rows(&self, user_id: i64) -> Result<Vec<PlexRow>, sqlx::Error> {
        sqlx::query_as::<_, PlexRow>(&crate::sql!(
            "SELECT id, timestamp, title, artist, duration, source_id, status,
                    mbid_recording, session_id
               FROM scrobbles
              WHERE user_id = ? AND source_name = 'Plex' AND skipped = FALSE
              ORDER BY timestamp, id",
        ))
        .bind(user_id)
        .fetch_all(&self.pool)
        .await
    }

    /// What `apply_plex_doubles` would remove.
    pub async fn preview_plex_doubles(
        &self,
        user_id: i64,
    ) -> Result<PlexDoublesPreview, sqlx::Error> {
        let rows = self.plex_rows(user_id).await?;
        let pairs = pair_plex_doubles(&rows);
        let mut days: BTreeMap<String, usize> = BTreeMap::new();
        for &(_, k) in &pairs {
            let day = chrono::DateTime::from_timestamp(rows[k].timestamp, 0)
                .map(|d| d.format("%Y-%m-%d").to_string())
                .unwrap_or_default();
            *days.entry(day).or_default() += 1;
        }
        let forwarded = |c: usize| rows[c].status == "synced";
        Ok(PlexDoublesPreview {
            copies: pairs.len(),
            forwarded: pairs.iter().filter(|&&(c, _)| forwarded(c)).count(),
            by_day: days.into_iter().map(|(day, copies)| PlexDoublesDay { day, copies }).collect(),
            sample: pairs
                .iter()
                .map(|&(c, k)| PlexDouble {
                    copy_id: rows[c].id,
                    kept_id: rows[k].id,
                    title: rows[c].title.clone(),
                    artist: rows[c].artist.clone(),
                    copy_at: rows[c].timestamp,
                    kept_at: rows[k].timestamp,
                    forwarded: forwarded(c),
                })
                .collect(),
        })
    }

    /// Remove every copy, **if** there are still exactly `expected`;
    /// otherwise `Ok(Err(now))` and nothing is changed.
    ///
    /// Before a copy goes, whatever it knew that the live play did not is
    /// filled in by the import's merge rule (`blanks_to_fill`), never
    /// overwriting. A liner note on the copy moves to the kept play; if both
    /// have one, the pair is left alone.
    pub async fn apply_plex_doubles(
        &self,
        user_id: i64,
        expected: usize,
    ) -> Result<Result<PlexDoublesApplied, usize>, sqlx::Error> {
        let rows = self.plex_rows(user_id).await?;
        let pairs = pair_plex_doubles(&rows);
        if pairs.len() != expected {
            return Ok(Err(pairs.len()));
        }
        let noted: HashSet<i64> = sqlx::query_as::<_, (i64,)>(&crate::sql!(
            "SELECT scrobble_id FROM notes WHERE user_id = ? AND scrobble_id IS NOT NULL",
        ))
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?
        .into_iter()
        .map(|(id,)| id)
        .collect();

        let mut applied = PlexDoublesApplied { removed: 0, kept_for_notes: 0, notes_moved: 0 };
        let mut sessions: BTreeSet<i64> = BTreeSet::new();
        for chunk in pairs.chunks(500) {
            let mut tx = crate::db::begin_write(&self.pool).await?;
            for &(c, k) in chunk {
                let (copy, kept) = (&rows[c], &rows[k]);
                if noted.contains(&copy.id) && noted.contains(&kept.id) {
                    applied.kept_for_notes += 1;
                    continue;
                }
                if let Some(known) = sparse_columns(&mut tx, copy.id).await? {
                    let what = play_from_sparse(&copy.title, &known);
                    let provenance = ImportProvenance {
                        client: client_from_sparse(&known),
                        ..Default::default()
                    };
                    fill_blanks(&mut tx, kept.id, &what, &provenance).await?;
                }
                if noted.contains(&copy.id) {
                    sqlx::query(&crate::sql!(
                        "UPDATE notes SET scrobble_id = ? WHERE scrobble_id = ? AND user_id = ?",
                    ))
                    .bind(kept.id)
                    .bind(copy.id)
                    .bind(user_id)
                    .execute(&mut *tx)
                    .await?;
                    applied.notes_moved += 1;
                }
                sqlx::query(&crate::sql!("DELETE FROM scrobble_artists WHERE scrobble_id = ?"))
                    .bind(copy.id)
                    .execute(&mut *tx)
                    .await?;
                sqlx::query(&crate::sql!("DELETE FROM scrobbles WHERE id = ? AND user_id = ?"))
                    .bind(copy.id)
                    .bind(user_id)
                    .execute(&mut *tx)
                    .await?;
                applied.removed += 1;
                sessions.extend(copy.session_id);
                sessions.extend(kept.session_id);
            }
            tx.commit().await?;
        }
        for session_id in sessions {
            self.recompute_session(session_id).await?;
        }
        Ok(Ok(applied))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: i64, ts: i64, title: &str, artist: &str, hist: bool) -> PlexRow {
        PlexRow {
            id,
            timestamp: ts,
            title: title.into(),
            artist: artist.into(),
            duration: Some(212),
            source_id: if hist {
                format!("{PLEX_HISTORY_PREFIX}{id}")
            } else {
                format!("plex-155345-scrobble-{ts}")
            },
            status: "synced".into(),
            mbid_recording: None,
            session_id: None,
        }
    }

    /// The Pi's shape: the live play at its start, the history copy 106 s
    /// on, under the same title and credit.
    #[test]
    fn a_history_copy_half_a_track_on_is_found() {
        let a = "久石譲, Royal Philharmonic Orchestra";
        let rows = vec![
            row(1, 1_796_165_000, "Reprise (from ‘Spirited Away’)", a, false),
            row(2, 1_796_165_106, "Reprise (from ‘Spirited Away’)", a, true),
        ];
        assert_eq!(pair_plex_doubles(&rows), vec![(1, 0)]);
    }

    /// A play the live path missed has no live row around it and stays —
    /// including the second of two plays back to back, whose history row is
    /// past the end of the first.
    #[test]
    fn a_play_only_history_saw_is_kept() {
        let rows = vec![
            row(1, 1000, "Let Down", "Radiohead", false),
            row(2, 1000 + 212 + 106, "Let Down", "Radiohead", true),
            row(3, 9000, "Airbag", "Radiohead", true),
        ];
        assert!(pair_plex_doubles(&rows).is_empty());
    }

    /// Each live play is claimed once. A second history row inside the same
    /// play is not removed on a guess: it stays for a person to look at.
    #[test]
    fn a_live_play_is_claimed_once() {
        let rows = vec![
            row(1, 1000, "Let Down", "Radiohead", false),
            row(2, 1100, "Let Down", "Radiohead", true),
            row(3, 1150, "Let Down", "Radiohead", true),
        ];
        assert_eq!(pair_plex_doubles(&rows), vec![(1, 0)]);
    }

    /// A different song of the same name is not a copy; a Various Artists
    /// placeholder is not a different artist.
    #[test]
    fn the_artist_must_not_be_someone_else() {
        let rows = vec![
            row(1, 1000, "Intro", "The xx", false),
            row(2, 1100, "Intro", "M83", true),
            row(3, 5000, "Punch", "Jon Pardi", false),
            row(4, 5100, "Punch", "Various Artists", true),
        ];
        assert_eq!(pair_plex_doubles(&rows), vec![(3, 2)]);
    }
}
