//! Plays imported without an artist, waiting for one (#187).
//!
//! Apple's export names the song and the album and not who made them. A
//! listen cannot be stored like that, and guessing would file it under
//! somebody else, so the plays of such a song wait here together and become
//! listens the moment MusicBrainz is sure or a person says.

use super::reviews::ReviewCandidate;
use super::*;
use crate::exports::Heard;
use serde::Serialize;
use std::collections::{BTreeMap, HashSet};

/// A song whose artist the export did not say.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct UnnamedSong {
    pub id: i64,
    /// `apple_music`, `youtube_music` or `youtube`.
    pub source: String,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub album: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_secs: Option<i64>,
    /// Plays waiting, not counting skips.
    pub plays: i64,
    pub skips: i64,
    /// First and last of them, Unix seconds.
    pub first: i64,
    pub last: i64,
    /// Who MusicBrainz thinks it could be, likeliest first. Empty before it
    /// has been asked, or when it knows nobody.
    pub candidates: Vec<ReviewCandidate>,
    /// Has MusicBrainz been asked?
    pub asked: bool,
}

#[derive(sqlx::FromRow)]
struct UnnamedRow {
    id: i64,
    source: String,
    title: String,
    album: Option<String>,
    duration_secs: Option<i64>,
    plays: String,
    candidates: String,
    asked_at: Option<i64>,
}

impl UnnamedRow {
    fn song(self) -> (UnnamedSong, Vec<Heard>) {
        let plays: Vec<Heard> = serde_json::from_str(&self.plays).unwrap_or_default();
        let skips = plays.iter().filter(|p| p.skipped).count() as i64;
        let song = UnnamedSong {
            id: self.id,
            source: self.source,
            title: self.title,
            album: self.album,
            duration_secs: self.duration_secs,
            plays: plays.len() as i64 - skips,
            skips,
            first: plays.iter().map(|p| p.at).min().unwrap_or(0),
            last: plays.iter().map(|p| p.at).max().unwrap_or(0),
            candidates: serde_json::from_str(&self.candidates).unwrap_or_default(),
            asked: self.asked_at.is_some(),
        };
        (song, plays)
    }
}

const COLUMNS: &str = "id, source, title, album, duration_secs, plays, candidates, asked_at";

impl Database {
    /// Keep plays nobody is named for, one row a song. Plays already waiting
    /// are not added twice, and a song somebody dismissed stays dismissed.
    /// Returns how many plays are new here.
    pub async fn keep_unnamed(&self, user_id: i64, plays: &[&Heard]) -> Result<usize, sqlx::Error> {
        let mut songs: BTreeMap<(String, String, String), Vec<&Heard>> = BTreeMap::new();
        for p in plays {
            let key = |s: &str| reviews::key(s);
            let album = p.album.as_deref().map(key).unwrap_or_default();
            songs.entry((p.source.clone(), key(&p.title), album)).or_default().push(p);
        }
        let mut added = 0;
        for ((source, title_key, album_key), new) in songs {
            let mut tx = begin_write(&self.pool).await?;
            let held: Option<(i64, String, bool)> = sqlx::query_as(&crate::sql!(
                "SELECT id, plays, dismissed FROM import_unnamed
                  WHERE user_id = ? AND source = ? AND title_key = ? AND album_key = ?"
            ))
            .bind(user_id)
            .bind(&source)
            .bind(&title_key)
            .bind(&album_key)
            .fetch_optional(&mut *tx)
            .await?;
            let (id, mut all, dismissed): (Option<i64>, Vec<Heard>, bool) = match held {
                Some((id, plays, d)) => {
                    (Some(id), serde_json::from_str(&plays).unwrap_or_default(), d)
                }
                None => (None, Vec::new(), false),
            };
            let known: HashSet<String> = all.iter().map(|p| p.key.clone()).collect();
            let fresh: Vec<Heard> =
                new.iter().filter(|p| !known.contains(&p.key)).map(|p| (*p).clone()).collect();
            if fresh.is_empty() {
                continue;
            }
            if !dismissed {
                added += fresh.len();
            }
            all.extend(fresh);
            let json = serde_json::to_string(&all).unwrap_or_else(|_| "[]".into());
            match id {
                Some(id) => {
                    sqlx::query(&crate::sql!("UPDATE import_unnamed SET plays = ? WHERE id = ?"))
                        .bind(json)
                        .bind(id)
                        .execute(&mut *tx)
                        .await?;
                }
                None => {
                    sqlx::query(&crate::sql!(
                        "INSERT INTO import_unnamed
                            (user_id, source, title_key, album_key, title, album, duration_secs,
                             plays, created_at)
                         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)"
                    ))
                    .bind(user_id)
                    .bind(&source)
                    .bind(&title_key)
                    .bind(&album_key)
                    .bind(&new[0].title)
                    .bind(&new[0].album)
                    .bind(new.iter().find_map(|p| p.duration_secs))
                    .bind(json)
                    .bind(Self::now_secs())
                    .execute(&mut *tx)
                    .await?;
                }
            }
            tx.commit().await?;
        }
        Ok(added)
    }

    /// The songs waiting for this user, most played first.
    pub async fn unnamed_songs(&self, user_id: i64) -> Result<Vec<UnnamedSong>, sqlx::Error> {
        let rows: Vec<UnnamedRow> = sqlx::query_as(&crate::sql!(&format!(
            "SELECT {COLUMNS} FROM import_unnamed WHERE user_id = ? AND dismissed = FALSE ORDER BY id"
        )))
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;
        let mut songs: Vec<UnnamedSong> = rows.into_iter().map(|r| r.song().0).collect();
        songs.sort_by_key(|s| (-s.plays, s.id));
        Ok(songs)
    }

    /// One of them, with its plays.
    pub async fn unnamed_song(
        &self,
        user_id: i64,
        id: i64,
    ) -> Result<Option<(UnnamedSong, Vec<Heard>)>, sqlx::Error> {
        let row: Option<UnnamedRow> = sqlx::query_as(&crate::sql!(&format!(
            "SELECT {COLUMNS} FROM import_unnamed WHERE user_id = ? AND id = ? AND dismissed = FALSE"
        )))
        .bind(user_id)
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(UnnamedRow::song))
    }

    /// What MusicBrainz offered when asked.
    pub async fn set_unnamed_candidates(
        &self,
        user_id: i64,
        id: i64,
        candidates: &[ReviewCandidate],
    ) -> Result<(), sqlx::Error> {
        sqlx::query(&crate::sql!(
            "UPDATE import_unnamed SET candidates = ?, asked_at = ? WHERE id = ? AND user_id = ?"
        ))
        .bind(serde_json::to_string(candidates).unwrap_or_else(|_| "[]".into()))
        .bind(Self::now_secs())
        .bind(id)
        .bind(user_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Give a song its artist, or several joined with ";": its plays become
    /// listens. `None` when it is
    /// not there. Returns (listens added, already held).
    pub async fn name_unnamed(
        &self,
        user_id: i64,
        id: i64,
        artist: &str,
    ) -> Result<Option<(usize, usize)>, sqlx::Error> {
        let Some((_, mut plays)) = self.unnamed_song(user_id, id).await? else { return Ok(None) };
        let everyone: Vec<String> =
            artist.split(';').map(|a| a.trim().to_string()).filter(|a| !a.is_empty()).collect();
        let Some(artist) = everyone.first().cloned() else { return Ok(None) };
        for p in &mut plays {
            p.artists.clone_from(&everyone);
        }
        let (mut added, mut held) = (0, 0);
        let mut claimed = HashSet::new();
        // A listen each, then the row: stopped halfway, the ones already in
        // are met by their key the next time.
        for p in &plays {
            let (play, provenance) = p.listen(&artist);
            match self
                .import_listen_in_run(user_id, &play, p.skipped, provenance, &mut claimed)
                .await?
            {
                ImportOutcome::Inserted if !p.skipped => added += 1,
                ImportOutcome::Inserted => {}
                _ => held += 1,
            }
        }
        sqlx::query(&crate::sql!("DELETE FROM import_unnamed WHERE id = ? AND user_id = ?"))
            .bind(id)
            .bind(user_id)
            .execute(&self.pool)
            .await?;
        Ok(Some((added, held)))
    }

    /// Leave a song's plays out for good.
    pub async fn dismiss_unnamed(&self, user_id: i64, id: i64) -> Result<bool, sqlx::Error> {
        let done = sqlx::query(&crate::sql!(
            "UPDATE import_unnamed SET dismissed = TRUE
              WHERE id = ? AND user_id = ? AND dismissed = FALSE"
        ))
        .bind(id)
        .bind(user_id)
        .execute(&self.pool)
        .await?;
        Ok(done.rows_affected() > 0)
    }

    /// Of these keys, the ones already stored as listens from their source.
    pub async fn held_keys(
        &self,
        user_id: i64,
        source: &str,
    ) -> Result<HashSet<String>, sqlx::Error> {
        // EXEMPT from the skip filter: a skip already imported is held too.
        let rows: Vec<(String,)> = sqlx::query_as(&crate::sql!(
            "SELECT source_id FROM scrobbles WHERE user_id = ? AND source_name = ?"
        ))
        .bind(user_id)
        .bind(source)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(|(k,)| k).collect())
    }
}
