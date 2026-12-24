//! Setting MusicBrainz IDs on purpose, and the matches waiting for a person.
//!
//! Three ways in, one writer: **Fix IDs** on a Sanitiser album (#163), a
//! release MBID pasted by hand, and accepting a match review the backfill
//! was not sure enough to apply (`crate::matcher`). Each writes to the
//! caller's own listens only, journals what it replaced (`mbid_edits`), and
//! hands the listens to the credit pass exactly as the album-first lookup
//! does (`credit_source = 'album-matched'`), so one undo puts everything back.

use super::mbid_edits::{self, Set};
use super::*;
use crate::musicbrainz::ReleaseTracks;
use serde::{Deserialize, Serialize};

/// A candidate a review offers, as the backfill saw it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, utoipa::ToSchema)]
pub struct ReviewCandidate {
    /// The release's MBID (a release review) or the recording's.
    pub mbid: String,
    pub title: String,
    pub artist: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub album: Option<String>,
    /// For a recording: the release it was found on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_mbid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track_count: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub length_secs: Option<i64>,
    /// The matcher's score, 0–1.
    pub score: f64,
    /// Why it is not certain ("on another release", "title differs (…)").
    #[serde(default)]
    pub why: Vec<String>,
}

/// A match waiting for this user.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct MatchReview {
    pub id: i64,
    /// `release` (an album) or `recording` (a track).
    pub kind: String,
    pub artist: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub album: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Your listens waiting on it.
    pub plays: i64,
    pub candidates: Vec<ReviewCandidate>,
}

/// One title of an album as Fix IDs would leave it.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct TrackPlan {
    pub title: String,
    pub plays: i64,
    /// The recording on the chosen release it matched; absent = not on it,
    /// and left as it is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recording: Option<String>,
    /// The recording MBID it carries now, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_recording: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_release: Option<String>,
    /// The recording was picked by hand (#174), not matched by title.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub paired: bool,
}

/// Titles a person paired with a release track by hand, in Fix IDs (#174):
/// `(title, recording)`. A pairing wins over the title match; every
/// recording has to be on the release, which the handler checks.
pub type HandPairs = [(String, String)];

/// The recording `title` gets from `release`: a hand pairing first, then the
/// title match. `true` when it was the hand.
fn pick<'a>(
    title: &str,
    release: &'a ReleaseTracks,
    pairs: &'a HandPairs,
) -> Option<(&'a str, bool)> {
    if let Some((_, rec)) = pairs.iter().find(|(t, _)| key(t) == key(title)) {
        return Some((rec.as_str(), true));
    }
    credits::track_for(title, release).map(|r| (r, false))
}

/// `(id, kind, artist, album, title, candidates JSON)` — a review row.
type ReviewRow = (i64, String, String, Option<String>, Option<String>, String);
/// A [`ReviewRow`] with this user's waiting plays last.
type CountedReviewRow = (i64, String, String, Option<String>, Option<String>, String, i64);

pub(crate) fn key(s: &str) -> String {
    s.trim().to_lowercase()
}

fn blank(s: &Option<String>) -> bool {
    s.as_deref().is_none_or(|v| v.trim().is_empty())
}

impl Database {
    /// Record (or refresh) a review. Returns its id.
    pub async fn upsert_match_review(
        &self,
        kind: &str,
        artist: &str,
        album: Option<&str>,
        title: Option<&str>,
        candidates: &[ReviewCandidate],
    ) -> Result<i64, sqlx::Error> {
        let row: (i64,) = sqlx::query_as(&crate::sql!(
            "INSERT INTO match_reviews
                 (kind, artist_key, album_key, title_key, artist, album, title, candidates, created_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT (kind, artist_key, album_key, title_key)
             DO UPDATE SET candidates = excluded.candidates
             RETURNING id"
        ))
        .bind(kind)
        .bind(key(artist))
        .bind(album.map(key).unwrap_or_default())
        .bind(title.map(key).unwrap_or_default())
        .bind(artist.trim())
        .bind(album.map(str::trim))
        .bind(title.map(str::trim))
        .bind(serde_json::to_string(candidates).unwrap_or_else(|_| "[]".into()))
        .bind(chrono::Utc::now().timestamp())
        .fetch_one(&self.pool)
        .await?;
        Ok(row.0)
    }

    /// Park an album's queued listens on a review, so the lookup stops asking.
    pub async fn mark_album_review(&self, artist: &str, album: &str) -> Result<u64, sqlx::Error> {
        let r = sqlx::query(&crate::sql!(
            "UPDATE scrobbles SET credit_source = 'album-review'
              WHERE credit_source IS NULL
                AND LOWER(TRIM(artist)) = LOWER(TRIM(?)) AND LOWER(TRIM(album)) = LOWER(TRIM(?))
                AND (mbid_recording IS NULL OR TRIM(mbid_recording) = '')
                AND (mbid_release IS NULL OR TRIM(mbid_release) = '')"
        ))
        .bind(artist)
        .bind(album)
        .execute(&self.pool)
        .await?;
        Ok(r.rows_affected())
    }

    /// The reviews this user's listens are waiting on, oldest first, a page at
    /// a time: `after` is the last id of the previous page.
    pub async fn match_reviews(
        &self,
        user_id: i64,
        after: i64,
        limit: i64,
    ) -> Result<Vec<MatchReview>, sqlx::Error> {
        // One pass over this user's waiting listens per kind, joined to the
        // reviews by key. Release reviews: listens parked 'album-review'.
        // Recording reviews: listens of that title with no recording yet,
        // unless this user said "none of these".
        let rows: Vec<CountedReviewRow> = sqlx::query_as(&crate::sql!(
            "SELECT r.id, r.kind, r.artist, r.album, r.title, r.candidates, COUNT(s.id)
                   FROM match_reviews r
                   JOIN scrobbles s
                     ON s.user_id = ? AND s.skipped = FALSE
                    AND LOWER(TRIM(s.artist)) = r.artist_key
                    AND ((r.kind = 'release' AND s.credit_source = 'album-review'
                          AND LOWER(TRIM(s.album)) = r.album_key)
                      OR (r.kind = 'recording' AND LOWER(TRIM(s.title)) = r.title_key
                          AND (s.mbid_recording IS NULL OR TRIM(s.mbid_recording) = '')))
                  WHERE r.id > ?
                    AND NOT EXISTS (SELECT 1 FROM match_review_dismissals d
                                     WHERE d.review_id = r.id AND d.user_id = ?)
                  GROUP BY r.id, r.kind, r.artist, r.album, r.title, r.candidates
                  ORDER BY r.id
                  LIMIT ?"
        ))
        .bind(user_id)
        .bind(after)
        .bind(user_id)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(id, kind, artist, album, title, candidates, plays)| MatchReview {
                id,
                kind,
                artist,
                album,
                title,
                plays,
                candidates: serde_json::from_str(&candidates).unwrap_or_default(),
            })
            .collect())
    }

    pub async fn match_review(&self, id: i64) -> Result<Option<MatchReview>, sqlx::Error> {
        let row: Option<ReviewRow> = sqlx::query_as(&crate::sql!(
            "SELECT id, kind, artist, album, title, candidates FROM match_reviews WHERE id = ?"
        ))
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|(id, kind, artist, album, title, candidates)| MatchReview {
            id,
            kind,
            artist,
            album,
            title,
            plays: 0,
            candidates: serde_json::from_str(&candidates).unwrap_or_default(),
        }))
    }

    /// "None of these": an album's listens become a miss (the "Not on
    /// MusicBrainz" list); a track's review is hidden from this user.
    pub async fn dismiss_match_review(
        &self,
        user_id: i64,
        review: &MatchReview,
    ) -> Result<u64, sqlx::Error> {
        if review.kind == "release" {
            let r = sqlx::query(&crate::sql!(
                "UPDATE scrobbles SET credit_source = 'album-miss'
                  WHERE user_id = ? AND credit_source = 'album-review'
                    AND LOWER(TRIM(artist)) = LOWER(TRIM(?)) AND LOWER(TRIM(album)) = LOWER(TRIM(?))"
            ))
            .bind(user_id)
            .bind(&review.artist)
            .bind(review.album.as_deref().unwrap_or_default())
            .execute(&self.pool)
            .await?;
            return Ok(r.rows_affected());
        }
        sqlx::query(&crate::sql!(
            "INSERT INTO match_review_dismissals (review_id, user_id, created_at) VALUES (?, ?, ?)
             ON CONFLICT DO NOTHING"
        ))
        .bind(review.id)
        .bind(user_id)
        .bind(chrono::Utc::now().timestamp())
        .execute(&self.pool)
        .await?;
        Ok(0)
    }

    /// This user's listens of an album, as Fix IDs would see them: by the
    /// album's filed-under artist (the Sanitiser's own grouping), skips
    /// included — a skip of a track is still that recording.
    async fn album_listens(
        &self,
        conn: &mut <Db as sqlx::Database>::Connection,
        user_id: i64,
        artist: &str,
        album: &str,
        only_review: bool,
    ) -> Result<Vec<(i64, String, Option<String>, Option<String>)>, sqlx::Error> {
        let stmt = if only_review {
            crate::sql!(
                "SELECT id, title, mbid_recording, mbid_release FROM scrobbles
                  WHERE user_id = ?
                    AND credit_source = 'album-review'
                    AND LOWER(TRIM(artist)) = LOWER(TRIM(?)) AND LOWER(TRIM(album)) = LOWER(TRIM(?))"
            )
        } else {
            crate::sql!(
                "SELECT id, title, mbid_recording, mbid_release FROM scrobbles
                  WHERE user_id = ?
                    AND LOWER(TRIM(COALESCE(album_filed_under, artist))) = LOWER(TRIM(?))
                    AND LOWER(TRIM(album)) = LOWER(TRIM(?))"
            )
        };
        sqlx::query_as(&stmt).bind(user_id).bind(artist).bind(album).fetch_all(&mut *conn).await
    }

    /// What Fix IDs would do with `release` for this album: each title, how
    /// often it was played, and the recording it would get. Writes nothing.
    pub async fn plan_album_ids(
        &self,
        user_id: i64,
        artist: &str,
        album: &str,
        release: &ReleaseTracks,
        pairs: &HandPairs,
    ) -> Result<Vec<TrackPlan>, sqlx::Error> {
        let mut conn = self.pool.acquire().await?;
        let rows = self.album_listens(&mut conn, user_id, artist, album, false).await?;
        let mut by_title: Vec<TrackPlan> = Vec::new();
        for (_, title, rec, rel) in rows {
            if let Some(p) = by_title.iter_mut().find(|p| key(&p.title) == key(&title)) {
                p.plays += 1;
                continue;
            }
            let picked = pick(&title, release, pairs);
            by_title.push(TrackPlan {
                recording: picked.map(|(r, _)| r.to_string()),
                paired: picked.is_some_and(|(_, hand)| hand),
                title,
                plays: 1,
                current_recording: rec.filter(|s| !s.trim().is_empty()),
                current_release: rel.filter(|s| !s.trim().is_empty()),
            });
        }
        by_title.sort_by(|a, b| b.plays.cmp(&a.plays).then(a.title.cmp(&b.title)));
        Ok(by_title)
    }

    /// Fix IDs: put `release` on this user's listens of an album. Every
    /// listen whose title is on the release gets its release, release group
    /// and recording, **replacing** what it had (this is a person correcting
    /// it), and goes to the credit pass as `album-matched`; a title that is
    /// not on the release is left exactly as it was, unless a person paired it
    /// with one of the release's tracks by hand (`pairs`, #174). Journaled as
    /// one batch, so a pairing is undone like any Fix IDs.
    /// `only_review`: just the listens a review parked. Returns
    /// `(batch, set, left)`.
    pub async fn set_album_ids(
        &self,
        user_id: i64,
        artist: &str,
        album: &str,
        release: &ReleaseTracks,
        label: &str,
        only_review: bool,
        pairs: &HandPairs,
    ) -> Result<(String, u64, u64), sqlx::Error> {
        let batch = mbid_edits::new_batch();
        let mut tx = crate::db::begin_write(&self.pool).await?;
        let rows = self.album_listens(&mut tx, user_id, artist, album, only_review).await?;
        let (mut set, mut left) = (0u64, 0u64);
        for (id, title, rec, rel) in rows {
            let Some((recording, _)) = pick(&title, release, pairs) else {
                if only_review {
                    // Parked for the review, not on the release picked: a miss.
                    sqlx::query(&crate::sql!(
                        "UPDATE scrobbles SET credit_source = 'album-miss' WHERE id = ?"
                    ))
                    .bind(id)
                    .execute(&mut *tx)
                    .await?;
                }
                left += 1;
                continue;
            };
            let group = release.info.release_group.clone().filter(|g| !g.is_empty());
            if rec.as_deref() == Some(recording) && rel.as_deref() == Some(release.id.as_str()) {
                continue; // already right
            }
            let Some(before) = mbid_edits::snapshot(&mut tx, id).await? else { continue };
            let after = Set {
                mbid_recording: Some(recording.to_string()),
                mbid_release: Some(release.id.clone()),
                mbid_release_group: group.clone(),
                mbid_artist: None,
            };
            mbid_edits::journal(&mut tx, user_id, &batch, label, id, &before, &after).await?;
            // The release group follows the release; the album artist and
            // credits are left to the credit pass, which reads these IDs.
            // Cover art follows the release too: a stale CAA id would show
            // the wrong sleeve until the artwork queue asked again.
            sqlx::query(&crate::sql!(
                "UPDATE scrobbles
                    SET mbid_recording = ?, mbid_release = ?, mbid_release_group = ?,
                        credit_source = 'album-matched',
                        caa_id = CASE WHEN caa_release_mbid = ? THEN caa_id ELSE NULL END,
                        caa_release_mbid = CASE WHEN caa_release_mbid = ? THEN caa_release_mbid ELSE NULL END
                  WHERE id = ? AND user_id = ?"
            ))
            .bind(recording)
            .bind(&release.id)
            .bind(group)
            .bind(&release.id)
            .bind(&release.id)
            .bind(id)
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
            set += 1;
        }
        tx.commit().await?;
        if set > 0 {
            self.apply_release_info(&release.id, &release.info).await?;
        }
        Ok((batch, set, left))
    }

    /// Accept a recording review: this user's listens of that title with no
    /// recording yet get the chosen recording (and its release, where theirs
    /// is blank). Journaled. Returns `(batch, set)`.
    pub async fn set_track_ids(
        &self,
        user_id: i64,
        artist: &str,
        title: &str,
        recording: &str,
        release: Option<&str>,
        label: &str,
    ) -> Result<(String, u64), sqlx::Error> {
        let batch = mbid_edits::new_batch();
        let mut tx = crate::db::begin_write(&self.pool).await?;
        let rows: Vec<(i64, Option<String>)> = sqlx::query_as(&crate::sql!(
            "SELECT id, mbid_release FROM scrobbles
              WHERE user_id = ?
                AND LOWER(TRIM(artist)) = LOWER(TRIM(?)) AND LOWER(TRIM(title)) = LOWER(TRIM(?))
                AND (mbid_recording IS NULL OR TRIM(mbid_recording) = '')"
        ))
        .bind(user_id)
        .bind(artist)
        .bind(title)
        .fetch_all(&mut *tx)
        .await?;
        let mut set = 0u64;
        for (id, rel) in rows {
            let Some(before) = mbid_edits::snapshot(&mut tx, id).await? else { continue };
            let new_release = if blank(&rel) { release.map(str::to_string) } else { None };
            let after = Set {
                mbid_recording: Some(recording.to_string()),
                mbid_release: new_release.clone(),
                ..Default::default()
            };
            mbid_edits::journal(&mut tx, user_id, &batch, label, id, &before, &after).await?;
            sqlx::query(&crate::sql!(
                "UPDATE scrobbles SET mbid_recording = ?, mbid_release = COALESCE(?, mbid_release)
                  WHERE id = ? AND user_id = ?"
            ))
            .bind(recording)
            .bind(new_release)
            .bind(id)
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
            set += 1;
        }
        tx.commit().await?;
        Ok((batch, set))
    }
}
