//! Database tests that can only be about SQLite. Everything else is in
//! `tests.rs`, which runs on both backends.
//!
//! What belongs here: opening a database file in the shape of an old release
//! and upgrading it (Postgres begins at v0.126.7, and its upgrades are checked
//! in `pg_live`), and what only SQLite does or can be asked: its query
//! plans, its catalogue and its statement cache.

use super::testing::{empty_url, testdb};
use super::tests::{listen, patched_pair, play, rating};
use super::*;
use crate::ratings::LoveRule;
use std::sync::atomic::{AtomicU32, Ordering};

static N: AtomicU32 = AtomicU32::new(0);

/// A fresh database really ends up with every index, wherever it is created.
///
/// The drift guard in `db::guards` reads the *source*; this reads the
/// *database*. They catch different things: that one fails if a name is missing
/// from the shared list, this one fails if the list is never run, runs in the
/// wrong order, or silently errors — which is how `idx_scrobbles_user_source`
/// would go missing and `save_scrobble` start accepting the same listen twice.
#[tokio::test]
async fn a_fresh_database_has_every_index_the_shape_calls_for() {
    let db = testdb().await;
    let names: Vec<(String,)> = sqlx::query_as(&crate::sql!(
        "SELECT name FROM sqlite_master WHERE type = 'index' ORDER BY name"
    ))
    .fetch_all(&db.pool)
    .await
    .expect("read the index list");
    let have: std::collections::BTreeSet<String> = names.into_iter().map(|(n,)| n).collect();

    for want in [
        // Correctness first — each of these is a rule, not a speed-up.
        "idx_spools_one_per_sitting",
        "idx_notes_user_entity",
        "idx_notes_user_scrobble",
        "idx_notes_user_period",
        "idx_notes_user_line",
        // Then the ones that only make something fast.
        "idx_scrobbles_session",
        "idx_scrobbles_album_release",
        "idx_entities_match",
        "idx_entities_mbid",
        // And one from `init` itself, so this fails loudly if the whole
        // schema stopped being applied rather than only the new step.
        "idx_scrobbles_user_time",
    ] {
        assert!(have.contains(want), "a fresh database is missing {want}; it has {have:?}");
    }
}

/// Open a **real** existing database and prove the migration path survives it.
///
/// Opt-in and `#[ignore]`d: it needs a database nobody else has.
///
/// ```text
/// TAPEDECK_TEST_EXISTING_DB=/path/to/a/COPY/of/scrobbles.db \
///   cargo test --bin tapedeck -- --ignored an_existing_production_database
/// ```
///
/// **Point it at a copy.** It opens the file for writing and runs `init()`,
/// `migrate()` and `indexes()` against it, which is the whole thing being
/// tested.
///
/// Every other migration test in this file builds a pre-version schema by hand,
/// which is exactly the blind spot v0.61.1 fell into: a migration that could not
/// run against a real database crash-looped 297 times while the suite stayed
/// green, because every test starts from an empty file.
#[tokio::test]
#[ignore = "needs TAPEDECK_TEST_EXISTING_DB pointing at a copy of a real database"]
async fn an_existing_production_database_opens_and_keeps_its_listens() {
    let Ok(path) = std::env::var("TAPEDECK_TEST_EXISTING_DB") else {
        panic!("set TAPEDECK_TEST_EXISTING_DB to a COPY of a real scrobbles.db");
    };
    let url = format!("sqlite:{path}");

    async fn count(db: &Database) -> i64 {
        let n: (i64,) = sqlx::query_as(&crate::sql!("SELECT COUNT(*) FROM scrobbles"))
            .fetch_one(&db.pool)
            .await
            .expect("count listens");
        n.0
    }

    let started = std::time::Instant::now();
    let db = Database::new(&url, Arc::new(SecretBox::test_key()))
        .await
        .unwrap_or_else(|e| panic!("an existing database must open: {e}"));
    let opened_in = started.elapsed();

    let listens = count(&db).await;
    println!("opened in {opened_in:?}, {listens} listens");
    assert!(listens > 0, "the database came back empty");

    // The four columns that used to exist only in `migrate()`. On this database
    // they arrived by ALTER long ago; what is being checked is that adding them
    // to `init()` did not disturb anything.
    for (table, col) in [
        ("scrobbles", "chain_variant_id"),
        ("physical_plays", "chain_variant_id"),
        ("physical_releases", "chain_variant_id"),
        ("recommendations", "from_user_id"),
    ] {
        let n: (i64,) = sqlx::query_as(&crate::sql!(&format!(
            "SELECT COUNT(*) FROM pragma_table_info('{table}') WHERE name = '{col}'"
        )))
        .fetch_one(&db.pool)
        .await
        .expect("read the column list");
        assert_eq!(n.0, 1, "{table}.{col} is missing after opening");
    }

    // Opening twice must be a no-op, or the migration is not idempotent — which
    // matters because it runs on every single start.
    drop(db);
    let db2 = Database::new(&url, Arc::new(SecretBox::test_key()))
        .await
        .unwrap_or_else(|e| panic!("a second open must also work: {e}"));
    assert_eq!(count(&db2).await, listens, "reopening changed the listen count");
    println!("reopened cleanly, still {listens} listens");

    // Opening exercises perhaps fifty of the 577 rewritten query sites. These
    // are the heavy readouts, on real data with real edge cases — the thing a
    // synthetic fixture cannot stand in for.
    let uid: (i64,) = sqlx::query_as(&crate::sql!("SELECT MIN(id) FROM users"))
        .fetch_one(&db2.pool)
        .await
        .expect("a user");
    let uid = uid.0;

    let t = std::time::Instant::now();
    let dash = serde_json::to_value(
        db2.get_dashboard_stats(uid, chrono_tz::Tz::UTC, 1).await.expect("dashboard"),
    )
    .unwrap();
    println!("  dashboard        {:>7.0?}  total={}", t.elapsed(), dash["total"]);

    let t = std::time::Instant::now();
    let ranged = serde_json::to_value(
        db2.get_ranged_stats(uid, None, false, &Default::default()).await.expect("ranged stats"),
    )
    .unwrap();
    let totals = &ranged["totals"];
    println!(
        "  stats?range=all  {:>7.0?}  plays={} hours={}",
        t.elapsed(),
        totals["plays"],
        totals["hours"]
    );
    assert!(totals["plays"].as_i64().unwrap_or(0) > 0, "ranged stats came back empty");

    for kind in ["artists", "albums", "tracks"] {
        let t = std::time::Instant::now();
        let rows = db2.chart(uid, kind, None, 10, false).await.expect("chart");
        println!(
            "  chart {kind:<8}   {:>7.0?}  {} rows, top: {}",
            t.elapsed(),
            rows.len(),
            rows.first().map(|r| r.name.as_str()).unwrap_or("—")
        );
    }

    let t = std::time::Instant::now();
    let variants = db2.artists_with_spelling_variants(uid).await.expect("variants");
    println!("  spelling variants{:>7.0?}  {} groups", t.elapsed(), variants.len());
}

/// #197: `USER_ROWS` against the schema itself. A new table that points at
/// `users`, or at anything of a user's, fails here until deletion knows it.
#[tokio::test]
async fn deleting_a_user_covers_every_table() {
    use crate::db::users::{USER_LINKS, USER_ROWS};
    let db = testdb().await;
    // (table, column, points at, on delete)
    let keys: Vec<(String, String, String, String)> = sqlx::query_as(&crate::sql!(
        "SELECT m.name, f.\"from\", f.\"table\", f.on_delete
           FROM sqlite_master m JOIN pragma_foreign_key_list(m.name) f
          WHERE m.type = 'table'",
    ))
    .fetch_all(&db.pool)
    .await
    .unwrap();
    assert!(keys.iter().any(|(t, ..)| t == "user_sources"), "the schema was read");

    let mut wrong = Vec::new();
    for (table, column, target, on_delete) in &keys {
        // The database clears or unlinks these by itself.
        if on_delete == "CASCADE" || on_delete == "SET NULL" {
            continue;
        }
        if USER_LINKS.iter().any(|(t, c)| t == table && c == column) {
            continue;
        }
        let last = USER_ROWS.iter().rposition(|(t, _)| t == table);
        if target == "users" {
            let clause = format!("{column} = ?");
            if !USER_ROWS.iter().any(|(t, rows)| t == table && *rows == clause) {
                wrong.push(format!("{table}.{column} names a user and is never cleared"));
            }
        } else if table != target {
            let Some(first) = USER_ROWS.iter().position(|(t, _)| t == target) else { continue };
            match last {
                None => wrong.push(format!("{table}.{column} points at {target}, never cleared")),
                Some(last) if last > first => {
                    wrong.push(format!("{table} clears after {target}, which it points at"))
                }
                Some(_) => {}
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The same check `an_existing_database_opens_and_gains_period_notes`
/// exists for, aimed at the three columns this release adds. Every other
/// test here starts from an empty file and therefore never runs `migrate()`
/// against a real prior schema, which is exactly how a migration that
/// cannot run on an existing database passes the whole suite.
#[tokio::test]
async fn an_existing_database_gains_the_playback_columns() {
    let n = N.fetch_add(1, Ordering::SeqCst);
    let path = std::env::temp_dir().join(format!("td-oldplay-{}-{}.db", std::process::id(), n));
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{}", path.display(), suffix));
    }

    // A `scrobbles` table with a listen in it and none of the new columns.
    {
        let pool = sqlx::SqlitePool::connect(&format!("sqlite:{}?mode=rwc", path.display()))
            .await
            .unwrap();
        for ddl in [
            // The v0.65 shape, minus only the three columns this release
            // adds. Everything `migrate()` fills in on its own is left out
            // so those paths run too.
            "CREATE TABLE scrobbles (id INTEGER PRIMARY KEY AUTOINCREMENT, user_id INTEGER,
                     title TEXT NOT NULL, artist TEXT NOT NULL, artist_credit TEXT,
                     album TEXT, timestamp INTEGER NOT NULL, duration INTEGER,
                     source_id TEXT NOT NULL, source_name TEXT NOT NULL,
                     status TEXT NOT NULL DEFAULT 'pending',
                     skipped BOOLEAN NOT NULL DEFAULT FALSE,
                     caa_id INTEGER, caa_release_mbid TEXT,
                     language TEXT, genres TEXT, release_year INTEGER,
                     artwork_url TEXT, source_ref INTEGER, spotify_track_id TEXT,
                     container TEXT, source_quality TEXT,
                     dsd_to_pcm_converted BOOLEAN,
                     delivery_sample_rate INTEGER, delivery_bit_depth INTEGER,
                     chain_variant_id INTEGER,
                     UNIQUE(user_id, source_id, source_name))",
            "INSERT INTO scrobbles (user_id, title, artist, timestamp, source_id, source_name)
                     VALUES (1, 'Xtal', 'Aphex Twin', 1700000000, 'old-1', 'test')",
        ] {
            sqlx::query(&crate::sql!(ddl)).execute(&pool).await.unwrap();
        }
        pool.close().await;
    }

    let db = Database::new(&format!("sqlite:{}", path.display()), Arc::new(SecretBox::test_key()))
        .await
        .expect("an existing database must open");

    // The listen that was already there is untouched and readable — which
    // also proves `SELECT *` still maps onto `ScrobbleRecord`.
    let rows = db.get_recent_scrobbles(1, 10, 0, None, None, None, None, None, None).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].title, "Xtal");
    assert_eq!(rows[0].listened_ms, None, "an old listen cannot have reported this");

    // And the columns the migration was for actually work afterwards.
    db.set_listen_playback(
        1,
        "old-1",
        "test",
        &PlaybackReport { listened_ms: Some(1500), ..Default::default() },
    )
    .await
    .unwrap();
    let rows = db.get_recent_scrobbles(1, 10, 0, None, None, None, None, None, None).await.unwrap();
    assert_eq!(rows[0].listened_ms, Some(1500));
}

/// An existing database gains the Patch schema and the sharing switch.
///
/// Two things this pins, and both are the v0.61.1 trap in waiting.
/// `signal_chains.shared` is a migrated column, so anything in `init()`
/// that *references* it — an index, a partial index, a view — fails on
/// every database that has data in it while passing on a fresh one. And
/// the Patch tables are created in `init()` with `IF NOT EXISTS`, which is
/// only safe because they are wholly new: none of them may ever come to
/// depend on a column `migrate()` adds.
///
/// The default is the half worth asserting. `shared` must come back
/// **false** for a chain that predates the column: nobody consents to
/// publishing their listening by upgrading a binary.
#[tokio::test]
async fn an_existing_database_gains_the_patch_schema() {
    let n = N.fetch_add(1, Ordering::SeqCst);
    let path = std::env::temp_dir().join(format!("td-oldpatch-{}-{}.db", std::process::id(), n));
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{}", path.display(), suffix));
    }

    // A chain from before any of this existed, with hours on it.
    {
        let pool = sqlx::SqlitePool::connect(&format!("sqlite:{}?mode=rwc", path.display()))
            .await
            .unwrap();
        for ddl in [
            "CREATE TABLE users (id INTEGER PRIMARY KEY AUTOINCREMENT,
                     username TEXT UNIQUE NOT NULL, display_name TEXT,
                     password_hash TEXT NOT NULL, role TEXT NOT NULL DEFAULT 'user',
                     created_at INTEGER NOT NULL)",
            "INSERT INTO users (id, username, password_hash, created_at)
                     VALUES (1, 'ash', 'x', 1700000000)",
            "CREATE TABLE signal_chains (id INTEGER PRIMARY KEY AUTOINCREMENT,
                     user_id INTEGER NOT NULL REFERENCES users(id),
                     name TEXT NOT NULL, description TEXT,
                     components JSON NOT NULL DEFAULT '[]',
                     listening_context TEXT NOT NULL DEFAULT 'unknown',
                     is_active BOOLEAN DEFAULT TRUE, total_hours REAL DEFAULT 0,
                     created_at INTEGER NOT NULL, UNIQUE(user_id, name))",
            "INSERT INTO signal_chains (user_id, name, created_at)
                     VALUES (1, 'Desk Reference', 1700000000)",
        ] {
            sqlx::query(&crate::sql!(ddl)).execute(&pool).await.unwrap();
        }
        pool.close().await;
    }

    let db = Database::new(&format!("sqlite:{}", path.display()), Arc::new(SecretBox::test_key()))
        .await
        .expect("an existing database must open");

    // The chain that was already there kept its name and is **not** shared.
    let (name, shared): (String, bool) =
        sqlx::query_as(&crate::sql!("SELECT name, shared FROM signal_chains WHERE user_id = 1"))
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(name, "Desk Reference");
    assert!(!shared, "a chain that predates the column must not be published by an upgrade");

    // Nobody is published by an upgrade. This is the half that only a
    // migrated database can prove: on a fresh one the column comes from
    // `init()` and its default is never tested against a row that already
    // existed.
    let (published,): (i64,) =
        sqlx::query_as(&crate::sql!("SELECT federation_enabled FROM users WHERE id = 1"))
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(
        published, 0,
        "an account that predates the column must not become discoverable by an upgrade"
    );

    // And every Patch table is there to be written to.
    for table in [
        "actors",
        "remote_actors",
        "patches",
        "activities",
        "activity_deliveries",
        "inbox_activities",
    ] {
        let (n,): (i64,) = sqlx::query_as(&crate::sql!(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?"
        ))
        .bind(table)
        .fetch_one(&db.pool)
        .await
        .unwrap();
        assert_eq!(n, 1, "{} must exist on a migrated database", table);
    }

    // A patch with both ends named on one side is refused by the CHECK,
    // which is what stops an edge that means two different things at once.
    let bad = sqlx::query(&crate::sql!(
        "INSERT INTO patches (uuid, follower_user_id, follower_actor_id, target_user_id,
                                  state, created_at, updated_at)
             VALUES ('u1', 1, 1, 1, 'pending', 1, 1)",
    ))
    .execute(&db.pool)
    .await;
    assert!(bad.is_err(), "a patch cannot have a local and a remote follower");
}

/// Opening a database that an *older* Tapedeck wrote.
///
/// Every test above starts from `Database::new` on an empty file, which
/// takes the `init()` path and never exercises `migrate()` against a real
/// prior schema — so a migration that cannot run on an existing database
/// passes the whole suite and fails on every install that has data in it.
/// v0.61.0 shipped exactly that: an index on `notes(period_key)` in
/// `init()`, which runs *before* `migrate()` adds the column, propagating
/// with `?` so the process exited and systemd restarted it forever.
#[tokio::test]
async fn an_existing_database_opens_and_gains_period_notes() {
    let n = N.fetch_add(1, Ordering::SeqCst);
    let path = std::env::temp_dir().join(format!("td-old-{}-{}.db", std::process::id(), n));
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{}", path.display(), suffix));
    }

    // The pre-v0.61.0 shape of every table the notes migration touches,
    // including the CHECK that the rebuild exists to widen.
    {
        let pool = sqlx::SqlitePool::connect(&format!("sqlite:{}?mode=rwc", path.display()))
            .await
            .unwrap();
        for ddl in [
            "CREATE TABLE users (id INTEGER PRIMARY KEY AUTOINCREMENT, username TEXT NOT NULL,
                     email TEXT, password_hash TEXT NOT NULL, role TEXT NOT NULL DEFAULT 'user',
                     created_at INTEGER NOT NULL DEFAULT 0, settings TEXT)",
            "CREATE TABLE entities (id INTEGER PRIMARY KEY AUTOINCREMENT, kind TEXT NOT NULL,
                     name TEXT NOT NULL, artist_name TEXT NOT NULL DEFAULT '', mbid TEXT)",
            "CREATE TABLE scrobbles (id INTEGER PRIMARY KEY AUTOINCREMENT, user_id INTEGER,
                     title TEXT NOT NULL, artist TEXT NOT NULL, timestamp INTEGER NOT NULL,
                     source_id TEXT NOT NULL, source_name TEXT NOT NULL)",
            "CREATE TABLE notes (
                     id INTEGER PRIMARY KEY AUTOINCREMENT,
                     user_id INTEGER NOT NULL REFERENCES users(id),
                     entity_id INTEGER REFERENCES entities(id),
                     scrobble_id INTEGER REFERENCES scrobbles(id),
                     body_md TEXT NOT NULL,
                     visibility TEXT NOT NULL DEFAULT 'private',
                     created_at INTEGER NOT NULL,
                     updated_at INTEGER NOT NULL,
                     CHECK ((entity_id IS NULL) <> (scrobble_id IS NULL)))",
            "CREATE TABLE note_revisions (id INTEGER PRIMARY KEY AUTOINCREMENT,
                     note_id INTEGER NOT NULL REFERENCES notes(id), body_md TEXT NOT NULL,
                     created_at INTEGER NOT NULL)",
            "INSERT INTO users (id, username, password_hash) VALUES (1, 'ashwin', 'x')",
            "INSERT INTO entities (id, kind, name) VALUES (1, 'release', 'Untrue')",
            "INSERT INTO notes (user_id, entity_id, body_md, visibility, created_at, updated_at)
                     VALUES (1, 1, 'what I thought in 2026', 'private', 100, 100)",
        ] {
            sqlx::query(&crate::sql!(ddl)).execute(&pool).await.unwrap();
        }
        pool.close().await;
    }

    // The whole point: this is what systemd was running in a loop.
    let db = Database::new(&format!("sqlite:{}", path.display()), Arc::new(SecretBox::test_key()))
        .await
        .expect("an existing database must open");

    // The note that was already there survived the table rebuild.
    let kept = db.note_for_entity(1, 1).await.unwrap().expect("the old note is still there");
    assert_eq!(kept.body_md, "what I thought in 2026");
    assert!(kept.period_key.is_none());

    // And the thing the migration was for actually works afterwards.
    let target = NoteTarget::period("month", "2026-08").unwrap();
    db.upsert_note(1, &target, "the month Bach took over", "private").await.unwrap();
    let found = db.note_for_period(1, "month:2026-08").await.unwrap().expect("period note");
    assert_eq!(found.body_md, "the month Bach took over");
}

/// A database on the previous release opens and gains pins.
///
/// The third CHECK rebuild, and the same check
/// `an_existing_database_opens_and_gains_period_notes` exists for — every
/// other test in this file starts from an empty file, takes the `init()`
/// path, and therefore never runs `migrate()` against a real prior schema.
/// That is exactly how a migration that cannot run on an existing database
/// passes the whole suite, which is what v0.61.1 was.
///
/// The prior schema here is the **three-target** one, CHECK and all: a
/// `line_key` added by `ALTER TABLE` would sit under a constraint that
/// counts three targets and would reject every pin as having none.
#[tokio::test]
async fn an_existing_database_opens_and_gains_pinned_lines() {
    let n = N.fetch_add(1, Ordering::SeqCst);
    let path = std::env::temp_dir().join(format!("td-oldpin-{}-{}.db", std::process::id(), n));
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{}", path.display(), suffix));
    }

    {
        let pool = sqlx::SqlitePool::connect(&format!("sqlite:{}?mode=rwc", path.display()))
            .await
            .unwrap();
        for ddl in [
            "CREATE TABLE users (id INTEGER PRIMARY KEY AUTOINCREMENT, username TEXT NOT NULL,
                     email TEXT, password_hash TEXT NOT NULL, role TEXT NOT NULL DEFAULT 'user',
                     created_at INTEGER NOT NULL DEFAULT 0, settings TEXT)",
            "CREATE TABLE entities (id INTEGER PRIMARY KEY AUTOINCREMENT, kind TEXT NOT NULL,
                     name TEXT NOT NULL, artist_name TEXT NOT NULL DEFAULT '', mbid TEXT)",
            "CREATE TABLE scrobbles (id INTEGER PRIMARY KEY AUTOINCREMENT, user_id INTEGER,
                     title TEXT NOT NULL, artist TEXT NOT NULL, timestamp INTEGER NOT NULL,
                     source_id TEXT NOT NULL, source_name TEXT NOT NULL)",
            "CREATE TABLE notes (
                     id INTEGER PRIMARY KEY AUTOINCREMENT,
                     user_id INTEGER NOT NULL REFERENCES users(id),
                     entity_id INTEGER REFERENCES entities(id),
                     scrobble_id INTEGER REFERENCES scrobbles(id),
                     period_key TEXT,
                     body_md TEXT NOT NULL,
                     visibility TEXT NOT NULL DEFAULT 'private',
                     created_at INTEGER NOT NULL,
                     updated_at INTEGER NOT NULL,
                     CHECK ((entity_id IS NOT NULL) + (scrobble_id IS NOT NULL)
                            + (period_key IS NOT NULL) = 1))",
            "CREATE TABLE note_revisions (id INTEGER PRIMARY KEY AUTOINCREMENT,
                     note_id INTEGER NOT NULL REFERENCES notes(id), body_md TEXT NOT NULL,
                     created_at INTEGER NOT NULL)",
            "INSERT INTO users (id, username, password_hash) VALUES (1, 'ashwin', 'x')",
            "INSERT INTO entities (id, kind, name) VALUES (1, 'release', 'Untrue')",
            "INSERT INTO notes (user_id, entity_id, body_md, visibility, created_at, updated_at)
                     VALUES (1, 1, 'what I thought in 2026', 'private', 100, 100)",
            "INSERT INTO notes (user_id, period_key, body_md, visibility, created_at, updated_at)
                     VALUES (1, 'month:2026-08', 'the month Bach took over', 'private', 100, 100)",
        ] {
            sqlx::query(&crate::sql!(ddl)).execute(&pool).await.unwrap();
        }
        pool.close().await;
    }

    let db = Database::new(&format!("sqlite:{}", path.display()), Arc::new(SecretBox::test_key()))
        .await
        .expect("an existing database must open");

    // Both older targets survived the rebuild, with their own targets
    // intact — the insert names its columns on both sides precisely so a
    // period note does not come back as an entity one.
    let kept = db.note_for_entity(1, 1).await.unwrap().expect("the old note is still there");
    assert_eq!(kept.body_md, "what I thought in 2026");
    assert!(kept.line_key.is_none());
    let month = db.note_for_period(1, "month:2026-08").await.unwrap().expect("period note");
    assert_eq!(month.body_md, "the month Bach took over");

    // And the thing the migration was for actually works afterwards.
    let target = NoteTarget::line("Burial", "Archangel", 12).unwrap();
    db.upsert_note(1, &target, "the whole record turns here", "private").await.unwrap();
    let pins = db.pins_for_track(1, "burial", "  ARCHANGEL ").await.unwrap();
    assert_eq!(pins.len(), 1, "a pin is found under any spelling of the fold");
    assert_eq!(pins[0].body_md, "the whole record turns here");
    assert_eq!(
        NoteTarget::line_number(pins[0].line_key.as_deref().unwrap()),
        Some(12),
        "the line number survives the round trip"
    );
    assert_eq!(
        NoteTarget::line_names(pins[0].line_label.as_deref().unwrap()),
        Some(("Burial", "Archangel")),
        "and so does the spelling, which the folded key cannot carry"
    );
}

/// The same check for `equipment.status`, and for the same reason: every
/// other test in this file starts from an empty file, which takes the
/// `init()` path and never exercises `migrate()` against a real prior
/// schema. A column added only to `init()` opens fine here and crash-loops
/// on every database that already exists.
#[tokio::test]
async fn an_existing_database_gains_the_gear_status_column() {
    let n = N.fetch_add(1, Ordering::SeqCst);
    let path = std::env::temp_dir().join(format!("td-oldgear-{}-{}.db", std::process::id(), n));
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{}", path.display(), suffix));
    }

    // The pre-status shape, with a row already in it.
    {
        let pool = sqlx::SqlitePool::connect(&format!("sqlite:{}?mode=rwc", path.display()))
            .await
            .unwrap();
        for ddl in [
            "CREATE TABLE users (id INTEGER PRIMARY KEY AUTOINCREMENT, username TEXT NOT NULL,
                     email TEXT, password_hash TEXT NOT NULL, role TEXT NOT NULL DEFAULT 'user',
                     created_at INTEGER NOT NULL DEFAULT 0, settings TEXT)",
            "CREATE TABLE equipment (id INTEGER PRIMARY KEY AUTOINCREMENT,
                     user_id INTEGER NOT NULL REFERENCES users(id),
                     name TEXT NOT NULL, type TEXT NOT NULL, brand TEXT, model TEXT,
                     total_hours REAL DEFAULT 0, first_used INTEGER, last_used INTEGER,
                     notes TEXT, purchased_at INTEGER, UNIQUE(user_id, name))",
            "INSERT INTO users (id, username, password_hash) VALUES (1, 'ashwin', 'x')",
            "INSERT INTO equipment (user_id, name, type, brand, notes)
                     VALUES (1, 'HD 650', 'headphones', 'Sennheiser', 'the good pads')",
        ] {
            sqlx::query(&crate::sql!(ddl)).execute(&pool).await.unwrap();
        }
        pool.close().await;
    }

    let db = Database::new(&format!("sqlite:{}", path.display()), Arc::new(SecretBox::test_key()))
        .await
        .expect("an existing database must open");

    let gear = db.get_equipment(1).await.unwrap();
    assert_eq!(gear.len(), 1);
    assert_eq!(gear[0].name, "HD 650");
    assert!(gear[0].status.is_none(), "nothing has been said about it yet");

    // And the column is writable, which is the half the migration is for.
    db.update_equipment(
        1,
        gear[0].id,
        "HD 650",
        "headphones",
        Some("Sennheiser"),
        None,
        Some("the good pads"),
        None,
        Some("sold"),
        crate::db::gear::GearDates { left_at: Some(Some(1_762_000_000)), due_back: None },
    )
    .await
    .unwrap();
    let after = db.get_equipment(1).await.unwrap();
    assert_eq!(after[0].status.as_deref(), Some("sold"));
    assert_eq!(after[0].left_at, Some(1_762_000_000), "and so are the v0.140.0 dates");
    assert_eq!(after[0].notes.as_deref(), Some("the good pads"));
}

/// An existing database has entities with no `match_key`, and it is the one
/// that needs it most — the split loves this release exists to reunite are
/// already sitting in it.
///
/// The same check `an_existing_database_opens_and_gains_period_notes` exists
/// for. Every other test starts from an empty file and so never runs
/// `migrate()` against a real prior schema, which is precisely how a
/// migration that cannot run on an existing database passes the whole suite
/// (v0.61.1).
#[tokio::test]
async fn an_existing_database_gains_the_forgiving_entity_key() {
    let n = N.fetch_add(1, Ordering::SeqCst);
    let path = std::env::temp_dir().join(format!("td-oldent-{}-{}.db", std::process::id(), n));
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{}", path.display(), suffix));
    }

    // The pre-v0.69 `entities` shape: no `match_key`, and two rows that are
    // the same recording under two spellings — the reported bug, already in
    // the database.
    {
        let pool = sqlx::SqlitePool::connect(&format!("sqlite:{}?mode=rwc", path.display()))
            .await
            .unwrap();
        for ddl in [
            "CREATE TABLE entities (id INTEGER PRIMARY KEY AUTOINCREMENT,
                     kind TEXT NOT NULL, name TEXT NOT NULL,
                     artist_name TEXT NOT NULL DEFAULT '',
                     entity_key TEXT NOT NULL UNIQUE, mbid TEXT, image_url TEXT,
                     created_at INTEGER NOT NULL)",
            "INSERT INTO entities (kind, name, artist_name, entity_key, created_at)
                     VALUES ('recording','Archangel','Burial','recording|burial|archangel',1)",
            "INSERT INTO entities (kind, name, artist_name, entity_key, created_at)
                     VALUES ('recording','Archangel','Burial feat. Someone',
                             'recording|burial feat. someone|archangel',1)",
        ] {
            sqlx::query(&crate::sql!(ddl)).execute(&pool).await.unwrap();
        }
        pool.close().await;
    }

    let db = Database::new(&format!("sqlite:{}", path.display()), Arc::new(SecretBox::test_key()))
        .await
        .expect("an existing database must open");

    // Backfilled, not left null — the rows that were already there are the
    // ones the fold has to recognise.
    let keys: Vec<(i64, Option<String>)> =
        sqlx::query_as(&crate::sql!("SELECT id, match_key FROM entities ORDER BY id"))
            .fetch_all(&db.pool)
            .await
            .unwrap();
    assert_eq!(keys.len(), 2);
    for (id, k) in &keys {
        assert_eq!(
            k.as_deref(),
            Some("recording|burial|archangel"),
            "entity {id} folds to the same key"
        );
    }

    // The index is non-unique on purpose: both rows above carry the same
    // folded key, so a unique one would refuse to be created on exactly the
    // databases that need it.
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    db.set_love(uid, 1, true).await.unwrap();

    // A third spelling now resolves onto the *first* row rather than making
    // a fourth, and inherits its love.
    let again =
        db.upsert_entity("recording", "Archangel", "BURIAL  FEAT. SOMEONE", None).await.unwrap();
    assert_eq!(again, 1, "resolved to the earliest of the two, deterministically");
    assert!(db.is_loved(uid, again).await.unwrap());
}

/// An existing database gains the stable ids a replica reconciles on — and so
/// does every row written afterwards.
///
/// The second half is the one that matters. The columns are easy; what fails
/// silently is an `INSERT` site that was not updated to bind one, because the
/// column is nullable and nothing errors — the row is simply invisible to any
/// future reconciliation, and it stays that way. So this asserts a *new* row of
/// every kind carries an id, not just a migrated one.
///
/// Same shape and the same reason as `an_existing_database_gains_the_gear_status_column`:
/// every other test starts from an empty file, takes the `init()` path and never
/// exercises `migrate()` against a real prior schema. That is the v0.61.1 blind
/// spot — 297 restarts in 26 minutes while the suite stayed green.
#[tokio::test]
async fn an_existing_database_gains_stable_ids_and_keeps_minting_them() {
    let n = N.fetch_add(1, Ordering::SeqCst);
    let path = std::env::temp_dir().join(format!("td-olduuid-{}-{}.db", std::process::id(), n));
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{}", path.display(), suffix));
    }

    // The pre-uuid shape, with a row in each table that is getting one.
    {
        let pool = sqlx::SqlitePool::connect(&format!("sqlite:{}?mode=rwc", path.display()))
            .await
            .unwrap();
        for ddl in [
            "CREATE TABLE users (id INTEGER PRIMARY KEY AUTOINCREMENT, username TEXT NOT NULL,
                 password_hash TEXT NOT NULL, role TEXT NOT NULL DEFAULT 'user',
                 created_at INTEGER NOT NULL DEFAULT 0, settings TEXT)",
            "CREATE TABLE equipment (id INTEGER PRIMARY KEY AUTOINCREMENT,
                 user_id INTEGER NOT NULL REFERENCES users(id),
                 name TEXT NOT NULL, type TEXT NOT NULL, brand TEXT, model TEXT,
                 total_hours REAL DEFAULT 0, first_used INTEGER, last_used INTEGER,
                 notes TEXT, purchased_at INTEGER, UNIQUE(user_id, name))",
            "CREATE TABLE signal_chains (id INTEGER PRIMARY KEY AUTOINCREMENT,
                 user_id INTEGER NOT NULL REFERENCES users(id),
                 name TEXT NOT NULL, description TEXT,
                 components TEXT NOT NULL DEFAULT '[]',
                 listening_context TEXT NOT NULL DEFAULT 'unknown', icon TEXT,
                 is_active BOOLEAN DEFAULT TRUE, total_hours REAL DEFAULT 0,
                 created_at INTEGER NOT NULL, UNIQUE(user_id, name))",
            "INSERT INTO users (id, username, password_hash) VALUES (1, 'ashwin', 'x')",
            "INSERT INTO equipment (user_id, name, type, brand, notes)
                 VALUES (1, 'HD 650', 'headphones', 'Sennheiser', 'the good pads')",
            "INSERT INTO signal_chains (user_id, name, created_at)
                 VALUES (1, 'Desk', 0)",
        ] {
            sqlx::query(&crate::sql!(ddl)).execute(&pool).await.unwrap();
        }
        pool.close().await;
    }

    let url = format!("sqlite:{}", path.display());
    let db = Database::new(&url, Arc::new(SecretBox::test_key()))
        .await
        .expect("an existing database must open");

    /// Every row's id, in insertion order, with NULLs kept so a gap is visible.
    async fn ids(db: &Database, table: &str) -> Vec<Option<String>> {
        sqlx::query_scalar::<_, Option<String>>(&crate::sql!(&format!(
            "SELECT uuid FROM {table} ORDER BY id"
        )))
        .fetch_all(&db.pool)
        .await
        .unwrap()
    }

    // The migration half: the rows that predate the column have one now.
    for table in ["equipment", "signal_chains"] {
        let got = ids(&db, table).await;
        assert_eq!(got.len(), 1, "{table}: the row survived the migration");
        assert!(got[0].is_some(), "{table}: a row predating the column was backfilled");
    }
    // And the data came with it, rather than a fresh table wearing the name.
    let gear = db.get_equipment(1).await.unwrap();
    assert_eq!(gear[0].name, "HD 650");
    assert_eq!(gear[0].notes.as_deref(), Some("the good pads"));

    // The half that fails silently: a row written *after* the migration.
    db.upsert_equipment(1, "Bifrost", "dac", Some("Schiit"), None, 0.0, None).await.unwrap();
    db.create_chain(&SignalChain {
        id: None,
        user_id: 1,
        name: "Vinyl".into(),
        description: None,
        components: vec![],
        listening_context: ListeningContext::Active,
        icon: None,
        is_active: true,
        shared: false,
        total_hours: 0.0,
        created_at: 0,
    })
    .await
    .unwrap();

    for table in ["equipment", "signal_chains"] {
        let got = ids(&db, table).await;
        assert_eq!(got.len(), 2, "{table}: the new row landed");
        assert!(
            got.iter().all(|u| u.is_some()),
            "{table}: an INSERT site is not binding an id — the column is nullable, so \
             nothing errors and the row is simply unreconcilable for ever"
        );
        assert_ne!(got[0], got[1], "{table}: two rows must not share an id");
    }

    // Opening runs on every start, so being a no-op the second time is the
    // property that matters — a backfill that re-ran would mint new ids and
    // orphan whatever already referred to the old ones.
    let before = ids(&db, "equipment").await;
    drop(db);
    let db = Database::new(&url, Arc::new(SecretBox::test_key()))
        .await
        .expect("reopening must be idempotent");
    assert_eq!(before, ids(&db, "equipment").await, "a reopen must not re-mint ids");
}

/// An existing database gains a sittings history, and keeps writing one.
///
/// The half that fails silently is the second: every other test in this file
/// starts from `Database::new` on an empty file, which takes the `init()` path
/// and never exercises `migrate()` against a real prior schema — so a migration
/// that cannot run on an existing database passes the whole suite. v0.61.1 is
/// what that costs.
#[tokio::test]
async fn an_existing_database_gains_a_sittings_history() {
    let n = N.fetch_add(1, Ordering::SeqCst);
    let path = std::env::temp_dir().join(format!("td-oldspool-{}-{}.db", std::process::id(), n));
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{}", path.display(), suffix));
    }

    // The pre-history shape: spools with no notes and no guests, members with
    // no presence, and a member row already in it.
    {
        let pool = sqlx::SqlitePool::connect(&format!("sqlite:{}?mode=rwc", path.display()))
            .await
            .unwrap();
        for ddl in [
            "CREATE TABLE users (id INTEGER PRIMARY KEY AUTOINCREMENT, username TEXT NOT NULL,
                 password_hash TEXT NOT NULL, role TEXT NOT NULL DEFAULT 'user',
                 created_at INTEGER NOT NULL DEFAULT 0, settings TEXT, display_name TEXT)",
            "CREATE TABLE spools (id INTEGER PRIMARY KEY AUTOINCREMENT, uuid TEXT NOT NULL UNIQUE,
                 host_user_id INTEGER NOT NULL, title TEXT, started_at INTEGER NOT NULL,
                 ended_at INTEGER, session_uuid TEXT)",
            "CREATE TABLE spool_members (spool_id INTEGER NOT NULL, user_id INTEGER NOT NULL,
                 state TEXT NOT NULL DEFAULT 'invited', joined_at INTEGER,
                 PRIMARY KEY (spool_id, user_id))",
            "INSERT INTO users (id, username, password_hash) VALUES (1, 'ashwin', 'x')",
            "INSERT INTO spools (uuid, host_user_id, title, started_at, ended_at)
                 VALUES ('old', 1, 'An old evening', 100, 200)",
            "INSERT INTO spool_members (spool_id, user_id, state, joined_at)
                 VALUES (1, 1, 'joined', 100)",
        ] {
            sqlx::query(&crate::sql!(ddl)).execute(&pool).await.unwrap();
        }
        pool.close().await;
    }

    let url = format!("sqlite:{}", path.display());
    let db = Database::new(&url, Arc::new(SecretBox::test_key()))
        .await
        .expect("an existing database must open");

    // The migration half: the evening survived, and it has a page now.
    let hist = db.spool_history(1, 50).await.unwrap();
    assert_eq!(hist.len(), 1);
    assert_eq!(hist[0].title.as_deref(), Some("An old evening"));
    assert_eq!(hist[0].notes, None);

    // **No backfill of `present_from`, and that is the correct reading rather
    // than a saving.** NULL means the whole sitting, which is exactly what
    // every member of every existing spool was offered — writing `joined_at`
    // into it would retroactively cut people out of plays they had accepted.
    let view = db.spool_detail("old", 1).await.unwrap().unwrap();
    assert_eq!(view.members.len(), 1);
    assert_eq!(view.members[0].present_from, None);

    // The half that fails silently: a sitting written *after* the migration.
    let them = db.create_user("kim", None, "pw", "user").await.unwrap();
    // Adding somebody carries the consent guard, so the fixture has to be a
    // real patch rather than two accounts that merely exist.
    let patch = db.request_patch(them, 1).await.unwrap();
    db.settle_patch(&patch, 1, true).await.unwrap();
    let uuid = db.start_spool(1, Some("A new one"), &[], &["Tobias".into()]).await.unwrap();
    assert!(db.update_spool(&uuid, 1, None, Some(Some("wrote about it")), None).await.unwrap());
    assert_eq!(db.add_spool_members(&uuid, 1, &[them], Some(500)).await.unwrap(), 1);

    let view = db.spool_detail(&uuid, 1).await.unwrap().unwrap();
    assert_eq!(view.notes.as_deref(), Some("wrote about it"));
    assert_eq!(view.guests, vec!["Tobias".to_string()]);
    let added = view.members.iter().find(|m| m.user_id == them).unwrap();
    assert_eq!(added.present_from, Some(500));
}

/// **A database that predates the columns gains them and starts filling them.**
///
/// Every other test in this file opens an empty file and therefore takes the
/// `init()` path, which means a migration that cannot run against a real prior
/// schema **passes the entire suite** — the v0.61.1 crash loop, 297 restarts in
/// 26 minutes, found in production rather than here.
///
/// The other half it pins is that `SELECT *` still maps onto `ScrobbleRecord`
/// after four columns arrive by `ALTER TABLE` rather than from `init()`, and
/// that the listen already in the table is untouched: nothing backfills these,
/// because the ids were never stored and there is nothing to recover.
#[tokio::test]
async fn an_existing_database_gains_the_client_supplied_mbids() {
    let n = N.fetch_add(1, Ordering::SeqCst);
    let path = std::env::temp_dir().join(format!("td-oldmbid-{}-{}.db", std::process::id(), n));
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{}", path.display(), suffix));
    }

    {
        let pool = sqlx::SqlitePool::connect(&format!("sqlite:{}?mode=rwc", path.display()))
            .await
            .unwrap();
        for ddl in [
            // The shipped shape minus exactly the four columns this adds —
            // including `mbid_release_group`, which was the one being read by
            // three separate sources and written by none.
            "CREATE TABLE scrobbles (id INTEGER PRIMARY KEY AUTOINCREMENT, user_id INTEGER,
                     title TEXT NOT NULL, artist TEXT NOT NULL, artist_credit TEXT,
                     album TEXT, timestamp INTEGER NOT NULL, duration INTEGER,
                     source_id TEXT NOT NULL, source_name TEXT NOT NULL,
                     status TEXT NOT NULL DEFAULT 'pending',
                     skipped BOOLEAN NOT NULL DEFAULT FALSE,
                     mbid_recording TEXT, mbid_release TEXT, mbid_artist TEXT,
                     caa_id INTEGER, caa_release_mbid TEXT, isrc TEXT,
                     UNIQUE(user_id, source_id, source_name))",
            "INSERT INTO scrobbles (user_id, title, artist, timestamp, source_id, source_name,
                     mbid_recording)
                     VALUES (1, 'Xtal', 'Aphex Twin', 1700000000, 'old-1', 'test', 'rec-old')",
        ] {
            sqlx::query(&crate::sql!(ddl)).execute(&pool).await.unwrap();
        }
        pool.close().await;
    }

    let db = Database::new(&format!("sqlite:{}", path.display()), Arc::new(SecretBox::test_key()))
        .await
        .expect("an existing database must open");

    let rows = db.get_recent_scrobbles(1, 10, 0, None, None, None, None, None, None).await.unwrap();
    assert_eq!(rows.len(), 1, "the listen that was already there");
    assert_eq!(rows[0].mbid_recording.as_deref(), Some("rec-old"));
    assert_eq!(
        rows[0].mbid_release_group, None,
        "nothing backfills these — the id was never stored, so there is nothing to recover"
    );

    // And a listen written afterwards carries all four.
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    let mut p = play("Ageispolis", "Aphex Twin", Database::now_secs() as u64);
    p.mbid_release_group = Some("rg-new".into());
    p.mbid_release_track = Some("rt-new".into());
    p.mbid_work = Some("work-new".into());
    p.mbid_album_artist = Some(vec!["aa-new".into()]);
    let source_id = p.source_id.clone();
    db.save_scrobble(uid, &p, None, None, None, None, None, None, None, ListenDisposition::LIVE)
        .await
        .unwrap();

    let rows =
        db.get_recent_scrobbles(uid, 10, 0, None, None, None, None, None, None).await.unwrap();
    let row = rows.iter().find(|r| r.source_id == source_id).expect("the new listen");
    assert_eq!(row.mbid_release_group.as_deref(), Some("rg-new"));
    assert_eq!(row.mbid_release_track.as_deref(), Some("rt-new"));
    assert_eq!(row.mbid_work.as_deref(), Some("work-new"));
    assert_eq!(row.mbid_album_artist.as_deref(), Some(r#"["aa-new"]"#));
}

/// An existing database gains the ratings shape.
///
/// Every other test here opens an empty file and therefore takes the `init()`
/// path, so a migration that cannot run against a real prior schema **passes
/// the whole suite** — the v0.61.1 crash loop, 297 restarts in 26 minutes. This
/// builds the pre-ratings `loves` table by hand, opens it through the normal
/// path, and asserts both that it opens and that what was in it survived with
/// the NULL `source` that keeps it out of every future withdrawal.
#[tokio::test]
async fn an_existing_database_gains_the_ratings_shape() {
    let n = N.fetch_add(1, Ordering::SeqCst);
    let path = std::env::temp_dir().join(format!("td-ratings-mig-{}-{}.db", std::process::id(), n));
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{}", path.display(), suffix));
    }

    {
        let pool = sqlx::SqlitePool::connect(&format!("sqlite:{}?mode=rwc", path.display()))
            .await
            .unwrap();
        // The shape before this feature: no `source` column on `loves`.
        for ddl in [
            "CREATE TABLE users (id INTEGER PRIMARY KEY AUTOINCREMENT, username TEXT)",
            "CREATE TABLE entities (id INTEGER PRIMARY KEY AUTOINCREMENT, kind TEXT NOT NULL,
                 name TEXT NOT NULL, artist_name TEXT NOT NULL DEFAULT '',
                 entity_key TEXT NOT NULL UNIQUE, mbid TEXT, created_at INTEGER NOT NULL)",
            "CREATE TABLE loves (id INTEGER PRIMARY KEY AUTOINCREMENT, user_id INTEGER NOT NULL,
                 entity_id INTEGER NOT NULL, created_at INTEGER NOT NULL,
                 UNIQUE(user_id, entity_id))",
            "INSERT INTO users (id, username) VALUES (1, 'ash')",
            "INSERT INTO entities (id, kind, name, artist_name, entity_key, created_at)
                 VALUES (1, 'recording', 'Xtal', 'Aphex Twin', 'recording|aphex twin|xtal', 1)",
            "INSERT INTO loves (user_id, entity_id, created_at) VALUES (1, 1, 1)",
        ] {
            sqlx::query(&crate::sql!(ddl)).execute(&pool).await.unwrap();
        }
        pool.close().await;
    }

    let db = Database::new(&format!("sqlite:{}", path.display()), Arc::new(SecretBox::test_key()))
        .await
        .expect("an existing database opens");

    // The love that predates the column is still there, and reads NULL — which
    // is the honest value: it was not derived from a rating, so no threshold
    // may ever take it back.
    let source: Option<String> = sqlx::query_scalar(&crate::sql!(
        "SELECT source FROM loves WHERE user_id = 1 AND entity_id = 1"
    ))
    .fetch_one(&db.pool)
    .await
    .expect("the love survived");
    assert_eq!(source, None, "a love that predates ratings is not a rating's to withdraw");

    // And the new table is there and usable. The source row is created through
    // the normal path rather than by hand: `library_ratings.source_id` is a
    // real foreign key, and the pool opens with `foreign_keys(true)`.
    let source = db
        .create_source(1, "plex", "Front room", true, "http://plex", "{}", None, None, "{}")
        .await
        .expect("a source on a migrated database");
    db.upsert_library_ratings(
        1,
        source,
        "plex",
        &[rating("recording", "Aphex Twin", "Xtal", 10.0, 10.0)],
    )
    .await
    .expect("ratings can be stored on a migrated database");
    assert_eq!(db.list_library_ratings(1, 10).await.unwrap().len(), 1);

    // Applying at full marks must not reach the hand-made love.
    let report = db.apply_rating_loves(1, LoveRule::new(1.0, false), false).await.unwrap();
    assert_eq!(report.withdrawn, 0);
    assert_eq!(report.already, 0, "it is unmatched — nothing has been listened to here");
}

/// Why the test above keeps to one connection, and why every index the
/// migrations create says IF NOT EXISTS: SQLite checks a plain CREATE INDEX's
/// name against the connection's cached schema, which another connection's
/// DROP TABLE has made stale; IF NOT EXISTS verifies the schema first and does
/// the right thing.
#[tokio::test]
async fn ddl_on_another_connection_sees_a_stale_schema() {
    let db = testdb().await;
    let mut a = db.pool.acquire().await.unwrap();
    let mut b = db.pool.acquire().await.unwrap();
    for c in [&mut a, &mut b] {
        sqlx::query(&crate::sql!("SELECT 1 FROM radio_presets LIMIT 1"))
            .execute(&mut **c)
            .await
            .unwrap();
    }
    sqlx::query(&crate::sql!("DROP TABLE radio_presets")).execute(&mut *a).await.unwrap();
    sqlx::query(&crate::sql!("CREATE TABLE radio_presets (id INTEGER PRIMARY KEY, user_id INTEGER, station_id TEXT, band TEXT)"))
        .execute(&mut *a)
        .await
        .unwrap();
    let index = "idx_radio_presets_station ON radio_presets(user_id, station_id, band)";
    let plain =
        sqlx::query(&crate::sql!(&format!("CREATE UNIQUE INDEX {index}"))).execute(&mut *b).await;
    assert!(plain.is_err_and(|e| e.to_string().contains("already exists")));
    sqlx::query(&crate::sql!(&format!("CREATE UNIQUE INDEX IF NOT EXISTS {index}")))
        .execute(&mut *b)
        .await
        .unwrap();
    let (n,): (i64,) = sqlx::query_as(&crate::sql!(
        "SELECT COUNT(*) FROM sqlite_master WHERE name = 'idx_radio_presets_station'",
    ))
    .fetch_one(&mut *a)
    .await
    .unwrap();
    assert_eq!(n, 1, "IF NOT EXISTS created it on the new table");
}

/// And it does it in one pass, which the equivalence test above cannot see.
///
/// The plan is the hardware-independent evidence — this project's own rule,
/// after v0.58.0 found a regression a laptop clock could not. Splitting
/// these back into separate queries would keep every number correct and
/// quietly restore seven whole-history scans to the busiest page in the
/// application, which is how v0.70.1 became an outage rather than a slow
/// screen.
#[tokio::test]
async fn the_dashboard_reads_the_history_once_and_builds_no_temp_btree() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();

    let whole = format!(
        "SELECT COUNT(*),
                    SUM(CASE WHEN is_lossless = TRUE THEN 1 ELSE 0 END),
                    SUM(CASE WHEN {FIDELITY_KNOWN} THEN 1 ELSE 0 END),
                    SUM(duration),
                    AVG(quality_score)
               FROM scrobbles WHERE user_id = ? AND skipped = FALSE"
    );
    let recent = "SELECT SUM(CASE WHEN timestamp >= ?2 THEN 1 ELSE 0 END),
                             SUM(CASE WHEN timestamp >= ?3 THEN duration END)
                        FROM scrobbles
                       WHERE user_id = ?1 AND skipped = FALSE AND timestamp >= ?4"
        .to_string();

    for (name, sql, binds) in [("whole history", whole, 1usize), ("today and this week", recent, 4)]
    {
        let explain = format!("EXPLAIN QUERY PLAN {sql}");
        let mut q = sqlx::query_as::<_, (i64, i64, i64, String)>(&explain);
        for _ in 0..binds {
            q = q.bind(uid);
        }
        let plan: Vec<String> =
            q.fetch_all(&db.pool).await.unwrap().into_iter().map(|r| r.3).collect();

        // A `SEARCH … USING INDEX` is the wanted shape; a bare `SCAN` is
        // not, and neither is a sort structure built over every row.
        assert!(
            !plan.iter().any(|l| l.contains("TEMP B-TREE")),
            "the {name} read builds a temp B-tree — that is what the three dropped \
                 COUNT(DISTINCT) queries did, over the whole history, per dashboard load. \
                 Plan:\n{}",
            plan.join("\n")
        );
        assert!(
            plan.iter().any(|l| l.contains("USING INDEX") || l.contains("USING COVERING")),
            "the {name} read is not using an index at all. Plan:\n{}",
            plan.join("\n")
        );
    }
}

/// The album page's "whole record" button must not scan the whole history.
///
/// `album_release_mbid` folds both names in its `WHERE`, which no ordinary
/// index can serve — so before `idx_scrobbles_album_release` the plan was a
/// full pass over every listen the user has. On a Pi with the database on
/// an SD card the first click ran long enough for the tunnel to answer
/// Cloudflare's own 502, while the second, with the pages warm, was fine.
///
/// Asserted on the **plan**, not on a timing, because the timing is a fact
/// about the machine running the test and the plan is not — the rule
/// v0.58.0 arrived at after a laptop failed to reproduce a Pi regression.
/// Nothing about the answer changes when the index is dropped, so a test
/// phrased only about the result would keep passing while the endpoint went
/// back to being unusable.
#[tokio::test]
async fn the_whole_record_lookup_seeks_instead_of_scanning() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    let now = Database::now_secs() as u64;

    // Three listens claiming one release and two claiming another, so the
    // answer is a plurality rather than whatever happens to come first.
    for (i, mbid) in ["rel-a", "rel-a", "rel-a", "rel-b", "rel-b"].iter().enumerate() {
        let mut p = play("Archangel", "Burial", now - 1000 + i as u64);
        p.album = Some("Untrue".into());
        p.mbid_release = Some((*mbid).into());
        db.save_scrobble(
            uid,
            &p,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            ListenDisposition::LIVE,
        )
        .await
        .unwrap();
    }

    // A listen with no release MBID at all is outside the partial index,
    // and must not become the answer.
    let mut bare = play("Archangel", "Burial", now - 10);
    bare.album = Some("Untrue".into());
    db.save_scrobble(uid, &bare, None, None, None, None, None, None, None, ListenDisposition::LIVE)
        .await
        .unwrap();

    // The spelling is folded, so the caller's casing is not the stored one.
    let got = db.album_release_mbid(uid, "  burial ", "UNTRUE").await.unwrap();
    assert_eq!(got.as_deref(), Some("rel-a"), "the plurality release wins");

    async fn plan(db: &Database, sql: &str) -> String {
        let rows: Vec<(i64, i64, i64, String)> =
            sqlx::query_as(&crate::sql!(&format!("EXPLAIN QUERY PLAN {sql}")))
                .fetch_all(&db.pool)
                .await
                .unwrap();
        rows.into_iter().map(|r| r.3).collect::<Vec<_>>().join(" | ")
    }

    // The fix itself: a **seek**, not a scan. Deliberately not asserting on
    // the word "COVERING" — SQLite 3.51 says it and the 3.44 bundled into
    // the binary does not, and the difference is 41 steps against 37. What
    // must never come back is `SCAN scrobbles`.
    let p = plan(
        &db,
        "SELECT mbid_release FROM scrobbles
              WHERE user_id = 1 AND LOWER(TRIM(COALESCE(album_filed_under, artist))) = LOWER(TRIM('Burial'))
                AND LOWER(TRIM(album)) = LOWER(TRIM('Untrue'))
                AND mbid_release IS NOT NULL AND TRIM(mbid_release) != ''
              GROUP BY mbid_release ORDER BY COUNT(*) DESC LIMIT 1",
    )
    .await;
    assert!(
        p.contains("SEARCH scrobbles USING") && p.contains("idx_scrobbles_album_release"),
        "the whole-record lookup should seek idx_scrobbles_album_release, got: {p}"
    );
    assert!(!p.contains("SCAN scrobbles"), "it must not scan the history, got: {p}");

    // And the half that keeps it from becoming v0.59.0 all over again: the
    // partial predicate must keep this index away from the whole-history
    // aggregations, which want a sequential scan on slow storage. If the
    // `WHERE mbid_release IS NOT NULL` is ever dropped, the planner takes
    // it for these too and Statistics gets slower on the hardware that
    // actually runs this.
    for agg in [
        "SELECT LOWER(TRIM(artist)), COUNT(*) FROM scrobbles
              WHERE user_id = 1 AND skipped = FALSE GROUP BY 1 ORDER BY 2 DESC LIMIT 50",
        "SELECT LOWER(TRIM(artist)), LOWER(TRIM(album)), COUNT(*) FROM scrobbles
              WHERE user_id = 1 AND skipped = FALSE GROUP BY 1, 2 ORDER BY 3 DESC LIMIT 50",
    ] {
        let p = plan(&db, agg).await;
        assert!(
            !p.contains("idx_scrobbles_album_release"),
            "an aggregation must not be lured onto the partial index, got: {p}"
        );
    }
}

/// A history imported into a new install is planned as the size it is, on
/// every connection, without a restart (#87).
#[tokio::test]
async fn statistics_refreshed_after_an_import_reach_the_whole_pool() {
    let db = testdb().await;
    let uid = db.create_user("hana", None, "x", "user").await.unwrap();

    // Open the whole pool first, so every connection has read the statistics
    // of an empty database.
    let mut open = Vec::new();
    for _ in 0..5 {
        open.push(db.pool.acquire().await.unwrap());
    }
    drop(open);

    let mut tx = crate::db::begin_write(&db.pool).await.unwrap();
    for n in 0..3_000i64 {
        sqlx::query(&crate::sql!(
            "INSERT INTO scrobbles (user_id, title, artist, timestamp, source_id, source_name)
             VALUES (?, ?, 'A', ?, ?, 'import')",
        ))
        .bind(uid)
        .bind(format!("t{n}"))
        .bind(1_000_000 + n * 200)
        .bind(format!("s{n}"))
        .execute(&mut *tx)
        .await
        .unwrap();
    }
    tx.commit().await.unwrap();

    db.refresh_plan_stats().await;

    let mut open = Vec::new();
    for _ in 0..5 {
        let mut conn = db.pool.acquire().await.unwrap();
        let plan: Vec<(i64, i64, i64, String)> = sqlx::query_as(&crate::sql!(
            "EXPLAIN QUERY PLAN
             UPDATE scrobbles SET company = 'x' WHERE user_id = 1 AND id IN (1, 2, 3)",
        ))
        .fetch_all(&mut *conn)
        .await
        .unwrap();
        assert!(plan[0].3.contains("PRIMARY KEY"), "planned as an empty table: {}", plan[0].3);
        open.push(conn);
    }
}

/// **The Patch screens must not scan the history once per row.**
///
/// Written after v0.80.0 took the real instance down. `patch_artists`,
/// `discover_decks` and `deck_view` each asked, per outer row, for a count
/// or an `EXISTS` keyed on `LOWER(TRIM(artist))` — a join key that is a
/// function of a column, which no index can serve, so each one is a full
/// scan of the whole history *per artist* or *per user*. On a laptop with
/// three listens they were instant. On a 50,000-listen instance they held a
/// pool connection for minutes, and once every connection was held the
/// whole application stopped: sessions could not be validated, the engine
/// could not read its sources, and `auth_status` reported the instance as
/// having no users at all.
///
/// This asserts on the **query plan**, which is hardware-independent, where
/// a timing is not — the rule v0.58.0 arrived at. One `SCAN scrobbles` is
/// the honest cost of a grouped aggregation; two or more means something is
/// being re-scanned per row.
/// The language queue answers the same thing, without scanning per track.
///
/// The old statement got its duration from a correlated subquery joined on
/// `LOWER(TRIM(d.title)) = LOWER(TRIM(s.title))`, which no index can serve
/// — a full scan of the history per candidate. On the real instance that
/// was 357s average and 753s worst, five at a time against a pool of five,
/// for two days. A faster query that answers differently is not a fix, so
/// this runs **the old SQL beside the new method** and compares.
#[tokio::test]
async fn the_language_queue_reads_the_history_twice_and_answers_the_same() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();

    // Three tracks wanting a language, one already resolved, one skipped,
    // and one by the placeholder artist — the four exclusions in the
    // predicate, so a rewrite that drops one is caught here.
    let seed: &[(&str, &str, &str, Option<i64>, Option<&str>, i64)] = &[
        ("Star", "Heize", "Late Autumn", Some(211), None, 0),
        ("Star", "Heize", "Late Autumn", Some(211), None, 0),
        ("Star", "Heize", "Late Autumn", Some(999), None, 0),
        ("Adieu", "Cœur de pirate", "Blonde", Some(184), None, 0),
        ("Adieu", "Cœur de pirate", "Blonde", None, None, 0),
        ("Xtal", "Aphex Twin", "SAW 85-92", None, Some("English/Other"), 0),
        ("Teardrop", "Massive Attack", "Mezzanine", Some(330), Some("English"), 0),
        ("Skipped", "Some Artist", "X", Some(120), None, 1),
        ("Comp", "Various Artists", "X", Some(120), None, 0),
    ];
    for (i, (title, artist, album, dur, lang, skipped)) in seed.iter().enumerate() {
        sqlx::query(&crate::sql!(
            "INSERT INTO scrobbles
                   (user_id, title, artist, album, duration, language, skipped,
                    timestamp, source_id, source_name, status)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 'test', 'imported')",
        ))
        .bind(uid)
        .bind(title)
        .bind(artist)
        .bind(album)
        .bind(dur)
        .bind(lang)
        .bind(skipped)
        .bind(1_760_000_000i64 + i as i64)
        .bind(format!("seed-{i}"))
        .execute(&db.pool)
        .await
        .unwrap();
    }

    // The statement exactly as it was before the rewrite.
    let old_sql = format!(
        "SELECT title, artist, MAX(album) AS album,
                    (SELECT duration FROM scrobbles d
                      WHERE LOWER(TRIM(d.title)) = LOWER(TRIM(s.title))
                        AND LOWER(TRIM(d.artist)) = LOWER(TRIM(s.artist))
                        AND d.duration IS NOT NULL
                      GROUP BY d.duration ORDER BY COUNT(*) DESC LIMIT 1) AS duration,
                    COUNT(*) AS plays
               FROM scrobbles s
              WHERE skipped = FALSE
                AND (language IS NULL OR language = '{}')
                AND TRIM(title) != '' AND TRIM(artist) != ''
                AND LOWER(TRIM(artist)) {NOT_VARIOUS}
              GROUP BY LOWER(TRIM(title)), LOWER(TRIM(artist))
              ORDER BY plays DESC LIMIT ?",
        crate::language::DEFAULT_LANGUAGE
    );
    let mut old: Vec<(String, String, Option<String>, Option<i64>, i64)> =
        sqlx::query_as(&crate::sql!(&old_sql)).bind(50i64).fetch_all(&db.pool).await.unwrap();
    // Flattened to the shape the old statement returned, so the comparison
    // is about the answer rather than about the struct that now carries it.
    let mut new: Vec<(String, String, Option<String>, Option<i64>, i64)> = db
        .tracks_wanting_language(50, 0)
        .await
        .unwrap()
        .into_iter()
        .map(|c| (c.title, c.artist, c.album, c.duration, c.plays))
        .collect();
    old.sort();
    new.sort();
    assert_eq!(new, old, "the rewrite must return what the old statement returned");

    // And it really is answering, not returning an empty set that happens
    // to match a broken `old`.
    assert_eq!(new.len(), 3, "three tracks want a language: {new:?}");
    let star = new.iter().find(|r| r.0 == "Star").unwrap();
    assert_eq!(star.3, Some(211), "the modal duration, not the outlier");
    assert_eq!(star.4, 3, "plays");
    let adieu = new.iter().find(|r| r.0 == "Adieu").unwrap();
    assert_eq!(adieu.3, Some(184), "a track with one known duration keeps it");
    assert!(
        new.iter().all(|r| r.1 != "Various Artists" && r.0 != "Skipped"),
        "the placeholder artist and skips stay out"
    );

    // The count must describe the same population as the listing, or the
    // Settings card cannot reach the end of its own queue.
    assert_eq!(
        db.count_tracks_wanting_language().await.unwrap(),
        new.len() as i64,
        "the count and the listing must agree"
    );

    // And the plan: no correlated subquery, and the history scanned once
    // per statement rather than once per candidate.
    for (name, sql) in [
        (
            "candidates",
            format!(
                "SELECT LOWER(TRIM(title)) || CHAR(31) || LOWER(TRIM(artist)) AS k,
                        title, artist, MAX(album), COUNT(*) AS plays
                   FROM scrobbles WHERE {}
                  GROUP BY LOWER(TRIM(title)), LOWER(TRIM(artist))
                  ORDER BY plays DESC LIMIT 50",
                Database::language_queue_predicate()
            ),
        ),
        (
            "durations",
            "SELECT LOWER(TRIM(title)) || CHAR(31) || LOWER(TRIM(artist)) AS k,
                        duration, COUNT(*) AS n
                   FROM scrobbles
                  WHERE duration IS NOT NULL AND skipped = FALSE
                    AND LOWER(TRIM(title)) || CHAR(31) || LOWER(TRIM(artist)) IN ('a')
                  GROUP BY k, duration"
                .to_string(),
        ),
    ] {
        let rows: Vec<(i64, i64, i64, String)> =
            sqlx::query_as(&crate::sql!(&format!("EXPLAIN QUERY PLAN {sql}")))
                .fetch_all(&db.pool)
                .await
                .unwrap_or_default();
        let plan: Vec<String> = rows.into_iter().map(|r| r.3).collect();
        assert!(
            !plan.iter().any(|l| l.contains("CORRELATED")),
            "{name} has a correlated subquery — that is the bug. Plan:\n{}",
            plan.join("\n")
        );
        let scans = plan.iter().filter(|l| l.contains("SCAN scrobbles")).count();
        assert!(scans <= 1, "{name} scans scrobbles {scans} times. Plan:\n{}", plan.join("\n"));
    }
}

#[tokio::test]
async fn the_patch_screens_scan_the_history_once() {
    let db = testdb().await;
    let (me, them, chain) = patched_pair(&db).await;
    listen(&db, them, Some(chain), "Teardrop", "Massive Attack", 1_760_000_100).await;
    listen(&db, me, None, "Risingson", "Massive Attack", 1_760_000_200).await;

    // The three queries as the handlers issue them, by plan.
    let plans: Vec<(&str, String)> = vec![
        (
            "patch_artists",
            format!(
                "SELECT s.artist, COUNT(*) {} GROUP BY LOWER(TRIM(s.artist)) LIMIT 50",
                Database::PATCH_VISIBLE_LISTENS
            ),
        ),
        (
            "my_artist_plays",
            "SELECT LOWER(TRIM(artist)), COUNT(*) FROM scrobbles
                   WHERE user_id = ? AND skipped = FALSE GROUP BY LOWER(TRIM(artist))"
                .into(),
        ),
        (
            "discover overlap",
            "SELECT s.user_id, s.artist, COUNT(*) FROM scrobbles s
                   JOIN signal_chains c ON c.id = s.chain_id AND c.shared = 1
                  WHERE s.skipped = FALSE GROUP BY s.user_id, LOWER(TRIM(s.artist))"
                .into(),
        ),
    ];

    for (name, sql) in plans {
        let rows: Vec<(i64, i64, i64, String)> =
            sqlx::query_as(&crate::sql!(&format!("EXPLAIN QUERY PLAN {sql}")))
                .bind(me)
                .bind(me)
                .fetch_all(&db.pool)
                .await
                .unwrap_or_default();
        let plan: Vec<String> = rows.into_iter().map(|r| r.3).collect();
        let scans = plan.iter().filter(|l| l.contains("SCAN scrobbles")).count();
        assert!(
            scans <= 1,
            "{name} scans `scrobbles` {scans} times — a correlated subquery keyed on a \
                 function of a column is a full scan per row, which is what took the instance \
                 down. Plan:\n{}",
            plan.join("\n")
        );
        assert!(
            !plan.iter().any(|l| l.contains("CORRELATED")),
            "{name} has a correlated subquery. Plan:\n{}",
            plan.join("\n")
        );
    }
}

/// **The rows already written get folded once, and only once.**
///
/// Every source stored whatever its upstream spelled, so a real history holds
/// `FLAC` beside `flac`. The new listens are handled at the chokepoint; this is
/// the half that reaches the ones already there.
///
/// Pins the marker as well as the fold, because the guard is not cosmetic: the
/// `WHERE` is self-limiting, but *asking* costs a scan of the whole `scrobbles`
/// table and on the real host that is 77,000 rows off an SD card for an answer
/// that cannot change after the first pass.
#[tokio::test]
async fn mixed_codec_casing_is_folded_once_and_the_pass_does_not_run_again() {
    let url = empty_url().await;

    // A history holding both spellings, written by an older binary.
    {
        let db = Database::new(&url, Arc::new(SecretBox::test_key())).await.unwrap();
        let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
        for (i, codec) in ["FLAC", "flac"].iter().enumerate() {
            let p = play("Xtal", "Aphex Twin", Database::now_secs() as u64 - 500 + i as u64 * 100);
            let q = AudioQuality { codec: Some((*codec).into()), ..Default::default() };
            db.save_scrobble(
                uid,
                &p,
                Some(&q),
                None,
                None,
                None,
                None,
                None,
                None,
                ListenDisposition::LIVE,
            )
            .await
            .unwrap();
        }
        // Put the uppercase spelling back, behind `save_scrobble`'s fold, and
        // clear the marker — this is what an existing database looks like.
        sqlx::query(&crate::sql!("UPDATE scrobbles SET codec = 'FLAC' WHERE id = 1"))
            .execute(&db.pool)
            .await
            .unwrap();
        sqlx::query(&crate::sql!("DELETE FROM app_settings WHERE key = 'codec_casing_folded'"))
            .execute(&db.pool)
            .await
            .unwrap();
        let mixed: (i64,) =
            sqlx::query_as(&crate::sql!("SELECT COUNT(DISTINCT codec) FROM scrobbles"))
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(mixed.0, 2, "two spellings of one format, as an old history holds them");
    }

    // Reopening runs the pass.
    {
        let db = Database::new(&url, Arc::new(SecretBox::test_key())).await.unwrap();
        let spellings: Vec<(String,)> = sqlx::query_as(&crate::sql!(
            "SELECT DISTINCT codec FROM scrobbles WHERE codec IS NOT NULL"
        ))
        .fetch_all(&db.pool)
        .await
        .unwrap();
        assert_eq!(spellings.len(), 1, "one format is one spelling");
        assert_eq!(spellings[0].0, "flac");
        assert_eq!(
            db.get_app_setting("codec_casing_folded").await.unwrap().as_deref(),
            Some("1"),
            "and it records that it ran, so a 77k-row scan is not repeated every start"
        );
    }
}

/// A database from before v0.137.0 has a CHECK that knows only FM and DAB.
/// The upgrade rebuilds the table: the presets it held survive, the
/// unique index comes back, and a web station can be saved.
#[tokio::test]
async fn an_old_preset_table_learns_web_stations() {
    let db = testdb().await;
    let me = db.create_user("ashwin", None, "x", "admin").await.unwrap();
    // One connection for the whole old shape. Each pooled connection caches
    // the schema, and a plain CREATE INDEX checks its name against that cache
    // before noticing it is stale: on a connection last used before the DROP,
    // the old index still "exists" (flaky in v0.137.0's CI; see
    // `ddl_on_another_connection_sees_a_stale_schema` below).
    let mut conn = db.pool.acquire().await.unwrap();
    for stmt in [
        "DROP TABLE radio_presets",
        "CREATE TABLE radio_presets (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            user_id INTEGER NOT NULL REFERENCES users(id),
            station_id TEXT NOT NULL,
            name TEXT NOT NULL,
            short_name TEXT,
            band TEXT NOT NULL CHECK (band IN ('fm','dab')),
            dial TEXT,
            city TEXT,
            position INTEGER NOT NULL,
            created_at INTEGER NOT NULL
        )",
        "CREATE UNIQUE INDEX idx_radio_presets_station ON radio_presets(user_id, station_id, band)",
    ] {
        sqlx::query(&crate::sql!(stmt)).execute(&mut *conn).await.unwrap();
    }
    sqlx::query(&crate::sql!(
        "INSERT INTO radio_presets (user_id, station_id, name, band, dial, position, created_at)
         VALUES (?, 'de0.d3c3', 'MDR KULTUR', 'fm', '94.4', 1, 1000)",
    ))
    .bind(me)
    .execute(&mut *conn)
    .await
    .unwrap();
    drop(conn);

    db.migrate().await.unwrap();

    let kept = db.radio_presets(me).await.unwrap();
    assert_eq!(kept.len(), 1);
    assert_eq!((kept[0].name.as_str(), kept[0].dial.as_deref()), ("MDR KULTUR", Some("94.4")));
    let soma = db
        .add_web_preset(
            me,
            &NewWebStation {
                station_id: "web-0123456789ab",
                name: "Groove Salad",
                stream_url: "https://a.example/s",
                homepage: None,
                logo: None,
            },
        )
        .await
        .unwrap()
        .expect("a web station can be saved after the upgrade");
    assert_eq!(soma.position, 2);
    assert!(db.web_presets_supported().await);
    assert!(
        db.add_radio_preset(me, "de0.d3c3", "MDR KULTUR", None, "fm", None, None)
            .await
            .unwrap()
            .is_none(),
        "the unique index came back with the table"
    );
    // Running it again finds nothing to do.
    db.migrate().await.unwrap();
    assert_eq!(db.radio_presets(me).await.unwrap().len(), 2);
}

/// An upgrade that can't complete leaves FM and DAB working and refuses a web
/// station with a reason, not a CHECK failure (#65); the next start completes
/// it.
#[tokio::test]
async fn a_failed_preset_upgrade_refuses_web_stations_with_a_reason() {
    let db = testdb().await;
    let me = db.create_user("ashwin", None, "x", "admin").await.unwrap();
    assert!(db.web_presets_supported().await, "a fresh database holds web stations");
    let mut conn = db.pool.acquire().await.unwrap();
    for stmt in [
        "DROP TABLE radio_presets",
        "CREATE TABLE radio_presets (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            user_id INTEGER NOT NULL REFERENCES users(id),
            station_id TEXT NOT NULL, name TEXT NOT NULL, short_name TEXT,
            band TEXT NOT NULL CHECK (band IN ('fm','dab')),
            dial TEXT, city TEXT, position INTEGER NOT NULL, created_at INTEGER NOT NULL
        )",
        // In the way of the rebuild's CREATE TABLE: the upgrade fails.
        "CREATE TABLE radio_presets_new (x INTEGER)",
    ] {
        sqlx::query(&crate::sql!(stmt)).execute(&mut *conn).await.unwrap();
    }
    drop(conn);

    db.migrate().await.unwrap();
    assert!(!db.web_presets_supported().await);
    let web = NewWebStation {
        station_id: "web-0123456789ab",
        name: "Groove Salad",
        stream_url: "https://a.example/s",
        homepage: None,
        logo: None,
    };
    let refused = db.add_web_preset(me, &web).await.unwrap_err();
    assert!(
        matches!(&refused, sqlx::Error::Protocol(m) if m == WEB_PRESETS_UNAVAILABLE),
        "{refused}"
    );
    assert!(
        db.add_radio_preset(me, "de0.d3c3", "MDR KULTUR", None, "fm", Some("94.4"), None)
            .await
            .unwrap()
            .is_some(),
        "FM still saves"
    );

    // What was in the way is gone; the next start completes the upgrade.
    sqlx::query(&crate::sql!("DROP TABLE radio_presets_new")).execute(&db.pool).await.unwrap();
    db.migrate().await.unwrap();
    assert!(db.web_presets_supported().await);
    assert!(db.add_web_preset(me, &web).await.unwrap().is_some());
    assert_eq!(db.radio_presets(me).await.unwrap().len(), 2, "the FM preset came through");
}

/// SQLite only: Postgres refuses such a time as it is written.
///
/// A listen stored with a time no calendar holds must not stop the settler:
/// its window doubled past what an `i64` holds (Schemathesis, v0.142.0).
#[tokio::test]
async fn a_listen_dated_outside_the_calendar_still_settles() {
    for odd in [i64::MIN, i64::MAX, -663_108_346_734_047_616] {
        let db = testdb().await;
        let uid = db.create_user("wes", None, "x", "user").await.unwrap();
        for ts in [1_760_000_000, 1_760_000_300, odd as u64, 1_760_900_000] {
            listen(&db, uid, None, &format!("t{ts}"), "A", ts).await;
        }
        tokio::time::timeout(std::time::Duration::from_secs(20), db.settle_sessions_now(uid))
            .await
            .expect("settled for ever")
            .unwrap();
        assert_eq!(db.unsettled_session_hours(uid).await.unwrap(), 0, "{odd}");
    }
}

/// **A FLAC that was scored 30 gets the score it should always have had.**
///
/// Ingest called neither `classify_codec` nor anything like it, so a listen
/// arriving with a codec and nothing else was stored with no `format_type` and
/// no `is_lossless` — outside `FIDELITY_KNOWN`, and sent down `compute_score`'s
/// PCM arm with `lossless = false` and a bitrate of zero. 30.0 for a lossless
/// file, which is the bottom of the lossy scale, and `avg_quality` averages
/// exactly that column.
///
/// Three things pinned, because each fails differently:
///
/// * the score moves, which is the point;
/// * **a stated `is_lossless` survives** — the pass respects what a source said
///   for the same reason ingest does, and overruling it here would be worse
///   than the bug, since it would rewrite a client's own statement;
/// * and **a skip is repaired too**. Its stored fidelity is as much a fact as a
///   play's, and leaving one mis-scored makes two stored columns disagree.
#[tokio::test]
async fn a_listen_that_reported_a_codec_and_was_never_classified_gets_scored() {
    let url = empty_url().await;

    {
        let db = Database::new(&url, Arc::new(SecretBox::test_key())).await.unwrap();
        let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
        let now = Database::now_secs() as u64;
        for (i, disposition) in [
            ListenDisposition::LIVE,
            ListenDisposition { imported: false, skipped: true, skip_unknown: false, short: false },
        ]
        .into_iter()
        .enumerate()
        {
            let p = play("Xtal", "Aphex Twin", now - 900 + i as u64 * 300);
            let q = AudioQuality {
                codec: Some("flac".into()),
                bit_depth: Some(16),
                sample_rate: Some(44100),
                ..Default::default()
            };
            db.save_scrobble(uid, &p, Some(&q), None, None, None, None, None, None, disposition)
                .await
                .unwrap();
        }
        // A third that stated its own fidelity, which must survive.
        let p = play("Ageispolis", "Aphex Twin", now - 100);
        let q = AudioQuality {
            codec: Some("flac".into()),
            is_lossless: Some(false),
            ..Default::default()
        };
        db.save_scrobble(
            uid,
            &p,
            Some(&q),
            None,
            None,
            None,
            None,
            None,
            None,
            ListenDisposition::LIVE,
        )
        .await
        .unwrap();

        // What an older binary left behind: a codec, no classification, and a
        // score computed down the wrong arm.
        sqlx::query(&crate::sql!(
            "UPDATE scrobbles SET format_type = NULL, quality_score = 30.0,
                    is_lossless = CASE WHEN title = 'Ageispolis' THEN FALSE ELSE NULL END",
        ))
        .execute(&db.pool)
        .await
        .unwrap();
        sqlx::query(&crate::sql!(
            "DELETE FROM app_settings WHERE key = 'ingest_quality_classified'"
        ))
        .execute(&db.pool)
        .await
        .unwrap();
    }

    {
        let db = Database::new(&url, Arc::new(SecretBox::test_key())).await.unwrap();
        let rows: Vec<(String, bool, Option<String>, Option<bool>, Option<f64>)> =
            sqlx::query_as(&crate::sql!(
                "SELECT title, skipped, format_type, is_lossless, quality_score
               FROM scrobbles ORDER BY timestamp",
            ))
            .fetch_all(&db.pool)
            .await
            .unwrap();
        assert_eq!(rows.len(), 3);

        let (_, skipped, fmt, lossless, score) = &rows[0];
        assert!(!*skipped);
        assert_eq!(fmt.as_deref(), Some("pcm"));
        assert_eq!(*lossless, Some(true), "derived from the codec");
        assert_eq!(*score, Some(100.0), "16/44.1 lossless, where it was stored as 30");

        let (_, skipped, fmt, _, score) = &rows[1];
        assert!(*skipped, "the skipped one");
        assert_eq!(fmt.as_deref(), Some("pcm"), "a skip's fidelity is a fact too");
        assert_eq!(*score, Some(100.0));

        let (title, _, _, lossless, score) = &rows[2];
        assert_eq!(title, "Ageispolis");
        assert_eq!(*lossless, Some(false), "what the client stated is not overruled");
        // Lossy by its own statement and no bitrate: since #162 that is not
        // guessed at, where it used to be the bottom of the MP3 scale.
        assert_eq!(*score, None, "and its score follows its own statement");

        assert_eq!(
            db.get_app_setting("ingest_quality_classified").await.unwrap().as_deref(),
            Some("1"),
            "recorded, so a whole-table scan is not repeated every start"
        );
    }
}
