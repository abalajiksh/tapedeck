//! Histories other services hand over (`crate::exports`): what an upload
//! holds before importing it, the import itself, and the songs whose artist
//! the export never said (`db::unnamed`).

use super::auth::AuthUser;
use super::import::{count, held_part, imported_line, read_upload, update, ImportRegistry, Upload};
use super::models::ErrorResponse;
use super::{AppState, JsonObject};
use crate::db::unnamed::UnnamedSong;
use crate::db::{Database, ImportOutcome};
use crate::exports::{self, Found, Heard};
use crate::musicbrainz::MusicBrainzClient;
use crate::openapi::{BadRequest, NotFound, Unauthorized};
use axum::{
    extract::{Multipart, Path, State},
    http::StatusCode,
    response::{IntoResponse, Json, Response},
    routing::{delete, get, post},
    Router,
};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::Arc;
use utoipa::ToSchema;

fn err(status: StatusCode, msg: impl Into<String>) -> Response {
    (status, Json(ErrorResponse { code: status.as_u16(), error: msg.into() })).into_response()
}

fn server_error(e: impl std::fmt::Display) -> Response {
    tracing::error!("Service exports: {e}");
    err(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error")
}

/// Is this one of the exports read here? Parsing 30,000 rows of HTML is work
/// for a blocking thread.
pub(super) async fn recognise(upload: Upload) -> Result<(Upload, Option<Found>), String> {
    tokio::task::spawn_blocking(move || {
        let zone = upload.timezone.as_deref().and_then(|z| z.parse().ok());
        let mut files = Vec::new();
        for (name, bytes) in &upload.files {
            // Spotify's archive has its own reader, and is large enough not to
            // unpack twice.
            let names = zip_names(bytes);
            if names.is_some_and(|n| crate::spotify::looks_like_export(&n)) {
                return Ok((upload, None));
            }
            files.extend(exports::open(name, bytes)?);
        }
        let found = exports::read(&files, zone);
        Ok((upload, found))
    })
    .await
    .map_err(|e| format!("Could not read the upload: {e}"))?
}

fn zip_names(bytes: &[u8]) -> Option<Vec<String>> {
    let zip = zip::ZipArchive::new(std::io::Cursor::new(bytes)).ok()?;
    Some(zip.file_names().filter_map(|n| n.ok().map(|n| n.into_owned())).collect())
}

/// Import the chosen groups, then ask MusicBrainz about the songs nobody is
/// named for.
pub(super) async fn run(
    reg: &ImportRegistry,
    id: &str,
    db: &Database,
    mb: &MusicBrainzClient,
    uid: i64,
    found: Found,
    include: Option<&[String]>,
) -> Result<(), String> {
    let chosen = found.chosen(include);
    if chosen.is_empty() {
        return Err("Nothing in that export was chosen to import".into());
    }
    let (named, nobody): (Vec<&Heard>, Vec<&Heard>) =
        chosen.into_iter().partition(|p| p.artist.is_some());
    update(reg, id, |j| j.total = Some(named.len() + nobody.len()));
    let (mut skips, mut held) = (0usize, 0usize);
    let mut claimed = HashSet::new();
    for p in named {
        let (play, provenance) = p.listen(p.artist.as_deref().unwrap_or_default());
        let outcome = db
            .import_listen_in_run(uid, &play, p.skipped, provenance, &mut claimed)
            .await
            .map_err(|e| e.to_string())?;
        match outcome {
            ImportOutcome::Inserted if p.skipped => skips += 1,
            ImportOutcome::Duplicate => held += 1,
            _ => {}
        }
        update(reg, id, |j| count(j, outcome, p.skipped));
    }

    // Already a listen from an earlier run, under whoever was named for it.
    let mut keys = HashSet::new();
    for source in nobody.iter().map(|p| p.source.as_str()).collect::<HashSet<_>>() {
        keys.extend(db.held_keys(uid, source).await.map_err(|e| e.to_string())?);
    }
    let all = nobody.len();
    let nobody: Vec<&Heard> = nobody.into_iter().filter(|p| !keys.contains(&p.key)).collect();
    held += all - nobody.len();
    db.keep_unnamed(uid, &nobody).await.map_err(|e| e.to_string())?;
    update(reg, id, |j| j.fetched += all);

    // MusicBrainz answers a busy moment with a 503, so one refusal is not an
    // outage. What was not asked keeps its "Look up".
    let mut refused = 0;
    let waiting: Vec<UnnamedSong> = match nobody.is_empty() {
        true => Vec::new(),
        false => db.unnamed_songs(uid).await.map_err(|e| e.to_string())?,
    };
    let ask: Vec<UnnamedSong> = waiting.into_iter().filter(|s| !s.asked).collect();
    for (i, song) in ask.iter().enumerate() {
        update(reg, id, |j| {
            j.status =
                format!("Looking up who made \"{}\" ({} of {})", song.title, i + 1, ask.len())
        });
        match look_up(db, mb, uid, song).await {
            Ok(Some((added, met))) => {
                held += met;
                update(reg, id, |j| j.imported += added);
            }
            Ok(None) => {}
            Err(Asking::Unreachable(e)) => {
                tracing::warn!("Naming imported songs: {e}");
                refused += 1;
                if refused == 3 {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            }
            Err(Asking::Database(e)) => return Err(e.to_string()),
        }
    }
    let left = match all {
        0 => 0,
        _ => db.unnamed_songs(uid).await.map_err(|e| e.to_string())?.len(),
    };

    let from = if found.format == "apple_music" { " from Apple Music" } else { " from YouTube" };
    update(reg, id, |j| {
        j.state = "done".into();
        let mut parts = vec![imported_line(j.imported, j.enriched, from)];
        if skips > 0 {
            parts.push(format!("{skips} skips recorded"));
        }
        parts.extend(held_part(held));
        if left > 0 {
            parts.push(format!(
                "{left} song{} waiting for an artist",
                if left == 1 { "" } else { "s" }
            ));
        }
        if refused > 0 {
            parts.push("MusicBrainz could not be asked about all of them".into());
        }
        j.status = parts.join(" · ");
    });
    Ok(())
}

enum Asking {
    Unreachable(String),
    Database(sqlx::Error),
}

/// Ask MusicBrainz who made a song. Certain, its plays become listens and the
/// counts come back (added, already held); otherwise the candidates are kept.
async fn look_up(
    db: &Database,
    mb: &MusicBrainzClient,
    uid: i64,
    song: &UnnamedSong,
) -> Result<Option<(usize, usize)>, Asking> {
    let (sure, candidates) = mb
        .who_made(&song.title, song.album.as_deref(), song.duration_secs)
        .await
        .map_err(|e| Asking::Unreachable(e.to_string()))?;
    if let Some(artist) = sure {
        return db.name_unnamed(uid, song.id, &artist).await.map_err(Asking::Database);
    }
    db.set_unnamed_candidates(uid, song.id, &candidates).await.map_err(Asking::Database)?;
    Ok(None)
}

/// What an upload holds, before any of it is imported.
#[derive(Serialize, ToSchema)]
pub struct ExportPreview {
    /// `apple_music`, `google_takeout`, or `other` for the formats that are
    /// imported whole; those have no groups.
    pub format: String,
    pub groups: Vec<ExportGroup>,
    /// Why entries were not read as plays, most first.
    pub left_out: Vec<LeftOut>,
    /// Worth knowing before importing.
    pub notes: Vec<String>,
}

/// Plays to take or leave together.
#[derive(Serialize, ToSchema)]
pub struct ExportGroup {
    /// For `include`.
    pub id: String,
    pub label: String,
    /// Imported unless `include` says otherwise.
    pub included: bool,
    /// Plays that count as listens.
    pub plays: usize,
    pub skips: usize,
    /// Of all of these, already here from an earlier import.
    pub already_held: usize,
    /// Plays of songs the export names no artist for. MusicBrainz is asked;
    /// what it can't settle waits under `/import/unnamed`.
    pub no_artist: usize,
    /// First and last of them, Unix seconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last: Option<i64>,
}

#[derive(Serialize, ToSchema)]
pub struct LeftOut {
    pub why: String,
    pub count: usize,
}

/// See what an export holds.
///
/// Session-only. Takes the same body as `/import/file` and stores nothing.
/// Reads Apple's "Apple Media Services information" copy and Google Takeout's
/// YouTube history (HTML or JSON), zipped or not, in one file or several.
#[utoipa::path(
    post,
    path = "/api/v1/import/file/preview",
    tag = "Import & export",
    request_body(content = super::import::ImportUpload, content_type = "multipart/form-data"),
    responses(
        (status = 200, description = "OK.", body = ExportPreview),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
    )
)]
async fn preview_file(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    mut multipart: Multipart,
) -> Response {
    let upload = match read_upload(&mut multipart).await {
        Ok(u) => u,
        Err(e) => return super::bad_input(e),
    };
    let found = match recognise(upload).await {
        Ok((_, Some(found))) => found,
        Ok((_, None)) => {
            return Json(ExportPreview {
                format: "other".into(),
                groups: Vec::new(),
                left_out: Vec::new(),
                notes: Vec::new(),
            })
            .into_response()
        }
        Err(e) => return super::bad_input(e),
    };
    let mut held = HashSet::new();
    for source in found.plays.iter().map(|p| p.source.as_str()).collect::<HashSet<_>>() {
        match state.db.held_keys(user.user_id, source).await {
            Ok(keys) => held.extend(keys),
            Err(e) => return server_error(e),
        }
    }
    let groups = found
        .groups
        .iter()
        .map(|g| {
            let of: Vec<&Heard> = found.plays.iter().filter(|p| p.group == g.id).collect();
            let skips = of.iter().filter(|p| p.skipped).count();
            ExportGroup {
                id: g.id.into(),
                label: g.label.into(),
                included: g.included,
                plays: of.len() - skips,
                skips,
                already_held: of.iter().filter(|p| held.contains(&p.key)).count(),
                no_artist: of
                    .iter()
                    .filter(|p| p.artist.is_none() && !held.contains(&p.key))
                    .count(),
                first: of.iter().map(|p| p.at).min(),
                last: of.iter().map(|p| p.at).max(),
            }
        })
        .collect();
    let mut left_out: Vec<LeftOut> =
        found.left_out.iter().map(|(why, n)| LeftOut { why: (*why).into(), count: *n }).collect();
    left_out.sort_by_key(|l| std::cmp::Reverse(l.count));
    Json(ExportPreview { format: found.format.into(), groups, left_out, notes: found.notes })
        .into_response()
}

#[derive(Serialize, ToSchema)]
pub struct UnnamedSongs {
    /// Most played first.
    pub songs: Vec<UnnamedSong>,
}

/// Imported songs waiting for an artist.
///
/// Session-only. An Apple export names a song and its album and not who made
/// them. Their plays are not listens yet: they become listens when an artist
/// is given, by MusicBrainz or by you.
#[utoipa::path(
    get,
    path = "/api/v1/import/unnamed",
    tag = "Import & export",
    responses(
        (status = 200, description = "OK.", body = UnnamedSongs),
        (status = 401, response = Unauthorized),
    )
)]
async fn unnamed_songs(State(state): State<Arc<AppState>>, user: AuthUser) -> Response {
    match state.db.unnamed_songs(user.user_id).await {
        Ok(songs) => Json(UnnamedSongs { songs }).into_response(),
        Err(e) => server_error(e),
    }
}

/// Who made it.
#[derive(Deserialize, ToSchema)]
pub struct NameSong {
    /// Several are separated with ";", the main one first.
    #[schema(min_length = 1, max_length = 500, pattern = r"[^;\s]", example = "Adele")]
    pub artist: String,
}

/// What naming a song did.
#[derive(Serialize, ToSchema)]
pub struct SongNamed {
    /// Its artist, or none when MusicBrainz could not settle it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artist: Option<String>,
    /// Listens added.
    pub added: usize,
    /// Plays that were already here.
    pub already_held: usize,
}

/// Say who made a song.
///
/// Session-only. Its plays become listens and it leaves the list.
#[utoipa::path(
    post,
    path = "/api/v1/import/unnamed/{id}/name",
    tag = "Import & export",
    params(("id" = i64, Path)),
    request_body = NameSong,
    responses(
        (status = 200, description = "Named.", body = SongNamed),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 404, response = NotFound),
    )
)]
async fn name_song(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<i64>,
    JsonObject(req): JsonObject<NameSong>,
) -> Response {
    let artist = req.artist.trim();
    if artist.split(';').all(|a| a.trim().is_empty()) || artist.chars().count() > 500 {
        return super::bad_input("Give the artist's name, up to 500 characters");
    }
    match state.db.name_unnamed(user.user_id, id, artist).await {
        Ok(Some((added, already_held))) => {
            Json(SongNamed { artist: Some(artist.into()), added, already_held }).into_response()
        }
        Ok(None) => err(StatusCode::NOT_FOUND, "No such song is waiting"),
        Err(e) => server_error(e),
    }
}

/// Ask MusicBrainz who made a song.
///
/// Session-only. When one artist fits, its plays become listens; otherwise
/// `artist` is missing and the song's `candidates` are refreshed.
#[utoipa::path(
    post,
    path = "/api/v1/import/unnamed/{id}/lookup",
    tag = "Import & export",
    params(("id" = i64, Path)),
    responses(
        (status = 200, description = "Asked.", body = SongNamed),
        (status = 401, response = Unauthorized),
        (status = 404, response = NotFound),
        (status = 502, description = "MusicBrainz could not be asked.", body = ErrorResponse),
    )
)]
async fn look_up_song(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<i64>,
) -> Response {
    let song = match state.db.unnamed_song(user.user_id, id).await {
        Ok(Some((song, _))) => song,
        Ok(None) => return err(StatusCode::NOT_FOUND, "No such song is waiting"),
        Err(e) => return server_error(e),
    };
    let (sure, candidates) = match state
        .mb_client
        .who_made(&song.title, song.album.as_deref(), song.duration_secs)
        .await
    {
        Ok(found) => found,
        Err(e) => {
            return err(StatusCode::BAD_GATEWAY, format!("MusicBrainz could not be asked: {e}"))
        }
    };
    let Some(artist) = sure else {
        return match state.db.set_unnamed_candidates(user.user_id, id, &candidates).await {
            Ok(()) => Json(SongNamed { artist: None, added: 0, already_held: 0 }).into_response(),
            Err(e) => server_error(e),
        };
    };
    match state.db.name_unnamed(user.user_id, id, &artist).await {
        Ok(Some((added, already_held))) => {
            Json(SongNamed { artist: Some(artist), added, already_held }).into_response()
        }
        Ok(None) => err(StatusCode::NOT_FOUND, "No such song is waiting"),
        Err(e) => server_error(e),
    }
}

/// Leave a song out.
///
/// Session-only. Its plays are never imported, by a later import of the same
/// export either.
#[utoipa::path(
    delete,
    path = "/api/v1/import/unnamed/{id}",
    tag = "Import & export",
    params(("id" = i64, Path)),
    responses(
        (status = 204, description = "Left out."),
        (status = 401, response = Unauthorized),
        (status = 404, response = NotFound),
    )
)]
async fn dismiss_song(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<i64>,
) -> Response {
    match state.db.dismiss_unnamed(user.user_id, id).await {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => err(StatusCode::NOT_FOUND, "No such song is waiting"),
        Err(e) => server_error(e),
    }
}

#[derive(utoipa::OpenApi)]
#[openapi(paths(preview_file, unnamed_songs, name_song, look_up_song, dismiss_song))]
pub struct Api;

pub fn create_exports_router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/v1/import/file/preview", post(preview_file))
        .route("/api/v1/import/unnamed", get(unnamed_songs))
        .route("/api/v1/import/unnamed/:id/name", post(name_song))
        .route("/api/v1/import/unnamed/:id/lookup", post(look_up_song))
        .route("/api/v1/import/unnamed/:id", delete(dismiss_song))
}

#[cfg(all(test, not(feature = "postgres")))]
mod tests {
    use super::*;

    fn heard(key: &str, title: &str, at: i64, skipped: bool) -> Heard {
        Heard {
            group: "plays".into(),
            title: title.into(),
            album: Some("Album".into()),
            at,
            duration_secs: Some(200),
            heard_ms: Some(if skipped { 1000 } else { 200_000 }),
            skipped,
            key: key.into(),
            source: exports::apple::SOURCE.into(),
            client: "Apple Music (Windows)".into(),
            ..Default::default()
        }
    }

    async fn db() -> (Database, i64) {
        let n = rand::random::<u64>();
        let path = std::env::temp_dir().join(format!("td-exports-{n:x}.db"));
        let url = format!("sqlite:{}?mode=rwc", path.display());
        let db = Database::new(&url, Arc::new(crate::crypto::SecretBox::test_key())).await.unwrap();
        let uid = db.create_user("ash", None, "x", "user").await.unwrap();
        (db, uid)
    }

    #[tokio::test]
    async fn plays_nobody_is_named_for_wait_and_become_listens_when_somebody_is() {
        let (db, uid) = db().await;
        let plays = [
            heard("apple-1", "Flowers", 1_751_203_356, false),
            heard("apple-2", "Flowers", 1_751_203_570, false),
            heard("apple-3", "flowers", 1_751_204_000, true),
        ];
        let all: Vec<&Heard> = plays.iter().collect();
        assert_eq!(db.keep_unnamed(uid, &all).await.unwrap(), 3);
        assert_eq!(db.keep_unnamed(uid, &all).await.unwrap(), 0, "not twice");
        let songs = db.unnamed_songs(uid).await.unwrap();
        assert_eq!((songs.len(), songs[0].plays, songs[0].skips), (1, 2, 1));
        let id = songs[0].id;
        assert!(db.name_unnamed(uid + 1, id, "X").await.unwrap().is_none(), "somebody else's");
        let done = db.name_unnamed(uid, id, "Miley Cyrus; Somebody").await.unwrap();
        assert_eq!(done, Some((2, 0)), "back to back plays are two listens");
        assert!(db.unnamed_songs(uid).await.unwrap().is_empty());
        assert_eq!(db.held_keys(uid, "apple_music").await.unwrap().len(), 3);
    }

    #[tokio::test]
    async fn a_song_left_out_stays_out() {
        let (db, uid) = db().await;
        let first = heard("apple-1", "Flowers", 1_751_203_356, false);
        db.keep_unnamed(uid, &[&first]).await.unwrap();
        let id = db.unnamed_songs(uid).await.unwrap()[0].id;
        assert!(!db.dismiss_unnamed(uid + 1, id).await.unwrap());
        assert!(db.dismiss_unnamed(uid, id).await.unwrap());
        let more = heard("apple-9", "Flowers", 1_751_300_000, false);
        assert_eq!(db.keep_unnamed(uid, &[&first, &more]).await.unwrap(), 0);
        assert!(db.unnamed_songs(uid).await.unwrap().is_empty());
    }

    /// The whole job against a MusicBrainz that answers with a real search:
    /// it names the song only one artist fits and offers the others.
    #[tokio::test]
    async fn an_import_asks_who_made_what_it_was_not_told() {
        let app = Router::new().route(
            "/recording",
            get(|| async { include_str!("../fixtures/mb_search_flowers.json") }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let config = crate::musicbrainz::MusicBrainzConfig {
            api_base_url: format!("http://{addr}"),
            user_agent: "tapedeck-tests/0 ( http://127.0.0.1/ )".into(),
            rate_limit_per_second: 100,
            ..Default::default()
        };
        let cache = sqlx::SqlitePool::connect("sqlite::memory:").await.unwrap();
        let mb = MusicBrainzClient::new(config, cache).await.unwrap();

        let (db, uid) = db().await;
        let on = |key: &str, album: &str, at: i64| Heard {
            album: Some(album.into()),
            ..heard(key, "Flowers", at, false)
        };
        let found = || Found {
            format: "apple_music",
            groups: vec![exports::Group { id: "plays", label: "Songs", included: true }],
            plays: vec![
                on("apple-1", "Endless Summer Vacation", 1_751_203_356),
                on("apple-2", "Some Party Mix", 1_751_204_000),
            ],
            ..Default::default()
        };
        let reg = ImportRegistry::default();
        let id = super::super::import::start(&reg, &db, "file", uid).await;
        run(&reg, &id, &db, &mb, uid, found(), None).await.unwrap();
        let status = reg.lock().unwrap()[&id].status.clone();
        assert_eq!(status, "Imported 1 new listen from Apple Music · 1 song waiting for an artist");
        let songs = db.unnamed_songs(uid).await.unwrap();
        assert_eq!(songs[0].album.as_deref(), Some("Some Party Mix"));
        assert_eq!(songs[0].candidates[0].artist, "Miley Cyrus");
        assert!(songs[0].asked);

        // Again: nothing new, and nobody is asked twice.
        run(&reg, &id, &db, &mb, uid, found(), None).await.unwrap();
        assert_eq!(db.held_keys(uid, "apple_music").await.unwrap().len(), 1);
        assert_eq!(db.unnamed_songs(uid).await.unwrap()[0].plays, 1);
    }
}
