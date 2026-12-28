//! Where preprocessing rules (#207, `crate::preprocess`) are kept, and the
//! listens they hold for review.

use super::Database;
use crate::models::Play;
use crate::preprocess::{Document, Prepared, Rules};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// Everybody's compiled rules, read once and dropped when they change.
#[derive(Default)]
pub(super) struct RulesCache(Mutex<HashMap<i64, Arc<Rules>>>);

/// A listen held for review.
#[derive(Debug, Clone, serde::Serialize, utoipa::ToSchema, sqlx::FromRow)]
pub struct HeldListen {
    pub scrobble_id: i64,
    /// The rule that held it, when it has a name.
    pub rule: Option<String>,
    /// Whether releasing it forwards it to your connected services.
    pub forwards: bool,
    pub title: String,
    /// Everyone credited, in one string.
    pub artist: String,
    pub album: Option<String>,
    /// As it was sent, where a rule changed it.
    pub sent_title: Option<String>,
    pub sent_artist: Option<String>,
    pub sent_album: Option<String>,
    pub timestamp: i64,
    pub duration: Option<i64>,
    pub listened_ms: Option<i64>,
    pub source_name: String,
    pub media_player: Option<String>,
}

/// One spelling in the history, and how many recent listens carry it.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Spelling {
    pub title: String,
    pub artist: String,
    pub album: Option<String>,
    pub artist_credit: Option<String>,
    pub album_artist: Option<String>,
    pub source_name: String,
    pub submission_client: Option<String>,
    pub media_player: Option<String>,
    pub music_service_name: Option<String>,
    pub plays: i64,
}

impl Database {
    pub async fn preprocessing(&self, user_id: i64) -> Result<Document, sqlx::Error> {
        let text: Option<String> = sqlx::query_scalar(&crate::sql!(
            "SELECT rules FROM preprocessing_rules WHERE user_id = ?"
        ))
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(text
            .and_then(|t| {
                serde_json::from_str(&t)
                    .map_err(|e| tracing::warn!("Preprocessing rules of user {user_id}: {e}"))
                    .ok()
            })
            .unwrap_or_default())
    }

    /// The caller has compiled `doc`, so it can run.
    pub async fn set_preprocessing(&self, user_id: i64, doc: &Document) -> Result<(), sqlx::Error> {
        let text = serde_json::to_string(doc).map_err(|e| sqlx::Error::Encode(e.into()))?;
        sqlx::query(&crate::sql!(
            "INSERT INTO preprocessing_rules (user_id, rules, updated_at) VALUES (?, ?, ?)
             ON CONFLICT (user_id) DO UPDATE SET rules = excluded.rules, updated_at = excluded.updated_at"
        ))
        .bind(user_id)
        .bind(text)
        .bind(Self::now_secs())
        .execute(&self.pool)
        .await?;
        self.rules.0.lock().unwrap().remove(&user_id);
        Ok(())
    }

    /// What `user_id`'s rules make of a listen. Every write path and the
    /// duplicate check come through here.
    pub async fn prepare_listen(
        &self,
        user_id: i64,
        sent: &Play,
        client: Option<&str>,
    ) -> Result<Prepared, sqlx::Error> {
        let known = self.rules.0.lock().unwrap().get(&user_id).cloned();
        let rules = match known {
            Some(r) => r,
            None => {
                let doc = self.preprocessing(user_id).await?;
                let rules = if doc == Document::default() {
                    Rules::default()
                } else {
                    Rules::compile(&doc).unwrap_or_else(|e| {
                        tracing::warn!("Preprocessing rules of user {user_id} left out: {e}");
                        Rules::default()
                    })
                };
                let rules = Arc::new(rules);
                self.rules.0.lock().unwrap().insert(user_id, rules.clone());
                rules
            }
        };
        Ok(rules.prepare(sent, client))
    }

    /// Hold a stored listen for review. `forwards` is whether it would have
    /// been forwarded.
    pub(super) async fn hold_for_review(
        &self,
        user_id: i64,
        source_id: &str,
        source_name: &str,
        rule: &str,
        forwards: bool,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(&crate::sql!(
            "INSERT INTO listen_reviews (scrobble_id, user_id, rule, forwards, created_at)
             SELECT id, user_id, NULLIF(?, ''), ?, ? FROM scrobbles
              WHERE user_id = ? AND source_id = ? AND source_name = ?
             ON CONFLICT (scrobble_id) DO NOTHING"
        ))
        .bind(rule)
        .bind(forwards)
        .bind(Self::now_secs())
        .bind(user_id)
        .bind(source_id)
        .bind(source_name)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// The listens waiting, newest first, and how many there are.
    pub async fn held_listens(
        &self,
        user_id: i64,
        limit: i64,
    ) -> Result<(Vec<HeldListen>, i64), sqlx::Error> {
        let held = sqlx::query_as(&crate::sql!(
            "SELECT r.scrobble_id, r.rule, r.forwards, s.title,
                    COALESCE(s.artist_display, s.artist) AS artist, s.album,
                    s.sent_title, s.sent_artist, s.sent_album, s.timestamp, s.duration,
                    s.listened_ms, s.source_name, s.media_player
               FROM listen_reviews r JOIN scrobbles s ON s.id = r.scrobble_id
              WHERE r.user_id = ? AND s.skipped = FALSE
              ORDER BY s.timestamp DESC, s.id DESC LIMIT ?"
        ))
        .bind(user_id)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        let total = sqlx::query_scalar(&crate::sql!(
            "SELECT COUNT(*) FROM listen_reviews r JOIN scrobbles s ON s.id = r.scrobble_id
              WHERE r.user_id = ? AND s.skipped = FALSE"
        ))
        .bind(user_id)
        .fetch_one(&self.pool)
        .await?;
        Ok((held, total))
    }

    /// Let a held listen go, forwarding it unless `forward` is false or it
    /// never would have been. False when it isn't held for `user_id`.
    pub async fn release_listen(
        &self,
        user_id: i64,
        scrobble_id: i64,
        forward: bool,
    ) -> Result<bool, sqlx::Error> {
        let mut tx = crate::db::begin_write(&self.pool).await?;
        let forwards: Option<bool> = sqlx::query_scalar(&crate::sql!(
            "DELETE FROM listen_reviews WHERE scrobble_id = ? AND user_id = ? RETURNING forwards"
        ))
        .bind(scrobble_id)
        .bind(user_id)
        .fetch_optional(&mut *tx)
        .await?;
        if forwards == Some(true) && forward {
            sqlx::query(&crate::sql!(
                "UPDATE scrobbles SET status = 'pending' WHERE id = ? AND user_id = ?"
            ))
            .bind(scrobble_id)
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(forwards.is_some())
    }

    /// The spellings in the latest `listens` listens as they were sent, for
    /// showing what a set of rules would do.
    pub async fn recent_spellings(
        &self,
        user_id: i64,
        listens: i64,
    ) -> Result<Vec<Spelling>, sqlx::Error> {
        sqlx::query_as(&crate::sql!(
            "SELECT title, artist, album, artist_credit, album_artist, source_name,
                    submission_client, media_player, music_service_name, COUNT(*) AS plays
               FROM (SELECT COALESCE(sent_title, title) AS title,
                            COALESCE(sent_artist, artist_display, artist) AS artist,
                            COALESCE(sent_album, album) AS album,
                            CASE WHEN artist_display IS NULL AND sent_artist IS NULL
                                 THEN artist_credit END AS artist_credit,
                            album_artist, source_name, submission_client, media_player,
                            music_service_name
                       FROM scrobbles WHERE user_id = ? AND skipped = FALSE
                      ORDER BY timestamp DESC, id DESC LIMIT ?) recent
              GROUP BY title, artist, album, artist_credit, album_artist, source_name,
                       submission_client, media_player, music_service_name
              ORDER BY plays DESC, title, artist"
        ))
        .bind(user_id)
        .bind(listens)
        .fetch_all(&self.pool)
        .await
    }
}

/// One case for both backends: `db::tests` runs it on SQLite, `pg_live` on
/// Postgres.
#[cfg(test)]
pub(crate) async fn rules_case(db: &Database, uid: i64) {
    use crate::models::ListenDisposition;
    let t0 = 1_760_000_000u64;
    let listen = |title: &str, artist: &str, album: &str, at: u64, key: &str| {
        let mut p = Play::new(title.into(), artist.into(), at, key.into(), "ingest:app".into());
        p.album = Some(album.into());
        p.duration = Some(200);
        p
    };
    async fn save(db: &Database, uid: i64, p: &Play) -> bool {
        let live = ListenDisposition::LIVE;
        db.save_scrobble(uid, p, None, None, None, None, None, Some("app"), None, live)
            .await
            .unwrap()
    }
    let doc: Document = serde_json::from_value(serde_json::json!({
        "edits": [
            {"field": "title", "search": "/ - Remastered( \\d+)?$/i"},
            {"field": "artist", "search": "Ólafur Arnald", "replace": "Ólafur Arnalds"},
            {"field": "album", "search": "Unknown Album"}
        ],
        "review": [{"name": "Live takes", "when": [{"field": "title", "matches": "(Live)"}]}]
    }))
    .unwrap();

    // Before there are rules: stored as sent.
    assert!(save(db, uid, &listen("Before - Remastered", "A", "Al", t0 - 9_000, "k0")).await);
    db.set_preprocessing(uid, &doc).await.unwrap();
    assert_eq!(db.preprocessing(uid).await.unwrap(), doc);

    let raw =
        listen("Öxi - REMASTERED 2011", "Ólafur Arnald feat. Nils", "Unknown Album", t0, "k1");
    assert!(save(db, uid, &raw).await);
    type Row = (
        String,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    );
    let row: Row = sqlx::query_as(&crate::sql!(
        "SELECT title, artist, album, artist_display, sent_title, sent_artist, sent_album
           FROM scrobbles WHERE source_id = 'k1' AND skipped = FALSE"
    ))
    .fetch_one(&db.pool)
    .await
    .unwrap();
    let some = |s: &str| Some(s.to_string());
    assert_eq!(
        row,
        (
            "Öxi".into(),
            "Ólafur Arnalds".into(),
            None,
            some("Ólafur Arnalds feat. Nils"),
            some("Öxi - REMASTERED 2011"),
            some("Ólafur Arnald feat. Nils"),
            some("Unknown Album"),
        )
    );

    // The same play by another way in is one listen, however it is spelled,
    // and whether it was stored before or after the rules.
    for (i, (title, artist)) in [
        ("Öxi - REMASTERED 2011", "Ólafur Arnald feat. Nils"),
        ("Öxi", "Ólafur Arnalds"),
        ("Öxi - Remastered", "Ólafur Arnalds feat. Nils"),
    ]
    .into_iter()
    .enumerate()
    {
        let copy = listen(title, artist, "Al", t0 + 20, &format!("copy-{i}"));
        assert!(!save(db, uid, &copy).await, "{title} by {artist} was stored twice");
    }
    assert!(!save(db, uid, &listen("Before - Remastered", "A", "Al", t0 - 8_980, "copy-c")).await);

    // What is forwarded is the edited listen, with its credit joined.
    let pending = db.get_pending_scrobbles().await.unwrap();
    let sent = pending.iter().find(|p| p.play.source_id == "k1").unwrap();
    assert_eq!(
        (sent.play.title.as_str(), &*sent.play.artist),
        ("Öxi", "Ólafur Arnalds feat. Nils")
    );

    // Held: recorded and counted, not forwarded until released.
    let held = listen("Song (Live)", "B", "Al", t0 + 5_000, "k2");
    assert!(save(db, uid, &held).await);
    assert!(save(db, uid, &listen("Two (Live)", "B", "Al", t0 + 6_000, "k3")).await);
    let waiting =
        |all: &[crate::db::PendingScrobble], k: &str| all.iter().any(|p| p.play.source_id == k);
    assert!(!waiting(&db.get_pending_scrobbles().await.unwrap(), "k2"));
    let (list, total) = db.held_listens(uid, 10).await.unwrap();
    assert_eq!((list.len(), total), (2, 2));
    assert_eq!(
        (list[1].title.as_str(), list[1].rule.as_deref()),
        ("Song (Live)", Some("Live takes"))
    );
    assert!(list[1].forwards);
    assert!(!db.release_listen(uid + 1, list[1].scrobble_id, true).await.unwrap());
    assert!(db.release_listen(uid, list[1].scrobble_id, true).await.unwrap());
    assert!(!db.release_listen(uid, list[1].scrobble_id, true).await.unwrap(), "only once");
    assert!(db.release_listen(uid, list[0].scrobble_id, false).await.unwrap());
    let pending = db.get_pending_scrobbles().await.unwrap();
    assert!(waiting(&pending, "k2") && !waiting(&pending, "k3"));

    // A correction by hand is what is forwarded and counted, and the copy sent
    // under the old name is still the same listen.
    let id = list[1].scrobble_id;
    let (title, artist) = (Some("Song"), Some("Bee feat. Cee"));
    db.update_scrobble(uid, id, title, artist, Some(""), None, None, None, None, None, None, None)
        .await
        .unwrap();
    let pending = db.get_pending_scrobbles().await.unwrap();
    let sent = &pending.iter().find(|p| p.id == id).unwrap().play;
    assert_eq!((&*sent.title, &*sent.artist, &sent.album), ("Song", "Bee feat. Cee", &None));
    let credited: Vec<String> = sqlx::query_scalar(&crate::sql!(
        "SELECT name FROM scrobble_artists WHERE scrobble_id = ? ORDER BY position"
    ))
    .bind(id)
    .fetch_all(&db.pool)
    .await
    .unwrap();
    assert_eq!(credited, ["Bee", "Cee"]);
    assert!(!save(db, uid, &listen("Song (Live)", "B", "Al", t0 + 5_010, "copy-d")).await);
    // Saving the form without touching the artist corrects nothing.
    db.update_scrobble(uid, id, None, artist, None, None, None, None, None, None, None, None)
        .await
        .unwrap();
    assert!(!save(db, uid, &listen("Song (Live)", "B", "Al", t0 + 5_010, "copy-e")).await);

    // An import runs the same edits, and is never held.
    let old = listen("Older (Live) - Remastered", "C", "Al", t0 - 900_000, "k4");
    assert!(matches!(
        db.import_listen(uid, &old).await.unwrap(),
        crate::db::ImportOutcome::Inserted
    ));
    assert_eq!(db.held_listens(uid, 10).await.unwrap().1, 0);

    let seen = db.recent_spellings(uid, 100).await.unwrap();
    assert!(seen.iter().any(|s| s.title == "Older (Live) - Remastered" && s.artist == "C"));
    assert!(seen.iter().any(|s| s.artist == "Ólafur Arnald feat. Nils"));
}
