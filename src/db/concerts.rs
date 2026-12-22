//! Concerts: who played, what they played, and the listens it became (#178).
//!
//! A concert is one document: its page saves all of it at once. A song keeps
//! its row while its id is sent back, so the listen it became stays linked
//! through any edit. That link is the only one there is; a listen finds its
//! concert through it.

use super::*;
use serde::{Deserialize, Serialize};

/// The source name every concert listen is stored under.
pub const SOURCE: &str = "concert";

#[derive(Debug, Clone, Serialize, sqlx::FromRow, utoipa::ToSchema)]
pub struct ConcertRow {
    pub id: i64,
    #[serde(skip)]
    #[schema(ignore)]
    pub uuid: String,
    /// `show` or `festival`.
    pub kind: String,
    /// The tour or the festival.
    pub title: Option<String>,
    /// The local day, `YYYY-MM-DD`.
    pub date: String,
    /// Local time, `HH:MM`.
    pub doors: Option<String>,
    /// The venue's IANA time zone.
    pub tz: String,
    /// Unix seconds: the doors, else 20:00.
    pub starts_at: i64,
    pub venue: Option<String>,
    pub city: Option<String>,
    /// ISO 3166-1 alpha-2.
    pub country: Option<String>,
    pub setlistfm_url: Option<String>,
    /// The MusicBrainz event it was saved from.
    pub mbid_event: Option<String>,
    /// `going`, `interested` or `missed`. A past concert you were `going` to
    /// is one you saw.
    pub plan: String,
    pub notes: Option<String>,
    #[serde(skip)]
    #[schema(ignore)]
    pub ticket: Option<String>,
    #[serde(skip)]
    #[schema(ignore)]
    pub ticket_file: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ActRow {
    pub concert_id: i64,
    pub position: i64,
    pub name: String,
    pub role: String,
    pub starts: Option<String>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct SongRow {
    pub id: i64,
    pub concert_id: i64,
    pub act: i64,
    pub title: String,
    pub cover_of: Option<String>,
    pub encore: bool,
    pub tape: bool,
    pub scrobble_id: Option<i64>,
    /// When its listen says it was played.
    pub played_at: Option<i64>,
}

/// What a ticket says. Kept as one value: nothing asks a question of a part.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Ticket {
    /// In the currency's smallest unit.
    #[serde(default)]
    #[schema(minimum = 0, maximum = 100000000)]
    pub price_cents: Option<i64>,
    #[serde(default)]
    #[schema(minimum = 0, maximum = 100000000)]
    pub fees_cents: Option<i64>,
    /// ISO 4217.
    #[serde(default)]
    #[schema(pattern = "^[A-Z]{3}$")]
    pub currency: Option<String>,
    /// Who sold it.
    #[serde(default)]
    pub vendor: Option<String>,
    #[serde(default)]
    pub order_ref: Option<String>,
    /// Where you were, e.g. `Floor` or `Row 14, seat 22`.
    #[serde(default)]
    pub seat: Option<String>,
    /// How many it let in.
    #[serde(default)]
    #[schema(minimum = 1, maximum = 99)]
    pub admit: Option<i64>,
    /// `YYYY-MM-DD`, from 1850 to 2199.
    #[serde(default)]
    #[schema(
        format = "date",
        pattern = "^(18[5-9][0-9]|19[0-9]{2}|2[01][0-9]{2})-((0[13578]|1[02])-(0[1-9]|[12][0-9]|3[01])|(0[469]|11)-(0[1-9]|[12][0-9]|30)|02-(0[1-9]|[12][0-9]))$",
        example = "2025-12-12"
    )]
    pub bought_on: Option<String>,
}

/// A concert as its page saves it, already checked.
#[derive(Debug, Clone, Default)]
pub struct ConcertDraft {
    pub kind: String,
    pub title: Option<String>,
    pub date: String,
    pub doors: Option<String>,
    pub tz: String,
    pub starts_at: i64,
    pub venue: Option<String>,
    pub city: Option<String>,
    pub country: Option<String>,
    pub setlistfm_url: Option<String>,
    pub mbid_event: Option<String>,
    pub plan: String,
    pub notes: Option<String>,
    pub ticket: Option<Ticket>,
    pub acts: Vec<ActDraft>,
}

#[derive(Debug, Clone, Default)]
pub struct ActDraft {
    pub name: String,
    pub role: String,
    pub starts: Option<String>,
    pub songs: Vec<SongDraft>,
}

#[derive(Debug, Clone, Default)]
pub struct SongDraft {
    pub id: Option<i64>,
    pub title: String,
    pub cover_of: Option<String>,
    pub encore: bool,
    pub tape: bool,
}

/// A song you have, for matching a setlist against.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct OwnSong {
    pub title: String,
    pub album: Option<String>,
    pub duration: Option<i64>,
    pub mbid_recording: Option<String>,
}

/// The concert a listen comes from, for its row in History.
#[derive(Debug, Clone, Serialize, sqlx::FromRow, utoipa::ToSchema)]
pub struct ListenConcert {
    #[serde(skip)]
    #[schema(ignore)]
    pub scrobble_id: i64,
    pub id: i64,
    pub title: Option<String>,
    pub venue: Option<String>,
    pub city: Option<String>,
}

/// A show an artist played and you saw.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct SeenLive {
    /// The concert's id.
    pub id: i64,
    /// The day at the venue, `YYYY-MM-DD`.
    pub date: String,
    pub title: Option<String>,
    pub venue: Option<String>,
    pub city: Option<String>,
}

const CONCERT: &str = "id, uuid, kind, title, date, doors, tz, starts_at, venue, city, country, \
     setlistfm_url, mbid_event, plan, notes, ticket, ticket_file, created_at, updated_at";

impl Database {
    pub async fn concerts(&self, user_id: i64) -> Result<Vec<ConcertRow>, sqlx::Error> {
        sqlx::query_as(&crate::sql!(&format!(
            "SELECT {CONCERT} FROM concerts WHERE user_id = ? ORDER BY starts_at DESC, id DESC"
        )))
        .bind(user_id)
        .fetch_all(&self.pool)
        .await
    }

    pub async fn concert(&self, user_id: i64, id: i64) -> Result<Option<ConcertRow>, sqlx::Error> {
        sqlx::query_as(&crate::sql!(&format!(
            "SELECT {CONCERT} FROM concerts WHERE user_id = ? AND id = ?"
        )))
        .bind(user_id)
        .bind(id)
        .fetch_optional(&self.pool)
        .await
    }

    /// Who played, for one concert or all of a person's.
    pub async fn concert_acts(
        &self,
        user_id: i64,
        id: Option<i64>,
    ) -> Result<Vec<ActRow>, sqlx::Error> {
        sqlx::query_as(&crate::sql!(
            "SELECT a.concert_id, a.position, a.name, a.role, a.starts
               FROM concert_acts a JOIN concerts c ON c.id = a.concert_id
              WHERE c.user_id = ? AND a.concert_id = COALESCE(?, a.concert_id)
              ORDER BY a.concert_id, a.position"
        ))
        .bind(user_id)
        .bind(id)
        .fetch_all(&self.pool)
        .await
    }

    pub async fn concert_songs(
        &self,
        user_id: i64,
        id: Option<i64>,
    ) -> Result<Vec<SongRow>, sqlx::Error> {
        sqlx::query_as(&crate::sql!(
            "SELECT g.id, g.concert_id, g.act, g.title, g.cover_of, g.encore = 1 AS encore,
                    g.tape = 1 AS tape, g.scrobble_id, s.timestamp AS played_at
               FROM concert_songs g JOIN concerts c ON c.id = g.concert_id
               LEFT JOIN scrobbles s ON s.id = g.scrobble_id AND s.skipped = FALSE
              WHERE c.user_id = ? AND g.concert_id = COALESCE(?, g.concert_id)
              ORDER BY g.concert_id, g.act, g.position"
        ))
        .bind(user_id)
        .bind(id)
        .fetch_all(&self.pool)
        .await
    }

    /// Save a concert whole. `None` for one that is not this person's. Songs
    /// that lost their place come back with the listens they had become.
    pub async fn save_concert(
        &self,
        user_id: i64,
        id: Option<i64>,
        d: &ConcertDraft,
    ) -> Result<Option<(i64, Vec<i64>)>, sqlx::Error> {
        let now = Self::now_secs();
        let ticket = d.ticket.as_ref().and_then(|t| serde_json::to_string(t).ok());
        let mut tx = begin_write(&self.pool).await?;
        let id: i64 = match id {
            Some(id) => {
                let n = sqlx::query(&crate::sql!(
                    "UPDATE concerts SET kind = ?, title = ?, date = ?, doors = ?, tz = ?,
                        starts_at = ?, venue = ?, city = ?, country = ?, setlistfm_url = ?,
                        mbid_event = ?, plan = ?, notes = ?, ticket = ?, updated_at = ?
                      WHERE id = ? AND user_id = ?"
                ))
                .bind(&d.kind)
                .bind(&d.title)
                .bind(&d.date)
                .bind(&d.doors)
                .bind(&d.tz)
                .bind(d.starts_at)
                .bind(&d.venue)
                .bind(&d.city)
                .bind(&d.country)
                .bind(&d.setlistfm_url)
                .bind(&d.mbid_event)
                .bind(&d.plan)
                .bind(&d.notes)
                .bind(&ticket)
                .bind(now)
                .bind(id)
                .bind(user_id)
                .execute(&mut *tx)
                .await?
                .rows_affected();
                if n == 0 {
                    return Ok(None);
                }
                id
            }
            None => {
                sqlx::query_scalar(&crate::sql!(
                    "INSERT INTO concerts (uuid, user_id, kind, title, date, doors, tz, starts_at,
                        venue, city, country, setlistfm_url, mbid_event, plan, notes, ticket,
                        created_at, updated_at)
                     VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) RETURNING id"
                ))
                .bind(new_uuid())
                .bind(user_id)
                .bind(&d.kind)
                .bind(&d.title)
                .bind(&d.date)
                .bind(&d.doors)
                .bind(&d.tz)
                .bind(d.starts_at)
                .bind(&d.venue)
                .bind(&d.city)
                .bind(&d.country)
                .bind(&d.setlistfm_url)
                .bind(&d.mbid_event)
                .bind(&d.plan)
                .bind(&d.notes)
                .bind(&ticket)
                .bind(now)
                .bind(now)
                .fetch_one(&mut *tx)
                .await?
            }
        };

        sqlx::query(&crate::sql!("DELETE FROM concert_acts WHERE concert_id = ?"))
            .bind(id)
            .execute(&mut *tx)
            .await?;
        let had: Vec<(i64, Option<i64>)> = sqlx::query_as(&crate::sql!(
            "SELECT id, scrobble_id FROM concert_songs WHERE concert_id = ?"
        ))
        .bind(id)
        .fetch_all(&mut *tx)
        .await?;
        let mut left: std::collections::HashMap<i64, Option<i64>> = had.into_iter().collect();
        for (a, act) in d.acts.iter().enumerate() {
            sqlx::query(&crate::sql!(
                "INSERT INTO concert_acts (concert_id, position, name, role, starts)
                 VALUES (?, ?, ?, ?, ?)"
            ))
            .bind(id)
            .bind(a as i64)
            .bind(&act.name)
            .bind(&act.role)
            .bind(&act.starts)
            .execute(&mut *tx)
            .await?;
            for (n, song) in act.songs.iter().enumerate() {
                // An id that is not one of this concert's is a new song.
                let kept = song.id.filter(|i| left.remove(i).is_some());
                if let Some(kept) = kept {
                    sqlx::query(&crate::sql!(
                        "UPDATE concert_songs SET act = ?, position = ?, title = ?, cover_of = ?,
                            encore = ?, tape = ? WHERE id = ?"
                    ))
                    .bind(a as i64)
                    .bind(n as i64)
                    .bind(&song.title)
                    .bind(&song.cover_of)
                    .bind(i64::from(song.encore))
                    .bind(i64::from(song.tape))
                    .bind(kept)
                    .execute(&mut *tx)
                    .await?;
                } else {
                    sqlx::query(&crate::sql!(
                        "INSERT INTO concert_songs (act, position, title, cover_of, encore, tape,
                            concert_id) VALUES (?, ?, ?, ?, ?, ?, ?)"
                    ))
                    .bind(a as i64)
                    .bind(n as i64)
                    .bind(&song.title)
                    .bind(&song.cover_of)
                    .bind(i64::from(song.encore))
                    .bind(i64::from(song.tape))
                    .bind(id)
                    .execute(&mut *tx)
                    .await?;
                }
            }
        }
        for gone in left.keys() {
            sqlx::query(&crate::sql!("DELETE FROM concert_songs WHERE id = ?"))
                .bind(gone)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(Some((id, left.into_values().flatten().collect())))
    }

    /// Delete one, leaving its listens. Answers with those and the ticket's
    /// file, for the caller to deal with.
    pub async fn delete_concert(
        &self,
        user_id: i64,
        id: i64,
    ) -> Result<Option<(Vec<i64>, Option<String>)>, sqlx::Error> {
        let Some(row) = self.concert(user_id, id).await? else { return Ok(None) };
        let songs = self.concert_songs(user_id, Some(id)).await?;
        let mut tx = begin_write(&self.pool).await?;
        for sql in [
            "DELETE FROM concert_songs WHERE concert_id = ?",
            "DELETE FROM concert_acts WHERE concert_id = ?",
            "DELETE FROM concerts WHERE id = ?",
        ] {
            sqlx::query(&crate::sql!(sql)).bind(id).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(Some((songs.into_iter().filter_map(|s| s.scrobble_id).collect(), row.ticket_file)))
    }

    pub async fn set_ticket_file(
        &self,
        user_id: i64,
        id: i64,
        file: Option<&str>,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(&crate::sql!(
            "UPDATE concerts SET ticket_file = ?, updated_at = ? WHERE id = ? AND user_id = ?"
        ))
        .bind(file)
        .bind(Self::now_secs())
        .bind(id)
        .bind(user_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Tie a song to the listen it became.
    pub async fn link_concert_song(
        &self,
        concert_id: i64,
        song_id: i64,
        scrobble_id: i64,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(&crate::sql!(
            "UPDATE concert_songs SET scrobble_id = ? WHERE id = ? AND concert_id = ?"
        ))
        .bind(scrobble_id)
        .bind(song_id)
        .bind(concert_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Everything by one artist that you have played from something you have.
    /// A song only ever heard at a concert is not in your library.
    pub async fn own_songs(&self, user_id: i64, artist: &str) -> Result<Vec<OwnSong>, sqlx::Error> {
        sqlx::query_as(&crate::sql!(
            "SELECT s.title, MAX(s.album) AS album, MAX(s.duration) AS duration,
                    MAX(s.mbid_recording) AS mbid_recording
               FROM scrobble_artists sa JOIN scrobbles s ON s.id = sa.scrobble_id
              WHERE sa.artist_key = ? AND s.user_id = ? AND s.skipped = FALSE
                AND s.medium <> 'live'
              GROUP BY s.title ORDER BY COUNT(*) DESC, s.title"
        ))
        .bind(Self::artist_key(artist))
        .bind(user_id)
        .fetch_all(&self.pool)
        .await
    }

    /// Plays of an artist between two moments, concerts left out.
    pub async fn plays_around(
        &self,
        user_id: i64,
        artist: &str,
        from: i64,
        to: i64,
    ) -> Result<Vec<i64>, sqlx::Error> {
        sqlx::query_scalar(&crate::sql!(
            "SELECT s.timestamp FROM scrobble_artists sa JOIN scrobbles s ON s.id = sa.scrobble_id
              WHERE sa.artist_key = ? AND s.user_id = ? AND s.skipped = FALSE
                AND s.medium <> 'live' AND s.timestamp >= ? AND s.timestamp < ?"
        ))
        .bind(Self::artist_key(artist))
        .bind(user_id)
        .bind(from)
        .bind(to)
        .fetch_all(&self.pool)
        .await
    }

    /// The times you saw an artist, latest first.
    pub async fn seen_live(
        &self,
        user_id: i64,
        artist: &str,
    ) -> Result<Vec<SeenLive>, sqlx::Error> {
        let now = Self::now_secs();
        let key = Self::artist_key(artist);
        let mut played = self.concert_acts(user_id, None).await?;
        played.retain(|a| Self::artist_key(&a.name) == key);
        if played.is_empty() {
            return Ok(Vec::new());
        }
        let shows = self.concerts(user_id).await?.into_iter();
        Ok(shows
            .filter(|c| c.plan == "going" && c.starts_at <= now)
            .filter(|c| played.iter().any(|a| a.concert_id == c.id))
            .map(|c| SeenLive {
                id: c.id,
                date: c.date,
                title: c.title,
                venue: c.venue,
                city: c.city,
            })
            .collect())
    }

    /// Which concert each of these listens was heard at.
    pub async fn concerts_of(
        &self,
        user_id: i64,
        listens: &[i64],
    ) -> Result<Vec<ListenConcert>, sqlx::Error> {
        if listens.is_empty() {
            return Ok(Vec::new());
        }
        let marks = vec!["?"; listens.len()].join(", ");
        let sql = format!(
            "SELECT g.scrobble_id, c.id, c.title, c.venue, c.city
               FROM concert_songs g JOIN concerts c ON c.id = g.concert_id
              WHERE c.user_id = ? AND g.scrobble_id IN ({marks})"
        );
        let stmt = crate::sql!(&sql);
        let mut q = sqlx::query_as(&stmt).bind(user_id);
        for id in listens {
            q = q.bind(*id);
        }
        q.fetch_all(&self.pool).await
    }
}
