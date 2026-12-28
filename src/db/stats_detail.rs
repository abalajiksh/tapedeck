//! What the Statistics page adds in v0.140.0 (#173): the same headline counts
//! for the period just before, the longest and shortest track, artists rising
//! and falling, genres with their artist counts, and the listens behind one
//! top artist, album or genre.
//!
//! Every window here is `[from, to)` over `timestamp`, either bound open.
//! Paired counts share a population: the current and previous totals come
//! from one function with one definition, so a percentage change compares
//! like with like (and with what the page's own cards count). Skips are never
//! counted.

use super::*;

/// An artist needs this many plays in one of the two periods to be called
/// rising or falling: otherwise one listen becoming three reads as +200%.
pub const TREND_FLOOR: i64 = 5;
/// Rising and falling list at most this many each.
const TREND_ROWS: usize = 10;
/// The shortest track leaves out anything under this: a scrobble needs 30 s
/// (Last.fm's and ListenBrainz's own rule), and below it are jingles and
/// broken lengths rather than tracks.
pub const SHORTEST_FLOOR_SECS: i64 = 30;

/// The headline counts for one window, defined as the page's cards define
/// them.
#[derive(Debug, Default, Clone, PartialEq, serde::Serialize, utoipa::ToSchema)]
pub struct WindowTotals {
    pub plays: i64,
    /// Summed over listens with a known length, one decimal place.
    pub hours: f64,
    pub artists: i64,
    pub albums: i64,
    pub tracks: i64,
}

/// One track by its length.
#[derive(Debug, Clone, serde::Serialize, utoipa::ToSchema)]
pub struct TrackLength {
    pub title: String,
    pub artist: String,
    pub artist_credit: Option<String>,
    pub album: Option<String>,
    /// Who the album is filed under, for opening it.
    pub album_artist: Option<String>,
    pub seconds: i64,
}

/// An artist's plays in the period and in the one before.
#[derive(Debug, Clone, PartialEq, serde::Serialize, utoipa::ToSchema)]
pub struct ArtistTrend {
    pub name: String,
    pub current: i64,
    pub previous: i64,
    /// Whole percent against `previous`; absent when there was nothing
    /// before (new in this period).
    pub change_pct: Option<i64>,
}

/// A genre with how many artists it covers.
#[derive(Debug, Clone, serde::Serialize, utoipa::ToSchema)]
pub struct GenreDetail {
    pub name: String,
    /// Listens carrying the tag. One listen carries several tags.
    pub mentions: i64,
    /// A whole percentage of all tag mentions in the window, **not of
    /// listens**.
    pub pct: i64,
    /// Distinct credited artists on listens carrying the tag.
    pub artists: i64,
}

/// A name and its plays.
#[derive(Debug, Clone, serde::Serialize, utoipa::ToSchema, sqlx::FromRow)]
pub struct NamedPlays {
    pub name: String,
    pub plays: i64,
}

/// One track played in the window.
#[derive(Debug, Clone, serde::Serialize, utoipa::ToSchema, sqlx::FromRow)]
#[schema(as = StatsPeriodTrack)]
pub struct PeriodTrack {
    pub title: String,
    pub artist: String,
    pub artist_credit: Option<String>,
    pub album: Option<String>,
    pub album_artist: Option<String>,
    pub plays: i64,
    /// Unix seconds.
    pub last_played: i64,
}

type LengthRow = (String, String, Option<String>, Option<String>, Option<String>, i64);

fn hours(secs: Option<i64>) -> f64 {
    (secs.unwrap_or(0) as f64 / 3600.0 * 10.0).round() / 10.0
}

/// Rising and falling, from `(name, current, previous)` per artist.
pub fn trends(rows: Vec<(String, i64, i64)>) -> (Vec<ArtistTrend>, Vec<ArtistTrend>) {
    let mut rising = Vec::new();
    let mut falling = Vec::new();
    for (name, current, previous) in rows {
        if current.max(previous) < TREND_FLOOR || current == previous {
            continue;
        }
        let change_pct = (previous > 0)
            .then(|| ((current - previous) as f64 / previous as f64 * 100.0).round() as i64);
        let t = ArtistTrend { name, current, previous, change_pct };
        if current > previous {
            rising.push(t);
        } else {
            falling.push(t);
        }
    }
    let by = |d: fn(&ArtistTrend) -> i64| {
        move |a: &ArtistTrend, b: &ArtistTrend| d(b).cmp(&d(a)).then_with(|| a.name.cmp(&b.name))
    };
    rising.sort_by(by(|t| t.current - t.previous));
    falling.sort_by(by(|t| t.previous - t.current));
    rising.truncate(TREND_ROWS);
    falling.truncate(TREND_ROWS);
    (rising, falling)
}

impl Database {
    /// The headline counts for `[from, to)`. The same definitions as
    /// `get_ranged_stats`' cards, so a change against them is like for like.
    pub async fn window_totals(
        &self,
        user_id: i64,
        from: Option<i64>,
        to: Option<i64>,
        src: &ChartSource,
    ) -> Result<WindowTotals, sqlx::Error> {
        let row: (i64, Option<i64>, i64, i64, i64) = sqlx::query_as(&crate::sql!(
            "SELECT COUNT(*),
                    CAST(SUM(duration) AS BIGINT),
                    COUNT(DISTINCT artist),
                    COUNT(DISTINCT CASE WHEN album IS NOT NULL THEN album END),
                    COUNT(DISTINCT title || '|' || artist)
               FROM scrobbles
              WHERE user_id = ? AND skipped = FALSE
                AND (? IS NULL OR timestamp >= ?)
                AND (? IS NULL OR COALESCE(music_service_name, music_service) = ?)
                AND (? IS NULL OR media_player = ?)
                AND COALESCE(?, medium) = medium AND COALESCE(?, '') <> medium AND (? IS NULL OR timestamp < ?)"
        ))
        .bind(user_id)
        .bind(from)
        .bind(from)
        .bind(&src.music_service)
        .bind(&src.music_service)
        .bind(&src.media_player)
        .bind(&src.media_player)
        .bind(&src.medium)
        .bind(&src.without_medium)
        .bind(to)
        .bind(to)
        .fetch_one(&self.pool)
        .await?;
        Ok(WindowTotals {
            plays: row.0,
            hours: hours(row.1),
            artists: row.2,
            albums: row.3,
            tracks: row.4,
        })
    }

    /// When every counted listen in the scope happened, oldest first.
    pub async fn listen_stamps(
        &self,
        user_id: i64,
        src: &ChartSource,
    ) -> Result<Vec<i64>, sqlx::Error> {
        sqlx::query_scalar(&crate::sql!(
            "SELECT timestamp FROM scrobbles
              WHERE user_id = ? AND skipped = FALSE
                AND (? IS NULL OR COALESCE(music_service_name, music_service) = ?)
                AND (? IS NULL OR media_player = ?)
                AND COALESCE(?, medium) = medium AND COALESCE(?, '') <> medium
              ORDER BY timestamp, id"
        ))
        .bind(user_id)
        .bind(&src.music_service)
        .bind(&src.music_service)
        .bind(&src.media_player)
        .bind(&src.media_player)
        .bind(&src.medium)
        .bind(&src.without_medium)
        .fetch_all(&self.pool)
        .await
    }

    /// `(plays, repeats)` since `from`: repeats are the plays of a track heard
    /// before, at any time and through anything. Both from one pass, so they
    /// share a population.
    pub async fn repeats(
        &self,
        user_id: i64,
        from: Option<i64>,
        src: &ChartSource,
    ) -> Result<(i64, i64), sqlx::Error> {
        sqlx::query_as(&crate::sql!(
            "SELECT COUNT(*), CAST(COALESCE(SUM(CASE WHEN nth > 1 THEN 1 ELSE 0 END), 0) AS BIGINT)
               FROM (SELECT timestamp, medium, media_player,
                            COALESCE(music_service_name, music_service) AS service,
                            ROW_NUMBER() OVER (PARTITION BY LOWER(TRIM(title)), LOWER(TRIM(artist))
                                               ORDER BY timestamp, id) AS nth
                       FROM scrobbles WHERE user_id = ? AND skipped = FALSE) h
              WHERE (? IS NULL OR timestamp >= ?)
                AND (? IS NULL OR service = ?)
                AND (? IS NULL OR media_player = ?)
                AND COALESCE(?, medium) = medium AND COALESCE(?, '') <> medium"
        ))
        .bind(user_id)
        .bind(from)
        .bind(from)
        .bind(&src.music_service)
        .bind(&src.music_service)
        .bind(&src.media_player)
        .bind(&src.media_player)
        .bind(&src.medium)
        .bind(&src.without_medium)
        .fetch_one(&self.pool)
        .await
    }

    /// `(timestamp, folded title)` of every listen of one album.
    pub async fn album_plays(
        &self,
        user_id: i64,
        artist: &str,
        album: &str,
    ) -> Result<Vec<(i64, String)>, sqlx::Error> {
        sqlx::query_as(&crate::sql!(
            "SELECT timestamp, LOWER(TRIM(title)) FROM scrobbles
              WHERE user_id = ? AND skipped = FALSE
                AND LOWER(TRIM(COALESCE(album_filed_under, artist))) = LOWER(TRIM(?))
                AND LOWER(TRIM(album)) = LOWER(TRIM(?))"
        ))
        .bind(user_id)
        .bind(artist)
        .bind(album)
        .fetch_all(&self.pool)
        .await
    }

    /// The same for one artist, over every listen crediting them.
    pub async fn artist_listens(
        &self,
        user_id: i64,
        artist: &str,
    ) -> Result<Vec<(i64, String)>, sqlx::Error> {
        sqlx::query_as(&crate::sql!(&format!(
            "SELECT timestamp, LOWER(TRIM(title)) FROM scrobbles s
              WHERE user_id = ? AND skipped = FALSE AND {CREDITS_ARTIST}"
        )))
        .bind(user_id)
        .bind(Database::artist_key(artist))
        .fetch_all(&self.pool)
        .await
    }

    /// The longest track played in the window, and the shortest of at least
    /// [`SHORTEST_FLOOR_SECS`]. By the track's length, not how long it played.
    pub async fn track_lengths(
        &self,
        user_id: i64,
        from: Option<i64>,
        src: &ChartSource,
    ) -> Result<(Option<TrackLength>, Option<TrackLength>), sqlx::Error> {
        let mut out = Vec::new();
        for order in ["DESC", "ASC"] {
            let row: Option<LengthRow> = sqlx::query_as(&crate::sql!(&format!(
                "SELECT title, artist, artist_credit, album,
                        COALESCE(album_filed_under, artist), CAST(duration AS BIGINT)
                   FROM scrobbles
                  WHERE user_id = ? AND skipped = FALSE AND (? IS NULL OR timestamp >= ?)
                AND (? IS NULL OR COALESCE(music_service_name, music_service) = ?)
                AND (? IS NULL OR media_player = ?)
                AND COALESCE(?, medium) = medium AND COALESCE(?, '') <> medium
                    AND duration >= ?
                  ORDER BY duration {order}, timestamp DESC, id DESC LIMIT 1"
            )))
            .bind(user_id)
            .bind(from)
            .bind(from)
            .bind(&src.music_service)
            .bind(&src.music_service)
            .bind(&src.media_player)
            .bind(&src.media_player)
            .bind(&src.medium)
            .bind(&src.without_medium)
            .bind(SHORTEST_FLOOR_SECS)
            .fetch_optional(&self.pool)
            .await?;
            out.push(row.map(|(title, artist, artist_credit, album, album_artist, seconds)| {
                TrackLength { title, artist, artist_credit, album, album_artist, seconds }
            }));
        }
        let shortest = out.pop().flatten();
        let longest = out.pop().flatten();
        Ok((longest, shortest))
    }

    /// Artists rising and falling: plays since `since` against plays in
    /// `[before, since)`, over everyone credited (as the top artists are).
    pub async fn artist_trends(
        &self,
        user_id: i64,
        before: i64,
        since: i64,
        src: &ChartSource,
    ) -> Result<(Vec<ArtistTrend>, Vec<ArtistTrend>), sqlx::Error> {
        let rows: Vec<(String, i64, i64)> = sqlx::query_as(&crate::sql!(
            "SELECT MAX(sa.name),
                    CAST(SUM(CASE WHEN s.timestamp >= ? THEN 1 ELSE 0 END) AS BIGINT),
                    CAST(SUM(CASE WHEN s.timestamp < ? THEN 1 ELSE 0 END) AS BIGINT)
               FROM scrobble_artists sa JOIN scrobbles s ON s.id = sa.scrobble_id
              WHERE s.user_id = ? AND s.skipped = FALSE AND s.timestamp >= ?
                AND (? IS NULL OR COALESCE(s.music_service_name, s.music_service) = ?)
                AND (? IS NULL OR s.media_player = ?)
                AND COALESCE(?, s.medium) = s.medium AND COALESCE(?, '') <> s.medium
              GROUP BY sa.artist_key
             HAVING COUNT(*) >= ?"
        ))
        .bind(since)
        .bind(since)
        .bind(user_id)
        .bind(before)
        .bind(&src.music_service)
        .bind(&src.music_service)
        .bind(&src.media_player)
        .bind(&src.media_player)
        .bind(&src.medium)
        .bind(&src.without_medium)
        .bind(TREND_FLOOR)
        .fetch_all(&self.pool)
        .await?;
        Ok(trends(rows))
    }

    /// Genres in the window with how many artists each covers, most
    /// mentioned first.
    pub async fn genre_details(
        &self,
        user_id: i64,
        from: Option<i64>,
        limit: i64,
        src: &ChartSource,
    ) -> Result<Vec<GenreDetail>, sqlx::Error> {
        let mentions: Vec<(String, i64)> = sqlx::query_as(&crate::sql!(
            "SELECT MAX(g.value) AS name, COUNT(*) AS c
               FROM scrobbles s, json_each(s.genres) g
              WHERE s.user_id = ? AND s.skipped = FALSE
                AND (? IS NULL OR s.timestamp >= ?)
                AND (? IS NULL OR COALESCE(s.music_service_name, s.music_service) = ?)
                AND (? IS NULL OR s.media_player = ?)
                AND COALESCE(?, s.medium) = s.medium AND COALESCE(?, '') <> s.medium AND s.genres IS NOT NULL
              GROUP BY LOWER(g.value) ORDER BY c DESC, LOWER(g.value)"
        ))
        .bind(user_id)
        .bind(from)
        .bind(from)
        .bind(&src.music_service)
        .bind(&src.music_service)
        .bind(&src.media_player)
        .bind(&src.media_player)
        .bind(&src.medium)
        .bind(&src.without_medium)
        .fetch_all(&self.pool)
        .await?;
        let total: i64 = mentions.iter().map(|(_, c)| c).sum();
        // A second pass, not a join in the first: joining the credits would
        // count a listen with two artists twice towards the mentions.
        let artists: Vec<(String, i64)> = sqlx::query_as(&crate::sql!(
            "SELECT LOWER(g.value) AS k, COUNT(DISTINCT sa.artist_key) AS n
               FROM scrobbles s JOIN scrobble_artists sa ON sa.scrobble_id = s.id,
                    json_each(s.genres) g
              WHERE s.user_id = ? AND s.skipped = FALSE
                AND (? IS NULL OR s.timestamp >= ?)
                AND (? IS NULL OR COALESCE(s.music_service_name, s.music_service) = ?)
                AND (? IS NULL OR s.media_player = ?)
                AND COALESCE(?, s.medium) = s.medium AND COALESCE(?, '') <> s.medium AND s.genres IS NOT NULL
              GROUP BY LOWER(g.value)"
        ))
        .bind(user_id)
        .bind(from)
        .bind(from)
        .bind(&src.music_service)
        .bind(&src.music_service)
        .bind(&src.media_player)
        .bind(&src.media_player)
        .bind(&src.medium)
        .bind(&src.without_medium)
        .fetch_all(&self.pool)
        .await?;
        let artists: std::collections::HashMap<String, i64> = artists.into_iter().collect();
        Ok(mentions
            .into_iter()
            .take(limit.max(0) as usize)
            .map(|(name, c)| GenreDetail {
                artists: artists.get(&name.to_lowercase()).copied().unwrap_or(0),
                pct: if total > 0 { (c as f64 / total as f64 * 100.0).round() as i64 } else { 0 },
                mentions: c,
                name,
            })
            .collect())
    }

    /// The artists on listens carrying one genre in the window, by plays.
    pub async fn genre_artists(
        &self,
        user_id: i64,
        genre: &str,
        from: Option<i64>,
        src: &ChartSource,
    ) -> Result<Vec<NamedPlays>, sqlx::Error> {
        sqlx::query_as(&crate::sql!(
            "SELECT MAX(sa.name) AS name, COUNT(*) AS plays
               FROM scrobbles s JOIN scrobble_artists sa ON sa.scrobble_id = s.id,
                    json_each(s.genres) g
              WHERE s.user_id = ? AND s.skipped = FALSE
                AND (? IS NULL OR s.timestamp >= ?)
                AND (? IS NULL OR COALESCE(s.music_service_name, s.music_service) = ?)
                AND (? IS NULL OR s.media_player = ?)
                AND COALESCE(?, s.medium) = s.medium AND COALESCE(?, '') <> s.medium AND s.genres IS NOT NULL
                AND LOWER(g.value) = LOWER(?)
              GROUP BY sa.artist_key ORDER BY plays DESC, sa.artist_key LIMIT 200"
        ))
        .bind(user_id)
        .bind(from)
        .bind(from)
        .bind(&src.music_service)
        .bind(&src.music_service)
        .bind(&src.media_player)
        .bind(&src.media_player)
        .bind(&src.medium)
        .bind(&src.without_medium)
        .bind(genre.trim())
        .fetch_all(&self.pool)
        .await
    }

    /// The tracks credited to one artist (any of its names) played in the
    /// window, most played first. Over the credits, as Top Artists counts.
    pub async fn artist_period_tracks(
        &self,
        user_id: i64,
        artist: &str,
        from: Option<i64>,
        src: &ChartSource,
    ) -> Result<Vec<PeriodTrack>, sqlx::Error> {
        let key = self.counted_artist_key(user_id, artist).await?;
        sqlx::query_as(&crate::sql!(
            "SELECT MAX(s.title) AS title, MAX(s.artist) AS artist,
                    MAX(s.artist_credit) AS artist_credit, MAX(s.album) AS album,
                    MAX(COALESCE(s.album_filed_under, s.artist)) AS album_artist,
                    COUNT(*) AS plays, MAX(s.timestamp) AS last_played
               FROM scrobbles s JOIN scrobble_artists sa ON sa.scrobble_id = s.id
              WHERE s.user_id = ? AND s.skipped = FALSE AND (? IS NULL OR s.timestamp >= ?)
                AND (? IS NULL OR COALESCE(s.music_service_name, s.music_service) = ?)
                AND (? IS NULL OR s.media_player = ?)
                AND COALESCE(?, s.medium) = s.medium AND COALESCE(?, '') <> s.medium
                AND sa.artist_key = ?
              GROUP BY LOWER(TRIM(s.title)), LOWER(TRIM(s.artist))
              ORDER BY plays DESC, MAX(s.timestamp) DESC, LOWER(TRIM(s.title)), LOWER(TRIM(s.artist)) LIMIT 200"
        ))
        .bind(user_id)
        .bind(from)
        .bind(from)
        .bind(&src.music_service)
        .bind(&src.music_service)
        .bind(&src.media_player)
        .bind(&src.media_player)
        .bind(&src.medium)
        .bind(&src.without_medium)
        .bind(&key)
        .fetch_all(&self.pool)
        .await
    }

    /// The tracks of one album (as Top Albums groups it: the name and who it
    /// is filed under) played in the window, most played first.
    pub async fn album_period_tracks(
        &self,
        user_id: i64,
        album: &str,
        album_artist: &str,
        from: Option<i64>,
        src: &ChartSource,
    ) -> Result<Vec<PeriodTrack>, sqlx::Error> {
        sqlx::query_as(&crate::sql!(
            "SELECT MAX(title) AS title, MAX(artist) AS artist,
                    MAX(artist_credit) AS artist_credit, MAX(album) AS album,
                    MAX(COALESCE(album_filed_under, artist)) AS album_artist,
                    COUNT(*) AS plays, MAX(timestamp) AS last_played
               FROM scrobbles
              WHERE user_id = ? AND skipped = FALSE AND (? IS NULL OR timestamp >= ?)
                AND (? IS NULL OR COALESCE(music_service_name, music_service) = ?)
                AND (? IS NULL OR media_player = ?)
                AND COALESCE(?, medium) = medium AND COALESCE(?, '') <> medium
                AND LOWER(TRIM(album)) = LOWER(TRIM(?))
                AND LOWER(TRIM(COALESCE(album_filed_under, artist))) = LOWER(TRIM(?))
              GROUP BY LOWER(TRIM(title)), LOWER(TRIM(artist))
              ORDER BY plays DESC, MAX(timestamp) DESC, LOWER(TRIM(title)), LOWER(TRIM(artist)) LIMIT 200"
        ))
        .bind(user_id)
        .bind(from)
        .bind(from)
        .bind(&src.music_service)
        .bind(&src.music_service)
        .bind(&src.media_player)
        .bind(&src.media_player)
        .bind(&src.medium)
        .bind(&src.without_medium)
        .bind(album)
        .bind(album_artist)
        .fetch_all(&self.pool)
        .await
    }
}

/// One case for both backends: `db::tests` runs it on SQLite, `pg_live` on
/// Postgres.
#[cfg(test)]
pub(crate) async fn repeats_and_plays_case(db: &Database, uid: i64) {
    let t0 = 1_760_000_000i64;
    let day = 86_400;
    // (title, artist, album, days in, skipped)
    let listens = [
        ("Svefn", "Ágúst", "Ágætis", 0, false),
        ("SVEFN", "Ágúst", "Ágætis", 3, false),
        ("Olsen", "Ágúst", "Ágætis", 3, false),
        ("Olsen", "Ágúst", "Ágætis", 5, true),
        ("Svefn", "Someone", "Other", 6, false),
        ("Olsen", "Ágúst", "Ágætis", 20, false),
    ];
    for (i, (title, artist, album, d, skipped)) in listens.into_iter().enumerate() {
        let ts = t0 + d * day + i as i64 * 3_600;
        let mut p =
            Play::new(title.into(), artist.into(), ts as u64, format!("rhythm-{i}"), "test".into());
        p.album = Some(album.into());
        let how = ListenDisposition { skipped, ..ListenDisposition::LIVE };
        db.save_scrobble(uid, &p, None, None, None, None, None, None, None, how).await.unwrap();
    }
    let any = ChartSource::default();
    assert_eq!(db.repeats(uid, None, &any).await.unwrap(), (5, 2));
    // The first plays are outside the window, and still make these repeats.
    assert_eq!(db.repeats(uid, Some(t0 + 10 * day), &any).await.unwrap(), (1, 1));
    assert_eq!(db.repeats(uid, Some(t0 + 90 * day), &any).await.unwrap(), (0, 0));
    assert_eq!(db.repeats(uid + 1, None, &any).await.unwrap(), (0, 0));
    assert_eq!(db.listen_stamps(uid, &any).await.unwrap().len(), 5);
    assert_eq!(db.album_plays(uid, "Ágúst", "Ágætis").await.unwrap().len(), 4);
    let by = db.artist_listens(uid, " Ágúst").await.unwrap();
    let titles: std::collections::HashSet<_> = by.iter().map(|r| r.1.as_str()).collect();
    assert_eq!((by.len(), titles.len()), (4, 2));
}
