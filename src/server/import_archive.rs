//! `POST /api/v1/import/archive`: a history a client has already read, as one
//! compressed file (`crate::exports::archive`).
//!
//! The one import a token can start. `/import/file` is a page a person is
//! looking at; this is a desktop app that was paired once and holds no
//! password.

use super::auth::WriteAuth;
use super::import::{
    count, held_part, import_feedback, import_log, import_one, import_spotify, imported_line,
    listen_to_play, persist_job, start, update, ImportRegistry, ImportStarted, ImportedListen,
};
use super::{exports as service_exports, AppState};
use crate::db::{Database, ImportOutcome};
use crate::exports::archive::{self, Kind, Manifest};
use crate::musicbrainz::MusicBrainzClient;
use crate::openapi::{BadRequest, Forbidden, Unauthorized};
use crate::rockbox::{LogTimezone, ParsedLog};
use crate::spotify;
use axum::{
    body::Bytes,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Json, Response},
    routing::post,
    Router,
};
use std::collections::HashSet;
use std::sync::Arc;
use tokio::sync::mpsc;

/// Import an archive packed by a client.
///
/// For a client that reads a service's export on the person's own computer
/// and sends only the listening history. Takes a session, or a token with
/// `write`. At most 64 MB as sent and 1 GB unpacked, or for every kind but
/// `listens` 256 MB and 500,000 plays unpacked; send a longer history as
/// several archives.
///
/// The body is a tar compressed with zstd. Its first file is `manifest.json`:
///
/// ```json
/// {"format": "tapedeck-import", "version": 1, "kind": "plays",
///  "client": "Starling 0.1.0", "source": "apple_music",
///  "files": [{"path": "plays/0001.jsonl", "bytes": 48213, "rows": 160,
///             "sha256": "…"}]}
/// ```
///
/// The files follow in the order the manifest lists them, named
/// `plays/<name>.jsonl`, with one JSON object to a line, oldest play first.
/// `kind` says what a line is:
///
/// * `plays`: a play out of an Apple Music or Google Takeout copy, which
///   `source` tells apart (`apple_music`, `google_takeout`). `artist` may be
///   missing: those wait under `/import/unnamed`.
/// * `spotify`: a play out of an Extended Streaming History. Its start and
///   whether it was a skip are worked out here from `ended_at`, `ms_played`
///   and `duration_ms`.
/// * `rockbox`: a row of a `.scrobbler.log`, its `timestamp` already UTC.
/// * `listens`: a listen as ListenBrainz or Tapedeck exports it. This kind may
///   also hold ListenBrainz's `feedback.jsonl`, whose loves are kept.
///
/// The whole archive is checked before anything is stored, and one that is not
/// what its manifest says is a 400. A line that is not a play is left out and
/// counted. A play already held is not stored again, whether it came by this
/// endpoint or by `/import/file`, so sending an archive twice is safe.
///
/// Imports land as `imported` and are **never forwarded**.
#[utoipa::path(
    post,
    path = "/api/v1/import/archive",
    tag = "Import & export",
    request_body(content = crate::openapi::Bytes, content_type = "application/zstd"),
    responses(
        (status = 202, description = "Job started; poll it.", body = ImportStarted),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
    ),
    security(("apiToken" = ["write"]), ("sessionCookie" = [])),
)]
async fn import_archive(
    State(state): State<Arc<AppState>>,
    WriteAuth { user }: WriteAuth,
    body: Bytes,
) -> Response {
    // Reading and hashing up to a gigabyte is work for a blocking thread.
    let sent = body.clone();
    let checked = tokio::task::spawn_blocking(move || archive::walk(&sent, |_, _, _| Ok(()))).await;
    let manifest = match checked {
        Ok(Ok(m)) => m,
        Ok(Err(e)) => return super::bad_input(e),
        Err(e) => return super::bad_input(format!("Could not read the archive: {e}")),
    };
    tracing::info!(
        "📥 Import archive: {} {:?} from {:?}, {} bytes",
        manifest.plays(),
        manifest.kind,
        manifest.client.as_deref().unwrap_or("an unnamed client"),
        body.len()
    );

    let id = start(&state.imports, &state.db, "file", user.user_id).await;
    let (reg, db, uid) = (state.imports.clone(), state.db.clone(), user.user_id);
    let mb = state.mb_client.clone();
    let job_id = id.clone();
    tokio::spawn(async move {
        if let Err(e) = run(&reg, &id, &db, &mb, uid, manifest, body).await {
            update(&reg, &id, |j| {
                j.state = "error".into();
                j.status = e;
            });
        }
        persist_job(&reg, &id, &db).await;
        db.refresh_plan_stats().await;
    });
    (StatusCode::ACCEPTED, Json(ImportStarted { job_id })).into_response()
}

/// Import a checked archive.
async fn run(
    reg: &ImportRegistry,
    id: &str,
    db: &Database,
    mb: &MusicBrainzClient,
    uid: i64,
    manifest: Manifest,
    body: Bytes,
) -> Result<(), String> {
    let now = chrono::Utc::now().timestamp();
    match manifest.kind {
        Kind::Plays => {
            let format = archive::found_format(manifest.source.as_deref())
                .ok_or("The archive does not say which service it is from")?;
            let (plays, malformed) = collect(body, move |l| archive::heard(l, now)).await?;
            let found = archive::found(format, plays);
            service_exports::run(reg, id, db, mb, uid, found, None).await?;
            if let Some(part) = unreadable(malformed) {
                update(reg, id, |j| j.status = format!("{} · {part}", j.status));
            }
            Ok(())
        }
        Kind::Spotify => {
            let (entries, malformed) =
                collect(body, move |l| archive::spotify_entry(l, now)).await?;
            let parsed = spotify::Parsed { entries, malformed, ..Default::default() };
            import_spotify(reg, id, db, uid, &parsed).await
        }
        Kind::Rockbox => {
            let (entries, malformed) = collect(body, move |l| archive::log_entry(l, now)).await?;
            let client = manifest.source;
            let parsed = ParsedLog { entries, declared_tz: LogTimezone::Utc, client, malformed };
            import_log(reg, id, db, uid, &parsed).await
        }
        Kind::Listens => import_listens(reg, id, db, uid, manifest.plays(), body).await,
    }
}

fn unreadable(rows: usize) -> Option<String> {
    (rows > 0).then(|| format!("{rows} unreadable rows ignored"))
}

/// Every play of an archive whose lines are small, and how many lines were not
/// one.
async fn collect<T, F>(body: Bytes, read: F) -> Result<(Vec<T>, usize), String>
where
    T: Send + 'static,
    F: Fn(&str) -> Option<T> + Send + 'static,
{
    tokio::task::spawn_blocking(move || {
        let (mut out, mut malformed) = (Vec::new(), 0);
        archive::walk(&body, |_, _, line| {
            match read(line) {
                Some(play) => out.push(play),
                None => malformed += 1,
            }
            Ok(())
        })?;
        Ok((out, malformed))
    })
    .await
    .map_err(|e| format!("Could not read the archive: {e}"))?
}

/// What the reading thread hands to the inserting one.
enum Read {
    Listens(Vec<ImportedListen>),
    /// All of it, once every listen has been handed over.
    Done {
        feedback: String,
        malformed: usize,
    },
}

/// Listens are inserted as they are read rather than collected first: a line
/// of our own export is 1.7 KB, and holding a whole history of them parsed is
/// more memory than the small boards have.
async fn import_listens(
    reg: &ImportRegistry,
    id: &str,
    db: &Database,
    uid: i64,
    total: usize,
    body: Bytes,
) -> Result<(), String> {
    const BATCH: usize = 500;
    // A line may be 256 KB, so a batch is also cut by the bytes it was read from.
    const BATCH_BYTES: usize = 4 * 1024 * 1024;
    update(reg, id, |j| j.total = Some(total));

    let (tx, mut rx) = mpsc::channel::<Read>(2);
    let reader = tokio::task::spawn_blocking(move || {
        let gone = |_| "The import stopped".to_string();
        let mut batch = Vec::with_capacity(BATCH);
        let mut batch_bytes = 0;
        let (mut feedback, mut malformed) = (String::new(), 0);
        archive::walk(&body, |_, f, line| {
            if f.path == archive::FEEDBACK {
                feedback.push_str(line);
                feedback.push('\n');
                return Ok(());
            }
            match read_listen(line) {
                Some(listen) => {
                    batch.push(listen);
                    batch_bytes += line.len();
                }
                None => malformed += 1,
            }
            if batch.len() == BATCH || batch_bytes >= BATCH_BYTES {
                tx.blocking_send(Read::Listens(std::mem::take(&mut batch))).map_err(gone)?;
                batch_bytes = 0;
            }
            Ok(())
        })?;
        tx.blocking_send(Read::Listens(batch)).map_err(gone)?;
        tx.blocking_send(Read::Done { feedback, malformed }).map_err(gone)
    });

    let (mut skips, mut held) = (0usize, 0usize);
    let mut claimed = HashSet::new();
    let mut end = None;
    while let Some(read) = rx.recv().await {
        let listens = match read {
            Read::Listens(l) => l,
            Read::Done { feedback, malformed } => {
                end = Some((feedback, malformed));
                break;
            }
        };
        for listen in &listens {
            let outcome = import_one(db, uid, listen, &mut claimed).await?;
            match outcome {
                ImportOutcome::Inserted if listen.skipped => skips += 1,
                ImportOutcome::Duplicate => held += 1,
                _ => {}
            }
            update(reg, id, |j| count(j, outcome, listen.skipped));
        }
    }
    reader.await.map_err(|e| format!("Could not read the archive: {e}"))??;
    let (feedback, malformed) = end.ok_or("The archive ended early")?;
    let loved = import_feedback(db, uid, &feedback).await;

    update(reg, id, |j| {
        j.state = "done".into();
        let mut parts = vec![imported_line(j.imported, j.enriched, "")];
        if skips > 0 {
            parts.push(format!("{skips} skips recorded"));
        }
        parts.extend(held_part(held));
        if loved > 0 {
            parts.push(format!("{loved} loved tracks"));
        }
        parts.extend(unreadable(malformed));
        j.status = parts.join(" · ");
    });
    Ok(())
}

/// One listen, by the reading `/import/file` gives a `.jsonl`.
fn read_listen(line: &str) -> Option<ImportedListen> {
    let mut v = serde_json::from_str::<serde_json::Value>(line).ok()?;
    crate::json_num::normalise_whole_numbers(&mut v);
    listen_to_play(&v)
}

#[derive(utoipa::OpenApi)]
#[openapi(paths(import_archive))]
pub struct Api;

pub fn create_import_archive_router() -> Router<Arc<AppState>> {
    Router::new().route("/api/v1/import/archive", post(import_archive))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exports::archive::pack;
    use crate::exports::Heard;

    async fn world() -> (Database, i64, MusicBrainzClient) {
        let db = crate::db::testing::testdb().await;
        let uid = db.create_user("ash", None, "x", "user").await.unwrap();
        // Nothing listens there: a lookup is a refusal, never the network.
        let config = crate::musicbrainz::MusicBrainzConfig {
            api_base_url: "http://127.0.0.1:9".into(),
            user_agent: "tapedeck-tests/0 ( http://127.0.0.1/ )".into(),
            rate_limit_per_second: 100,
            ..Default::default()
        };
        let cache = crate::db::testing::empty_pool().await;
        (db, uid, MusicBrainzClient::new(config, cache).await.unwrap())
    }

    /// Check it and import it, as the endpoint does.
    async fn send(
        db: &Database,
        mb: &MusicBrainzClient,
        uid: i64,
        bytes: Vec<u8>,
    ) -> (usize, String) {
        let reg = ImportRegistry::default();
        let id = start(&reg, db, "file", uid).await;
        let manifest = archive::walk(&bytes, |_, _, _| Ok(())).unwrap();
        run(&reg, &id, db, mb, uid, manifest, bytes.into()).await.unwrap();
        let job = reg.lock().unwrap()[&id].clone();
        assert_eq!(job.state, "done");
        (job.imported, job.status)
    }

    fn jsonl<T: serde::Serialize>(rows: &[T]) -> String {
        rows.iter().map(|r| serde_json::to_string(r).unwrap() + "\n").collect()
    }

    const SPOTIFY_ROW: &str = r#"[{"ts": "2024-04-15T02:30:40Z", "platform": "android",
        "ms_played": 191430, "conn_country": "DE", "ip_addr": "10.0.0.1",
        "master_metadata_track_name": "Respire encore",
        "master_metadata_album_artist_name": "Clara Luciani",
        "master_metadata_album_album_name": "Coeur",
        "spotify_track_uri": "spotify:track:7ixCRBD0FZMRBeOBhTu2KD",
        "episode_name": null, "episode_show_name": null, "spotify_episode_uri": null,
        "reason_start": "trackdone", "reason_end": "trackdone", "skipped": false}]"#;

    #[tokio::test]
    #[cfg_attr(feature = "postgres", ignore = "needs TAPEDECK_TEST_POSTGRES_URL")]
    async fn a_spotify_play_is_one_listen_by_either_door_in_either_order() {
        let entries = spotify::parse(&[SPOTIFY_ROW]).entries;
        assert_eq!(entries.len(), 1);
        for archive_first in [true, false] {
            let (db, uid, mb) = world().await;
            let bytes = pack(Kind::Spotify, None, &[("plays/1.jsonl", jsonl(&entries))]);
            let reg = ImportRegistry::default();
            let id = start(&reg, &db, "file", uid).await;
            let parsed = spotify::parse(&[SPOTIFY_ROW]);
            if archive_first {
                assert_eq!(send(&db, &mb, uid, bytes).await.0, 1);
                import_spotify(&reg, &id, &db, uid, &parsed).await.unwrap();
            } else {
                import_spotify(&reg, &id, &db, uid, &parsed).await.unwrap();
                assert_eq!(send(&db, &mb, uid, bytes).await.0, 0);
            }
            let held = db.get_all_scrobbles(uid).await.unwrap();
            assert_eq!(held.len(), 1);
            assert_eq!((held[0].timestamp, held[0].source_name.as_str()), (1713148049, "spotify"));
        }
    }

    #[tokio::test]
    #[cfg_attr(feature = "postgres", ignore = "needs TAPEDECK_TEST_POSTGRES_URL")]
    async fn an_apple_song_with_no_artist_waits_and_a_bad_line_costs_itself() {
        let (db, uid, mb) = world().await;
        let play = |key: &str, artist: Option<&str>, at| Heard {
            group: "plays".into(),
            title: "Flowers".into(),
            artist: artist.map(str::to_string),
            at,
            key: key.into(),
            source: "apple_music".into(),
            client: "Apple Music (Windows)".into(),
            ..Default::default()
        };
        let rows = jsonl(&[
            play("apple-1", Some("Miley Cyrus"), 1_751_203_356),
            play("apple-2", None, 1_751_204_000),
        ]);
        let bytes =
            pack(Kind::Plays, Some("apple_music"), &[("plays/1.jsonl", rows + "{\"no\":1}\n")]);
        let (imported, status) = send(&db, &mb, uid, bytes.clone()).await;
        assert_eq!(imported, 1);
        assert!(status.contains("1 song waiting for an artist"), "{status}");
        assert!(status.ends_with("1 unreadable rows ignored"), "{status}");

        assert_eq!(send(&db, &mb, uid, bytes).await.0, 0, "sent twice, held once");
        assert_eq!(db.unnamed_songs(uid).await.unwrap()[0].plays, 1);
    }

    #[tokio::test]
    #[cfg_attr(feature = "postgres", ignore = "needs TAPEDECK_TEST_POSTGRES_URL")]
    async fn a_rockbox_log_keeps_its_skips() {
        let (db, uid, mb) = world().await;
        let log = "#AUDIOSCROBBLER/1.1\n#TZ/UTC\n#CLIENT/Rockbox h1n1\n\
                   Can\tTago Mago\tHalleluhwah\t4\t1108\tL\t1700000000\t\n\
                   Can\tTago Mago\tAumgn\t5\t1057\tS\t1700002000\t\n";
        let parsed = crate::rockbox::parse(log, chrono_tz::UTC);
        let bytes = pack(
            Kind::Rockbox,
            parsed.client.as_deref(),
            &[("plays/1.jsonl", jsonl(&parsed.entries))],
        );
        let (imported, status) = send(&db, &mb, uid, bytes).await;
        assert_eq!(imported, 1);
        assert!(status.contains("Rockbox") && status.contains("1 skips recorded"), "{status}");
    }

    /// More than one batch, over two files, so the reader and the inserter
    /// take turns.
    #[tokio::test]
    #[cfg_attr(feature = "postgres", ignore = "needs TAPEDECK_TEST_POSTGRES_URL")]
    async fn listens_arrive_whole_across_batches_and_files() {
        let (db, uid, mb) = world().await;
        let part = |from: i64, n: i64| -> String {
            (from..from + n)
                .map(|i| {
                    format!(
                        "{{\"listened_at\":{},\"track_metadata\":{{\"track_name\":\"T{i}\",\
                         \"artist_name\":\"A\"}}}}\n",
                        1_700_000_000 + i * 300
                    )
                })
                .collect()
        };
        let bytes = pack(
            Kind::Listens,
            None,
            &[("plays/1.jsonl", part(0, 700)), ("plays/2.jsonl", part(700, 401))],
        );
        assert_eq!(send(&db, &mb, uid, bytes.clone()).await.0, 1101);
        let (again, status) = send(&db, &mb, uid, bytes).await;
        assert_eq!(again, 0);
        assert!(status.contains("1101 already held"), "{status}");
    }
}
