use axum::{
    body::Body,
    extract::{Query, State},
    http::{header, StatusCode},
    response::{IntoResponse, Json},
    routing::get,
    Router,
};
use serde::Deserialize;
use std::sync::Arc;

use super::auth::AuthUser;
use super::models::ErrorResponse;
use super::AppState;
use crate::db::ScrobbleRecord;
use crate::openapi::{Bytes, Forbidden, Unauthorized};

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ExportQuery {
    /// `json`, the default, or `csv`. Anything else is a 400.
    #[param(pattern = "^(json|csv)$", default = "json")]
    pub format: Option<String>,
}

/// Streaming phase for the paged export (keeps memory O(page), not O(history)).
enum Phase {
    Open,
    Rows(i64),
    Close,
    End,
}

// GET /api/v1/export?format=json|csv — full listen dump, streamed in pages so a
// huge history can't blow up memory. JSON is a plain array (import-compatible).
/// Export your listens.
///
/// Session-only. Your whole history, newest first, streamed in pages so a
/// large one cannot exhaust the server's memory. Skipped listens are in it too,
/// with `skipped: true`: they are stored though never counted (CSV leaves them
/// out, having no column to mark one with). JSON by default
/// — an array of `Listen`, the shape the importer reads back with its length,
/// credits, identifiers and audio format — or CSV with
/// `title,artist,album,format,chain,mbid,time`.
#[utoipa::path(
    get,
    path = "/api/v1/export",
    tag = "Import & export",
    params(ExportQuery),
    responses(
        (status = 200, description = "An attachment, `tapedeck-export.json` or `.csv`.", content(
            (Vec<ScrobbleRecord> = "application/json"),
            (String = "text/csv"),
        )),
        (status = 401, response = Unauthorized),
    )
)]
async fn export(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Query(q): Query<ExportQuery>,
) -> impl IntoResponse {
    let csv_fmt = match q.format.as_deref() {
        None | Some("json") => false,
        Some("csv") => true,
        // An empty or unknown format used to be JSON, so a typo in `csv`
        // downloaded the other file (#91).
        Some(_) => return super::bad_input("format must be json or csv"),
    };
    let db = state.db.clone();
    let uid = user.user_id;
    const PAGE: i64 = 5000;

    let stream = futures_util::stream::unfold((Phase::Open, true), move |(phase, first)| {
        let db = db.clone();
        async move {
            match phase {
                Phase::Open => {
                    let chunk = if csv_fmt {
                        "title,artist,album,format,chain,mbid,time\n".to_string()
                    } else {
                        "[".to_string()
                    };
                    Some((Ok::<String, std::io::Error>(chunk), (Phase::Rows(0), first)))
                }
                Phase::Rows(off) => {
                    // A page that cannot be read ends the download as a
                    // failure. An empty page here is how the export knows it
                    // reached the end, so defaulting one closed the array and
                    // handed over a well-formed file missing every listen
                    // after `off`: a backup that looks complete and is not.
                    let page = match db
                        // Every stored listen, skips included and marked
                        // `skipped`: a backup holds what is stored, not only
                        // what is counted (#133).
                        .export_page(uid, PAGE, off)
                        .await
                    {
                        Ok(p) => p,
                        Err(e) => {
                            tracing::warn!(
                                "export: could not read listens from row {off}: {}",
                                crate::logging::error_chain(&e)
                            );
                            return Some((Err(std::io::Error::other(e)), (Phase::End, first)));
                        }
                    };
                    if page.is_empty() {
                        return Some((Ok(String::new()), (Phase::Close, first)));
                    }
                    let mut buf = String::new();
                    let mut first = first;
                    for r in &page {
                        // CSV has no column to mark a skip with, and a row
                        // there reads as a listen, so it keeps leaving them
                        // out. JSON is the backup.
                        if csv_fmt && r.skipped {
                            continue;
                        }
                        if csv_fmt {
                            buf.push_str(&format!(
                                "{},{},{},{},{},{},{}\n",
                                csv(&r.title),
                                csv(&r.artist),
                                csv(r.album.as_deref().unwrap_or("")),
                                csv(r.format_type.as_deref().unwrap_or("")),
                                r.chain_id.map(|c| c.to_string()).unwrap_or_default(),
                                csv(r.mbid_recording.as_deref().unwrap_or("")),
                                r.timestamp
                            ));
                        } else {
                            if first {
                                first = false;
                            } else {
                                buf.push(',');
                            }
                            buf.push_str(&serde_json::to_string(r).unwrap_or_default());
                        }
                    }
                    let n = page.len() as i64;
                    Some((Ok(buf), (Phase::Rows(off + n), first)))
                }
                Phase::Close => {
                    let chunk = if csv_fmt { String::new() } else { "]".to_string() };
                    Some((Ok(chunk), (Phase::End, first)))
                }
                Phase::End => None,
            }
        }
    });

    let (ct, disp) = if csv_fmt {
        ("text/csv", "attachment; filename=\"tapedeck-export.csv\"")
    } else {
        ("application/json", "attachment; filename=\"tapedeck-export.json\"")
    };
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, ct), (header::CONTENT_DISPOSITION, disp)],
        Body::from_stream(stream),
    )
        .into_response()
}

// GET /api/v1/backup — admin-only consistent SQLite snapshot download.
/// Download a database snapshot.
///
/// **Session-only, admin role.** A snapshot of the whole database — every
/// user's listens, and the encrypted credentials. On SQLite, the database
/// file itself (`VACUUM INTO`). On Postgres, a `pg_dump` custom-format
/// archive for `pg_restore`; a host without `pg_dump` answers 501, and the
/// listens can still be taken with `GET /api/v1/export?format=json` or `csv`.
///
/// The encryption key deliberately lives **outside** the database, so it
/// does not ride along in this file. That is what the encryption protects
/// against: a leaked backup, not host compromise. Do not describe it as
/// more than that.
#[utoipa::path(
    get,
    path = "/api/v1/backup",
    tag = "Import & export",
    responses(
        (status = 200, description = "SQLite: the database file, as the attachment `tapedeck-backup.db`. Postgres: a `pg_dump` custom-format archive, as `tapedeck-backup.dump`.",
            content(
                (Bytes = "application/x-sqlite3"),
                (Bytes = "application/octet-stream")
            )),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
        (status = 501, description = "Postgres build without `pg_dump` on this host, or with one older than the server, which it refuses to back up. The listens can still be exported as JSON or CSV.",
            body = ErrorResponse),
    )
)]
async fn backup(State(state): State<Arc<AppState>>, user: AuthUser) -> impl IntoResponse {
    if !user.is_admin {
        return (
            StatusCode::FORBIDDEN,
            Json(ErrorResponse { code: 403, error: "Admin only".into() }),
        )
            .into_response();
    }
    #[cfg(not(feature = "postgres"))]
    let (ext, content_type) = ("db", "application/x-sqlite3");
    #[cfg(feature = "postgres")]
    let (ext, content_type) = ("dump", "application/octet-stream");
    // Named at random: by the second, two backups at once shared a file, and
    // one failed or was handed the other's half-written copy.
    let tmp =
        std::env::temp_dir().join(format!("tapedeck-backup-{:032x}.{ext}", rand::random::<u128>()));
    let tmp_str = tmp.to_string_lossy().to_string();

    match state.db.backup_to(&tmp_str).await {
        Ok(()) => {}
        Err(crate::db::BackupError::NoPgDump) => {
            return (
                StatusCode::NOT_IMPLEMENTED,
                Json(ErrorResponse {
                    code: 501,
                    error: "pg_dump is missing on this host, so the Postgres database cannot be \
                            backed up from here. Install the PostgreSQL client tools on the server, \
                            or export your listens as JSON or CSV instead."
                        .into(),
                }),
            )
                .into_response();
        }
        Err(crate::db::BackupError::PgDumpTooOld(detail)) => {
            let _ = tokio::fs::remove_file(&tmp).await;
            return (
                StatusCode::NOT_IMPLEMENTED,
                Json(ErrorResponse {
                    code: 501,
                    error: format!(
                        "pg_dump on this host is older than the Postgres server, and pg_dump \
                         refuses to back up a newer server ({detail}). Install the PostgreSQL \
                         client tools of the server's version, or export your listens as JSON \
                         or CSV instead."
                    ),
                }),
            )
                .into_response();
        }
        Err(e) => {
            let _ = tokio::fs::remove_file(&tmp).await;
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { code: 500, error: format!("Backup failed: {e}") }),
            )
                .into_response();
        }
    }
    let bytes = match tokio::fs::read(&tmp).await {
        Ok(b) => b,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { code: 500, error: format!("Backup read failed: {e}") }),
            )
                .into_response()
        }
    };
    let _ = tokio::fs::remove_file(&tmp).await;

    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, content_type.to_string()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"tapedeck-backup.{ext}\""),
            ),
        ],
        bytes,
    )
        .into_response()
}

/// Minimal RFC-4180 field escaping: quote if it contains a comma, quote, or newline.
fn csv(s: &str) -> String {
    if s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

#[derive(utoipa::OpenApi)]
#[openapi(paths(export, backup))]
pub struct Api;

pub fn create_export_router() -> Router<Arc<AppState>> {
    Router::new().route("/api/v1/export", get(export)).route("/api/v1/backup", get(backup))
}
