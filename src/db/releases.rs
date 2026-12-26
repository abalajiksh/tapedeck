//! When releases came out and which labels put them out (#220, #224): one
//! answer a release, for the whole instance.

use super::*;
use crate::musicbrainz::ReleaseIssue;
use crate::statistics::Releases;

impl Database {
    /// Releases some listen names that nobody has asked about yet, the most
    /// played first.
    pub async fn releases_to_ask(&self, limit: i64) -> Result<Vec<String>, sqlx::Error> {
        sqlx::query_scalar(&crate::sql!(
            "SELECT s.mbid_release FROM scrobbles s
              WHERE s.skipped = FALSE AND s.mbid_release IS NOT NULL AND s.mbid_release <> ''
                AND NOT EXISTS (SELECT 1 FROM release_facts f WHERE f.mbid = s.mbid_release)
              GROUP BY s.mbid_release ORDER BY COUNT(*) DESC, s.mbid_release LIMIT ?"
        ))
        .bind(limit)
        .fetch_all(&self.pool)
        .await
    }

    pub async fn store_release_issue(
        &self,
        mbid: &str,
        r: &ReleaseIssue,
    ) -> Result<(), sqlx::Error> {
        let mut tx = begin_write(&self.pool).await?;
        sqlx::query(&crate::sql!(
            "INSERT INTO release_facts (mbid, title, group_mbid, released, tracks, updated_at)
             VALUES (?, ?, ?, ?, ?, ?)
             ON CONFLICT (mbid) DO UPDATE SET title = excluded.title,
                group_mbid = excluded.group_mbid, released = excluded.released,
                tracks = excluded.tracks,
                updated_at = excluded.updated_at"
        ))
        .bind(mbid)
        .bind(&r.title)
        .bind(&r.group_mbid)
        .bind(&r.released)
        .bind(r.tracks)
        .bind(chrono::Utc::now().timestamp())
        .execute(&mut *tx)
        .await?;
        sqlx::query(&crate::sql!("DELETE FROM release_labels WHERE release_mbid = ?"))
            .bind(mbid)
            .execute(&mut *tx)
            .await?;
        for (i, (label, name)) in r.labels.iter().enumerate() {
            sqlx::query(&crate::sql!(
                "INSERT INTO release_labels (release_mbid, position, label_mbid, name)
                 VALUES (?, ?, ?, ?)"
            ))
            .bind(mbid)
            .bind(i as i64)
            .bind(label)
            .bind(name)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await
    }

    /// Every release asked about so far, by MBID.
    pub async fn release_issues(&self) -> Result<Releases, sqlx::Error> {
        type Row = (String, String, Option<String>, Option<String>, Option<i64>);
        let rows: Vec<Row> = sqlx::query_as(&crate::sql!(
            "SELECT mbid, title, group_mbid, released, tracks FROM release_facts"
        ))
        .fetch_all(&self.pool)
        .await?;
        let mut out: Releases = rows
            .into_iter()
            .map(|(mbid, title, group_mbid, released, tracks)| {
                (mbid, ReleaseIssue { title, group_mbid, released, tracks, labels: Vec::new() })
            })
            .collect();
        let labels: Vec<(String, String, String)> = sqlx::query_as(&crate::sql!(
            "SELECT release_mbid, label_mbid, name FROM release_labels
              ORDER BY release_mbid, position"
        ))
        .fetch_all(&self.pool)
        .await?;
        for (release, label, name) in labels {
            if let Some(r) = out.get_mut(&release) {
                r.labels.push((label, name));
            }
        }
        Ok(out)
    }
}
