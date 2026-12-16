//! MBIDs set by hand, and putting them back.
//!
//! Fix IDs, a pasted MusicBrainz link and an accepted match review all write
//! MusicBrainz IDs onto a person's listens. An ID is not just a field: the
//! credit pass reads it and re-credits the listen, files its album, rebuilds
//! its `scrobble_artists`. So before an edit touches a listen, its whole
//! identity and credit state is kept ([`Snapshot`]), and undoing the batch
//! puts every column and artist row back exactly — the credits a later pass
//! filed from the new IDs included. A listen whose IDs changed again since
//! (another edit, a later fix) is left alone and counted, never clobbered.

use super::*;
use serde::{Deserialize, Serialize};

/// The columns an MBID edit can move, directly or through the credit pass.
const COLUMNS: &str = "artist, artist_credit, artist_display, previous_artist_credit, \
    album_artist, album_filed_under, credit_source, mbid_recording, mbid_release, \
    mbid_artist, mbid_release_group, mbid_album_artist, caa_id, caa_release_mbid";

/// One listen as it was before an edit.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct Snapshot {
    pub artist: String,
    pub artist_credit: Option<String>,
    pub artist_display: Option<String>,
    pub previous_artist_credit: Option<String>,
    pub album_artist: Option<String>,
    pub album_filed_under: Option<String>,
    pub credit_source: Option<String>,
    pub mbid_recording: Option<String>,
    pub mbid_release: Option<String>,
    pub mbid_artist: Option<String>,
    pub mbid_release_group: Option<String>,
    pub mbid_album_artist: Option<String>,
    pub caa_id: Option<i64>,
    pub caa_release_mbid: Option<String>,
    /// `(artist_key, name, position, mbid)`.
    pub artists: Vec<(String, String, i64, Option<String>)>,
}

/// The IDs an edit set, to tell whether a listen still holds them.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct Set {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mbid_recording: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mbid_release: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mbid_release_group: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mbid_artist: Option<String>,
}

type Row = (
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<i64>,
    Option<String>,
);

/// Read one listen's [`Snapshot`] inside the edit's transaction.
pub(super) async fn snapshot(
    conn: &mut <Db as sqlx::Database>::Connection,
    id: i64,
) -> Result<Option<Snapshot>, sqlx::Error> {
    let sql = format!("SELECT {COLUMNS} FROM scrobbles WHERE id = ?");
    let stmt = crate::sql!(&sql);
    let row: Option<Row> = sqlx::query_as(&stmt).bind(id).fetch_optional(&mut *conn).await?;
    let Some(r) = row else { return Ok(None) };
    let artists: Vec<(String, String, i64, Option<String>)> = sqlx::query_as(&crate::sql!(
        "SELECT artist_key, name, position, mbid FROM scrobble_artists
          WHERE scrobble_id = ? ORDER BY position"
    ))
    .bind(id)
    .fetch_all(&mut *conn)
    .await?;
    Ok(Some(Snapshot {
        artist: r.0,
        artist_credit: r.1,
        artist_display: r.2,
        previous_artist_credit: r.3,
        album_artist: r.4,
        album_filed_under: r.5,
        credit_source: r.6,
        mbid_recording: r.7,
        mbid_release: r.8,
        mbid_artist: r.9,
        mbid_release_group: r.10,
        mbid_album_artist: r.11,
        caa_id: r.12,
        caa_release_mbid: r.13,
        artists,
    }))
}

/// Keep `before` for one listen of a batch. Call before the edit's UPDATE.
pub(super) async fn journal(
    conn: &mut <Db as sqlx::Database>::Connection,
    user_id: i64,
    batch: &str,
    label: &str,
    id: i64,
    before: &Snapshot,
    after: &Set,
) -> Result<(), sqlx::Error> {
    sqlx::query(&crate::sql!(
        "INSERT INTO mbid_edits (user_id, batch, scrobble_id, label, before, after, created_at)
         VALUES (?, ?, ?, ?, ?, ?, ?)"
    ))
    .bind(user_id)
    .bind(batch)
    .bind(id)
    .bind(label)
    .bind(serde_json::to_string(before).unwrap_or_default())
    .bind(serde_json::to_string(after).unwrap_or_default())
    .bind(chrono::Utc::now().timestamp())
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// A batch id: unguessable is not the point (every read is scoped by user),
/// unique is.
pub fn new_batch() -> String {
    hex::encode(rand::random::<[u8; 12]>())
}

/// One batch of edits, for the "recent ID fixes" list.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct EditBatch {
    pub batch: String,
    /// What was done, as the person saw it ("Fix IDs: Planet Pit").
    pub label: String,
    pub listens: i64,
    pub created_at: i64,
    /// When it was undone; absent while it stands.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub undone_at: Option<i64>,
}

/// What undoing a batch did.
#[derive(Debug, Clone, Default, Serialize, utoipa::ToSchema)]
pub struct Undone {
    /// Listens put back as they were.
    pub restored: u64,
    /// Listens whose IDs changed again after this edit, left as they are.
    pub changed_since: u64,
}

fn same(a: &Option<String>, b: &Option<String>) -> bool {
    let n = |s: &Option<String>| {
        s.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
    };
    n(a) == n(b)
}

impl Database {
    /// This user's recent ID-fix batches, newest first.
    pub async fn mbid_edit_batches(
        &self,
        user_id: i64,
        limit: i64,
    ) -> Result<Vec<EditBatch>, sqlx::Error> {
        let rows: Vec<(String, String, i64, i64, Option<i64>)> = sqlx::query_as(&crate::sql!(
            "SELECT batch, MAX(label), COUNT(*), MAX(created_at), MAX(undone_at)
               FROM mbid_edits WHERE user_id = ?
              GROUP BY batch ORDER BY MAX(created_at) DESC, MAX(id) DESC LIMIT ?"
        ))
        .bind(user_id)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(batch, label, listens, created_at, undone_at)| EditBatch {
                batch,
                label,
                listens,
                created_at,
                undone_at,
            })
            .collect())
    }

    /// Put a batch back. `None` when this user has no such batch, or it was
    /// already undone.
    pub async fn undo_mbid_batch(
        &self,
        user_id: i64,
        batch: &str,
    ) -> Result<Option<Undone>, sqlx::Error> {
        let mut tx = crate::db::begin_write(&self.pool).await?;
        let rows: Vec<(i64, i64, String, String)> = sqlx::query_as(&crate::sql!(
            "SELECT id, scrobble_id, before, after FROM mbid_edits
              WHERE user_id = ? AND batch = ? AND undone_at IS NULL ORDER BY id"
        ))
        .bind(user_id)
        .bind(batch)
        .fetch_all(&mut *tx)
        .await?;
        if rows.is_empty() {
            return Ok(None);
        }
        let mut out = Undone::default();
        for (_, scrobble_id, before, after) in &rows {
            let (Ok(before), Ok(after)) =
                (serde_json::from_str::<Snapshot>(before), serde_json::from_str::<Set>(after))
            else {
                out.changed_since += 1;
                continue;
            };
            let Some(now) = snapshot(&mut tx, *scrobble_id).await? else { continue };
            let holds =
                |set: &Option<String>, cur: &Option<String>| set.is_none() || same(set, cur);
            if !(holds(&after.mbid_recording, &now.mbid_recording)
                && holds(&after.mbid_release, &now.mbid_release)
                && holds(&after.mbid_release_group, &now.mbid_release_group)
                && holds(&after.mbid_artist, &now.mbid_artist))
            {
                out.changed_since += 1;
                continue;
            }
            sqlx::query(&crate::sql!(
                "UPDATE scrobbles SET artist = ?, artist_credit = ?, artist_display = ?,
                        previous_artist_credit = ?, album_artist = ?, album_filed_under = ?,
                        credit_source = ?, mbid_recording = ?, mbid_release = ?, mbid_artist = ?,
                        mbid_release_group = ?, mbid_album_artist = ?, caa_id = ?,
                        caa_release_mbid = ?
                  WHERE id = ? AND user_id = ?"
            ))
            .bind(&before.artist)
            .bind(&before.artist_credit)
            .bind(&before.artist_display)
            .bind(&before.previous_artist_credit)
            .bind(&before.album_artist)
            .bind(&before.album_filed_under)
            .bind(&before.credit_source)
            .bind(&before.mbid_recording)
            .bind(&before.mbid_release)
            .bind(&before.mbid_artist)
            .bind(&before.mbid_release_group)
            .bind(&before.mbid_album_artist)
            .bind(before.caa_id)
            .bind(&before.caa_release_mbid)
            .bind(scrobble_id)
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
            sqlx::query(&crate::sql!("DELETE FROM scrobble_artists WHERE scrobble_id = ?"))
                .bind(scrobble_id)
                .execute(&mut *tx)
                .await?;
            for (key, name, position, mbid) in &before.artists {
                sqlx::query(&crate::sql!(
                    "INSERT INTO scrobble_artists (scrobble_id, artist_key, name, position, mbid)
                     VALUES (?, ?, ?, ?, ?) ON CONFLICT DO NOTHING"
                ))
                .bind(scrobble_id)
                .bind(key)
                .bind(name)
                .bind(position)
                .bind(mbid)
                .execute(&mut *tx)
                .await?;
            }
            out.restored += 1;
        }
        sqlx::query(&crate::sql!(
            "UPDATE mbid_edits SET undone_at = ? WHERE user_id = ? AND batch = ? AND undone_at IS NULL"
        ))
        .bind(chrono::Utc::now().timestamp())
        .bind(user_id)
        .bind(batch)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(Some(out))
    }
}
