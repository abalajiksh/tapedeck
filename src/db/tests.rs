use super::*;
use crate::ratings::LoveRule;
use std::sync::atomic::{AtomicU32, Ordering};

static N: AtomicU32 = AtomicU32::new(0);

async fn testdb() -> Database {
    let n = N.fetch_add(1, Ordering::SeqCst);
    let path = std::env::temp_dir().join(format!("td-test-{}-{}.db", std::process::id(), n));
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{}", path.display(), suffix));
    }
    Database::new(&format!("sqlite:{}", path.display()), Arc::new(SecretBox::test_key()))
        .await
        .unwrap()
}

/// An album page resolves its artist's entity on every view, so looking up one
/// that already exists must not queue behind a writer.
#[tokio::test]
async fn finding_a_known_entity_waits_for_no_writer() {
    let db = testdb().await;
    let mbid = Some("0bfba3d3-6a04-4779-bb0a-df07df5b0558");
    let id = db.upsert_entity("artist", "Nina Simone", "", mbid).await.unwrap();
    let writer = crate::db::begin_write(&db.pool).await.unwrap();
    let again = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        db.upsert_entity("artist", "Nina Simone", "", mbid),
    )
    .await
    .expect("waited for the write lock");
    assert_eq!(again.unwrap(), id);
    writer.rollback().await.unwrap();
}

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
    let names: Vec<(String,)> =
        sqlx::query_as("SELECT name FROM sqlite_master WHERE type = 'index' ORDER BY name")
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

/// The dedup backstop is a *constraint*, so it is tested as one.
///
/// `save_scrobble` asks `exists` before inserting, and the UNIQUE behind it is
/// what makes that safe against a race rather than merely usually right. It is
/// declared inline in `init()`'s `CREATE TABLE`, so it carries whatever name
/// the engine chooses — which is why this asserts the *behaviour* and not an
/// index called `idx_scrobbles_user_source`. That name is a historical one
/// `migrate()` gives to databases predating the `user_id` column.
#[tokio::test]
async fn a_fresh_database_refuses_the_same_listen_twice_at_the_constraint() {
    let db = testdb().await;
    let insert =
        "INSERT INTO scrobbles (user_id, title, artist, timestamp, source_id, source_name, status)
                  VALUES (1, 'Xtal', 'Aphex Twin', 100, 'src-1', 'test', 'imported')";
    sqlx::query(insert).execute(&db.pool).await.expect("the first insert is fine");
    let again = sqlx::query(insert).execute(&db.pool).await;
    assert!(
        again.is_err(),
        "a second listen with the same (user_id, source_id, source_name) was accepted — \
         the dedup constraint is missing, and `exists` is on its own"
    );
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
        let n: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM scrobbles")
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
        let n: (i64,) = sqlx::query_as(&format!(
            "SELECT COUNT(*) FROM pragma_table_info('{table}') WHERE name = '{col}'"
        ))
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
    let uid: (i64,) =
        sqlx::query_as("SELECT MIN(id) FROM users").fetch_one(&db2.pool).await.expect("a user");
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

/// A build refuses a URL it cannot serve, in words, before it tries to connect.
///
/// The failure this prevents is a driver error twenty frames down when the real
/// answer is "you want the other build". Only checkable in the SQLite
/// direction here, because the Postgres build compiles this module out.
#[tokio::test]
async fn a_build_refuses_a_url_for_the_other_backend() {
    // `Database` is not Debug, so match rather than `expect_err`.
    let msg =
        match Database::new("postgres://u:p@localhost/tapedeck", Arc::new(SecretBox::test_key()))
            .await
        {
            Ok(_) => panic!("a SQLite build must not accept a postgres URL"),
            Err(e) => e.to_string(),
        };
    assert!(msg.contains("SQLite"), "should name the build it is: {msg}");
    assert!(msg.contains("sqlite"), "should name the scheme it accepts: {msg}");
    assert!(msg.contains("--features postgres"), "should point at the other build: {msg}");
}

fn play(title: &str, artist: &str, ts: u64) -> Play {
    Play::new(title.into(), artist.into(), ts, format!("src-{ts}"), "test".into())
}

/// Save one live listen with nothing around it.
async fn save_live(db: &Database, uid: i64, p: &Play) {
    db.save_scrobble(uid, p, None, None, None, None, None, None, None, ListenDisposition::LIVE)
        .await
        .unwrap();
}

/// The genre trajectory's periods: the year (or month) a listen falls in at
/// the listener's offset. A listen at 23:30 UTC on New Year's Eve is 2025 an
/// hour east of Greenwich and 2024 at it. `pg_live` holds Postgres, which has
/// no `strftime`, to these same answers.
#[tokio::test]
async fn trajectory_periods_follow_the_listeners_offset() {
    let db = testdb().await;
    let me = db.setup_admin("tester", None, "x").await.unwrap();
    for (i, ts) in [1_735_687_800u64, 1_749_988_800, 1_677_664_800].into_iter().enumerate() {
        db.save_scrobble(
            me,
            &play(&format!("t{i}"), "Artist", ts),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            Default::default(),
        )
        .await
        .unwrap();
    }
    sqlx::query("UPDATE scrobbles SET genres = '[\"Ambient\",\"idm\"]' WHERE user_id = ?")
        .bind(me)
        .execute(&db.pool)
        .await
        .unwrap();

    let years = db.listens_by_period(me, 1.0, false).await.unwrap();
    assert_eq!(years, [("2023".to_string(), 1, 1), ("2025".to_string(), 2, 2)]);
    let utc = db.listens_by_period(me, 0.0, false).await.unwrap();
    assert_eq!(utc.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(), ["2023", "2024", "2025"]);
    let months = db.listens_by_period(me, 1.0, true).await.unwrap();
    assert_eq!(
        months.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(),
        ["2023-03", "2025-01", "2025-06"]
    );
    let behind = db.listens_by_period(me, -5.5, true).await.unwrap();
    assert_eq!(
        behind.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(),
        ["2023-03", "2024-12", "2025-06"]
    );

    let genres = db.genre_plays_by_period(me, 1.0, false).await.unwrap();
    assert_eq!(
        genres,
        [
            ("2023".to_string(), "Ambient".to_string(), 1),
            ("2023".to_string(), "idm".to_string(), 1),
            ("2025".to_string(), "Ambient".to_string(), 2),
            ("2025".to_string(), "idm".to_string(), 2),
        ]
    );
}

/// "Never on this gear": tracks heard more than once, none of those times
/// through a chain that has the gear as a step. Finds the chains in Rust now
/// (Postgres has no `json_each` over objects); this holds it to the answers
/// of the SQLite query it replaced. `pg_live` runs the same case on Postgres.
#[tokio::test]
async fn never_on_gear_reads_the_chains_components() {
    let db = testdb().await;
    let me = db.setup_admin("tester", None, "x").await.unwrap();

    let gear: i64 = sqlx::query_scalar(
        "INSERT INTO equipment (user_id, name, type) VALUES (?, 'Stylus', 'cartridge') RETURNING id",
    )
    .bind(me)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    let chain = |components: String| {
        let db = &db;
        async move {
            let id: i64 = sqlx::query_scalar(
                "INSERT INTO signal_chains (user_id, name, components, created_at)
                 VALUES (?, ?, ?, 0) RETURNING id",
            )
            .bind(me)
            .bind(format!("chain-{}", components.len()))
            .bind(components)
            .fetch_one(&db.pool)
            .await
            .unwrap();
            id
        }
    };
    let with_gear = chain(format!(
        r#"[{{"type":"source","name":"Turntable","detail":null}},
            {{"type":"transducer","name":"Stylus","detail":null,"equipment_id":{gear}}}]"#
    ))
    .await;
    let without = chain(r#"[{"type":"dac","name":"E30","detail":null}]"#.to_string()).await;
    // (title, chain): X twice without the gear, Y once with it, Z once,
    // W twice on no chain at all.
    for (i, (title, on)) in [
        ("X", Some(without)),
        ("X", Some(without)),
        ("Y", Some(without)),
        ("Y", Some(with_gear)),
        ("Z", Some(without)),
        ("W", None),
        ("W", None),
    ]
    .into_iter()
    .enumerate()
    {
        let p = crate::models::Play::new(
            title.into(),
            "Artist".into(),
            1_700_000_000 + i as u64 * 600,
            format!("gear-{i}"),
            "test".into(),
        );
        db.save_scrobble(me, &p, None, None, None, None, None, None, None, Default::default())
            .await
            .unwrap();
        sqlx::query("UPDATE scrobbles SET chain_id = ? WHERE source_id = ?")
            .bind(on)
            .bind(format!("gear-{i}"))
            .execute(&db.pool)
            .await
            .unwrap();
    }
    let names = |rows: Vec<crate::db::RediscoveryRow>| {
        let mut n: Vec<String> = rows.into_iter().map(|r| r.name).collect();
        n.sort();
        n
    };
    let got = names(db.never_on_gear(me, gear, 50).await.unwrap());
    assert_eq!(got, ["W", "X"], "Y was heard on the gear once; Z only once at all");
    // Gear on no chain: every track heard more than once.
    let nowhere = names(db.never_on_gear(me, gear + 1_000, 50).await.unwrap());
    assert_eq!(nowhere, ["W", "X", "Y"]);

    // The query this replaced, verbatim (SQLite's `json_each` +
    // `json_extract`): the new code must answer exactly as it did.
    let old: Vec<(String,)> = sqlx::query_as(
        "SELECT title AS name FROM scrobbles s
          WHERE s.user_id = ? AND s.skipped = FALSE
            AND NOT EXISTS (
                  SELECT 1 FROM scrobbles s2
                    JOIN signal_chains c ON c.id = s2.chain_id
                   WHERE s2.user_id = s.user_id AND s2.skipped = FALSE
                     AND LOWER(TRIM(s2.title)) = LOWER(TRIM(s.title))
                     AND LOWER(TRIM(s2.artist)) = LOWER(TRIM(s.artist))
                     AND EXISTS (
                           SELECT 1 FROM json_each(c.components) j
                            WHERE json_extract(j.value, '$.equipment_id') = ?
                         )
                )
          GROUP BY LOWER(TRIM(s.title)), LOWER(TRIM(s.artist))
         HAVING COUNT(*) > 1",
    )
    .bind(me)
    .bind(gear)
    .fetch_all(&db.pool)
    .await
    .unwrap();
    let mut old: Vec<String> = old.into_iter().map(|r| r.0).collect();
    old.sort();
    assert_eq!(old, got, "the replaced json_each query answered differently");
}

/// #135: a track of 30 s or less is a listen — stored and counted — but not
/// forwarded unless the listener turns on `forward_short_tracks`. 31 s, or no
/// length at all, goes out as before; a backfill stays a backfill.
#[tokio::test]
async fn a_short_track_is_counted_but_kept_from_forwarding_unless_asked() {
    let db = testdb().await;
    let uid = db.create_user("short", None, "pw", "user").await.unwrap();
    let status = |title: &'static str| {
        let db = &db;
        async move {
            let (s,): (String,) =
                sqlx::query_as("SELECT status FROM scrobbles WHERE user_id = ? AND title = ?")
                    .bind(uid)
                    .bind(title)
                    .fetch_one(&db.pool)
                    .await
                    .unwrap();
            s
        }
    };
    let now = Database::now_secs() as u64;
    for (title, duration, ts) in [
        ("Twenty", Some(20), now - 900),
        ("Thirty", Some(30), now - 800),
        ("ThirtyOne", Some(31), now - 700),
        ("NoLength", None, now - 600),
    ] {
        let mut p = play(title, "Short Artist", ts);
        p.duration = duration;
        assert!(db
            .save_scrobble(
                uid,
                &p,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                ListenDisposition::LIVE
            )
            .await
            .unwrap());
    }
    assert_eq!(status("Twenty").await, "imported");
    assert_eq!(status("Thirty").await, "imported");
    assert_eq!(status("ThirtyOne").await, "pending");
    assert_eq!(status("NoLength").await, "pending");
    assert_eq!(db.listening_coverage(uid).await.unwrap().plays, 4, "every one is a listen");

    db.merge_preferences(uid, &serde_json::json!({ "forward_short_tracks": true })).await.unwrap();
    let mut p = play("Fifteen", "Short Artist", now - 500);
    p.duration = Some(15);
    db.save_scrobble(uid, &p, None, None, None, None, None, None, None, ListenDisposition::LIVE)
        .await
        .unwrap();
    assert_eq!(status("Fifteen").await, "pending", "asked for: forwarded");
    assert!(!db.holds_back_short(uid, Some(15)).await.unwrap());
}

/// A member with no listens yet gets zeros from the coverage queries
/// `listening_profile` stands on, not an error: over no rows every SUM is
/// NULL. SQLite reads that as 0 for an i64 anyway; `pg_live` holds Postgres,
/// which would not (tapedeck-e2e #68).
#[tokio::test]
async fn coverage_of_an_empty_history_is_zero() {
    let db = testdb().await;
    let uid = db.create_user("empty", None, "pw", "user").await.unwrap();
    let cov = db.listening_coverage(uid).await.unwrap();
    assert_eq!((cov.plays, cov.with_mbid, cov.with_format, cov.with_quality), (0, 0, 0, 0));
    assert_eq!((cov.first_listen, cov.last_listen), (None, None));
    assert_eq!(db.genre_coverage(uid).await.unwrap(), (0, 0));
}

/// A grouped row's cover has to come from **one listen**.
///
/// Reported 2026-08-21: a Cœur de pirate record wore a 5-CD compilation's
/// sleeve on Top Charts while the album page showed the right one. The
/// group held listens of two releases — ordinary, since one of its tracks
/// also appears on that compilation — and the three artwork columns were
/// three independent `MAX()`es, so each was answered by whichever row won
/// its own comparison.
///
/// The numbers below are the real ones, and they are chosen so the old
/// query is *wrong in every column at once*: `MAX(artwork_url)` and
/// `MAX(caa_release_mbid)` both pick the compilation, because `MAX` on text
/// is lexicographic and `"ead839e9…" > "9e5838c1…"`, while `MAX(caa_id)`
/// picks the album, because its id is numerically larger. A test built on
/// tidier values would pass against the bug.
/// The dashboard's folded aggregates answer exactly what the thirteen
/// separate queries did.
///
/// Written against the **old SQL run side by side**, not against numbers
/// typed out by hand: this collapsed seven whole-history scans into one,
/// and a faster query that answers differently is not a fix. Every
/// predicate here is one the conditional aggregates had to reproduce —
/// nulls in `duration` and `quality_score`, a skip that must not count, and
/// listens either side of both the day and the week boundary.
#[tokio::test]
async fn the_dashboard_folds_its_scans_without_changing_the_answers() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    let tz = chrono_tz::Europe::Berlin;
    let now = Database::now_secs();
    let today_start = crate::analytics::local_day_start(now, tz);
    let week_start = crate::analytics::local_week_start(now, tz, 1);

    // A history spanning both boundaries, with the awkward rows in it: a
    // listen with no duration, one with no quality score, and a skip.
    let rows: [(&str, &str, i64, Option<i64>, Option<i64>, bool); 6] = [
        ("Aphex Twin", "Xtal", today_start + 60, Some(300), Some(90), false),
        ("Aphex Twin", "Xtal", today_start + 120, None, Some(70), false),
        ("Burial", "Archangel", week_start + 60, Some(240), None, false),
        ("Burial", "Archangel", week_start - 86_400, Some(240), Some(50), false),
        ("Massive Attack", "Teardrop", now - 400 * 86_400, Some(330), Some(60), false),
        // Skipped: excluded from every one of these figures.
        ("Massive Attack", "Angel", today_start + 300, Some(370), Some(99), true),
    ];
    for (i, (artist, title, ts, dur, q, skipped)) in rows.iter().enumerate() {
        sqlx::query(
            "INSERT INTO scrobbles
                   (user_id, title, artist, album, timestamp, duration, source_id, source_name,
                    status, skipped, quality_score, is_lossless, codec)
                 VALUES (?, ?, ?, 'an album', ?, ?, ?, 'test', 'synced', ?, ?, ?, ?)",
        )
        .bind(uid)
        .bind(title)
        .bind(artist)
        .bind(ts)
        .bind(dur)
        .bind(format!("s{i}"))
        .bind(skipped)
        .bind(q)
        .bind(i % 2 == 0)
        .bind(if i % 3 == 0 { "flac" } else { "" })
        .execute(&db.pool)
        .await
        .unwrap();
    }

    let got = serde_json::to_value(db.get_dashboard_stats(uid, tz, 1).await.unwrap()).unwrap();

    // The originals, run verbatim.
    let one = |sql: &'static str| {
        let pool = db.pool.clone();
        async move {
            sqlx::query_as::<_, (Option<i64>,)>(sql)
                .bind(uid)
                .fetch_one(&pool)
                .await
                .unwrap()
                .0
                .unwrap_or(0)
        }
    };
    let ranged = |sql: &'static str, floor: i64| {
        let pool = db.pool.clone();
        async move {
            sqlx::query_as::<_, (Option<i64>,)>(sql)
                .bind(uid)
                .bind(floor)
                .fetch_one(&pool)
                .await
                .unwrap()
                .0
                .unwrap_or(0)
        }
    };

    assert_eq!(
        got["total"].as_i64().unwrap(),
        one("SELECT COUNT(*) FROM scrobbles WHERE user_id = ? AND skipped = FALSE").await
    );
    assert_eq!(
        got["fidelity_known"].as_i64().unwrap(),
        one(concat!(
            "SELECT COUNT(*) FROM scrobbles WHERE user_id = ? AND skipped = FALSE AND ",
            "(COALESCE(format_type, '') = 'dsd' OR is_lossless IS NOT NULL ",
            "OR COALESCE(codec, '') != '')"
        ))
        .await
    );
    assert_eq!(
        got["today"].as_i64().unwrap(),
        ranged(
            "SELECT COUNT(*) FROM scrobbles
                  WHERE user_id = ? AND skipped = FALSE AND timestamp >= ?",
            today_start
        )
        .await
    );
    assert_eq!(
        got["this_week"].as_i64().unwrap(),
        ranged(
            "SELECT COUNT(*) FROM scrobbles
                  WHERE user_id = ? AND skipped = FALSE AND timestamp >= ?",
            week_start
        )
        .await
    );

    let secs = one("SELECT SUM(duration) FROM scrobbles
              WHERE user_id = ? AND skipped = FALSE AND duration IS NOT NULL")
    .await;
    assert_eq!(got["total_hours"].as_f64().unwrap(), (secs as f64 / 3600.0 * 10.0).round() / 10.0);
    let today_secs = ranged(
        "SELECT SUM(duration) FROM scrobbles
              WHERE user_id = ? AND skipped = FALSE AND timestamp >= ? AND duration IS NOT NULL",
        today_start,
    )
    .await;
    assert_eq!(
        got["today_hours"].as_f64().unwrap(),
        (today_secs as f64 / 3600.0 * 10.0).round() / 10.0
    );

    // The skip is the one that is easiest to lose in a rewrite: it is the
    // busiest listen in the fixture on every axis.
    assert_eq!(got["total"].as_i64().unwrap(), 5, "the skip counts nowhere");
    // Derived from the fixture rather than hardcoded, because **on a Monday
    // `week_start` *is* `today_start`** and the "earlier this week" row
    // falls inside today — so a literal `2` was right six days a week and
    // failed on the seventh. Found by running the suite on a Monday, which
    // is the only way it ever announces itself.
    //
    // It still asserts the thing it was written for: the filter excludes
    // the skip, so a rewrite that started counting skipped listens in
    // "today" fails here whatever the day.
    let today_expected =
        rows.iter().filter(|(_, _, ts, _, _, skipped)| !skipped && *ts >= today_start).count();
    assert_eq!(got["today"].as_i64().unwrap(), today_expected as i64);
    assert!(got["avg_quality"].as_f64().unwrap() > 0.0, "nulls are skipped, not zeroed");

    // Dropped deliberately: three `COUNT(DISTINCT)` scans that nothing
    // rendered and that Statistics already shows against a range control.
    for gone in ["unique_artists", "unique_albums", "unique_tracks"] {
        assert!(got.get(gone).is_none(), "{gone} should not be computed any more");
    }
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

/// Authenticating does not write to the database every time.
///
/// It used to. `validate_session` stamped `last_active_at` on **every**
/// authenticated request, and with the deck polling every three seconds
/// that is twenty writes a minute per open tab — each taking SQLite's write
/// lock, and each turning a read request into a write one. Thirty-three of
/// them queued behind the stuck query in the v0.70.1 incident, recorded
/// there as a symptom when they were also an amplifier.
///
/// Asserted through `validate_session` itself rather than on the constant,
/// because what matters is that repeated authentication leaves the stamp
/// alone — and that it still moves once the interval has passed, or this
/// would be "we stopped recording it" wearing a performance fix's clothes.
#[tokio::test]
async fn authenticating_does_not_write_on_every_request() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    let token = db.create_web_session(uid).await.unwrap();

    let stamp = || {
        let pool = db.pool.clone();
        async move {
            sqlx::query_as::<_, (i64,)>("SELECT last_active_at FROM web_sessions")
                .fetch_one(&pool)
                .await
                .unwrap()
                .0
        }
    };

    // Backdate it so the first call is due, then let it write.
    let before = Database::now_secs() - Database::ACTIVITY_STAMP_INTERVAL_SECS - 1;
    sqlx::query("UPDATE web_sessions SET last_active_at = ?")
        .bind(before)
        .execute(&db.pool)
        .await
        .unwrap();
    assert!(db.validate_session(&token).await.unwrap().is_some());
    let after_due = stamp().await;
    assert!(after_due > before, "a stamp older than the interval must still be refreshed");

    // Now the half that matters, and it needs a *distinguishable* fresh
    // stamp: setting it to `now` would be rewritten as `now`, so writing
    // every time and not writing at all look identical inside one test run.
    // Five seconds ago is fresh by any reading of the interval and is not a
    // value an unconditional write could produce.
    let fresh = Database::now_secs() - 5;
    sqlx::query("UPDATE web_sessions SET last_active_at = ?")
        .bind(fresh)
        .execute(&db.pool)
        .await
        .unwrap();

    // Twenty requests — a minute of the deck polling one tab.
    for _ in 0..20 {
        assert!(db.validate_session(&token).await.unwrap().is_some());
    }
    assert_eq!(
        stamp().await,
        fresh,
        "a fresh stamp was rewritten — that is a write, and the write lock, on every \
             authenticated request"
    );
}

#[tokio::test]
async fn a_grouped_cover_comes_from_one_listen() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    let now = Database::now_secs() as u64;

    const ALBUM: &str = "en cas de tempête, ce jardin sera fermé.";
    const RIGHT_MBID: &str = "9e5838c1-f4ef-4948-95a0-b201d64f33cb";
    const RIGHT_CAA: i64 = 44_286_336_686;
    const COMP_MBID: &str = "ead839e9-66cb-4ecf-a5e0-bc3a1a0691e2";
    const COMP_CAA: i64 = 32_013_642_354;

    // The compilation-tagged listen is older; the album's own is newest.
    for (title, ts, mbid, caa) in [
        ("Dans la nuit (feat. Loud)", now - 5_000, COMP_MBID, COMP_CAA),
        ("Combustible", now - 100, RIGHT_MBID, RIGHT_CAA),
    ] {
        let mut p = play(title, "Cœur de pirate", ts);
        p.album = Some(ALBUM.into());
        p.caa_id = Some(caa);
        p.caa_release_mbid = Some(mbid.into());
        let source_id = p.source_id.clone();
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
        // `artwork_url` is written by the backfill rather than at insert,
        // so it is set here the way the chain would.
        sqlx::query("UPDATE scrobbles SET artwork_url = ? WHERE user_id = ? AND source_id = ?")
            .bind(format!("https://coverartarchive.org/release/{mbid}/{caa}-250.jpg"))
            .bind(uid)
            .bind(&source_id)
            .execute(&db.pool)
            .await
            .unwrap();
    }

    let rows = db.chart(uid, "albums", None, 10, false).await.unwrap();
    let row = rows.iter().find(|r| r.name == ALBUM).expect("the album charted");

    assert_eq!(row.plays, 2, "both listens still count — a cover fix, not a filter");
    assert_eq!(
        row.caa_release_mbid.as_deref(),
        Some(RIGHT_MBID),
        "the release must be the newest listen's, not the lexicographic max"
    );
    assert_eq!(row.caa_id, Some(RIGHT_CAA));
    assert_eq!(
        row.artwork_url.as_deref(),
        Some(
            format!("https://coverartarchive.org/release/{RIGHT_MBID}/{RIGHT_CAA}-250.jpg")
                .as_str()
        ),
        "and all three have to name the same release"
    );

    // The old query really was incoherent on this exact data — asserted so
    // the test cannot start passing for the wrong reason if the fixture
    // drifts to values where three independent maxes happen to agree.
    let (old_url, old_caa, old_mbid): (Option<String>, Option<i64>, Option<String>) =
        sqlx::query_as(
            "SELECT MAX(artwork_url), MAX(caa_id), MAX(caa_release_mbid)
                   FROM scrobbles WHERE user_id = ? AND album = ?",
        )
        .bind(uid)
        .bind(ALBUM)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(old_caa, Some(RIGHT_CAA), "the old MAX picked the album's id…");
    assert_eq!(old_mbid.as_deref(), Some(COMP_MBID), "…the compilation's release…");
    assert!(old_url.unwrap().contains(COMP_MBID), "…and the compilation's cover");

    // The album page is the surface that was always right. The point of the
    // fix is that the two now agree, not merely that the chart moved.
    let (page_url, page_caa, page_mbid) =
        db.album_artwork(uid, "Cœur de pirate", ALBUM).await.unwrap().expect("a cover");
    assert_eq!(page_mbid.as_deref(), row.caa_release_mbid.as_deref());
    assert_eq!(page_caa, row.caa_id);
    assert_eq!(page_url.as_deref(), row.artwork_url.as_deref());
}

/// A track's record is the artist's own album, however recently it was heard
/// on a compilation.
///
/// The mixdown gives the track of the period its album's cover. "The cover it
/// was last heard under" put a "100 Hits" sleeve on a track the moment its
/// newest play came from one.
#[tokio::test]
async fn a_tracks_record_is_its_own_album_and_never_a_compilation() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    let now = Database::now_secs() as u64;

    // Twice on the album, then three times — and most recently — on a
    // compilation filed under Various Artists.
    for (ts, album, filed) in [
        (now - 9_000, "Blonde", None),
        (now - 8_000, "Blonde", None),
        (now - 300, "100 Hits", Some("Various Artists")),
        (now - 200, "100 Hits", Some("Various Artists")),
        (now - 100, "100 Hits", Some("Various Artists")),
    ] {
        let mut p = play("Adieu", "Cœur de pirate", ts);
        p.album = Some(album.into());
        let source_id = p.source_id.clone();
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
        sqlx::query(
            "UPDATE scrobbles SET album_filed_under = ? WHERE user_id = ? AND source_id = ?",
        )
        .bind(filed)
        .bind(uid)
        .bind(&source_id)
        .execute(&db.pool)
        .await
        .unwrap();
    }
    assert_eq!(
        db.track_album(uid, " cœur de pirate ", "ADIEU").await.unwrap().as_deref(),
        Some("Blonde"),
        "the album, though the compilation was played more and later"
    );

    // Heard only on a compilation: no record of its own to name.
    let mut p = play("Somewhere", "Somebody", now - 50);
    p.album = Some("100 Hits".into());
    let source_id = p.source_id.clone();
    db.save_scrobble(uid, &p, None, None, None, None, None, None, None, ListenDisposition::LIVE)
        .await
        .unwrap();
    sqlx::query("UPDATE scrobbles SET album_filed_under = 'Various Artists' WHERE user_id = ? AND source_id = ?")
        .bind(uid)
        .bind(&source_id)
        .execute(&db.pool)
        .await
        .unwrap();
    assert_eq!(db.track_album(uid, "Somebody", "Somewhere").await.unwrap(), None);
    assert_eq!(db.track_album(uid, "Nobody", "Nothing").await.unwrap(), None);
}

/// A listen with no cover must not blank a group that has one.
///
/// The naive "take the newest row" would: an import carries no artwork at
/// all, and one arriving today would drop the sleeve off a record played
/// for years. The pick only ever considers rows that actually have
/// artwork — the same semantics `album_artwork` gets from its `WHERE`.
#[tokio::test]
async fn a_coverless_listen_does_not_blank_the_group() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    let now = Database::now_secs() as u64;

    for (title, ts, art) in [
        ("Archangel", now - 9_000, true),
        // Newer, and carrying nothing — the shape an import lands in.
        ("Near Dark", now - 10, false),
    ] {
        let mut p = play(title, "Burial", ts);
        p.album = Some("Untrue".into());
        if art {
            p.caa_id = Some(123_456);
            p.caa_release_mbid = Some("11111111-1111-1111-1111-111111111111".into());
        }
        let source_id = p.source_id.clone();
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
        if art {
            sqlx::query("UPDATE scrobbles SET artwork_url = ? WHERE user_id = ? AND source_id = ?")
                .bind("https://example.invalid/untrue.jpg")
                .bind(uid)
                .bind(&source_id)
                .execute(&db.pool)
                .await
                .unwrap();
        }
    }

    let rows = db.chart(uid, "albums", None, 10, false).await.unwrap();
    let row = rows.iter().find(|r| r.name == "Untrue").expect("charted");
    assert_eq!(row.plays, 2);
    assert_eq!(row.artwork_url.as_deref(), Some("https://example.invalid/untrue.jpg"));
    assert_eq!(row.caa_id, Some(123_456));
}

/// The one unauthenticated route on the instance must not become a
/// membership oracle.
///
/// A username that does not exist and one that has not published have to be
/// indistinguishable, or a stranger can type names at a private,
/// invite-only server and learn who has an account on it. Phrased about the
/// *answer* rather than about the SQL, because a later rewrite that splits
/// the two cases apart would be a correct-looking query and a leak.
#[tokio::test]
async fn an_unknown_user_and_an_unpublished_one_are_the_same_answer() {
    let db = testdb().await;
    let quiet = db.create_user("quiet", None, "pw", "user").await.unwrap();
    let loud = db.create_user("loud", None, "pw", "user").await.unwrap();

    // Nobody publishes until they say so — including accounts that predate
    // the column, which is what the `NOT NULL DEFAULT 0` is for.
    assert!(db.public_np_target("quiet").await.unwrap().is_none());
    assert!(
        db.public_np_target("nobody-here").await.unwrap().is_none(),
        "an unknown username answers exactly as an unpublished one does"
    );

    db.set_public_np_settings(loud, true, PublicNpFields::from_names(["position"])).await.unwrap();
    let (id, _, fields) = db.public_np_target("LOUD").await.unwrap().expect("published");
    assert_eq!(id, loud, "matched case-insensitively, like every other username lookup");
    assert!(fields.position);
    assert!(!fields.artwork, "one tick grants one field");

    // Turning it off is immediate and total, and it does not have to also
    // clear the ticks: the master switch is what the public route reads.
    db.set_public_np_settings(loud, false, fields).await.unwrap();
    assert!(db.public_np_target("loud").await.unwrap().is_none());

    // A disabled account never publishes, whatever its own switch says —
    // an admin turning someone off must not leave a public page running.
    db.set_public_np_settings(quiet, true, PublicNpFields::default()).await.unwrap();
    assert!(db.public_np_target("quiet").await.unwrap().is_some());
    sqlx::query("UPDATE users SET disabled = 1 WHERE id = ?")
        .bind(quiet)
        .execute(&db.pool)
        .await
        .unwrap();
    assert!(db.public_np_target("quiet").await.unwrap().is_none());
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
            sqlx::query_as(&format!("EXPLAIN QUERY PLAN {sql}")).fetch_all(&db.pool).await.unwrap();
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

/// A skip reports what bracketed it, which is the whole point of the row.
///
/// Bailing out is a judgement about a track *in a sequence*, so the
/// neighbours are the only context this application can honestly record —
/// and they come from one bounded range scan rather than a subquery per
/// row, which is the quadratic shape recorded three times in this file.
#[tokio::test]
async fn a_skip_carries_what_played_either_side_of_it() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    let base = Database::now_secs() as u64 - 10_000;

    for (title, offset, skipped) in
        [("Archangel", 0u64, false), ("Near Dark", 300, true), ("Endorphin", 600, false)]
    {
        let mut p = play(title, "Burial", base + offset);
        p.duration = Some(240);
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
            ListenDisposition { imported: false, skipped, skip_unknown: false, short: false },
        )
        .await
        .unwrap();
        if skipped {
            let report = PlaybackReport { listened_ms: Some(30_000), ..Default::default() };
            db.set_listen_playback(uid, &p.source_id, &p.source_name, &report).await.unwrap();
        }
    }

    let (total, rows) = db.skips(uid, 25, 0).await.unwrap();
    assert_eq!(total, 1, "only the skip is in here");
    assert_eq!(rows.len(), 1);
    let s = &rows[0];
    assert_eq!(s.title, "Near Dark");
    assert_eq!(s.listened_ms, Some(30_000));
    assert_eq!(
        s.before.as_ref().map(|(t, _)| t.as_str()),
        Some("Archangel"),
        "the track it did not sit after"
    );
    assert_eq!(
        s.after.as_ref().map(|(t, _)| t.as_str()),
        Some("Endorphin"),
        "and the one that followed it"
    );

    // The whole-history question a page of recent skips cannot answer.
    let most = db.most_skipped(uid, 10).await.unwrap();
    assert_eq!(most.len(), 1);
    assert_eq!(most[0].0, "Near Dark");
    assert_eq!(most[0].2, 1);
}

/// A skip at the edge of a sitting has no neighbour, and says so.
///
/// `None` rather than reaching further for something unrelated — a track
/// from yesterday is not what this one failed to sit between.
#[tokio::test]
async fn a_skip_with_nothing_around_it_reports_no_context() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    let mut p = play("Near Dark", "Burial", Database::now_secs() as u64 - 100);
    p.duration = Some(240);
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
        ListenDisposition { imported: false, skipped: true, skip_unknown: false, short: false },
    )
    .await
    .unwrap();

    let (_, rows) = db.skips(uid, 25, 0).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].before.is_none());
    assert!(rows[0].after.is_none());
    assert!(rows[0].listened_ms.is_none(), "nothing measured a playhead here");
}

/// A skip written by a live source is stored, measured, and never sent.
///
/// Skips used to arrive only from imports and the shelf; Plex, Jellyfin,
/// Emby, Roon and a submitting client all write them now, which makes the
/// three properties below load-bearing rather than theoretical. The one
/// that would be worst to get wrong is the forwarding: a skip pushed to
/// Last.fm is a listen on someone's permanent public record that never
/// happened.
#[tokio::test]
async fn a_live_skip_is_measured_stored_and_never_forwarded() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    let now = Database::now_secs();

    let mut p = play("Archangel", "Burial", (now - 60) as u64);
    p.duration = Some(240);
    assert!(db
        .save_scrobble(
            uid,
            &p,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            ListenDisposition { imported: false, skipped: true, skip_unknown: false, short: false },
        )
        .await
        .unwrap());

    // How far in they got — the half a bool could never express.
    let report = PlaybackReport { listened_ms: Some(12_000), ..Default::default() };
    db.set_listen_playback(uid, &p.source_id, &p.source_name, &report).await.unwrap();

    let stored: ScrobbleRecord =
        sqlx::query_as("SELECT * FROM scrobbles WHERE user_id = ? AND title = ?")
            .bind(uid)
            .bind("Archangel")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    // `ScrobbleRecord` does not carry the flag, so ask the column.
    let (is_skipped,): (bool,) = sqlx::query_as("SELECT skipped FROM scrobbles WHERE id = ?")
        .bind(stored.id)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert!(is_skipped, "stored as a skip");
    assert_eq!(stored.listened_ms, Some(12_000), "and it says how far in");
    assert_eq!(stored.status, "imported", "never queued for a sink");
    assert!(stored.session_id.is_none(), "a skip is not part of a sitting");

    // The flush loop only ever picks up `'pending'`, so this is the
    // property that keeps it off a permanent public record.
    let pending = db.get_pending_scrobbles().await.unwrap();
    assert!(!pending.iter().any(|s| s.play.title == "Archangel"), "a skip must never be forwarded");

    // And it still does not count.
    assert_eq!(db.listen_count_and_latest(uid).await.unwrap().0, 0);
}

/// A skip must not reach *any* readout that counts listens.
///
/// This class of bug has now been found three times — the language
/// breakdown, the dashboard's top artist, and the artwork coverage
/// numerator — each time because a new query was written next to filtered
/// ones and quietly omitted the filter. Nothing errors; a number is simply
/// wrong. So this asserts on the *readouts* rather than on the SQL, which
/// A misspelled key must not be able to wipe an attribution.
///
/// This is the fourth place the same shape has come up (`bulk-chain`,
/// `default_chain_id`, `unify_album_releases`) and the reason is always the
/// same: a bare `Option` reads *absent* and *null* as the same thing, so a
/// typo in a body reads as "clear this" and answers 200. On the shelf that
/// means editing a purchase date silently unassigns the turntable.
#[tokio::test]
async fn absent_and_null_are_different_things_on_a_shelf_edit() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    let gear =
        db.upsert_equipment(uid, "SL-1200", "turntable", None, None, 0.0, None).await.unwrap();
    let id = db
        .create_physical(
            uid,
            "vinyl",
            "Burial",
            "Untrue",
            Some(2007),
            None,
            None,
            None,
            None,
            None,
            "[]",
            None,
            Some(1_700_000_000),
            None,
            None,
        )
        .await
        .unwrap();

    db.update_physical(uid, id, None, None, Some(Some(gear)), None, None, None, None, None, None)
        .await
        .unwrap();
    let r = db.get_physical(uid, id).await.unwrap().unwrap();
    assert_eq!(r.equipment_id, Some(gear));
    assert_eq!(r.purchased_at, Some(1_700_000_000));

    // Editing one field leaves the others alone. This is the assertion a
    // bare `Option` fails.
    db.update_physical(
        uid,
        id,
        Some(Some(1_800_000_000)),
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
    )
    .await
    .unwrap();
    let r = db.get_physical(uid, id).await.unwrap().unwrap();
    assert_eq!(r.purchased_at, Some(1_800_000_000));
    assert_eq!(r.equipment_id, Some(gear), "an untouched field must survive an edit");

    // An explicit null still clears — the picker's "— no deck —" needs it,
    // which is why the distinction has to survive deserialisation rather
    // than being designed away.
    db.update_physical(uid, id, None, None, Some(None), None, None, None, None, None, None)
        .await
        .unwrap();
    assert_eq!(db.get_physical(uid, id).await.unwrap().unwrap().equipment_id, None);
}

/// Every track off one record shows that record's sleeve.
///
/// A side used to go in with no artwork, so `backfill_artwork` resolved
/// each listen the way it resolves any other — by asking a provider about
/// (artist, title, album) — and a provider answers per *song*. Eleven
/// tracks off one side of *The Wall* came back with eleven different
/// covers, several of them compilations. The shelf is holding the object;
/// there is nothing to look up.
///
/// Asserted on the listens rather than on the update, because the failure
/// is one cover per track and only a readout can see that.
#[tokio::test]
async fn every_track_off_one_record_wears_that_record_s_sleeve() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    let id = db
        .create_physical(
            uid,
            "vinyl",
            "Pink Floyd",
            "The Wall",
            Some(1979),
            None,
            None,
            None,
            None,
            Some("https://example.test/the-wall.jpg"),
            "[]",
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap();

    // Four tracks off one side, each having been given a different cover by
    // a provider — which is exactly the reported state.
    for (i, wrong) in ["a.jpg", "b.jpg", "c.jpg", "d.jpg"].iter().enumerate() {
        let mut p = play(&format!("Track {i}"), "Pink Floyd", 1_760_000_000 + i as u64);
        p.album = Some("The Wall".into());
        p.source_id = format!("physical-{id}-A-1760000000-{}", i + 1);
        p.source_name = "physical".into();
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
        sqlx::query("UPDATE scrobbles SET artwork_url = ? WHERE user_id = ? AND source_id = ?")
            .bind(format!("https://provider.test/{wrong}"))
            .bind(uid)
            .bind(&p.source_id)
            .execute(&db.pool)
            .await
            .unwrap();
    }

    let cover = db.physical_cover(uid, id).await.unwrap().expect("the pressing has a sleeve");
    assert_eq!(cover, "https://example.test/the-wall.jpg");
    let n = db.set_physical_artwork(uid, id, &cover).await.unwrap();
    assert_eq!(n, 4, "every listen of the record, not only the newest side");

    let covers: Vec<Option<String>> = sqlx::query_scalar(
        "SELECT artwork_url FROM scrobbles WHERE user_id = ? AND source_name = 'physical'",
    )
    .bind(uid)
    .fetch_all(&db.pool)
    .await
    .unwrap();
    assert_eq!(covers.len(), 4);
    assert!(
        covers.iter().all(|c| c.as_deref() == Some(cover.as_str())),
        "one record, one cover — got {covers:?}"
    );

    // Idempotent: nothing to change is not a write.
    assert_eq!(db.set_physical_artwork(uid, id, &cover).await.unwrap(), 0);

    // And a listen from anywhere else is not touched.
    let mut other = play("Elsewhere", "Pink Floyd", 1_760_009_999);
    other.source_id = "plex-99-1760009999".into();
    other.source_name = "Plex".into();
    db.save_scrobble(
        uid,
        &other,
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
    assert_eq!(db.set_physical_artwork(uid, id, &cover).await.unwrap(), 0);
}
/// A side's plays and its hours are derived from the plays themselves, so
/// they cannot drift from them and un-recording a side takes its wear back.
///
/// The zero case is the one worth pinning: a side nobody has turned over
/// is *absent* from this, not a row of zeros, because the tracklist is what
/// knows a side exists. The caller fills those in — and if this ever starts
/// zero-filling on its own, the page would draw every side twice.
#[tokio::test]
async fn a_side_reports_the_plays_it_actually_had() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    let id = db
        .create_physical(
            uid,
            "vinyl",
            "Pink Floyd",
            "The Dark Side of the Moon",
            Some(1973),
            None,
            None,
            None,
            None,
            None,
            "[]",
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap();

    // Side A twice, side B once, and a half side — started partway, so it
    // is charged for what played rather than for the whole side.
    db.record_physical_play(uid, id, "A", 1_700_000_000, 1_200, 5, None, None).await.unwrap();
    db.record_physical_play(uid, id, "A", 1_700_100_000, 1_200, 5, None, None).await.unwrap();
    db.record_physical_play(uid, id, "B", 1_700_200_000, 900, 4, None, None).await.unwrap();
    let half =
        db.record_physical_play(uid, id, "B", 1_700_300_000, 400, 2, None, None).await.unwrap();

    let sides = db.side_plays(uid, id).await.unwrap();
    assert_eq!(sides.len(), 2, "only sides that were played, and one row each");
    assert_eq!(sides[0].side, "A");
    assert_eq!((sides[0].plays, sides[0].secs), (2, 2_400));
    assert_eq!(sides[0].last_played, Some(1_700_100_000));
    assert_eq!(sides[1].side, "B");
    assert_eq!(
        (sides[1].plays, sides[1].secs),
        (2, 1_300),
        "a side started partway counts the part that played"
    );

    // Derived, not accumulated: removing a play takes its time back. A
    // counter could not do this, which is the whole reason for the rule.
    sqlx::query("DELETE FROM physical_plays WHERE id = ?")
        .bind(half)
        .execute(&db.pool)
        .await
        .unwrap();
    let sides = db.side_plays(uid, id).await.unwrap();
    assert_eq!((sides[1].plays, sides[1].secs), (1, 900));
    assert_eq!(sides[1].last_played, Some(1_700_200_000));

    // Somebody else's shelf is not in here.
    let other = db.create_user("sam", None, "pw", "user").await.unwrap();
    assert!(db.side_plays(other, id).await.unwrap().is_empty());
}

/// Re-fetching a sleeve must update what is there, not stack a second copy
/// of all nineteen booklet pages on top of the first. The archive's own
/// image id is the key that makes that true.
#[tokio::test]
async fn refetching_a_sleeve_updates_rather_than_duplicates() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    let id = db
        .create_physical(
            uid,
            "cd",
            "Ólafur Arnalds",
            "re:member",
            None,
            None,
            None,
            None,
            None,
            None,
            "[]",
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap();

    for pass in 0..2 {
        for (n, kind) in [(0, "front"), (1, "booklet"), (2, "booklet")] {
            db.add_physical_image(
                uid,
                id,
                kind,
                "caa",
                Some(&format!("https://coverartarchive.org/x/{n}.jpg")),
                None,
                None,
                None,
                None,
                Some(&format!("page {}", n + pass)),
                n,
                Some(&format!("{n}")),
            )
            .await
            .unwrap();
        }
    }
    let images = db.list_physical_images(uid, id).await.unwrap();
    assert_eq!(images.len(), 3, "a second fetch must not duplicate the sleeve");
    // And it is an update, not a no-op: an editor's corrected caption should
    // land rather than being discarded as "already have it".
    assert_eq!(images[0].caption.as_deref(), Some("page 1"));

    // An upload carries no provider id, so two scans of the same page are
    // two scans — the partial unique index is `WHERE remote_id IS NOT NULL`
    // for exactly this reason.
    for _ in 0..2 {
        db.add_physical_image(
            uid,
            id,
            "booklet",
            "upload",
            None,
            None,
            Some("shelf/1/1/a.jpg"),
            Some("image/jpeg"),
            Some(10),
            None,
            9,
            None,
        )
        .await
        .unwrap();
    }
    assert_eq!(db.list_physical_images(uid, id).await.unwrap().len(), 5);

    // The count the shelf card reads comes off the same rows.
    assert_eq!(db.get_physical(uid, id).await.unwrap().unwrap().image_count, 5);

    // And deleting the pressing hands back the files it was holding, which
    // is the only thing that knows they exist.
    let files = db.delete_physical(uid, id).await.unwrap().unwrap();
    assert_eq!(files, vec!["shelf/1/1/a.jpg".to_string(), "shelf/1/1/a.jpg".to_string()]);
    assert!(db.list_physical_images(uid, id).await.unwrap().is_empty());
}

/// The SQL guard and the Rust one cannot drift.
///
/// Two copies of the same list is exactly how `fuzzy_exists` and
/// `is_various_artists` would come to disagree about which listens are
/// duplicates, so the fragments are checked against the constant they are
/// written from — including that they list *all* of it, which is what a
/// later addition to `VARIOUS_ARTISTS_KEYS` would otherwise silently miss.
#[tokio::test]
async fn the_sql_guard_lists_exactly_the_names_the_rust_one_knows() {
    for frag in [NOT_VARIOUS, IS_VARIOUS] {
        let inner = frag.split_once('(').unwrap().1.trim_end_matches(')');
        let listed: Vec<&str> = inner.split(',').map(|k| k.trim().trim_matches('\'')).collect();
        assert_eq!(listed, VARIOUS_ARTISTS_KEYS, "{frag} has drifted from the constant");
    }
    // Inlined as literals rather than bound, so a key carrying a quote
    // would end the string and change the statement.
    for k in VARIOUS_ARTISTS_KEYS {
        assert!(!k.contains('\''), "{k:?} cannot be inlined into SQL");
        assert_eq!(*k, k.trim().to_lowercase(), "{k:?} must already be folded");
    }
}

/// "Various Artists" is a filing convention, not a performer — so it
/// reaches no readout shaped like an artist, anywhere.
///
/// Asserted on the **readouts** rather than on the SQL, because that is the
/// only form that catches a query written later. It was third on Top Charts
/// with 170 plays when this was reported, and it had been excluded from the
/// Reports superlative since v0.57.0 — one screen fixed at a time is how it
/// survived on the others.
///
/// The second half is the half that keeps this honest: the plays are real
/// listening and **still count**. Dropping them from the totals would be
/// the paired-counts trap in reverse — a play total that silently omits
/// part of the history is worse than a chart row nobody wanted.
#[tokio::test]
async fn the_placeholder_reaches_no_artist_shaped_readout() {
    let db = testdb().await;
    // Two decks from the start, so the Patch readouts below have somebody
    // to be about without a second "ash".
    let (uid, them, chain) = patched_pair(&db).await;
    let now = Database::now_secs();

    // Enough compilation plays to win every artist ranking outright, and
    // one real artist to prove the readouts are not simply empty.
    for i in 0..12 {
        let mut p = play(&format!("Comp {i}"), "Various Artists", (now - 100 - i * 60) as u64);
        p.duration = Some(200);
        p.source_id = format!("va-{i}");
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
    for i in 0..3 {
        let mut p = play(&format!("Song {i}"), "Burial", (now - 2000 - i * 60) as u64);
        p.duration = Some(200);
        p.source_id = format!("real-{i}");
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

    let names = |rows: Vec<ChartRow>| -> Vec<String> { rows.into_iter().map(|r| r.name).collect() };
    let va = |v: &[String]| v.iter().any(|n| is_various_artists(n));

    // ── Top Charts ──
    let chart = names(db.chart(uid, "artists", None, 50, false).await.unwrap());
    assert!(!va(&chart), "Top Charts: {chart:?}");
    assert!(chart.iter().any(|n| n == "Burial"), "a real artist still charts");

    // ── Statistics ──
    let ranged = serde_json::to_value(
        db.get_ranged_stats(uid, None, false, &Default::default()).await.unwrap(),
    )
    .unwrap();
    let top: Vec<String> = ranged["top_artists"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|a| a["name"].as_str().map(str::to_string))
        .collect();
    assert!(!va(&top), "Statistics: {top:?}");
    assert!(top.iter().any(|n| n == "Burial"), "a real artist still ranks");

    // ── Dashboard ──
    let dash = serde_json::to_value(db.get_dashboard_stats(uid, chrono_tz::UTC, 1).await.unwrap())
        .unwrap();
    let dash_top = dash["top_artist"].as_str().map(str::to_string);
    assert!(!dash_top.as_deref().is_some_and(is_various_artists), "Dashboard: {dash_top:?}");

    // ── Search ──
    let (found, _, _) = db.search_library(uid, "various", 20).await.unwrap();
    let found: Vec<String> = found.into_iter().map(|a| a.0).collect();
    assert!(!va(&found), "Search: {found:?}");

    // ── The portrait backfill, which would spend a lookup on it ──
    let wanted = db.artists_without_images(uid, 20, 0).await.unwrap();
    assert!(!va(&wanted), "portrait queue: {wanted:?}");

    // ── And the plays are still every bit as real ──
    assert_eq!(db.listen_count_and_latest(uid).await.unwrap().0, 15, "every play counts");
    assert_eq!(dash["total"], 15, "the dashboard total is the whole history");

    // ── Patch: another deck's artists, and who you both play ──
    //
    // Same fragment as the four above, but asserted separately because
    // "one screen fixed at a time" is exactly how the placeholder survived
    // on Top Charts after the Reports superlative had already dropped it.
    let me = uid;
    for i in 0..6 {
        listen(&db, them, Some(chain), &format!("Comp {i}"), "Various Artists", 1_760_000_100 + i)
            .await;
    }
    listen(&db, them, Some(chain), "Archangel", "Burial", 1_760_000_300).await;
    // The viewer plays the placeholder too, so an overlap query with no
    // guard would report it as something they have in common.
    listen(&db, me, Some(chain), "Mine", "Various Artists", 1_760_000_400).await;
    listen(&db, me, Some(chain), "Shell", "Burial", 1_760_000_500).await;

    let tab: Vec<String> =
        db.patch_artists(me, 50, None).await.unwrap().into_iter().map(|a| a.name).collect();
    assert!(!va(&tab), "Patch artists: {tab:?}");
    assert!(tab.iter().any(|n| n == "Burial"), "a real artist still appears");

    let deck = db.deck_view(me, "kim").await.unwrap().expect("deck");
    assert!(!va(&deck.both_play), "you both play: {:?}", deck.both_play);
    assert!(deck.both_play.iter().any(|n| n == "Burial"), "a real overlap survives");

    let pulse = db.instance_pulse(0).await.unwrap();
    let heard: Vec<String> = pulse.artists.into_iter().map(|a| a.name).collect();
    assert!(!va(&heard), "instance pulse: {heard:?}");
}

/// is the only way a future query gets caught too.
#[tokio::test]
async fn a_skip_reaches_no_counting_readout() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    let now = Database::now_secs();

    // One real listen, and five skips of a different artist — enough that a
    // missing filter would put the skipped artist on top.
    let mut played = play("Played", "Real Artist", (now - 100) as u64);
    played.duration = Some(200);
    db.save_scrobble(
        uid,
        &played,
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
    for i in 0..5 {
        let mut p = play("Skipped", "Skipped Artist", (now - 3000 - i * 400) as u64);
        p.duration = Some(200);
        p.source_id = format!("skip-{i}");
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
            ListenDisposition { imported: false, skipped: true, skip_unknown: false, short: false },
        )
        .await
        .unwrap();
    }

    assert_eq!(db.listen_count_and_latest(uid).await.unwrap().0, 1, "listen count");

    let stats = serde_json::to_value(db.get_dashboard_stats(uid, chrono_tz::UTC, 1).await.unwrap())
        .unwrap();
    assert_eq!(
        stats["top_artist"].as_str(),
        Some("Real Artist"),
        "a skipped artist must never win the dashboard"
    );

    // Coverage readouts: both halves must count the same population, or the
    // progress bar reports a fraction of the wrong whole.
    let (art_total, _, _) = db.artwork_coverage(uid).await.unwrap();
    assert_eq!(art_total, 1, "artwork coverage counts only real listens");
    let (lang_total, _) = db.language_coverage().await.unwrap();
    assert_eq!(lang_total, 1, "language coverage counts only what the backfill will process");
}

/// The Statistics row's four "shape" figures, and the two rules that make
/// them mean anything.
///
/// `skips` is the one query in this file that deliberately counts skipped
/// rows, sitting beside a dozen that must not — so it is exactly the shape
/// of query that gets "fixed" by someone adding the usual filter.
///
/// `per_day` divides by **calendar** days rather than by days that saw a
/// listen. Written the obvious way, a burst of listening in one afternoon
/// reports the afternoon's rate as the year's.
#[tokio::test]
async fn the_shape_figures_count_the_right_populations() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    let now = Database::now_secs();

    // Ten listens and four skips, all inside one hour a fortnight ago —
    // a burst, so "per active day" and "per calendar day" disagree loudly.
    for i in 0..10i64 {
        let mut p = play(&format!("Track {i}"), "Real Artist", (now - 14 * 86_400 + i) as u64);
        p.duration = Some(200);
        p.source_id = format!("listen-{i}");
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
    for i in 0..4i64 {
        let mut p = play(&format!("Skipped {i}"), "Other", (now - 14 * 86_400 + 100 + i) as u64);
        p.duration = Some(200);
        p.source_id = format!("skip-{i}");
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
            ListenDisposition { imported: false, skipped: true, skip_unknown: false, short: false },
        )
        .await
        .unwrap();
    }

    let all = serde_json::to_value(
        db.get_ranged_stats(uid, None, false, &Default::default()).await.unwrap(),
    )
    .unwrap();
    let t = &all["totals"];

    assert_eq!(t["plays"].as_i64(), Some(10), "plays still exclude skips");
    assert_eq!(t["skips"].as_i64(), Some(4), "skips are counted, not filtered away");

    // The listening spans one hour but the history is a fortnight old, so
    // the honest rate is ten plays over fourteen days, not over one.
    let per_day = t["per_day"].as_f64().unwrap();
    assert!(
        (0.6..0.8).contains(&per_day),
        "per_day must divide by calendar days, got {per_day} (10 plays / ~14 days ≈ 0.71)"
    );

    // "Since" is about the whole history and ignores the range control, or
    // a one-week view answers with the start of that week.
    let first = t["first_listen"].as_i64().expect("first_listen");
    let week = serde_json::to_value(
        db.get_ranged_stats(uid, Some(now - 7 * 86_400), false, &Default::default()).await.unwrap(),
    )
    .unwrap();
    assert_eq!(week["totals"]["first_listen"].as_i64(), Some(first), "first_listen is not ranged");
    assert_eq!(week["totals"]["plays"].as_i64(), Some(0), "the burst is outside this week");
    assert_eq!(week["totals"]["skips"].as_i64(), Some(0), "and so are its skips");

    // The average quality's denominator, which is the thing the card has to
    // report. Nothing here carried a quality score, so it is zero — and a
    // card reading "80.6/100" over zero listens is what this prevents.
    assert_eq!(t["quality_known"].as_i64(), Some(0));

    assert_eq!(t["loves"].as_i64(), Some(0));
    let e = db.upsert_entity("recording", "Track 1", "Real Artist", None).await.unwrap();
    db.set_love(uid, e, true).await.unwrap();
    let after = serde_json::to_value(
        db.get_ranged_stats(uid, None, false, &Default::default()).await.unwrap(),
    )
    .unwrap();
    assert_eq!(after["totals"]["loves"].as_i64(), Some(1));
}

/// Three consecutive plays of one track must store three listens.
///
/// The window used to be the track's own duration, and a back-to-back
/// repeat lands *exactly* one duration later — right on an inclusive
/// `BETWEEN` boundary. Whether the second play survived came down to poll
/// jitter, which is why a track played twice showed up once, sometimes.
#[tokio::test]
async fn a_track_on_repeat_is_not_deduplicated_away() {
    let db = testdb().await;
    let duration = 200u64;

    for pass in 0..3u64 {
        // Each pass is banked halfway through, so consecutive plays are
        // exactly one track length apart.
        let scrobbled_at = 1_700_000_000 + pass * duration + duration / 2;
        let mut p = play("Combustible", "Cœur de pirate", scrobbled_at);
        p.duration = Some(duration);
        // A per-pass id, as the live sources now produce.
        p.source_id = format!("jellyfin-item1-scrobble-{scrobbled_at}");
        assert!(
            db.save_scrobble(
                1,
                &p,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                ListenDisposition::LIVE
            )
            .await
            .unwrap(),
            "pass {pass} should have been stored"
        );
    }
    assert_eq!(db.listen_count_and_latest(1).await.unwrap().0, 3);
}

/// The same play arriving twice from two code paths — the live session and
/// the history walk — is still one listen. This is what the window is for,
/// and it must keep working now that the window is smaller.
#[tokio::test]
async fn the_same_play_reported_twice_is_still_one_listen() {
    let db = testdb().await;
    let mut first = play("Combustible", "Cœur de pirate", 1_700_000_000);
    first.duration = Some(200);
    assert!(db
        .save_scrobble(1, &first, None, None, None, None, None, None, None, ListenDisposition::LIVE)
        .await
        .unwrap());

    // Seconds later, under a different source_id, as the history endpoint
    // re-reports what the live session already banked.
    let mut echo = play("Combustible", "Cœur de pirate", 1_700_000_000 + 45);
    echo.duration = Some(200);
    echo.source_id = "jellyfin-item1-history-9".into();
    assert!(
        !db.save_scrobble(
            1,
            &echo,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            ListenDisposition::LIVE
        )
        .await
        .unwrap(),
        "a re-report within the lag window is the same listen"
    );
    assert_eq!(db.listen_count_and_latest(1).await.unwrap().0, 1);
}

/// The Plex compilation double-scrobble: the live path banks the *track*
/// artist and the history walk banks the *album* artist, so the same listen
/// arrived seconds apart under two names and neither row could see the
/// other.
///
/// This is what put "Various Artists" at the top of a real history's artist
/// chart, so the assertion is on the listen count rather than on the SQL —
/// it is the count that was wrong.
#[tokio::test]
async fn a_compilation_reported_under_two_names_is_still_one_listen() {
    let db = testdb().await;
    let mut live = play("Wherever I May Roam", "Jon Pardi", 1_700_000_000);
    live.duration = Some(300);
    assert!(db
        .save_scrobble(1, &live, None, None, None, None, None, None, None, ListenDisposition::LIVE)
        .await
        .unwrap());

    // One second later, off `/status/sessions/history/all`, which carries
    // the album artist and no track artist at all.
    let mut hist = play("Wherever I May Roam", "Various Artists", 1_700_000_001);
    hist.duration = Some(300);
    hist.source_id = "plex-hist-15194".into();
    assert!(
        !db.save_scrobble(
            1,
            &hist,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            ListenDisposition::LIVE
        )
        .await
        .unwrap(),
        "the placeholder carries no performer, so it cannot make this a second listen"
    );
    assert_eq!(db.listen_count_and_latest(1).await.unwrap().0, 1);
}

/// Save `p` as user 1's live listen; whether a row was written.
async fn bank(db: &Database, p: &Play) -> bool {
    db.save_scrobble(1, p, None, None, None, None, None, None, None, ListenDisposition::LIVE)
        .await
        .unwrap()
}

/// The Plex history double, as it was on the Pi 4B on 2026-11-30.
///
/// The live path stamps a play's start; Plex's history stamps `viewedAt`,
/// about halfway through it. "Reprise (from 'Spirited Away')" was banked live
/// at its start, and the history walk offered it again 106 s later — the
/// same title and, once filled in from the library, the same artist, but
/// outside the 60 s window, so it was stored and forwarded a second time.
/// 228 Plex listens in nine days went that way.
#[tokio::test]
async fn a_plex_history_row_stamped_mid_play_is_the_live_listen() {
    let db = testdb().await;
    let artist = "久石譲, Royal Philharmonic Orchestra";
    let start = 1_796_165_000;
    let mut live = play("Reprise (from ‘Spirited Away’)", artist, start);
    live.duration = Some(212);
    live.source_id = "plex-155345-scrobble-1796165000".into();
    assert!(bank(&db, &live).await);

    let mut hist = play("Reprise (from ‘Spirited Away’)", artist, start + 106);
    hist.duration = Some(212);
    hist.source_id = format!("{}14747", crate::db::PLEX_HISTORY_PREFIX);
    assert!(!bank(&db, &hist).await, "half a track after the live start is the same play");

    // Anywhere inside the play, and a little past its end, is still it.
    let mut late = hist.clone();
    late.timestamp = start + 212 + 30;
    late.source_id = format!("{}14748", crate::db::PLEX_HISTORY_PREFIX);
    assert!(!bank(&db, &late).await, "anywhere inside the play is the same play");
    assert_eq!(db.listen_count_and_latest(1).await.unwrap().0, 1);
}

/// The span is a Plex-history rule, not a wider window for everyone: the same
/// title half a track later from any other source is still a second listen.
#[tokio::test]
async fn only_a_plex_history_row_is_matched_across_the_play() {
    let db = testdb().await;
    let mut live = play("Let Down", "Radiohead", 1_700_000_000);
    live.duration = Some(299);
    assert!(bank(&db, &live).await);

    let mut other = play("Let Down", "Radiohead", 1_700_000_150);
    other.duration = Some(299);
    other.source_id = "navidrome-tr-1-1700000150".into();
    assert!(bank(&db, &other).await, "a non-history row keeps the 60 s window");
    assert_eq!(db.listen_count_and_latest(1).await.unwrap().0, 2);
}

/// A repeat the live path missed is still a listen. Played twice back to
/// back, the second time between polls: its history row is half a track past
/// its own start, which is past the end of the first play by more than the
/// window, so it is not taken for the first play's echo.
#[tokio::test]
async fn a_back_to_back_repeat_from_plex_history_is_its_own_listen() {
    let db = testdb().await;
    let mut first = play("Let Down", "Radiohead", 1_700_000_000);
    first.duration = Some(299);
    first.source_id = "plex-109501-scrobble-1700000000".into();
    assert!(bank(&db, &first).await);

    // The second play starts at +299 and is marked played half way, at +448.
    let mut again = play("Let Down", "Radiohead", 1_700_000_000 + 299 + 149);
    again.duration = Some(299);
    again.source_id = format!("{}14800", crate::db::PLEX_HISTORY_PREFIX);
    assert!(bank(&db, &again).await, "the play after this one is not its echo");
    assert_eq!(db.listen_count_and_latest(1).await.unwrap().0, 2);
}

/// The placeholder is treated as *unknown*, never as a wildcard that
/// swallows anything nearby. Two genuinely different songs sharing a title
/// inside the window — two covers back to back — are two listens, and
/// losing one of those is a listen gone off a permanent record.
#[tokio::test]
async fn two_different_songs_sharing_a_title_stay_two_listens() {
    let db = testdb().await;
    let mut first = play("Hallelujah", "Jeff Buckley", 1_700_000_000);
    first.duration = Some(120);
    assert!(db
        .save_scrobble(1, &first, None, None, None, None, None, None, None, ListenDisposition::LIVE)
        .await
        .unwrap());

    let mut second = play("Hallelujah", "k.d. lang", 1_700_000_030);
    second.duration = Some(120);
    second.source_id = "plex-999-scrobble-1700000030".into();
    assert!(
        db.save_scrobble(
            1,
            &second,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            ListenDisposition::LIVE
        )
        .await
        .unwrap(),
        "two named artists that differ are two listens, however close together"
    );
    assert_eq!(db.listen_count_and_latest(1).await.unwrap().0, 2);
}

/// A recording MBID settles it whatever the two servers called the
/// performer — the composer-vs-singer case, where neither side is the
/// Various Artists placeholder.
#[tokio::test]
async fn a_shared_recording_mbid_collapses_two_spellings() {
    let db = testdb().await;
    let mbid = "b1a9c0de-0000-4000-8000-000000000001";
    let mut live = play("Ennodu Nee Irundhaal", "Sid Sriram", 1_700_000_000);
    live.duration = Some(300);
    live.mbid_recording = Some(mbid.into());
    assert!(db
        .save_scrobble(1, &live, None, None, None, None, None, None, None, ListenDisposition::LIVE)
        .await
        .unwrap());

    let mut hist = play("Ennodu Nee Irundhaal", "A.R. Rahman", 1_700_000_004);
    hist.duration = Some(300);
    hist.source_id = "plex-hist-4242".into();
    hist.mbid_recording = Some(mbid.into());
    assert!(
        !db.save_scrobble(
            1,
            &hist,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            ListenDisposition::LIVE
        )
        .await
        .unwrap(),
        "same recording, same moment — one listen"
    );
    assert_eq!(db.listen_count_and_latest(1).await.unwrap().0, 1);
}

/// Every DSD listen polled before v0.65.0 was written as lossy PCM with a
/// score of 60. The classifier fix alone does not touch them, because
/// `quality_score` is written once at ingest — so this pass is the only
/// thing that makes the reported symptom go away.
///
/// Also pins that it is idempotent: a second run must correct nothing.
#[tokio::test]
async fn the_dsd_listens_stored_as_lossy_are_re_filed_once() {
    let db = testdb().await;
    let mut p = play("Speak to Me", "Pink Floyd", 1_700_000_000);
    p.duration = Some(90);
    db.save_scrobble(1, &p, None, None, None, None, None, None, None, ListenDisposition::LIVE)
        .await
        .unwrap();

    // Exactly what a Plex DSF session used to land as.
    sqlx::query(
        "UPDATE scrobbles SET codec = 'dsd_lsbf_planar', container = 'dsf',
                    sample_rate = 352800, format_type = 'pcm', is_lossless = 0,
                    quality_score = 60.0",
    )
    .execute(&db.pool)
    .await
    .unwrap();

    assert_eq!(db.reclassify_dsd_listens().await.unwrap(), 1);
    let (ft, lossless, mult, score): (String, bool, Option<i64>, f64) = sqlx::query_as(
        "SELECT format_type, is_lossless, dsd_multiplier, quality_score FROM scrobbles",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(ft, "dsd");
    assert!(lossless, "a DSD stream is not lossy");
    assert_eq!(mult, Some(64), "352800 is DSD64 quoted in bytes");
    assert_eq!(score, 100.0);

    assert_eq!(
        db.reclassify_dsd_listens().await.unwrap(),
        0,
        "the WHERE selects only rows still misclassified, so a second run is a no-op"
    );
}

/// Jellyfin/Emby listens stored their stream's bitrate in bits per second
/// until v0.133.0. The repair brings them to kbps, rescores a lossy one (its
/// score was the top lossy tier for any bits-per-second figure), leaves a
/// lossless score and other sources alone, and runs once.
#[tokio::test]
async fn mediabrowser_bitrates_in_bits_per_second_are_brought_to_kbps_once() {
    let db = testdb().await;
    for (title, source, n) in
        [("Lossy", "emby", 1), ("Lossless", "jellyfin", 2), ("Plex", "Plex", 3), ("Dsd", "emby", 4)]
    {
        let mut p = play(title, "Artist", 1_700_000_000 + n * 1000);
        p.source_name = source.into();
        p.source_id = format!("{source}-{n}");
        db.save_scrobble(1, &p, None, None, None, None, None, None, None, ListenDisposition::LIVE)
            .await
            .unwrap();
    }
    for (title, sql) in [
        ("Lossy", "codec = 'mp3', format_type = 'pcm', is_lossless = 0, bitrate = 128000, quality_score = 60.0"),
        ("Lossless", "codec = 'flac', format_type = 'pcm', is_lossless = 1, bitrate = 231743, quality_score = 80.0"),
        ("Plex", "codec = 'flac', format_type = 'pcm', is_lossless = 1, bitrate = 232, quality_score = 80.0"),
        // DSD1024 in kbps: big, and already right.
        ("Dsd", "codec = 'dsd_lsbf_planar', format_type = 'dsd', is_lossless = 1, bitrate = 45158, quality_score = 98.0"),
    ] {
        sqlx::query(&format!("UPDATE scrobbles SET {sql} WHERE title = '{title}'"))
            .execute(&db.pool)
            .await
            .unwrap();
    }

    assert_eq!(db.rescale_mediabrowser_bitrates().await.unwrap(), 2);
    let rows: Vec<(String, i64, f64)> =
        sqlx::query_as("SELECT title, bitrate, quality_score FROM scrobbles ORDER BY title")
            .fetch_all(&db.pool)
            .await
            .unwrap();
    assert_eq!(
        rows,
        vec![
            // Seeded scores, untouched: only the rescaled row is re-scored.
            ("Dsd".into(), 45158, 98.0),
            ("Lossless".into(), 232, 80.0),
            ("Lossy".into(), 128, 50.0),
            ("Plex".into(), 232, 80.0),
        ]
    );
    assert_eq!(db.rescale_mediabrowser_bitrates().await.unwrap(), 0, "a second run is a no-op");
}

/// The reader's library lookup finds only the asker's own listens. It used to
/// match a title across everyone's, and Tapedeck then decrypted that listen's
/// owner's credentials and asked their server on the asker's behalf (media lab,
/// 2026-11-21: LYRICS_NOT_SCOPED).
#[tokio::test]
async fn the_library_lyrics_lookup_reads_only_the_askers_listens() {
    let db = testdb().await;
    let a = db.create_user("emby-member", None, "pw", "user").await.unwrap();
    let b = db.create_user("plex-member", None, "pw", "user").await.unwrap();
    let mut p = play("Hound Dog", "Elvis Presley", 1_700_000_000);
    p.source_name = "emby".into();
    p.source_id = "emby-289-Living-Room".into();
    db.save_scrobble(a, &p, None, None, None, None, None, None, None, ListenDisposition::LIVE)
        .await
        .unwrap();
    sqlx::query("UPDATE scrobbles SET source_ref = 7").execute(&db.pool).await.unwrap();

    let mine = db.library_ref_for_track(a, "hound dog", "ELVIS PRESLEY").await.unwrap();
    assert_eq!(mine.map(|r| (r.user_id, r.source_ref)), Some((a, 7)));
    assert!(
        db.library_ref_for_track(b, "Hound Dog", "Elvis Presley").await.unwrap().is_none(),
        "someone else's listen is never the asker's library"
    );
}

/// A pairing code mints exactly one token and hands it over exactly once.
/// Both halves matter: a second approval would give an attacker who watched
/// someone type a code a token of their own, and a request row left holding
/// the token would be a second live copy of a credential.
#[tokio::test]
async fn a_pairing_code_is_single_use_in_both_directions() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "admin").await.unwrap();

    let (device_code, user_code) =
        db.start_pairing("Pano on Android", "submit read", None).await.unwrap();
    assert_eq!(user_code.len(), 9, "8 characters plus the separator");
    assert_eq!(db.poll_pairing(&device_code).await.unwrap(), PairingPoll::Pending);

    assert_eq!(db.approve_pairing(&user_code, uid, None).await.unwrap(), PairingApproval::Approved);
    // A second approval must not mint a second token.
    assert_eq!(
        db.approve_pairing(&user_code, uid, None).await.unwrap(),
        PairingApproval::Unavailable
    );

    let token = match db.poll_pairing(&device_code).await.unwrap() {
        PairingPoll::Approved(t) => t,
        other => panic!("expected a token, got {other:?}"),
    };
    // Collected once; the row is gone, so polling again cannot re-serve it.
    assert_eq!(db.poll_pairing(&device_code).await.unwrap(), PairingPoll::Unknown);

    // The token really works, and carries the scopes that were asked for.
    let auth = db.validate_token(&token).await.unwrap().expect("valid");
    assert_eq!(auth.user.user_id, uid);
    assert!(auth.can_read());
}

/// A pairing started from one account's session cannot be approved by
/// another. Approving mints the token for the approver and hands it to
/// whoever polls, so allowing it delivered the approver's credential to the
/// starter — an admin's, in the Strix scan of v0.120.0.
#[tokio::test]
async fn only_the_account_that_started_a_pairing_can_approve_it() {
    let db = testdb().await;
    let admin = db.create_user("ash", None, "pw", "admin").await.unwrap();
    let member = db.create_user("kit", None, "pw", "user").await.unwrap();

    let (device_code, user_code) =
        db.start_pairing("member-dev", "submit read write", Some(member)).await.unwrap();
    let seen = db.pairing_by_user_code(&user_code).await.unwrap().expect("pending");
    assert_eq!(seen.started_by, Some(member));
    assert_eq!(seen.started_by_name.as_deref(), Some("kit"));

    assert_eq!(
        db.approve_pairing(&user_code, admin, None).await.unwrap(),
        PairingApproval::OtherAccount
    );
    assert_eq!(db.poll_pairing(&device_code).await.unwrap(), PairingPoll::Pending, "no token");

    assert_eq!(
        db.approve_pairing(&user_code, member, None).await.unwrap(),
        PairingApproval::Approved
    );
    let PairingPoll::Approved(token) = db.poll_pairing(&device_code).await.unwrap() else {
        panic!("the starter's own approval mints");
    };
    assert_eq!(db.validate_token(&token).await.unwrap().unwrap().user.user_id, member);
}

/// A device with no account — the case pairing exists for — still pairs
/// with whoever approves, and the approval screen says nobody started it.
#[tokio::test]
async fn an_anonymous_pairing_belongs_to_its_approver() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    let (_, user_code) = db.start_pairing("Fire TV", "submit", None).await.unwrap();
    let seen = db.pairing_by_user_code(&user_code).await.unwrap().expect("pending");
    assert_eq!(seen.started_by, None);
    assert_eq!(db.approve_pairing(&user_code, uid, None).await.unwrap(), PairingApproval::Approved);
    let after = db.pairing_by_user_code(&user_code).await.unwrap().expect("still there");
    assert!(after.approved);
    assert_eq!(after.started_by, None, "the approver is not reported as the starter");
}

/// `read` is an explicit grant. A token that only says `submit` must not be
/// able to read, or the scope column would be decoration again.
#[tokio::test]
async fn read_is_not_implied_by_submit() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();

    let plain = db.create_token(uid, "scrobbler", "submit", None, false).await.unwrap();
    assert!(!db.validate_token(&plain).await.unwrap().unwrap().can_read());

    let reader = db.create_token(uid, "plugin", "submit read", None, false).await.unwrap();
    assert!(db.validate_token(&reader).await.unwrap().unwrap().can_read());
}

/// The same discipline for `write`, and the pair that matters most: `read`
/// and `write` must not imply each other. A phone that may edit a listen is
/// a different grant from one that may enumerate the history, and every
/// scrobble client in the world holds `submit` — that one must carry
/// neither.
#[tokio::test]
async fn write_is_its_own_grant_and_implies_nothing() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();

    let submit = db.create_token(uid, "scrobbler", "submit", None, false).await.unwrap();
    let t = db.validate_token(&submit).await.unwrap().unwrap();
    assert!(!t.can_write(), "submit must not imply write");
    assert!(!t.can_read(), "submit must not imply read");

    // read does not carry write...
    let reader = db.create_token(uid, "plugin", "submit read", None, false).await.unwrap();
    let t = db.validate_token(&reader).await.unwrap().unwrap();
    assert!(t.can_read());
    assert!(!t.can_write(), "read must not imply write");

    // ...and write does not carry read.
    let writer = db.create_token(uid, "phone", "submit write", None, false).await.unwrap();
    let t = db.validate_token(&writer).await.unwrap().unwrap();
    assert!(t.can_write());
    assert!(!t.can_read(), "write must not imply read");

    // `all` is the one grant that covers both.
    let every = db.create_token(uid, "trusted", "all", None, false).await.unwrap();
    let t = db.validate_token(&every).await.unwrap().unwrap();
    assert!(t.can_read() && t.can_write());

    // Substrings must not match: `rewrite` is not `write`.
    let sneaky = db.create_token(uid, "odd", "submit rewrite readonly", None, false).await.unwrap();
    let t = db.validate_token(&sneaky).await.unwrap().unwrap();
    assert!(!t.can_write(), "'rewrite' must not grant write");
    assert!(!t.can_read(), "'readonly' must not grant read");
}

/// `save_scrobble` hardcoded `status = 'pending'`, so a listen submitted as
/// `listen_type: "import"` was indistinguishable from one that had just
/// played and went out to Last.fm — rewriting a permanent public record
/// with someone's backfill. The forwarding queue is the thing to assert on:
/// a backfill must never appear in it.
#[tokio::test]
async fn a_backfilled_listen_is_never_queued_for_forwarding() {
    let db = testdb().await;

    db.save_scrobble(
        1,
        &play("Live", "A", 1000),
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
    db.save_scrobble(
        1,
        &play("Backfilled", "A", 2000),
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        ListenDisposition { imported: true, skipped: false, skip_unknown: false, short: false },
    )
    .await
    .unwrap();

    let pending = db.get_pending_scrobbles().await.unwrap();
    assert_eq!(pending.len(), 1, "only the live listen may be forwarded");
    assert_eq!(pending[0].play.title, "Live");

    // Both are still *stored* — an import is history, not a discard.
    assert_eq!(db.listen_count_and_latest(1).await.unwrap().0, 2);
}

/// A listen whose client sent an unreadable `skipped` (`"maybe"`, `[1]`) may
/// have been a skip or a play. It is counted — far more listens are played
/// than skipped — but filed as `'imported'`, because forwarding a skip is the
/// one mistake that cannot be taken back.
#[tokio::test]
async fn an_unreadable_skip_is_counted_but_never_forwarded() {
    let db = testdb().await;

    db.save_scrobble(
        1,
        &play("Unclear", "A", 1000),
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        ListenDisposition { imported: false, skipped: false, skip_unknown: true, short: false },
    )
    .await
    .unwrap();

    assert!(
        db.get_pending_scrobbles().await.unwrap().is_empty(),
        "an unreadable skip flag must never reach a sink"
    );
    assert_eq!(db.listen_count_and_latest(1).await.unwrap().0, 1, "it is counted as played");
}

/// A skip is stored so skip-rate analytics has something real to count, and
/// filed as `'imported'` so nothing forwards it: a skip on someone's
/// Last.fm is a wrong scrobble on a permanent record.
#[tokio::test]
async fn a_skipped_listen_is_stored_uncounted_and_unforwarded() {
    let db = testdb().await;

    db.save_scrobble(
        1,
        &play("Played", "A", 1000),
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
    db.save_scrobble(
        1,
        &play("Skipped", "A", 2000),
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        ListenDisposition { imported: false, skipped: true, skip_unknown: false, short: false },
    )
    .await
    .unwrap();

    assert!(
        db.get_pending_scrobbles().await.unwrap().iter().all(|p| p.play.title != "Skipped"),
        "a skip must never reach a sink"
    );
    assert_eq!(
        db.listen_count_and_latest(1).await.unwrap().0,
        1,
        "a skip is excluded from every count"
    );

    let stored: (i64,) =
        sqlx::query_as("SELECT COUNT(*) FROM scrobbles WHERE user_id = 1 AND skipped = TRUE")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(stored.0, 1, "but it is kept, so skip-rate analytics can see it");
}

/// These five were built on every listen and dropped on the floor:
/// `AudioQuality` carried them and `save_scrobble` had no columns to bind
/// them to. The regression to guard is silent — a field that is simply
/// always NULL.
#[tokio::test]
async fn the_full_quality_record_round_trips() {
    let db = testdb().await;
    let q = AudioQuality {
        format_type: Some("dsd".into()),
        container: Some("dsf".into()),
        source_quality: Some("hi-res".into()),
        dsd_rate: Some(2_822_400),
        dsd_multiplier: Some(64),
        dsd_to_pcm_converted: Some(true),
        delivery_codec: Some("ldac".into()),
        delivery_sample_rate: Some(96_000),
        delivery_bit_depth: Some(24),
        ..Default::default()
    };
    db.save_scrobble(
        1,
        &play("T", "A", 1000),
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

    let row: (Option<String>, Option<String>, Option<bool>, Option<i32>, Option<i32>) =
        sqlx::query_as(
            "SELECT container, source_quality, dsd_to_pcm_converted,
                        delivery_sample_rate, delivery_bit_depth
                   FROM scrobbles WHERE user_id = 1",
        )
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(row.0.as_deref(), Some("dsf"));
    assert_eq!(row.1.as_deref(), Some("hi-res"));
    assert_eq!(row.2, Some(true));
    assert_eq!(row.3, Some(96_000));
    assert_eq!(row.4, Some(24));
}

/// The bug this pass had from the start: its SQL grouped by
/// `LOWER(TRIM(artist))` while the Rust grouping also lowercases, so a
/// case-only variant was merged away before anything could report it. On a
/// real 21k-listen history that meant thirteen groups went unreported and
/// the screen said there was nothing to fix.
#[tokio::test]
async fn case_only_variants_are_reported() {
    let db = testdb().await;
    let mut ts = 1000u64;
    for (artist, n) in [("Linkin Park", 5), ("LINKIN PARK", 2), ("Kiss", 1), ("KISS", 3)] {
        for _ in 0..n {
            ts += 1000;
            db.save_scrobble(
                1,
                &play("T", artist, ts),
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
    }

    let v = db.artists_with_spelling_variants(1).await.unwrap();
    let lp = v.iter().find(|g| g.primary.eq_ignore_ascii_case("linkin park")).expect("found");
    assert_eq!(lp.primary, "Linkin Park", "the most-played spelling wins");
    assert_eq!(lp.variants, vec![("LINKIN PARK".to_string(), 2)]);
    assert!(lp.case_only, "differs only in case");

    let kiss = v.iter().find(|g| g.primary.eq_ignore_ascii_case("kiss")).expect("found");
    assert_eq!(kiss.primary, "KISS", "and it is the count that decides, not the casing");
}

/// The other half: a ligature is not a case difference. These are two
/// artists to every query — two chart rows, two entity keys — so they must
/// be reported *and* not marked cosmetic.
#[tokio::test]
async fn ligature_variants_are_reported_as_real() {
    let db = testdb().await;
    let mut ts = 1000u64;
    for (artist, n) in [("Cœur de pirate", 4), ("Coeur de Pirate", 2)] {
        for _ in 0..n {
            ts += 1000;
            db.save_scrobble(
                1,
                &play("T", artist, ts),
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
    }

    let v = db.artists_with_spelling_variants(1).await.unwrap();
    let g = v.iter().find(|g| g.primary.starts_with('C')).expect("grouped");
    assert_eq!(g.primary, "Cœur de pirate");
    assert_eq!(g.variants, vec![("Coeur de Pirate".to_string(), 2)]);
    assert!(!g.case_only, "a ligature splits the play count — not cosmetic");
}

/// Two genuinely different artists must never be grouped, whatever the
/// normaliser folds.
#[tokio::test]
async fn different_artists_are_not_grouped() {
    let db = testdb().await;
    let mut ts = 1000u64;
    for artist in ["Burial", "Aphex Twin", "Karthik", "Karthika"] {
        ts += 1000;
        db.save_scrobble(
            1,
            &play("T", artist, ts),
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
    assert!(db.artists_with_spelling_variants(1).await.unwrap().is_empty());
}

/// The soundtrack case, in the exact shape it has in real data: an album
/// where every track carries the music director and each track also carries
/// its own singers.
///
/// The director must win, and must win *on breadth*. Ranking by play count
/// got this backwards on a real export — a singer whose one track had been
/// played more than the director's spread outranked them, and the fold ran
/// the wrong way, moving "Harris Jayaraj" onto a singer. Here the singers
/// deliberately out-play the director on their own track.
#[tokio::test]
async fn the_album_artist_wins_on_breadth_not_plays() {
    let db = testdb().await;
    let mut ts = 1_000u64;

    // Written out rather than looped so the play counts are visible: the
    // director is on three tracks with 1 play each, one singer has 9 on a
    // single track. Play count would crown the singer.
    let rows: [(&str, &str, usize); 5] = [
        ("Vaarayo Vaarayo", "Harris Jayaraj", 1),
        ("Hasili Fisiliye", "Harris Jayaraj", 1),
        ("Yaaro Yaaro", "Harris Jayaraj", 1),
        ("Vaarayo Vaarayo", "Unnikrishnan, Chinmayi & Megha", 9),
        ("Hasili Fisiliye", "Karthik", 2),
    ];
    for (title, artist, n) in rows {
        for _ in 0..n {
            ts += 1000;
            let mut p = play(title, artist, ts);
            p.album = Some("Aadhavan".into());
            db.save_scrobble(
                1,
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
    }

    let splits = db.tracks_with_split_attribution(1).await.unwrap();
    let v =
        splits.iter().find(|s| s.title == "vaarayo vaarayo").expect("the split track is listed");

    assert_eq!(v.primary, "Harris Jayaraj", "the director wins despite fewer plays");
    assert_eq!(v.primary_album_tracks, 3, "and wins because they are on every track");
    assert_eq!(v.folding.len(), 1);
    assert_eq!(v.folding[0].0, "Unnikrishnan, Chinmayi & Megha");
    assert_eq!(v.folding[0].1, 9);

    // Applying it keeps the singers rather than erasing them.
    let n = db
        .merge_track_attribution(
            1,
            "vaarayo vaarayo",
            "aadhavan",
            "Unnikrishnan, Chinmayi & Megha",
            "Harris Jayaraj",
        )
        .await
        .unwrap();
    assert_eq!(n, 9, "every stray listen moves");

    let credit: (Option<String>,) = sqlx::query_as(
        "SELECT artist_credit FROM scrobbles
             WHERE user_id = 1 AND LOWER(title) = 'vaarayo vaarayo'
               AND artist_credit IS NOT NULL LIMIT 1",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    let credit = credit.0.expect("the folded name is kept");
    assert!(credit.contains("Unnikrishnan"), "singers survive in the credit: {credit}");
    assert!(credit.contains("Harris Jayaraj"), "and so does the director: {credit}");

    // Nothing is left split.
    let after = db.tracks_with_split_attribution(1).await.unwrap();
    assert!(!after.iter().any(|s| s.title == "vaarayo vaarayo"));
}

#[tokio::test]
async fn dedup_rejects_duplicate_source() {
    let db = testdb().await;
    let p = play("Teardrop", "Massive Attack", 1000);
    assert!(db
        .save_scrobble(1, &p, None, None, None, None, None, None, None, ListenDisposition::LIVE)
        .await
        .unwrap());
    // same source_id + name → deduped
    assert!(!db
        .save_scrobble(1, &p, None, None, None, None, None, None, None, ListenDisposition::LIVE)
        .await
        .unwrap());
}

#[tokio::test]
async fn per_sink_delivery_is_tracked() {
    let db = testdb().await;
    db.save_scrobble(
        1,
        &play("T", "A", 2000),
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

    let pending = db.get_pending_scrobbles().await.unwrap();
    assert_eq!(pending.len(), 1);
    assert!(pending[0].delivered.is_empty());
    let id = pending[0].id;

    db.mark_sink_delivered(id, "lastfm").await.unwrap();
    db.mark_sink_delivered(id, "lastfm").await.unwrap(); // idempotent
    let pending = db.get_pending_scrobbles().await.unwrap();
    assert_eq!(pending[0].delivered, vec!["lastfm".to_string()]);

    // still pending until marked synced
    db.mark_scrobble_synced(id).await.unwrap();
    assert!(db.get_pending_scrobbles().await.unwrap().is_empty());
}

/// A listen a service declined for good is read back as refused by it, with
/// the reason kept on the row, and never as delivered (#85).
#[tokio::test]
async fn a_refusal_is_kept_with_its_reason_and_is_not_a_delivery() {
    let db = testdb().await;
    db.create_user("alice", None, "not-used-yet", "admin").await.unwrap();
    db.save_scrobble(
        1,
        &play("T", "A", 2000),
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
    let id = db.get_pending_scrobbles().await.unwrap()[0].id;
    db.mark_sink_refused(id, "Last.fm", "Last.fm ignored it: timestamp too old (code 3)")
        .await
        .unwrap();
    let pending = db.get_pending_scrobbles().await.unwrap();
    assert_eq!(pending[0].refused, vec!["Last.fm".to_string()]);
    assert!(pending[0].delivered.is_empty(), "a refusal is not a delivery");
    let stored: Option<String> =
        sqlx::query_scalar("SELECT refused_sinks FROM scrobbles WHERE id = ?")
            .bind(id)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert!(stored.unwrap().contains("timestamp too old"));
}

#[tokio::test]
async fn chain_name_and_output_binding_resolve() {
    let db = testdb().await;
    let uid = db.create_user("alice", None, "not-used-yet", "admin").await.unwrap();
    let chain = SignalChain {
        id: None,
        user_id: uid,
        name: "Desktop".into(),
        description: None,
        components: vec![],
        listening_context: ListeningContext::Active,
        icon: None,
        is_active: true,
        shared: false,
        total_hours: 0.0,
        created_at: 0,
    };
    let cid = db.create_chain(&chain).await.unwrap();

    // name → id (case-insensitive)
    assert_eq!(db.get_chain_by_name(uid, "desktop").await.unwrap(), Some(cid));
    assert_eq!(db.get_chain_by_name(uid, "nope").await.unwrap(), None);

    // auto-learn an output, unmapped resolves to None, then bind it
    db.record_output(uid, "Schiit Mimir", Some("usb")).await.unwrap();
    assert_eq!(db.resolve_binding(uid, "Schiit Mimir").await.unwrap(), None);
    db.set_binding(uid, "Schiit Mimir", Some(cid), None).await.unwrap();
    assert_eq!(db.resolve_binding(uid, "Schiit Mimir").await.unwrap(), Some((cid, None)));
}

#[tokio::test]
async fn bulk_set_chain_updates_only_targets() {
    let db = testdb().await;
    let uid = db.create_user("bob", None, "not-used-yet", "admin").await.unwrap();
    let cid = db
        .create_chain(&SignalChain {
            id: None,
            user_id: uid,
            name: "C".into(),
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
    db.save_scrobble(
        uid,
        &play("a", "x", 10),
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
    db.save_scrobble(
        uid,
        &play("b", "y", 20),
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
    let ids: Vec<i64> = db.get_all_scrobbles(uid).await.unwrap().iter().map(|r| r.id).collect();

    let n = db.bulk_set_scrobble_chain(uid, &ids[..1], Some(cid), None).await.unwrap();
    assert_eq!(n, 1);
    let rows = db.get_all_scrobbles(uid).await.unwrap();
    assert_eq!(rows.iter().filter(|r| r.chain_id == Some(cid)).count(), 1);
}

/// Chain and gear hours follow the listens, whenever the listens were
/// assigned.
///
/// This was an accumulator written at one insert site, which meant three
/// things looked identical from the outside — a chain that has plainly been
/// used reading zero. Only ingested listens counted (a polled Plex listen
/// added nothing), assigning a chain afterwards moved nothing, and
/// `equipment.total_hours` derives from this so gear inherited all of it.
/// The reported symptom was "assigning signal chains to devices doesn't
/// update the usage hours", which is the second of those.
#[tokio::test]
async fn chain_and_gear_hours_follow_the_listens_however_late_they_are_assigned() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "admin").await.unwrap();

    let gear = db
        .upsert_equipment(uid, "Bifrost 2", "dac", Some("Schiit"), None, 0.0, None)
        .await
        .unwrap();
    let cid = db
        .create_chain(&SignalChain {
            id: None,
            user_id: uid,
            name: "Desktop".into(),
            description: None,
            // The same gear at two steps. Joining `json_each` counted the
            // chain's whole running time once per mention, so a preamp used
            // twice doubled its own hours.
            components: vec![
                ChainComponent {
                    component_type: ComponentType::Dac,
                    name: "Bifrost 2".into(),
                    detail: None,
                    since: None,
                    equipment_id: Some(gear),
                    options: None,
                    slot_name: None,
                },
                ChainComponent {
                    component_type: ComponentType::Transport,
                    name: "Bifrost 2".into(),
                    detail: None,
                    since: None,
                    equipment_id: Some(gear),
                    options: None,
                    slot_name: None,
                },
            ],
            listening_context: ListeningContext::Active,
            icon: None,
            is_active: true,
            shared: false,
            total_hours: 0.0,
            created_at: 0,
        })
        .await
        .unwrap();

    // Two hours played, plus a skip of the same length. None of it is
    // assigned to the chain yet — which is the ordinary case, since a listen
    // polled from a media server carries no chain until one is bound.
    for (i, title) in ["a", "b"].iter().enumerate() {
        let mut p = play(title, "x", 1000 + i as u64);
        p.duration = Some(3600);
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
    let mut skipped = play("c", "x", 3000);
    skipped.duration = Some(3600);
    db.save_scrobble(
        uid,
        &skipped,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        ListenDisposition { imported: false, skipped: true, skip_unknown: false, short: false },
    )
    .await
    .unwrap();

    let hours = |c: &SignalChain| (c.total_hours * 100.0).round() / 100.0;
    assert_eq!(hours(&db.get_chain(uid, cid).await.unwrap().unwrap()), 0.0);

    // Now assign them, the way binding an output device or fixing a listen
    // by hand would. An accumulator counted nothing here; the derivation
    // picks up every listen that carries the chain.
    let ids: Vec<i64> = db.get_all_scrobbles(uid).await.unwrap().iter().map(|r| r.id).collect();
    assert_eq!(ids.len(), 3);
    db.bulk_set_scrobble_chain(uid, &ids, Some(cid), None).await.unwrap();

    let chain = db.get_chain(uid, cid).await.unwrap().unwrap();
    assert_eq!(hours(&chain), 2.0, "two played hours; the skip is not one of them");
    assert_eq!(
        hours(&db.get_chains(uid).await.unwrap()[0]),
        2.0,
        "the listing and the single read must agree"
    );

    // Gear sums its chains, and the doubled component must not double it.
    let gear_row = db.get_equipment(uid).await.unwrap().into_iter().find(|g| g.id == gear).unwrap();
    assert_eq!((gear_row.total_hours * 100.0).round() / 100.0, 2.0);

    // Unassigning takes the hours back with it, which an accumulator could
    // never do.
    db.bulk_set_scrobble_chain(uid, &ids, None, None).await.unwrap();
    assert_eq!(hours(&db.get_chain(uid, cid).await.unwrap().unwrap()), 0.0);
}

/// A token per app, each with its own chain, is the whole point of
/// `default_chain_id` — so validating a token must hand back the chain in
/// the same breath as the identity, and editing must not re-issue it.
/// Merge and split rewrite `session_id` across rows and then rebuild the
/// aggregates from what's left — the failure worth designing out is a
/// session whose counts disagree with its own listens.
/// A rebuild has to produce the same aggregates the per-session recompute
/// did, because it no longer calls it: the walk now folds every session in
/// Rust and writes it once, which is what took a 49k-listen rebuild from
/// ~50,000 autocommitted round trips down to one transaction. On the dev
/// machine the old version merely looked slow; on a Pi with the database on
/// an SD card it ran past a reverse proxy's 100s timeout and the request
/// died with a 524 while the rebuild carried on unseen.
///
/// The quality average is the part whose mechanics changed and the part
/// most easily got wrong: `AVG(quality_score)` ignores NULLs, and most
/// listens have none, so summing over every row and dividing by the row
/// count would score an imported history at nearly zero.
#[tokio::test]
async fn a_rebuild_groups_by_the_gap_and_keeps_the_aggregates_honest() {
    let db = testdb().await;
    let uid = db.create_user("ida", None, "x", "user").await.unwrap();

    // Three listens close together, then a long gap, then two more.
    // Durations and scores are deliberately uneven, and two listens carry
    // no score at all.
    // Scores come from formats (#162): MP3 at 192 is 75, at 128 is 50, at
    // 320 is 90.
    let listens: [(u64, u64, Option<i32>); 5] = [
        (1_000, 180, Some(192)),
        (1_200, 180, None),
        (1_400, 200, Some(128)),
        (10_000, 240, None),
        (10_300, 120, Some(320)),
    ];
    for (i, (ts, dur, kbps)) in listens.iter().enumerate() {
        let mut p = play(&format!("t{i}"), "A", *ts);
        p.duration = Some(*dur);
        let quality = AudioQuality {
            codec: kbps.map(|_| "mp3".into()),
            bitrate: *kbps,
            is_lossless: kbps.map(|_| false),
            ..Default::default()
        };
        db.save_scrobble(
            uid,
            &p,
            Some(&quality),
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

    let (sessions, linked) = db.rebuild_sessions(uid, 1800).await.unwrap();
    assert_eq!(sessions, 2, "the two-and-a-half-hour gap makes two sittings");
    assert_eq!(linked, 5, "every listen belongs to one of them");

    let rows = db.list_sessions(uid, 50, 0).await.unwrap();
    assert_eq!(rows.len(), 2);
    // `list_sessions` is newest first.
    let (early, late) = (&rows[1], &rows[0]);

    assert_eq!(early.track_count, 3);
    assert_eq!(early.started_at, 1_000);
    assert_eq!(early.ended_at, Some(1_600), "the last listen's start plus its length");
    assert_eq!(early.total_duration, 560);
    assert_eq!(late.track_count, 2);
    assert_eq!(late.total_duration, 360);

    // 75 and 50 averaged over the *two* listens that had a score, not over
    // all three.
    let early_q = early.avg_quality_score.expect("two of the three were scored");
    assert!((early_q - 62.5).abs() < 0.001, "expected 62.5, got {early_q}");
    let late_q = late.avg_quality_score.expect("one of the two was scored");
    assert!((late_q - 90.0).abs() < 0.001, "expected 90, got {late_q}");

    // Every listen actually carries its link — the bug `rebuild_sessions`
    // was written to fix in the first place was sessions with track counts
    // and no contents.
    let linked_rows: (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM scrobbles WHERE user_id = ? AND session_id IS NOT NULL",
    )
    .bind(uid)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(linked_rows.0, 5);

    // Idempotent: running it again regroups to the same shape rather than
    // stacking a second set of sessions on top.
    let (again, _) = db.rebuild_sessions(uid, 1800).await.unwrap();
    assert_eq!(again, 2);
    assert_eq!(db.list_sessions(uid, 50, 0).await.unwrap().len(), 2);
}

/// A regroup lets other writes in while it runs, and no listen is without a
/// session at any point in it (#87). Since #102 the settler does the writing,
/// in transactions of about `SETTLE_BATCH` listens.
#[tokio::test]
async fn a_rebuild_is_written_in_batches_that_are_each_a_whole_history() {
    let db = testdb().await;
    let uid = db.create_user("hana", None, "x", "user").await.unwrap();

    // Three batches of sittings, two listens each, 100 minutes apart.
    let sittings = super::sessions::SETTLE_BATCH as u64 * 2 + 50;
    for n in 0..sittings {
        for i in 0..2 {
            let mut p = play(&format!("t{n}-{i}"), "A", 1_000_000 + n * 6_000 + i * 200);
            p.duration = Some(180);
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
    }
    let (first, _) = db.rebuild_sessions(uid, 1800).await.unwrap();
    assert_eq!(first, sittings);
    let before = db.list_sessions(uid, 1000, 0).await.unwrap();

    // Every listen becomes a sitting of its own, so every batch has listens to
    // move out of the sittings the first rebuild made.
    let db = Arc::new(db);
    let rebuild = tokio::spawn({
        let db = db.clone();
        async move { db.rebuild_sessions(uid, 10).await }
    });
    let mut seen = HashSet::new();
    while !rebuild.is_finished() {
        let (loose, count): (i64, i64) = sqlx::query_as(
            "SELECT (SELECT COUNT(*) FROM scrobbles WHERE session_id IS NULL),
                    (SELECT COUNT(*) FROM sessions)",
        )
        .fetch_one(&db.pool)
        .await
        .unwrap();
        assert_eq!(loose, 0, "a listen lost its session partway through");
        seen.insert(count);
        sqlx::query("UPDATE users SET display_name = 'H' WHERE id = ?")
            .bind(uid)
            .execute(&db.pool)
            .await
            .expect("another write waits its turn, and gets one");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let (second, linked) = rebuild.await.unwrap().unwrap();
    assert_eq!((second, linked), (sittings * 2, sittings * 2));
    assert!(seen.len() > 1, "the batches were committed one at a time: {seen:?}");

    // The opening half of each split sitting is the sitting it was.
    let after = db.list_sessions(uid, 1000, 0).await.unwrap();
    assert_eq!(after.len() as u64, sittings * 2);
    assert!(after.iter().all(|s| s.track_count == 1 && s.total_duration == 180));
    let kept: HashSet<i64> = after.iter().map(|s| s.id).collect();
    assert!(before.iter().all(|s| kept.contains(&s.id)));

    // And folding everything together leaves one, with nothing left over.
    assert_eq!(db.rebuild_sessions(uid, 24 * 3600).await.unwrap().0, 1);
    let one = db.list_sessions(uid, 1000, 0).await.unwrap();
    assert_eq!(one.len(), 1);
    assert_eq!(one[0].track_count as u64, sittings * 2);
}

/// A regroup that moves nothing is still written in batches. Only moved listens
/// counted once, so every mark read went into one transaction, and a delete
/// waiting behind it on a large history gave up with "database is locked".
#[tokio::test]
async fn a_rebuild_that_moves_nothing_is_written_in_batches_too() {
    let db = testdb().await;
    let uid = db.create_user("hana", None, "x", "user").await.unwrap();
    // Thirty sittings of one listen, 100 minutes apart.
    let mut hours = Vec::new();
    for n in 0..30u64 {
        let ts = 1_000_000 + n * 6_000;
        hours.push(ts as i64);
        save_live(&db, uid, &play(&format!("t{n}"), "A", ts)).await;
    }
    db.settle_sessions_now(uid).await.unwrap();
    let before = db.list_sessions(uid, 100, 0).await.unwrap();
    assert_eq!(before.len(), 30);

    db.mark_session_hours(uid, &hours).await.unwrap();
    let waiting = db.unsettled_session_hours(uid).await.unwrap();
    assert_eq!(waiting, 30);
    let pass = db.settle_sessions(uid, 10, None).await.unwrap();
    assert_eq!((pass.moved, pass.hours, pass.more), (0, 10, true), "one pass is one batch");

    // The rest follows, and the sittings are the ones they were.
    let rest = db.settle_sessions_now(uid).await.unwrap();
    assert_eq!((rest.moved, rest.hours, rest.more), (0, 20, false));
    let after = db.list_sessions(uid, 100, 0).await.unwrap();
    let ids = |v: &[SessionRow]| v.iter().map(|s| s.id).collect::<Vec<_>>();
    assert_eq!(ids(&after), ids(&before));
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
        sqlx::query(
            "INSERT INTO scrobbles (user_id, title, artist, timestamp, source_id, source_name)
             VALUES (?, ?, 'A', ?, ?, 'import')",
        )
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
        let plan: Vec<(i64, i64, i64, String)> = sqlx::query_as(
            "EXPLAIN QUERY PLAN
             UPDATE scrobbles SET company = 'x' WHERE user_id = 1 AND id IN (1, 2, 3)",
        )
        .fetch_all(&mut *conn)
        .await
        .unwrap();
        assert!(plan[0].3.contains("PRIMARY KEY"), "planned as an empty table: {}", plan[0].3);
        open.push(conn);
    }
}

/// An account made after the first start is on the current grouping rules
/// from its first listen, so a restart must not regroup it: it used to have no
/// `session_grouping` row and was marked whole at every account's next start.
#[tokio::test]
async fn a_new_account_is_already_on_the_current_grouping() {
    let db = testdb().await;
    let uid = db.create_user("ines", None, "x", "user").await.unwrap();
    let version: i64 = sqlx::query_scalar("SELECT version FROM session_grouping WHERE user_id = ?")
        .bind(uid)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(version, crate::db::sessions::GROUPING_VERSION);
    db.save_scrobble(
        uid,
        &play("t", "A", 1_000),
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
    db.settle_sessions_now(uid).await.unwrap();
    assert_eq!(db.adopt_session_grouping().await.unwrap(), 0, "nobody to regroup");
    assert_eq!(db.unsettled_session_hours(uid).await.unwrap(), 0);
}

/// A regroup that changes no sitting leaves every `updated_at` alone, so the
/// statistics worker has nothing to redo; a real change still moves it.
#[tokio::test]
async fn a_regroup_that_changes_nothing_leaves_the_sittings_unstamped() {
    let db = testdb().await;
    let uid = db.create_user("jun", None, "x", "user").await.unwrap();
    for (i, ts) in [1_000, 1_200, 1_400, 10_000, 10_200].iter().enumerate() {
        db.save_scrobble(
            uid,
            &play(&format!("t{i}"), "A", *ts),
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
    db.settle_sessions_now(uid).await.unwrap();
    // Far in the past, so a bump cannot hide inside the same second.
    sqlx::query("UPDATE sessions SET updated_at = 100 WHERE user_id = ?")
        .bind(uid)
        .execute(&db.pool)
        .await
        .unwrap();
    async fn stamps(db: &Database, uid: i64) -> Vec<(i64, i64)> {
        // Oldest sitting first: the settler works newest first, so ids don't say.
        sqlx::query_as("SELECT id, updated_at FROM sessions WHERE user_id = ? ORDER BY started_at")
            .bind(uid)
            .fetch_all(&db.pool)
            .await
            .unwrap()
    }
    let before = stamps(&db, uid).await;
    assert_eq!(before.len(), 2);

    db.mark_all_sessions(uid).await.unwrap();
    let s = db.settle_sessions_now(uid).await.unwrap();
    assert_eq!(s.moved, 0, "the same rules group the same listens the same way");
    assert_eq!(stamps(&db, uid).await, before, "nothing changed, nothing stamped");

    // A listen joining the first sitting changes it, and only it.
    db.save_scrobble(
        uid,
        &play("t5", "A", 1_600),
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
    db.settle_sessions_now(uid).await.unwrap();
    let after = stamps(&db, uid).await;
    assert_eq!(after.len(), 2);
    assert!(after[0].1 > 100, "the sitting that gained a listen is stamped");
    assert_eq!(after[1], before[1], "the other sitting is not");
}

#[tokio::test]
async fn sessions_merge_and_split_and_keep_their_aggregates_honest() {
    let db = testdb().await;
    let uid = db.create_user("hana", None, "x", "user").await.unwrap();

    // Two sittings an hour apart: the gap makes them separate. Saving is all
    // it takes — the triggers mark the hours and the settler groups them.
    for (i, ts) in [1_000, 1_200, 1_400, 10_000, 10_200].iter().enumerate() {
        db.save_scrobble(
            uid,
            &play(&format!("t{i}"), "A", *ts),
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
    db.settle_sessions_now(uid).await.unwrap();

    let sessions = db.list_sessions(uid, 50, 0).await.unwrap();
    assert_eq!(sessions.len(), 2, "the hour gap should make two sittings");
    let (first, second) = (sessions[1].id, sessions[0].id);
    let first_uuid = sessions[1].uuid.clone();
    assert_eq!(sessions[1].track_count + sessions[0].track_count, 5);

    // Merge: the earlier session survives and absorbs everything.
    let target = db.merge_sessions(uid, &[first, second]).await.unwrap().unwrap();
    assert_eq!(target, first);
    let merged = db.list_sessions(uid, 50, 0).await.unwrap();
    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0].track_count, 5, "aggregates rebuilt from the listens");
    assert_eq!(merged[0].uuid, first_uuid, "the earliest uuid is the one kept");

    // Split it back at the fourth listen: the same listens as before the merge.
    let listens = db.session_scrobbles(uid, target).await.unwrap();
    assert_eq!(listens.len(), 5);
    let new_id = db.split_session(uid, target, listens[3].id).await.unwrap().unwrap();
    let after = db.list_sessions(uid, 50, 0).await.unwrap();
    assert_eq!(after.len(), 2);
    let head: Vec<i64> =
        db.session_scrobbles(uid, target).await.unwrap().iter().map(|s| s.id).collect();
    assert_eq!(head, listens[..3].iter().map(|s| s.id).collect::<Vec<_>>());
    assert_eq!(db.session_scrobbles(uid, new_id).await.unwrap().len(), 2);
    assert_eq!(after[1].uuid, first_uuid, "the opening half keeps the uuid");

    // Splitting at the first listen is a no-op, not an empty session.
    let head = db.session_scrobbles(uid, target).await.unwrap()[0].id;
    assert!(db.split_session(uid, target, head).await.unwrap().is_none());
    assert_eq!(db.list_sessions(uid, 50, 0).await.unwrap().len(), 2);

    // Another user's session is untouchable, and naming one foreign id among
    // the caller's own moves nothing.
    let other = db.create_user("ivan", None, "x", "user").await.unwrap();
    assert!(db.merge_sessions(other, &[target, new_id]).await.unwrap().is_none());
    assert!(db.split_session(other, target, listens[1].id).await.unwrap().is_none());
    listen(&db, other, None, "x", "B", 50_000).await;
    db.settle_sessions_now(other).await.unwrap();
    let foreign = db.list_sessions(other, 50, 0).await.unwrap()[0].id;
    assert!(db.merge_sessions(uid, &[target, foreign]).await.unwrap().is_none());
    // One sitting named twice is one sitting: nothing to merge, and no join
    // marks written through it that a later split would have to undo.
    let marks = || async {
        sqlx::query_as::<_, (i64,)>("SELECT COUNT(*) FROM session_edges")
            .fetch_one(&db.pool)
            .await
            .unwrap()
            .0
    };
    let before = marks().await;
    assert!(db.merge_sessions(uid, &[target, target, target]).await.unwrap().is_none());
    assert_eq!(marks().await, before);
    let mine = db.list_sessions(uid, 50, 0).await.unwrap();
    assert_eq!(mine.len(), 2);
    assert_eq!(mine.iter().map(|s| s.track_count).sum::<i64>(), 5);

    // Hand edits outlive a change of gap. A gap of a day would fold
    // everything into one sitting; the split still stands.
    db.rebuild_sessions(uid, 86_400).await.unwrap();
    assert_eq!(db.list_sessions(uid, 50, 0).await.unwrap().len(), 2, "the cut survives");
}

/// Every count a session carries equals the listens in it, after every edit,
/// and a session emptied by an edit is gone rather than left at zero.
#[tokio::test]
async fn session_counts_match_their_listens_after_every_edit() {
    let db = testdb().await;
    let uid = db.create_user("ola", None, "x", "user").await.unwrap();
    for (i, ts) in [1_000u64, 1_300, 1_600, 9_000, 9_300, 20_000].iter().enumerate() {
        listen(&db, uid, None, &format!("t{i}"), "A", *ts).await;
    }
    async fn honest(db: &Database, uid: i64) {
        db.settle_sessions_now(uid).await.unwrap();
        let rows: Vec<(i64, i64, i64)> = sqlx::query_as(
            "SELECT s.id, s.track_count,
                    (SELECT COUNT(*) FROM scrobbles c WHERE c.session_id = s.id AND c.skipped = FALSE)
               FROM sessions s WHERE s.user_id = ?",
        )
        .bind(uid)
        .fetch_all(&db.pool)
        .await
        .unwrap();
        for (id, stored, real) in rows {
            assert_eq!(stored, real, "session {id} says {stored}, holds {real}");
            assert!(real > 0, "session {id} was emptied and left behind");
        }
        let loose: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM scrobbles WHERE user_id = ? AND skipped = FALSE AND session_id IS NULL",
        )
        .bind(uid)
        .fetch_one(&db.pool)
        .await
        .unwrap();
        assert_eq!(loose, 0);
    }
    honest(&db, uid).await;
    let s = db.list_sessions(uid, 50, 0).await.unwrap();
    assert_eq!(s.len(), 3);
    db.merge_sessions(uid, &[s[2].id, s[0].id]).await.unwrap().unwrap();
    honest(&db, uid).await;
    assert_eq!(db.list_sessions(uid, 50, 0).await.unwrap().len(), 1, "the one between folds in");
    let only = db.list_sessions(uid, 50, 0).await.unwrap()[0].id;
    let l = db.session_scrobbles(uid, only).await.unwrap();
    db.split_session(uid, only, l[5].id).await.unwrap().unwrap();
    honest(&db, uid).await;
    // Deleting the listen that was split off empties its session.
    db.delete_scrobble(uid, l[5].id).await.unwrap();
    honest(&db, uid).await;
    assert_eq!(db.list_sessions(uid, 50, 0).await.unwrap().len(), 1);
    // A listen turned into a skip leaves its session.
    sqlx::query("UPDATE scrobbles SET skipped = TRUE WHERE id = ?")
        .bind(l[0].id)
        .execute(&db.pool)
        .await
        .unwrap();
    honest(&db, uid).await;
}

/// The late listen of #102: a listen from three hours ago that arrives after
/// one from a minute ago joins nothing new. It lands in the stretch it was
/// played in.
#[tokio::test]
async fn a_late_listen_lands_where_it_was_played_not_in_the_newest_session() {
    let db = testdb().await;
    let uid = db.create_user("pia", None, "x", "user").await.unwrap();
    let now = 1_760_020_000u64;
    listen(&db, uid, None, "older", "A", now - 3 * 3600 - 1200).await;
    listen(&db, uid, None, "now-1", "A", now - 400).await;
    listen(&db, uid, None, "now", "A", now - 60).await;
    db.settle_sessions_now(uid).await.unwrap();
    let newest = db.list_sessions(uid, 50, 0).await.unwrap().remove(0);
    assert_eq!(newest.track_count, 2);

    // Played three hours ago, sent now.
    listen(&db, uid, None, "offline", "A", now - 3 * 3600).await;
    db.settle_sessions_now(uid).await.unwrap();
    let after = db.list_sessions(uid, 50, 0).await.unwrap();
    let still = after.iter().find(|s| s.id == newest.id).unwrap();
    assert_eq!(still.track_count, 2, "the newest session did not take it");
    assert_eq!(still.started_at, newest.started_at);
    // It joins the listen twenty minutes before it, inside the gap.
    let older = after.iter().find(|s| s.started_at == (now - 3 * 3600 - 1200) as i64).unwrap();
    assert_eq!(older.track_count, 2);
}

/// A regroup by another gap keeps the name and notes of every sitting that
/// still opens on the same listen.
#[tokio::test]
async fn a_changed_gap_keeps_names_and_notes() {
    let db = testdb().await;
    let uid = db.create_user("rui", None, "x", "user").await.unwrap();
    // Sittings 20 and 50 minutes apart.
    for (i, ts) in [1_000u64, 1_200, 1_200 + 180 + 1_200, 4_000 + 3_000, 7_300].iter().enumerate() {
        listen(&db, uid, None, &format!("t{i}"), "A", *ts).await;
    }
    db.rebuild_sessions(uid, 600).await.unwrap();
    let s = db.list_sessions(uid, 50, 0).await.unwrap();
    assert_eq!(s.len(), 3);
    let opening = s[2].id;
    db.set_session_title(uid, opening, Some("Morning")).await.unwrap();
    db.set_session_notes(uid, s[0].id, Some("late one")).await.unwrap();

    // 30 minutes folds the first two together; the elder keeps its name.
    db.rebuild_sessions(uid, 1800).await.unwrap();
    let s = db.list_sessions(uid, 50, 0).await.unwrap();
    assert_eq!(s.len(), 2);
    assert_eq!(s[1].id, opening);
    assert_eq!(s[1].title.as_deref(), Some("Morning"));
    assert_eq!(s[0].notes.as_deref(), Some("late one"));

    // Back to 10 minutes: the same three, and still named.
    db.rebuild_sessions(uid, 600).await.unwrap();
    let s = db.list_sessions(uid, 50, 0).await.unwrap();
    assert_eq!(s.len(), 3);
    assert_eq!(s[2].title.as_deref(), Some("Morning"));
}

/// Two named sittings never swallow each other when a gap or a late listen
/// would join them. A merge by hand still does.
#[tokio::test]
async fn named_sittings_stay_apart_unless_merged_by_hand() {
    let db = testdb().await;
    let uid = db.create_user("sia", None, "x", "user").await.unwrap();
    for (i, ts) in [1_000u64, 1_200, 5_000, 5_200].iter().enumerate() {
        listen(&db, uid, None, &format!("t{i}"), "A", *ts).await;
    }
    db.settle_sessions_now(uid).await.unwrap();
    let s = db.list_sessions(uid, 50, 0).await.unwrap();
    assert_eq!(s.len(), 2);
    db.set_session_title(uid, s[1].id, Some("One")).await.unwrap();
    db.set_session_title(uid, s[0].id, Some("Two")).await.unwrap();

    // A late listen fills the silence between them.
    listen(&db, uid, None, "bridge", "A", 3_000).await;
    db.settle_sessions_now(uid).await.unwrap();
    let s = db.list_sessions(uid, 50, 0).await.unwrap();
    assert_eq!(s.len(), 2, "kept sittings stay apart");
    assert_eq!(s[1].title.as_deref(), Some("One"));
    assert_eq!(s[1].track_count, 3, "the bridge joins the elder");

    let target = db.merge_sessions(uid, &[s[0].id, s[1].id]).await.unwrap().unwrap();
    let s = db.list_sessions(uid, 50, 0).await.unwrap();
    assert_eq!(s.len(), 1);
    assert_eq!(s[0].id, target);
    assert_eq!(s[0].title.as_deref(), Some("One"));
}

/// Every write path marks what it changed: the triggers see inserts, deletes,
/// and updates of time, length, skip and device, from any code that makes
/// them — a write path added later included.
#[tokio::test]
async fn every_listen_write_marks_its_hour() {
    let db = testdb().await;
    let uid = db.create_user("tia", None, "x", "user").await.unwrap();
    async fn marks(db: &Database) -> Vec<(i64, i64)> {
        sqlx::query_as("SELECT hour, seq FROM session_dirty ORDER BY hour")
            .fetch_all(&db.pool)
            .await
            .unwrap()
    }
    sqlx::query("DELETE FROM session_dirty").execute(&db.pool).await.unwrap();
    sqlx::query(
        "INSERT INTO scrobbles (user_id, title, artist, timestamp, source_id, source_name)
         VALUES (?, 't', 'a', 7200, 's1', 'raw')",
    )
    .bind(uid)
    .execute(&db.pool)
    .await
    .unwrap();
    assert_eq!(marks(&db).await, vec![(2, 1)]);
    sqlx::query("UPDATE scrobbles SET timestamp = 11000 WHERE source_id = 's1'")
        .execute(&db.pool)
        .await
        .unwrap();
    assert_eq!(marks(&db).await, vec![(2, 2), (3, 1)], "the hour it left and the hour it reached");
    sqlx::query("UPDATE scrobbles SET duration = 99 WHERE source_id = 's1'")
        .execute(&db.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE scrobbles SET skipped = TRUE WHERE source_id = 's1'")
        .execute(&db.pool)
        .await
        .unwrap();
    assert_eq!(marks(&db).await, vec![(2, 2), (3, 5)]);
    // What grouping does not read does not mark.
    sqlx::query("UPDATE scrobbles SET title = 'u', session_id = NULL WHERE source_id = 's1'")
        .execute(&db.pool)
        .await
        .unwrap();
    assert_eq!(marks(&db).await, vec![(2, 2), (3, 5)]);
    sqlx::query("DELETE FROM scrobbles WHERE source_id = 's1'").execute(&db.pool).await.unwrap();
    assert_eq!(marks(&db).await, vec![(2, 2), (3, 6)]);
    db.settle_sessions_now(uid).await.unwrap();
    assert!(marks(&db).await.is_empty());
}

/// The settler deletes a mark only if nothing touched its hour while it
/// worked: the compare-and-delete that is the whole concurrency argument.
#[tokio::test]
async fn a_mark_touched_during_a_settle_survives_it() {
    let db = testdb().await;
    let uid = db.create_user("uma", None, "x", "user").await.unwrap();
    listen(&db, uid, None, "a", "A", 7_200).await;
    // Simulate a write landing between the settler's read of the marks and
    // its delete: bump the counter after planning, before writing.
    let marks: Vec<(i64, i64)> =
        sqlx::query_as("SELECT hour, seq FROM session_dirty").fetch_all(&db.pool).await.unwrap();
    sqlx::query("UPDATE session_dirty SET seq = seq + 1").execute(&db.pool).await.unwrap();
    for (hour, seq) in &marks {
        let gone =
            sqlx::query("DELETE FROM session_dirty WHERE user_id = ? AND hour = ? AND seq = ?")
                .bind(uid)
                .bind(hour)
                .bind(seq)
                .execute(&db.pool)
                .await
                .unwrap()
                .rows_affected();
        assert_eq!(gone, 0);
    }
    assert_eq!(db.unsettled_session_hours(uid).await.unwrap(), 1);
    db.settle_sessions_now(uid).await.unwrap();
    assert_eq!(db.unsettled_session_hours(uid).await.unwrap(), 0);
    assert_eq!(db.linked_listens(uid).await.unwrap(), 1);
}

/// A change of device between two listens opens a sitting when both name it;
/// an unknown device is no evidence either way.
#[tokio::test]
async fn a_device_change_opens_a_sitting() {
    let db = testdb().await;
    let uid = db.create_user("vic", None, "x", "user").await.unwrap();
    for (i, (ts, dev)) in
        [(1_000u64, Some(1i64)), (1_300, Some(1)), (1_600, Some(2)), (1_900, None)]
            .iter()
            .enumerate()
    {
        listen(&db, uid, None, &format!("t{i}"), "A", *ts).await;
        sqlx::query("UPDATE scrobbles SET device_id = NULL WHERE title = ?")
            .bind(format!("t{i}"))
            .execute(&db.pool)
            .await
            .unwrap();
        if let Some(d) = dev {
            // Devices need rows; a bare id is enough for grouping.
            sqlx::query(
                "INSERT OR IGNORE INTO devices (id, user_id, machine_id, first_seen, last_seen)
                 VALUES (?, ?, ?, 0, 0)",
            )
            .bind(d)
            .bind(uid)
            .bind(format!("d{d}"))
            .execute(&db.pool)
            .await
            .unwrap();
            sqlx::query("UPDATE scrobbles SET device_id = ? WHERE title = ?")
                .bind(d)
                .bind(format!("t{i}"))
                .execute(&db.pool)
                .await
                .unwrap();
        }
    }
    db.settle_sessions_now(uid).await.unwrap();
    let s = db.list_sessions(uid, 50, 0).await.unwrap();
    assert_eq!(s.iter().map(|s| s.track_count).collect::<Vec<_>>(), vec![2, 2]);
}

/// Per-edit review hands the operator a choice, so the preview has to show
/// the whole ballot — not just the winner — and count the listens that carry
/// no release at all, since unifying stamps those too.
#[tokio::test]
async fn mixed_album_preview_reports_every_candidate_and_the_untagged() {
    let db = testdb().await;
    let uid = db.create_user("jo", None, "x", "user").await.unwrap();

    // Four listens on release A, one on B, two with no release at all.
    let mut plays = Vec::new();
    for i in 0..7 {
        let mut p = play(&format!("t{i}"), "Band", 100 + i as u64);
        p.album = Some("Record".into());
        p.mbid_release = match i {
            0..=3 => Some("aaaaaaaa-0000-0000-0000-000000000000".into()),
            4 => Some("bbbbbbbb-0000-0000-0000-000000000000".into()),
            _ => None,
        };
        plays.push(p);
    }
    for p in &plays {
        db.save_scrobble(uid, p, None, None, None, None, None, None, None, ListenDisposition::LIVE)
            .await
            .unwrap();
    }

    let mixed = db.albums_with_mixed_releases(uid).await.unwrap();
    assert_eq!(mixed.len(), 1, "{mixed:?}");
    let m = &mixed[0];
    assert_eq!(m.variants, 2);
    assert_eq!(m.winner_plays, 4);
    assert_eq!(m.untagged, 2, "listens with no release are counted separately");
    assert_eq!(m.candidates.len(), 2, "the operator sees the whole ballot");
    assert_eq!(m.candidates[0].plays, 4, "most-claimed first");

    // Unifying onto the *minority* release is allowed — that's the point of
    // reviewing — and it also stamps the untagged listens.
    let loser = m.candidates[1].mbid.clone();
    let n = db.unify_album_releases(uid, &[("Band", "Record", &loser)]).await.unwrap();
    assert_eq!(n, (1, 6), "everything except the one already on that release");
    assert!(db.albums_with_mixed_releases(uid).await.unwrap().is_empty());
}

/// The rename changed `artist` alone, and the joined-credit pass, reading the
/// old spelling in `artist_credit`, put it back on every apply.
#[tokio::test]
async fn the_sanitisers_steps_do_not_undo_each_other() {
    let db = testdb().await;
    let uid = db.create_user("mira", None, "x", "user").await.unwrap();
    crate::db::sanitise::steps_agree_case(&db, uid).await;
}

/// A repair with nothing to change must not ask for the write lock: an apply
/// runs dozens of them in a row, and each one that did kept everybody else out.
#[cfg(not(feature = "postgres"))]
#[tokio::test]
async fn a_repair_with_nothing_to_change_does_not_wait_for_the_write_lock() {
    let db = testdb().await;
    let uid = db.create_user("mira", None, "x", "user").await.unwrap();

    let held = crate::db::begin_write(&db.pool).await.unwrap();
    let n = tokio::time::timeout(Duration::from_secs(3), async {
        db.unify_album_releases(uid, &[("Band", "Record", "rel")]).await.unwrap().1
            + db.rename_artist(uid, "A", "B").await.unwrap()
            + db.fold_artist_credit(uid, "A feat. C", "A").await.unwrap()
            + db.merge_track_attribution(uid, "t", "Record", "A", "B").await.unwrap()
    })
    .await
    .expect("nothing matches, so nothing may wait");
    assert_eq!(n, 0);
    held.rollback().await.unwrap();
}

/// Taking a script out clears what it said, also when an earlier removal was
/// cut short; with nothing to clear it leaves the history alone.
#[tokio::test]
async fn removing_a_script_clears_its_scores_and_only_then_writes() {
    let db = testdb().await;
    let uid = db.create_user("mira", None, "x", "user").await.unwrap();
    db.save_scrobble(
        uid,
        &play("t", "A", 100),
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
    assert!(!db.delete_user_script(uid).await.unwrap());

    // Scores with no script: the removal that stopped half way.
    sqlx::query("UPDATE scrobbles SET custom_score = 0.5, custom_version = 'v1'")
        .execute(&db.pool)
        .await
        .unwrap();
    assert!(!db.delete_user_script(uid).await.unwrap(), "there was no script");
    let left: Option<f64> =
        sqlx::query_scalar("SELECT custom_score FROM scrobbles").fetch_one(&db.pool).await.unwrap();
    assert_eq!(left, None);
}

/// The duplicate that started this: "A.R. Rahman" and "A. R. Rahman" split
/// one artist across two rows of the same top-50.
#[test]
fn artist_spellings_normalise_to_one_identity() {
    assert_eq!(normalise_artist("A.R. Rahman"), normalise_artist("A. R. Rahman"));
    assert_eq!(normalise_artist("A.R. Rahman"), normalise_artist("AR Rahman"));
    assert_eq!(normalise_artist("Sigur Rós"), normalise_artist("sigur rós"));
    // Different artists must not collapse together.
    assert_ne!(normalise_artist("Bill Evans"), normalise_artist("Gil Evans"));
    assert_ne!(normalise_artist("The Beatles"), normalise_artist("Beatles"));
}

#[tokio::test]
async fn spelling_variants_are_found_and_merged_into_the_most_played() {
    let db = testdb().await;
    let uid = db.create_user("gina", None, "x", "user").await.unwrap();
    for (i, artist) in
        ["A.R. Rahman", "A.R. Rahman", "A.R. Rahman", "A. R. Rahman"].iter().enumerate()
    {
        db.save_scrobble(
            uid,
            &play(&format!("t{i}"), artist, 100 + i as u64),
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

    let found = db.artists_with_spelling_variants(uid).await.unwrap();
    assert_eq!(found.len(), 1, "{found:?}");
    // The spelling with the most plays is the one that survives.
    assert_eq!(found[0].primary, "A.R. Rahman");
    assert_eq!(found[0].variants.len(), 1);

    db.rename_artist(uid, "A. R. Rahman", "A.R. Rahman").await.unwrap();
    assert!(db.artists_with_spelling_variants(uid).await.unwrap().is_empty());
}

#[tokio::test]
async fn a_token_carries_its_default_chain_and_keeps_working_after_an_edit() {
    let db = testdb().await;
    let uid = db.create_user("erin", None, "x", "user").await.unwrap();
    let mk = |name: &str| SignalChain {
        id: None,
        user_id: uid,
        name: name.into(),
        description: None,
        components: vec![],
        listening_context: ListeningContext::Active,
        icon: None,
        is_active: true,
        shared: false,
        total_hours: 0.0,
        created_at: 0,
    };
    let desk = db.create_chain(&mk("Desk")).await.unwrap();
    let couch = db.create_chain(&mk("Couch")).await.unwrap();

    let token = db.create_token(uid, "fooyin", "submit", Some(desk), false).await.unwrap();
    assert_eq!(db.validate_token(&token).await.unwrap().unwrap().default_chain_id, Some(desk));

    let id = db.list_tokens(uid).await.unwrap()[0].id;
    assert!(db.update_token(uid, id, "fooyin", Some(couch), false).await.unwrap());
    // Same token string, new chain — nothing to re-paste into the client.
    assert_eq!(db.validate_token(&token).await.unwrap().unwrap().default_chain_id, Some(couch));

    assert!(db.update_token(uid, id, "fooyin", None, false).await.unwrap());
    assert_eq!(db.validate_token(&token).await.unwrap().unwrap().default_chain_id, None);

    // Someone else's token id is not editable.
    let other = db.create_user("frank", None, "x", "user").await.unwrap();
    assert!(!db.update_token(other, id, "stolen", Some(desk), false).await.unwrap());
}

/// The relay switch has to survive the round trip, and — the half worth
/// pinning — must be **off** for a token created without mentioning it.
/// Every token that existed before this column did reads as not-live, which
/// is what stops an upgrade forwarding anything it wasn't forwarding
/// yesterday. The rail that bounds it lives in `ingest::import_is_live`.
#[tokio::test]
async fn a_token_relays_imports_only_once_it_is_told_to() {
    let db = testdb().await;
    let uid = db.create_user("gina", None, "x", "user").await.unwrap();

    let quiet = db.create_token(uid, "some plugin", "submit", None, false).await.unwrap();
    assert!(!db.validate_token(&quiet).await.unwrap().unwrap().imports_are_live);

    let live = db.create_token(uid, "fooyin", "submit", None, true).await.unwrap();
    assert!(db.validate_token(&live).await.unwrap().unwrap().imports_are_live);

    // Flipped after the fact, without re-issuing — the whole point of
    // editing a token in place rather than minting a new one.
    let id =
        db.list_tokens(uid).await.unwrap().iter().find(|t| t.name == "some plugin").unwrap().id;
    assert!(db.update_token(uid, id, "some plugin", None, true).await.unwrap());
    assert!(db.validate_token(&quiet).await.unwrap().unwrap().imports_are_live);
    assert!(
        db.list_tokens(uid).await.unwrap().iter().find(|t| t.id == id).unwrap().imports_are_live
    );

    // And back off again.
    assert!(db.update_token(uid, id, "some plugin", None, false).await.unwrap());
    assert!(!db.validate_token(&quiet).await.unwrap().unwrap().imports_are_live);
}

#[tokio::test]
async fn disabled_user_cannot_authenticate_by_password_token_or_session() {
    let db = testdb().await;
    let hash = Database::hash_password("password123").await.unwrap();
    let uid = db.create_user("carol", None, &hash, "user").await.unwrap();
    let token = db.create_token(uid, "t", "submit", None, false).await.unwrap();
    let session = db.create_web_session(uid).await.unwrap();

    // enabled: all three work
    assert!(db.authenticate("carol", "password123").await.unwrap().is_some());
    assert!(db.validate_token(&token).await.unwrap().is_some());
    assert!(db.validate_session(&session).await.unwrap().is_some());

    db.set_user_disabled(uid, true).await.unwrap();

    // disabled: every path is rejected
    assert!(db.authenticate("carol", "password123").await.unwrap().is_none());
    assert!(db.validate_token(&token).await.unwrap().is_none());
    assert!(db.validate_session(&session).await.unwrap().is_none());
}

/// A user must be able to change the password on an account somebody else
/// created for them, and must not be able to do it without proving they
/// know the current one.
/// An unknown username takes as long as a wrong password for a real one:
/// both run one verify. Measured as a ratio, which survives a slow or
/// busy machine; before the dummy it was well under one-tenth.
#[tokio::test]
async fn an_unknown_username_takes_as_long_as_a_real_one() {
    let db = testdb().await;
    let hash = Database::hash_password("right").await.unwrap();
    db.create_user("carol", None, &hash, "member").await.unwrap();
    let time = |user: &'static str| {
        let db = &db;
        async move {
            let t = std::time::Instant::now();
            for _ in 0..3 {
                assert!(db.authenticate(user, "wrong").await.unwrap().is_none());
            }
            t.elapsed().as_secs_f64()
        }
    };
    let real = time("carol").await;
    let unknown = time("nobody-here").await;
    let ratio = unknown / real;
    assert!(ratio > 0.5, "unknown {unknown:.3}s vs real {real:.3}s: ratio {ratio:.2}");
}

#[tokio::test]
async fn a_user_can_change_their_own_password_but_only_with_the_old_one() {
    let db = testdb().await;
    let hash = Database::hash_password("original-pw").await.unwrap();
    let uid = db.create_user("colin", None, &hash, "user").await.unwrap();

    assert!(db.check_user_password(uid, "original-pw").await);
    assert!(!db.check_user_password(uid, "not-the-password").await);

    let next = Database::hash_password("a-better-one").await.unwrap();
    assert!(db.update_user_password(uid, &next).await.unwrap());
    assert!(db.authenticate("colin", "a-better-one").await.unwrap().is_some());
    assert!(db.authenticate("colin", "original-pw").await.unwrap().is_none());
}

/// Changing a password is normally a reaction to "someone else may have
/// this", so the sessions opened with the old one must not survive it.
#[tokio::test]
async fn changing_a_password_drops_the_sessions_opened_with_the_old_one() {
    let db = testdb().await;
    let hash = Database::hash_password("original-pw").await.unwrap();
    let uid = db.create_user("colin", None, &hash, "user").await.unwrap();
    let elsewhere = db.create_web_session(uid).await.unwrap();
    assert!(db.validate_session(&elsewhere).await.unwrap().is_some());

    db.clear_user_sessions(uid).await.unwrap();
    assert!(db.validate_session(&elsewhere).await.unwrap().is_none());
}

/// A profile field distinguishes "leave alone" from "clear", so a request
/// naming one field cannot blank the others.
#[tokio::test]
async fn a_profile_edit_touches_only_the_fields_it_names() {
    let db = testdb().await;
    let uid = db.create_user("colin", Some("Colin"), "x", "user").await.unwrap();
    db.update_profile(uid, None, Some(Some("Collects tape.".into())), None).await.unwrap();

    let p = db.get_profile(uid).await.unwrap().unwrap();
    assert_eq!(p.bio.as_deref(), Some("Collects tape."));
    assert_eq!(p.display_name.as_deref(), Some("Colin"), "an unnamed field must survive");

    // Explicit null clears, and still leaves the rest alone.
    db.update_profile(uid, None, Some(None), None).await.unwrap();
    let p = db.get_profile(uid).await.unwrap().unwrap();
    assert_eq!(p.bio, None);
    assert_eq!(p.display_name.as_deref(), Some("Colin"));
}

/// One deck per person, enforced by the primary key: putting a second side
/// on replaces the first rather than erroring, because that is what
/// happened in the room — you took the record off.
#[tokio::test]
async fn a_user_has_one_deck_and_the_side_on_it_survives() {
    let db = testdb().await;
    let uid = db.create_user("colin", None, "x", "user").await.unwrap();
    let a = db
        .create_physical(
            uid, "vinyl", "Burial", "Untrue", None, None, None, None, None, None, "[]", None, None,
            None, None,
        )
        .await
        .unwrap();
    let b = db
        .create_physical(
            uid,
            "cd",
            "Aphex Twin",
            "SAW 85-92",
            None,
            None,
            None,
            None,
            None,
            None,
            "[]",
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap();

    assert!(db.get_spin(uid).await.unwrap().is_none(), "an empty deck to start");

    db.set_spin(uid, a, "A", 1_700_000_000, None, 0, "[]", None, None, 0).await.unwrap();
    let spin = db.get_spin(uid).await.unwrap().expect("a side is on");
    assert_eq!(spin.release_id, a);
    assert_eq!(spin.side, "A");
    assert_eq!(spin.paused_at, None);

    // Pausing keeps the same row rather than opening a second deck.
    db.set_spin(uid, a, "A", 1_700_000_000, Some(1_700_000_300), 0, "[]", None, None, 0)
        .await
        .unwrap();
    assert_eq!(db.get_spin(uid).await.unwrap().unwrap().paused_at, Some(1_700_000_300));

    // And a different record replaces it outright.
    db.set_spin(uid, b, "1", 1_700_001_000, None, 12, "[{}]", None, None, 0).await.unwrap();
    let spin = db.get_spin(uid).await.unwrap().unwrap();
    assert_eq!(spin.release_id, b);
    assert_eq!(spin.side, "1");
    assert_eq!(spin.paused_total, 12);

    assert!(db.clear_spin(uid).await.unwrap());
    assert!(db.get_spin(uid).await.unwrap().is_none());
}

/// Two people can each have a record on without seeing each other's.
#[tokio::test]
async fn one_persons_deck_is_not_anothers() {
    let db = testdb().await;
    let a = db.create_user("ashwin", None, "x", "admin").await.unwrap();
    let c = db.create_user("colin", None, "x", "user").await.unwrap();
    let mine = db
        .create_physical(
            a, "vinyl", "Burial", "Untrue", None, None, None, None, None, None, "[]", None, None,
            None, None,
        )
        .await
        .unwrap();
    db.set_spin(a, mine, "A", 1_700_000_000, None, 0, "[]", None, None, 0).await.unwrap();

    assert!(db.get_spin(a).await.unwrap().is_some());
    assert!(db.get_spin(c).await.unwrap().is_none());
    assert!(!db.clear_spin(c).await.unwrap(), "clearing an empty deck changes nothing");
    assert!(db.get_spin(a).await.unwrap().is_some(), "and leaves the other alone");
}

/// A tape remembers where it was left; a record has no such state.
///
/// The asymmetry is the design, not an omission — a cassette is sequential
/// and really is still parked halfway when you put it back in, while a
/// record has random access and goes back in its sleeve. Writing a park
/// point for vinyl would be modelling physics the object does not have.
#[tokio::test]
async fn a_tape_remembers_where_it_was_left_and_a_record_does_not() {
    let db = testdb().await;
    let uid = db.create_user("colin", None, "x", "user").await.unwrap();
    let tape = db
        .create_physical(
            uid, "cassette", "ABBA", "Gold", None, None, None, None, None, None, "[]", None, None,
            None, None,
        )
        .await
        .unwrap();
    let record = db
        .create_physical(
            uid, "vinyl", "Burial", "Untrue", None, None, None, None, None, None, "[]", None, None,
            None, None,
        )
        .await
        .unwrap();
    let disc = db
        .create_physical(
            uid,
            "cd",
            "Radiohead",
            "Pablo Honey",
            None,
            None,
            None,
            None,
            None,
            None,
            "[]",
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap();

    assert!(db.park_tape(uid, tape, "A", 754).await.unwrap(), "a cassette parks");
    assert!(!db.park_tape(uid, record, "A", 754).await.unwrap(), "a record does not");
    assert!(!db.park_tape(uid, disc, "1", 754).await.unwrap(), "nor does a disc");

    let shelf = db.list_physical(uid, None).await.unwrap();
    let got = |id: i64| shelf.iter().find(|r| r.id == id).unwrap();
    assert_eq!(got(tape).parked_side.as_deref(), Some("A"));
    assert_eq!(got(tape).parked_secs, Some(754));
    assert_eq!(got(record).parked_side, None);
    assert_eq!(got(record).parked_secs, None);

    // Playing it through winds it back to the start.
    assert!(db.rewind_tape(uid, tape).await.unwrap());
    let shelf = db.list_physical(uid, None).await.unwrap();
    assert_eq!(shelf.iter().find(|r| r.id == tape).unwrap().parked_side, None);

    // A C-number belongs to a cassette only (#103).
    assert!(db.set_tape_minutes(uid, tape, Some(60)).await.unwrap());
    assert!(!db.set_tape_minutes(uid, record, Some(60)).await.unwrap());
    let shelf = db.list_physical(uid, None).await.unwrap();
    assert_eq!(got_from(&shelf, tape).tape_minutes, Some(60));
    assert_eq!(got_from(&shelf, record).tape_minutes, None);
    assert!(db.set_tape_minutes(uid, tape, None).await.unwrap());
    assert_eq!(db.get_physical(uid, tape).await.unwrap().unwrap().tape_minutes, None);
}

fn got_from(shelf: &[crate::db::PhysicalRelease], id: i64) -> &crate::db::PhysicalRelease {
    shelf.iter().find(|r| r.id == id).unwrap()
}

/// The whole reason variants exist: two cartridges on one turntable, and
/// the hours have to land on the one that was actually fitted.
///
/// A variant overriding a step means the gear it replaced accrues **no**
/// wear for those listens — an elliptical stylus does not wear down while
/// the microlinear is in the headshell. Everything else in the chain is
/// shared and keeps accruing from both.
#[tokio::test]
async fn a_variant_moves_the_wear_onto_the_gear_that_was_fitted() {
    let db = testdb().await;
    let uid = db.create_user("ashwin", None, "x", "user").await.unwrap();

    let deck = db.upsert_equipment(uid, "LP5X", "turntable", None, None, 0.0, None).await.unwrap();
    let ell =
        db.upsert_equipment(uid, "Elliptical", "cartridge", None, None, 0.0, None).await.unwrap();
    let micro =
        db.upsert_equipment(uid, "Microlinear", "cartridge", None, None, 0.0, None).await.unwrap();

    let chain = db
        .create_chain(&SignalChain {
            id: None,
            user_id: uid,
            name: "Vinyl".into(),
            description: None,
            components: vec![
                ChainComponent {
                    component_type: ComponentType::Source,
                    name: "LP5X".into(),
                    detail: None,
                    since: None,
                    equipment_id: Some(deck),
                    options: None,
                    slot_name: None,
                },
                ChainComponent {
                    component_type: ComponentType::Source,
                    name: "Elliptical".into(),
                    detail: None,
                    since: None,
                    equipment_id: Some(ell),
                    options: None,
                    slot_name: None,
                },
            ],
            listening_context: ListeningContext::Active,
            icon: None,
            is_active: true,
            shared: false,
            total_hours: 0.0,
            created_at: 0,
        })
        .await
        .unwrap();

    let variant = db
        .create_variant(
            uid,
            chain,
            "Microlinear",
            &[VariantOverride { position: 1, equipment_id: Some(micro), name: None }],
        )
        .await
        .unwrap();

    // An hour on the base chain, then an hour on the variant.
    for (i, v) in [(1u64, None), (2u64, Some(variant))] {
        let mut play = play("t", "a", 1_700_000_000 + i * 10_000);
        play.duration = Some(3600);
        play.source_id = format!("s{i}");
        db.save_scrobble(
            uid,
            &play,
            None,
            None,
            Some(chain),
            v,
            None,
            None,
            None,
            ListenDisposition {
                imported: false,
                skipped: false,
                skip_unknown: false,
                short: false,
            },
        )
        .await
        .unwrap();
    }

    let (secs, _) = db.equipment_seconds(uid).await.unwrap();
    // The turntable is in both, so it gets both hours.
    assert_eq!(secs.get(&deck), Some(&7200), "the deck ran for both");
    // Each cartridge only for the listens it was fitted for.
    assert_eq!(secs.get(&ell), Some(&3600), "the elliptical only for its own");
    assert_eq!(secs.get(&micro), Some(&3600), "the microlinear only for its own");
}

/// "Various Artists" is a filing convention, not a performer.
///
/// Every track of every compilation credits it, so it wins any superlative
/// by construction on a shelf with compilations on it — which is how a
/// month's report came to be headed by a string that says nothing about
/// that month. The real name is in `artist_credit`, which is what v0.22.1
/// kept it for.
#[tokio::test]
async fn a_compilation_credits_the_performer_not_the_placeholder() {
    let db = testdb().await;
    let uid = db.create_user("ashwin", None, "x", "user").await.unwrap();

    // Three compilation tracks by one performer, and two by someone real.
    for (i, credit) in [Some("Punch"), Some("Punch"), Some("Punch")].iter().enumerate() {
        let mut p = play("t", "Various Artists", 1_700_000_000 + i as u64 * 100);
        p.source_id = format!("va{i}");
        // Two names, because `artist_credit` is only written when the
        // source named more than one — a single artist needs no credit.
        p.artists = credit.map(|c| vec![c.to_string(), "Kim Na Young".into()]);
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
            ListenDisposition {
                imported: false,
                skipped: false,
                skip_unknown: false,
                short: false,
            },
        )
        .await
        .unwrap();
    }
    for i in 0..2 {
        let mut p = play("u", "Burial", 1_700_100_000 + i as u64 * 100);
        p.source_id = format!("b{i}");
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
            ListenDisposition {
                imported: false,
                skipped: false,
                skip_unknown: false,
                short: false,
            },
        )
        .await
        .unwrap();
    }

    let rows = db.report_rows(uid, 1000).await.unwrap();
    assert_eq!(rows.len(), 5);
    // The credit survives the round trip — without it there is nothing to
    // prefer, and the whole fix has no input.
    let va: Vec<_> = rows.iter().filter(|r| is_various_artists(&r.artist)).collect();
    assert_eq!(va.len(), 3);
    assert!(
        va.iter().all(|r| r.artist_credit.as_deref() == Some("Punch; Kim Na Young")),
        "the performer has to reach the report, or there is nothing to credit"
    );
    // The primary is what a report counts — the whole joined credit would
    // be its own key and no more useful than the placeholder it replaced.
    assert_eq!(
        va[0].artist_credit.as_deref().and_then(|c| c.split(';').next()).map(str::trim),
        Some("Punch")
    );
}

#[tokio::test]
async fn count_active_admins_excludes_disabled() {
    let db = testdb().await;
    let a1 = db.create_user("a1", None, "x", "admin").await.unwrap();
    db.create_user("a2", None, "x", "admin").await.unwrap();
    assert_eq!(db.count_active_admins().await.unwrap(), 2);
    db.set_user_disabled(a1, true).await.unwrap();
    assert_eq!(db.count_active_admins().await.unwrap(), 1);
}

#[tokio::test]
async fn delete_user_cascades_their_data() {
    let db = testdb().await;
    let uid = db.create_user("dave", None, "x", "user").await.unwrap();
    db.save_scrobble(
        uid,
        &play("s", "a", 5),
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
    db.create_token(uid, "t", "submit", None, false).await.unwrap();
    // A connection has an FK to users — deletion must clear it, or the whole
    // cascade rolls back (the bug this guards against).
    db.set_connection(uid, "listenbrainz", r#"{"token":"secret"}"#, Some("dave")).await.unwrap();

    assert!(db.delete_user(uid).await.unwrap());
    assert!(db.get_all_scrobbles(uid).await.unwrap().is_empty());
    assert!(db.list_users().await.unwrap().iter().all(|u| u.id != uid));
    assert!(db.list_tokens(uid).await.unwrap().is_empty());
    assert!(db.list_connections(uid).await.unwrap().is_empty());
}

/// A session row that names the token that opened it, as sessions from before
/// v0.138.0 do.
async fn session_opened_by(db: &Database, uid: i64, tid: i64) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO sessions (user_id, started_at, ended_at, track_count, token_id, uuid)
         VALUES (?, 1760000100, 1760000280, 1, ?, 'u') RETURNING id",
    )
    .bind(uid)
    .bind(tid)
    .fetch_one(&db.pool)
    .await
    .unwrap()
}

/// A token that has submitted a listen owns a session row, and revoking it
/// still works: the secret stops authenticating and the session — the user's
/// listening history — is kept, just no longer attributed to the token.
///
/// The Strix scan of v0.120.0 found the delete failing on the foreign key and
/// leaving the token valid, which is revocation failing for exactly the tokens
/// that have been used.
#[tokio::test]
async fn a_token_that_has_submitted_can_still_be_revoked() {
    let db = testdb().await;
    let uid = db.create_user("gus", None, "x", "user").await.unwrap();
    let secret = db.create_token(uid, "t", "submit", None, false).await.unwrap();
    let tid = db.validate_token(&secret).await.unwrap().expect("valid").token_id;
    let sid = session_opened_by(&db, uid, tid).await;

    assert!(db.delete_token(uid, tid).await.expect("revoke a used token"));
    assert!(db.validate_token(&secret).await.unwrap().is_none(), "the secret is dead");
    let (kept,): (Option<i64>,) = sqlx::query_as("SELECT token_id FROM sessions WHERE id = ?")
        .bind(sid)
        .fetch_one(&db.pool)
        .await
        .expect("the session survives");
    assert_eq!(kept, None);
}

/// Somebody else's token id revokes nothing, and leaves their sessions alone.
#[tokio::test]
async fn revoking_is_scoped_to_the_caller() {
    let db = testdb().await;
    let a = db.create_user("hal", None, "x", "user").await.unwrap();
    let b = db.create_user("ida", None, "x", "user").await.unwrap();
    let secret = db.create_token(b, "t", "submit", None, false).await.unwrap();
    let tid = db.validate_token(&secret).await.unwrap().expect("valid").token_id;
    let sid = session_opened_by(&db, b, tid).await;

    assert!(!db.delete_token(a, tid).await.unwrap());
    assert!(db.validate_token(&secret).await.unwrap().is_some());
    let (kept,): (Option<i64>,) = sqlx::query_as("SELECT token_id FROM sessions WHERE id = ?")
        .bind(sid)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(kept, Some(tid));
}

/// The same foreign key, one level up: a user whose token opened a session
/// can be deleted. `tokens` used to clear before `sessions`.
#[tokio::test]
async fn delete_user_with_a_used_token() {
    let db = testdb().await;
    let uid = db.create_user("jo", None, "x", "user").await.unwrap();
    let secret = db.create_token(uid, "t", "submit", None, false).await.unwrap();
    let tid = db.validate_token(&secret).await.unwrap().expect("valid").token_id;
    session_opened_by(&db, uid, tid).await;

    assert!(db.delete_user(uid).await.expect("delete a user whose token was used"));
    assert!(db.validate_token(&secret).await.unwrap().is_none());
}

/// #197: `USER_ROWS` against the schema itself. A new table that points at
/// `users`, or at anything of a user's, fails here until deletion knows it.
#[tokio::test]
async fn deleting_a_user_covers_every_table() {
    use crate::db::users::{USER_LINKS, USER_ROWS};
    let db = testdb().await;
    // (table, column, points at, on delete)
    let keys: Vec<(String, String, String, String)> = sqlx::query_as(
        "SELECT m.name, f.\"from\", f.\"table\", f.on_delete
           FROM sqlite_master m JOIN pragma_foreign_key_list(m.name) f
          WHERE m.type = 'table'",
    )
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

/// The report in #197: somebody with a media server, a sitting and a patch.
#[tokio::test]
async fn delete_user_with_a_source_and_a_sitting() {
    let db = testdb().await;
    let host = db.create_user("kit", None, "x", "user").await.unwrap();
    let friend = db.create_user("lou", None, "x", "user").await.unwrap();
    for sql in [
        "INSERT INTO user_sources (id, user_id, kind) VALUES (1, ?, 'plex')",
        "INSERT INTO library_ratings (user_id, source_id, source_kind, kind, remote_id, entity_key,
             scale_max, fetched_at) VALUES (?, 1, 'plex', 'track', '7', 'k', 10, 0)",
        "INSERT INTO pushed_playlists (user_id, source_id, name_key, remote_id, pushed_at)
             VALUES (?, 1, 'n', '9', 0)",
        "INSERT INTO spools (id, uuid, host_user_id, started_at) VALUES (1, 's', ?, 0)",
    ] {
        sqlx::query(sql).bind(host).execute(&db.pool).await.unwrap();
    }
    for sql in [
        "INSERT INTO spool_members (spool_id, user_id, state) VALUES (1, ?, 'joined')",
        "INSERT INTO spool_captures (spool_id, user_id, from_user_id, title, artist, played_at)
             VALUES (1, ?1, ?2, 't', 'a', 0)",
        "INSERT INTO patches (uuid, follower_user_id, target_user_id, created_at, updated_at)
             VALUES ('p', ?1, ?2, 0, 0)",
        "INSERT INTO recommendations (user_id, from_user_id, kind, artist, origin, created_at)
             VALUES (?1, ?2, 'artist', 'Burial', 'kit', 0)",
    ] {
        let q = sqlx::query(sql).bind(friend);
        let q = if sql.contains("?2") { q.bind(host) } else { q };
        q.execute(&db.pool).await.unwrap();
    }

    assert!(db.delete_user(host).await.expect("delete a user with a source and a sitting"));
    assert!(db.list_users().await.unwrap().iter().any(|u| u.id == friend), "the friend stays");
    let (left,): (i64,) =
        sqlx::query_as("SELECT COUNT(*) FROM spool_captures").fetch_one(&db.pool).await.unwrap();
    assert_eq!(left, 0);
    let dub: (String, Option<i64>) =
        sqlx::query_as("SELECT origin, from_user_id FROM recommendations WHERE user_id = ?")
            .bind(friend)
            .fetch_one(&db.pool)
            .await
            .expect("a dub stays with whoever was given it");
    assert_eq!(dub, ("kit".to_string(), None));
}

#[tokio::test]
async fn interrupted_import_is_marked_on_startup() {
    let db = testdb().await;
    let uid = db.create_user("fay", None, "x", "admin").await.unwrap();
    // A job that started but never finished (process died) stays 'running'.
    let jid = db.create_import_job(uid, "file").await.unwrap();
    // A job that completed normally.
    let done = db.create_import_job(uid, "lastfm").await.unwrap();
    db.finish_import_job(done, "done", 10, 8, "ok").await.unwrap();

    let n = db.mark_running_imports_interrupted().await.unwrap();
    assert_eq!(n, 1, "only the unfinished job is touched");

    let imports = db.list_imports(uid).await.unwrap();
    let running = imports.iter().find(|r| r.id == jid).unwrap();
    assert_eq!(running.state, "interrupted");
    let finished = imports.iter().find(|r| r.id == done).unwrap();
    assert_eq!(finished.state, "done"); // untouched
}

#[tokio::test]
async fn connections_round_trip_and_hide_creds() {
    let db = testdb().await;
    let uid = db.create_user("erin", None, "x", "user").await.unwrap();
    db.set_connection(uid, "listenbrainz", r#"{"token":"secret"}"#, Some("erin_lb")).await.unwrap();

    // engine sees the credentials
    let fwd = db.get_connections_for_forwarding(uid).await.unwrap();
    assert_eq!(fwd, vec![("listenbrainz".to_string(), r#"{"token":"secret"}"#.to_string())]);

    // the public list exposes only service + account, never the token
    let list = db.list_connections(uid).await.unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].0, "listenbrainz");
    assert_eq!(list[0].1.as_deref(), Some("erin_lb"));

    assert!(db.delete_connection(uid, "listenbrainz").await.unwrap());
    assert!(db.list_connections(uid).await.unwrap().is_empty());
}

#[tokio::test]
async fn connection_credentials_are_encrypted_at_rest() {
    let db = testdb().await;
    let uid = db.create_user("frank", None, "x", "user").await.unwrap();
    db.set_connection(uid, "listenbrainz", r#"{"token":"PLAINTEXT_MARKER"}"#, None).await.unwrap();

    // The raw column must not contain the secret — a leaked backup is the
    // whole threat this defends against.
    let raw: (String,) =
        sqlx::query_as("SELECT credentials FROM user_connections WHERE user_id = ?")
            .bind(uid)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert!(!raw.0.contains("PLAINTEXT_MARKER"), "credential stored in the clear: {}", raw.0);
    assert!(SecretBox::is_encrypted(&raw.0));

    // …while the forwarding path still gets usable plaintext back.
    let fwd = db.get_connections_for_forwarding(uid).await.unwrap();
    assert_eq!(
        fwd,
        vec![("listenbrainz".to_string(), r#"{"token":"PLAINTEXT_MARKER"}"#.to_string())]
    );
}

#[tokio::test]
async fn source_credentials_round_trip_and_stay_sealed() {
    let db = testdb().await;
    let uid = db.create_user("grace", None, "x", "user").await.unwrap();
    db.create_source(
        uid,
        "plex",
        "Main",
        true,
        "http://plex.local:32400",
        r#"{"token":"PLEX_SECRET"}"#,
        Some("grace_plex"),
        None,
        "{}",
    )
    .await
    .unwrap();

    let raw: (String,) = sqlx::query_as("SELECT credentials FROM user_sources WHERE user_id = ?")
        .bind(uid)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert!(!raw.0.contains("PLEX_SECRET"));

    let src = db.list_sources_for_user(uid).await.unwrap().remove(0);
    assert_eq!(src.credential("token").as_deref(), Some("PLEX_SECRET"));
    assert_eq!(src.remote_account.as_deref(), Some("grace_plex"));
    assert!(src.is_usable());
}

#[tokio::test]
async fn sources_are_scoped_per_user() {
    let db = testdb().await;
    let a = db.create_user("heidi", None, "x", "user").await.unwrap();
    let b = db.create_user("ivan", None, "x", "user").await.unwrap();
    let a_id = db
        .create_source(
            a,
            "plex",
            "A",
            true,
            "http://a",
            r#"{"token":"ta"}"#,
            Some("heidi_plex"),
            None,
            "{}",
        )
        .await
        .unwrap();
    let b_id = db
        .create_source(
            b,
            "plex",
            "B",
            true,
            "http://b",
            r#"{"token":"tb"}"#,
            Some("ivan_plex"),
            None,
            "{}",
        )
        .await
        .unwrap();

    // Each user sees only their own row…
    assert_eq!(db.list_sources_for_user(a).await.unwrap().len(), 1);
    assert_eq!(db.get_source(a, a_id).await.unwrap().unwrap().url, "http://a");
    assert!(
        db.get_source(b, b_id).await.unwrap().unwrap().credential("token").as_deref() == Some("tb")
    );
    // An id belonging to someone else is a miss, not a leak.
    assert!(db.get_source(a, b_id).await.unwrap().is_none());

    // …while the engine sees both, each carrying its owner.
    let all = db.list_enabled_sources().await.unwrap();
    assert_eq!(all.len(), 2);
    assert!(all
        .iter()
        .any(|s| s.user_id == a && s.remote_account.as_deref() == Some("heidi_plex")));
    assert!(all.iter().any(|s| s.user_id == b && s.remote_account.as_deref() == Some("ivan_plex")));

    // Disabling drops it from the engine's view but keeps the config.
    db.update_source(
        a,
        a_id,
        "A",
        false,
        "http://a",
        r#"{"token":"ta"}"#,
        Some("heidi_plex"),
        None,
        "{}",
    )
    .await
    .unwrap();
    assert_eq!(db.list_enabled_sources().await.unwrap().len(), 1);
    assert!(db.get_source(a, a_id).await.unwrap().is_some());
}

#[tokio::test]
async fn several_sources_of_one_kind_coexist() {
    let db = testdb().await;
    let uid = db.create_user("kate", None, "x", "user").await.unwrap();

    let living = db
        .create_source(
            uid,
            "plex",
            "Living Room",
            true,
            "http://plex-a",
            r#"{"token":"ta"}"#,
            Some("kate"),
            None,
            "{}",
        )
        .await
        .unwrap();
    let study = db
        .create_source(
            uid,
            "plex",
            "Study",
            true,
            "http://plex-b",
            r#"{"token":"tb"}"#,
            Some("kate"),
            None,
            "{}",
        )
        .await
        .unwrap();
    let nav = db
        .create_source(
            uid,
            "navidrome",
            "NAS",
            true,
            "http://nd",
            r#"{"username":"kate","password":"pw"}"#,
            Some("kate"),
            None,
            "{}",
        )
        .await
        .unwrap();

    // Two Plex servers used to be impossible: the table had UNIQUE(user, kind).
    assert_ne!(living, study);
    assert_eq!(db.list_sources_for_user(uid).await.unwrap().len(), 3);
    assert_eq!(db.list_enabled_sources().await.unwrap().len(), 3);

    // Each keeps its own credentials and label.
    assert_eq!(
        db.get_source(uid, living).await.unwrap().unwrap().credential("token").as_deref(),
        Some("ta")
    );
    assert_eq!(
        db.get_source(uid, study).await.unwrap().unwrap().credential("token").as_deref(),
        Some("tb")
    );
    assert_eq!(db.get_source(uid, study).await.unwrap().unwrap().label, "Study");

    // Deleting one leaves its twin alone.
    assert!(db.delete_source(uid, living).await.unwrap());
    let left = db.list_sources_for_user(uid).await.unwrap();
    assert_eq!(left.len(), 2);
    assert!(left.iter().any(|s| s.id == study));
    assert!(left.iter().any(|s| s.id == nav));
}

/// A token made on a source takes it out of polling; removing the token, or
/// the source, puts things back. The token names its source on validation,
/// which is what lets ingest file the plugin's listens under that server.
#[tokio::test]
async fn a_plugin_token_moves_its_source_from_polling_to_the_plugin() {
    let db = testdb().await;
    let uid = db.create_user("lena", None, "x", "user").await.unwrap();
    let other = db.create_user("mo", None, "x", "user").await.unwrap();
    let nav = db
        .create_source(
            uid,
            "navidrome",
            "Pi",
            true,
            "http://nd",
            r#"{"username":"lena","password":"pw"}"#,
            Some("lena"),
            None,
            "{}",
        )
        .await
        .unwrap();
    assert_eq!(db.list_enabled_sources().await.unwrap().len(), 1);
    assert_eq!(db.sole_source_of_kind(uid, "navidrome").await.unwrap(), Some(nav));

    let first = db.create_source_token(uid, nav, "Navidrome plugin", "submit").await.unwrap();
    assert!(db.list_enabled_sources().await.unwrap().is_empty(), "plugin mode is not polled");
    assert_eq!(db.validate_token(&first).await.unwrap().unwrap().source_ref, Some(nav));
    assert_eq!(db.source_token(uid, nav).await.unwrap().unwrap().0, "submit");

    // Making another replaces the first rather than adding a second.
    let second =
        db.create_source_token(uid, nav, "Navidrome plugin", "submit write").await.unwrap();
    assert!(db.validate_token(&first).await.unwrap().is_none());
    assert_eq!(db.source_token(uid, nav).await.unwrap().unwrap().0, "submit write");

    // Someone else can't remove it.
    assert!(!db.delete_source_tokens(other, nav).await.unwrap());
    assert!(db.validate_token(&second).await.unwrap().is_some());

    // Removing it goes back to polling.
    assert!(db.delete_source_tokens(uid, nav).await.unwrap());
    assert!(db.validate_token(&second).await.unwrap().is_none());
    assert_eq!(db.list_enabled_sources().await.unwrap().len(), 1);

    // Deleting the source takes its token with it.
    let third = db.create_source_token(uid, nav, "Navidrome plugin", "submit").await.unwrap();
    assert!(db.delete_source(uid, nav).await.unwrap());
    assert!(db.validate_token(&third).await.unwrap().is_none());
    assert_eq!(db.sole_source_of_kind(uid, "navidrome").await.unwrap(), None);
}

#[tokio::test]
async fn a_listen_remembers_which_source_produced_it() {
    let db = testdb().await;
    let uid = db.create_user("liam", None, "x", "user").await.unwrap();
    let a = db
        .create_source(
            uid,
            "plex",
            "A",
            true,
            "http://a",
            r#"{"token":"ta"}"#,
            Some("liam"),
            None,
            "{}",
        )
        .await
        .unwrap();
    let b = db
        .create_source(
            uid,
            "plex",
            "B",
            true,
            "http://b",
            r#"{"token":"tb"}"#,
            Some("liam"),
            None,
            "{}",
        )
        .await
        .unwrap();

    db.save_scrobble(
        uid,
        &play("From A", "Artist", 100),
        None,
        None,
        None,
        None,
        None,
        Some("Plex"),
        Some(a),
        ListenDisposition::LIVE,
    )
    .await
    .unwrap();
    db.save_scrobble(
        uid,
        &play("From B", "Artist", 200),
        None,
        None,
        None,
        None,
        None,
        Some("Plex"),
        Some(b),
        ListenDisposition::LIVE,
    )
    .await
    .unwrap();

    // Without this the artwork proxy couldn't tell which of two Plex servers
    // to ask for a given listen's cover.
    let rows = db.get_all_scrobbles(uid).await.unwrap();
    let from_a = rows.iter().find(|r| r.title == "From A").unwrap();
    let from_b = rows.iter().find(|r| r.title == "From B").unwrap();
    assert_eq!(from_a.source_ref, Some(a));
    assert_eq!(from_b.source_ref, Some(b));
}

#[tokio::test]
async fn recording_a_poll_does_not_look_like_a_config_change() {
    let db = testdb().await;
    let uid = db.create_user("judy", None, "x", "user").await.unwrap();
    let sid = db
        .create_source(
            uid,
            "plex",
            "P",
            true,
            "http://p",
            r#"{"token":"t"}"#,
            Some("judy_plex"),
            None,
            "{}",
        )
        .await
        .unwrap();
    let before = db.get_source(uid, sid).await.unwrap().unwrap();

    db.record_source_poll(before.id, Some("boom")).await.unwrap();
    let after = db.get_source(uid, sid).await.unwrap().unwrap();

    // If a poll bumped updated_at the engine would rebuild the source every
    // single tick, reconnecting endlessly.
    assert_eq!(before.updated_at, after.updated_at);
    assert_eq!(after.last_error.as_deref(), Some("boom"));
    assert!(after.last_polled_at.is_some());
}

// ── Liner notes (Phase 7) ──

#[tokio::test]
async fn one_entity_per_spelling_and_the_mbid_is_only_an_alias() {
    let db = testdb().await;
    let first = db.upsert_entity("recording", "Xtal", "Aphex Twin", None).await.unwrap();
    // Same record typed differently is the same row...
    let again = db.upsert_entity("recording", " xtal ", "aphex twin", Some("mb-1")).await.unwrap();
    assert_eq!(first, again);
    // ...and learning the MBID later doesn't create a second one.
    assert_eq!(db.get_entity(first).await.unwrap().unwrap().mbid.as_deref(), Some("mb-1"));

    // A later lookup that knows nothing must not erase what we had.
    db.upsert_entity("recording", "Xtal", "Aphex Twin", None).await.unwrap();
    assert_eq!(db.get_entity(first).await.unwrap().unwrap().mbid.as_deref(), Some("mb-1"));

    // Same title by someone else is a different record.
    let other = db.upsert_entity("recording", "Xtal", "Some Coverband", None).await.unwrap();
    assert_ne!(first, other);
}

#[tokio::test]
async fn editing_a_note_keeps_what_it_said_before() {
    let db = testdb().await;
    let uid = db.create_user("ann", None, "x", "user").await.unwrap();
    let e = db.upsert_entity("release", "SAW 85-92", "Aphex Twin", None).await.unwrap();

    let id =
        db.upsert_note(uid, &NoteTarget::Entity(e), "first thoughts", "private").await.unwrap();
    let again =
        db.upsert_note(uid, &NoteTarget::Entity(e), "second thoughts", "public").await.unwrap();

    // One note per target — the second write edits rather than stacks.
    assert_eq!(id, again);
    assert_eq!(db.list_notes(uid).await.unwrap().len(), 1);
    let note = db.get_note(uid, id).await.unwrap().unwrap();
    assert_eq!(note.body_md, "second thoughts");
    assert_eq!(note.visibility, "public");

    // The earlier body survives the rewrite.
    let revs = db.note_revisions(uid, id).await.unwrap();
    assert_eq!(revs.len(), 1);
    assert_eq!(revs[0].body_md, "first thoughts");

    // Changing only the visibility is not a rewrite.
    db.upsert_note(uid, &NoteTarget::Entity(e), "second thoughts", "private").await.unwrap();
    assert_eq!(db.note_revisions(uid, id).await.unwrap().len(), 1);
}

/// A week, a month or a year is the third thing a note can be about, and
/// the CHECK on `notes` is what keeps the three from being confused for one
/// another. The key is the note's *identity*, so a malformed one has to be
/// refused at the door rather than stored — a note filed under a key the
/// Reports page cannot produce is a note its author can never find again,
/// which looks from the outside like a save that silently did nothing.
/// The whole point: a performer gets credit.
///
/// Play "Hilary Hahn plays Bach" and both of them have played it. Before
/// `scrobble_artists`, every chart in the application grouped by the single
/// `scrobbles.artist` column, so Bach took the listen and Hilary Hahn was
/// written into `artist_credit` as text that exactly one query read.
///
/// Asserts on the *readouts* rather than on the SQL, for the same reason
/// `a_skip_reaches_no_counting_readout` does: that is the only form that
/// catches a query written later.
#[tokio::test]
async fn a_performer_is_credited_alongside_the_composer() {
    let db = testdb().await;
    let uid = db.create_user("kit", None, "x", "user").await.unwrap();

    // Three violin sonatas, credited to both. Plus one listen of something
    // else, so "share of your listening" has a denominator worth dividing.
    for (i, ts) in [1_000u64, 2_000, 3_000].iter().enumerate() {
        let mut p = play(&format!("Partita {i}"), "Johann Sebastian Bach", *ts);
        p.album = Some("Bach: Violin Concertos".into());
        p.duration = Some(300);
        p.artists = Some(vec!["Johann Sebastian Bach".into(), "Hilary Hahn".into()]);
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
    let mut other = play("Xtal", "Aphex Twin", 9_000);
    other.duration = Some(300);
    db.save_scrobble(
        uid,
        &other,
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

    // The artist page, for somebody who is never the primary.
    let hh = db.artist_summary(uid, "Hilary Hahn").await.unwrap().expect("she has a page");
    assert_eq!(hh.plays, 3, "every sonata she played counts as hers");
    assert_eq!(db.artist_plays(uid, "Hilary Hahn").await.unwrap(), 3);
    assert_eq!(db.artist_top_tracks(uid, "Hilary Hahn", 10).await.unwrap().len(), 3);
    assert_eq!(db.artist_albums(uid, "Hilary Hahn", None, 10).await.unwrap().len(), 1);
    assert_eq!(
        db.artist_trend(uid, "Hilary Hahn", chrono_tz::UTC)
            .await
            .unwrap()
            .iter()
            .map(|(_, n)| n)
            .sum::<i64>(),
        3
    );

    // And the composer keeps his, undiminished — this adds a credit rather
    // than moving one.
    assert_eq!(db.artist_plays(uid, "Johann Sebastian Bach").await.unwrap(), 3);

    // The chart lists both, and `COUNT(*)` still means listens: a listen
    // crediting two artists must not count as two plays for either of them.
    let chart = db.chart(uid, "artists", None, 10, false).await.unwrap();
    let by_name = |n: &str| chart.iter().find(|r| r.name.eq_ignore_ascii_case(n));
    let bach = by_name("Johann Sebastian Bach").expect("Bach charts");
    let hahn = by_name("Hilary Hahn").expect("Hilary Hahn charts");
    assert_eq!(bach.plays, 3);
    assert_eq!(hahn.plays, 3);
    assert_eq!(by_name("Aphex Twin").unwrap().plays, 1);

    // Ranked among artists *heard*, not among record artists.
    let (rank, total) = db.artist_rank(uid, "Hilary Hahn").await.unwrap();
    assert!(rank > 0, "a performer has a rank at all");
    assert_eq!(total, 3, "Bach, Hilary Hahn and Aphex Twin");

    // An album is still the record's own, not the soloist's: fanning out
    // there would fold her albums into his.
    let album = db
        .album_summary(uid, "Johann Sebastian Bach", "Bach: Violin Concertos")
        .await
        .unwrap()
        .expect("the record");
    assert_eq!(album.plays, 3);
}

/// What a pushing client observed survives the round trip and reaches the
/// wire, and a client that says nothing costs nothing.
///
/// The reaching-the-wire half is the one worth pinning. These columns are
/// only useful if they come back out, and `ScrobbleRecord` is what
/// `/api/v1/scrobbles` serialises — a column added to the table but not to
/// that struct is written, stored, and invisible forever, with nothing
/// erroring to say so.
#[tokio::test]
async fn what_a_client_saw_of_the_playing_round_trips() {
    let db = testdb().await;
    let p = play("Xtal", "Aphex Twin", 1_700_000_000);
    assert!(db
        .save_scrobble(1, &p, None, None, None, None, None, None, None, ListenDisposition::LIVE)
        .await
        .unwrap());

    // A listen nobody reported this about stays null — not zero, which
    // would read as "heard none of it".
    let before =
        db.get_recent_scrobbles(1, 10, 0, None, None, None, None, None, None).await.unwrap();
    assert_eq!(before[0].listened_ms, None);
    assert_eq!(before[0].is_shuffle, None);
    assert_eq!(before[0].queue_source, None);

    db.set_listen_playback(
        1,
        &p.source_id,
        &p.source_name,
        &PlaybackReport {
            listened_ms: Some(3200),
            is_shuffle: Some(true),
            queue_source: Some("Late night".into()),
        },
    )
    .await
    .unwrap();

    let after =
        db.get_recent_scrobbles(1, 10, 0, None, None, None, None, None, None).await.unwrap();
    assert_eq!(after[0].listened_ms, Some(3200));
    assert_eq!(after[0].is_shuffle, Some(true));
    assert_eq!(after[0].queue_source.as_deref(), Some("Late night"));

    // A later report naming one field must not blank the other two —
    // that is what the COALESCE is for.
    db.set_listen_playback(
        1,
        &p.source_id,
        &p.source_name,
        &PlaybackReport { listened_ms: Some(9000), ..Default::default() },
    )
    .await
    .unwrap();
    let again =
        db.get_recent_scrobbles(1, 10, 0, None, None, None, None, None, None).await.unwrap();
    assert_eq!(again[0].listened_ms, Some(9000));
    assert_eq!(
        again[0].queue_source.as_deref(),
        Some("Late night"),
        "a partial report blanked the rest"
    );

    // An empty report issues no statement at all, which is what keeps this
    // free for every client that reports none of it.
    db.set_listen_playback(1, &p.source_id, &p.source_name, &PlaybackReport::default())
        .await
        .unwrap();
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
            sqlx::query(ddl).execute(&pool).await.unwrap();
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

/// The MBID queue asks once per track, not once per play.
///
/// A song played fifty times is fifty rows and **one** answer, and this is
/// a rate-limited lookup — asking per row would spend a whole batch on one
/// track. Also pins that an imported listen is in the queue at all, which
/// is the gap this exists for: only `flush_pending` ever wrote a recording
/// MBID, and it never sees a listen that arrived as `'imported'`.
#[tokio::test]
async fn the_mbid_queue_asks_once_per_track_and_includes_imports() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    let now = Database::now_secs() as u64;

    for i in 0..5 {
        let mut p = Play::new(
            "Xtal".into(),
            "Aphex Twin".into(),
            now - i * 300,
            format!("s-{i}"),
            "import".into(),
        );
        p.album = Some("Selected Ambient Works 85-92".into());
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
            ListenDisposition { imported: true, skipped: false, skip_unknown: false, short: false },
        )
        .await
        .unwrap();
    }
    // A track that already has one must not be queued again.
    let mut known =
        Play::new("Ageispolis".into(), "Aphex Twin".into(), now, "k".into(), "import".into());
    known.mbid_recording = Some("already-known".into());
    db.save_scrobble(
        uid,
        &known,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        ListenDisposition { imported: true, skipped: false, skip_unknown: false, short: false },
    )
    .await
    .unwrap();

    let queue = db.tracks_needing_recording_mbid(50, 0).await.unwrap();
    assert_eq!(queue.len(), 1, "five plays of one track are one question: {queue:?}");
    assert_eq!(queue[0].0, "Xtal");
    assert_eq!(
        queue[0].2.as_deref(),
        Some("Selected Ambient Works 85-92"),
        "album rides along as a search hint"
    );

    // Coverage counts *listens*, and the population excludes nothing but skips.
    let (total, resolved) = db.recording_mbid_coverage(uid).await.unwrap();
    assert_eq!((total, resolved), (6, 1));

    // Resolving it once settles every play of it.
    let mut found = Play::new("Xtal".into(), "Aphex Twin".into(), now, String::new(), "mb".into());
    found.mbid_recording = Some("the-recording".into());
    let n = db.set_recording_mbid_for_track("Xtal", "Aphex Twin", &found).await.unwrap();
    assert_eq!(n, 5, "one lookup, five listens");

    let (total, resolved) = db.recording_mbid_coverage(uid).await.unwrap();
    assert_eq!((total, resolved), (6, 6));
    assert!(db.tracks_needing_recording_mbid(50, 0).await.unwrap().is_empty());
}

/// The resolution cache, and the one rule that makes it worth having.
///
/// A push is one search per track and the far end meters them, so a
/// re-push should cost almost nothing. But the half that has to hold is
/// **a hand-picked match outranking a guess**: somebody read the candidates
/// and settled it, and the search that already got it wrong once must not
/// be given another vote on the next push.
#[tokio::test]
async fn a_hand_picked_match_outlives_every_guess_after_it() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    let get = |a: &'static str, t: &'static str| {
        let db = &db;
        async move { db.playlist_match(uid, -1, None, a, t).await.map(|m| m.map(|m| m.remote_id)) }
    };
    let found =
        |id: &str, manual| RememberedMatch { remote_id: id.into(), library_id: None, manual };

    assert_eq!(get("SE SO NEON", "A Long Dream").await.unwrap(), None);

    // What the matcher found. Remembered, so the next push does not ask.
    db.remember_playlist_match(
        uid,
        -1,
        None,
        "SE SO NEON",
        "A Long Dream",
        None,
        &found("t-1", false),
    )
    .await
    .unwrap();
    assert_eq!(get("SE SO NEON", "A Long Dream").await.unwrap().as_deref(), Some("t-1"));

    // The same fold `playlists::pick` matches with, so a cache hit and a
    // match cannot disagree about whether two spellings are one track.
    assert_eq!(get("se so neon", "a  long dream").await.unwrap().as_deref(), Some("t-1"));

    // A person corrects it from the offered candidates.
    db.remember_playlist_match(
        uid,
        -1,
        None,
        "SE SO NEON",
        "A Long Dream",
        Some("x"),
        &found("t-2", true),
    )
    .await
    .unwrap();
    assert_eq!(get("SE SO NEON", "A Long Dream").await.unwrap().as_deref(), Some("t-2"));

    // …and the next push's guess must not quietly undo it.
    db.remember_playlist_match(
        uid,
        -1,
        None,
        "SE SO NEON",
        "A Long Dream",
        None,
        &found("t-3", false),
    )
    .await
    .unwrap();
    assert_eq!(
        get("SE SO NEON", "A Long Dream").await.unwrap().as_deref(),
        Some("t-2"),
        "an automatic guess overwrote a hand-picked match"
    );

    // Forgetting it sends the next push back to searching.
    db.forget_playlist_match(uid, -1, None, "SE SO NEON", "A Long Dream").await.unwrap();
    assert_eq!(get("SE SO NEON", "A Long Dream").await.unwrap(), None);
}

/// A guess goes stale; a decision does not.
///
/// A catalogue can pull a track, and a cached id would then be added to
/// every future playlist and rejected by the far end with nothing saying
/// why — so an automatic entry expires. A hand-picked one does not, because
/// re-asking a search that was already corrected throws the correction away
/// on a timer.
#[tokio::test]
async fn a_guess_goes_stale_and_a_decision_does_not() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    let long_ago = Database::now_secs() - Database::MATCH_TTL_SECS - 1;

    for (artist, origin) in [("Guessed", "auto"), ("Chosen", "manual")] {
        sqlx::query(
            "INSERT INTO playlist_matches
                     (user_id, source_id, artist_key, title_key, remote_id, origin, resolved_at)
                 VALUES (?, -1, ?, ?, 'old', ?, ?)",
        )
        .bind(uid)
        .bind(normalise_artist(artist))
        .bind(normalise_artist("Song"))
        .bind(origin)
        .bind(long_ago)
        .execute(&db.pool)
        .await
        .unwrap();
    }

    assert_eq!(db.playlist_match(uid, -1, None, "Guessed", "Song").await.unwrap(), None);
    let chosen = db.playlist_match(uid, -1, None, "Chosen", "Song").await.unwrap().unwrap();
    assert_eq!((chosen.remote_id.as_str(), chosen.manual), ("old", true));
}

/// What a track resolved to in one library answers for no other (#213).
///
/// Pushing to A and then to B must ask again for B: the copy in A is a
/// different file, and one that is only in A is missing from B.
#[tokio::test]
async fn a_match_in_one_library_answers_for_no_other() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    let put = |library: Option<&'static str>, id: &str, manual| {
        let (db, id) = (&db, id.to_string());
        async move {
            let m = RememberedMatch { remote_id: id, library_id: library.map(Into::into), manual };
            db.remember_playlist_match(uid, 3, library, "Northfield", "Sampler One", None, &m)
                .await
                .unwrap();
        }
    };
    let get = |source, library: Option<&'static str>| {
        let db = &db;
        async move {
            db.playlist_match(uid, source, library, "Northfield", "Sampler One")
                .await
                .unwrap()
                .map(|m| (m.remote_id, m.library_id))
        }
    };

    put(Some("1"), "in-1", false).await;
    assert_eq!(get(3, Some("1")).await, Some(("in-1".into(), Some("1".into()))));
    assert_eq!(get(3, Some("4")).await, None, "another library");
    assert_eq!(get(3, None).await, None, "the whole server");
    assert_eq!(get(5, Some("1")).await, None, "a library 1 on another server");

    put(Some("4"), "in-4", false).await;
    put(None, "anywhere", false).await;
    assert_eq!(get(3, Some("1")).await.unwrap().0, "in-1");
    assert_eq!(get(3, Some("4")).await.unwrap().0, "in-4");
    assert_eq!(get(3, None).await, Some(("anywhere".into(), None)));

    // A choice outranks a guess here as well, in its own library only.
    put(Some("4"), "chosen", true).await;
    put(Some("4"), "guess", false).await;
    assert_eq!(get(3, Some("4")).await.unwrap().0, "chosen");
    assert_eq!(get(3, Some("1")).await.unwrap().0, "in-1");
    db.forget_playlist_match(uid, 3, Some("4"), "Northfield", "Sampler One").await.unwrap();
    assert_eq!(get(3, Some("4")).await, None);
    assert_eq!(get(3, Some("1")).await.unwrap().0, "in-1");
}

/// A re-push rewrites the playlist it made last time.
///
/// Keyed on the **name** rather than a local playlist id, because most of
/// what gets pushed has none — a Rediscovery collection is computed on
/// demand. Three pushes of one list used to make three playlists on the far
/// end, cleaned up by hand.
#[tokio::test]
async fn a_second_push_of_one_name_owns_the_same_remote_playlist() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();

    assert_eq!(db.pushed_playlist(uid, -1, "Dusty Vinyl").await.unwrap(), None);

    db.remember_pushed_playlist(uid, -1, "Dusty Vinyl", "tidal-abc").await.unwrap();
    assert_eq!(
        db.pushed_playlist(uid, -1, "Dusty Vinyl").await.unwrap().as_deref(),
        Some("tidal-abc")
    );
    // The name is matched the way a person types it, not byte for byte.
    assert_eq!(
        db.pushed_playlist(uid, -1, "  dusty vinyl ").await.unwrap().as_deref(),
        Some("tidal-abc")
    );

    // The same list sent to a different target remembers its own, or
    // pushing to Plex would rewrite the TIDAL one.
    assert_eq!(db.pushed_playlist(uid, 7, "Dusty Vinyl").await.unwrap(), None);
    db.remember_pushed_playlist(uid, 7, "Dusty Vinyl", "plex-99").await.unwrap();
    assert_eq!(
        db.pushed_playlist(uid, -1, "Dusty Vinyl").await.unwrap().as_deref(),
        Some("tidal-abc")
    );

    // A playlist deleted on the far end and remade must not leave the old
    // id behind — the mapping is replaced, never accumulated.
    db.remember_pushed_playlist(uid, -1, "Dusty Vinyl", "tidal-xyz").await.unwrap();
    assert_eq!(
        db.pushed_playlist(uid, -1, "Dusty Vinyl").await.unwrap().as_deref(),
        Some("tidal-xyz")
    );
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
            sqlx::query(ddl).execute(&pool).await.unwrap();
        }
        pool.close().await;
    }

    let db = Database::new(&format!("sqlite:{}", path.display()), Arc::new(SecretBox::test_key()))
        .await
        .expect("an existing database must open");

    // The chain that was already there kept its name and is **not** shared.
    let (name, shared): (String, bool) =
        sqlx::query_as("SELECT name, shared FROM signal_chains WHERE user_id = 1")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(name, "Desk Reference");
    assert!(!shared, "a chain that predates the column must not be published by an upgrade");

    // Nobody is published by an upgrade. This is the half that only a
    // migrated database can prove: on a fresh one the column comes from
    // `init()` and its default is never tested against a row that already
    // existed.
    let (published,): (i64,) = sqlx::query_as("SELECT federation_enabled FROM users WHERE id = 1")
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
        let (n,): (i64,) =
            sqlx::query_as("SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?")
                .bind(table)
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(n, 1, "{} must exist on a migrated database", table);
    }

    // A patch with both ends named on one side is refused by the CHECK,
    // which is what stops an edge that means two different things at once.
    let bad = sqlx::query(
        "INSERT INTO patches (uuid, follower_user_id, follower_actor_id, target_user_id,
                                  state, created_at, updated_at)
             VALUES ('u1', 1, 1, 1, 'pending', 1, 1)",
    )
    .execute(&db.pool)
    .await;
    assert!(bad.is_err(), "a patch cannot have a local and a remote follower");
}

// ── Patch: the actor layer ───────────────────────────────

/// The identity is minted once and then it is a fact about the past.
///
/// The trap this pins is the reason `actors.uri` is a stored column rather
/// than something derived on read: the origin an actor was minted under is
/// the address remote servers have cached, so recomputing it from today's
/// `PUBLIC_URL` would silently rename an actor other people follow — and to
/// them a rename is not a rename, it is the old actor vanishing and a
/// stranger appearing.
#[tokio::test]
async fn an_actor_is_minted_once_and_keeps_the_uri_it_was_minted_with() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();

    let first = db.actor_for_user(uid, "https://deck.example").await.unwrap();
    assert_eq!(first.uri, "https://deck.example/users/ash");
    assert!(first.public_key.starts_with("-----BEGIN PUBLIC KEY-----"));
    assert!(
        first.private_key.starts_with("-----BEGIN PRIVATE KEY-----"),
        "unsealed on the way out"
    );
    assert!(first.frozen_at.is_none(), "a fresh identity has not left the building");

    // The operator changes PUBLIC_URL. The actor does not move.
    let again = db.actor_for_user(uid, "https://somewhere-else.example").await.unwrap();
    assert_eq!(again.uri, first.uri, "the URI is written once, never re-derived");
    assert_eq!(again.public_key, first.public_key, "and the key is not regenerated");
    assert_eq!(again.private_key, first.private_key);
}

/// The private half is a credential and goes through `seal` like every
/// other replayed secret, so ciphertext never leaves this file. Read
/// straight off the column to prove it — going through `actor_for_user`
/// would only prove the round trip works.
#[tokio::test]
async fn the_private_key_is_sealed_in_the_column() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    let actor = db.actor_for_user(uid, "https://deck.example").await.unwrap();

    let stored: String = sqlx::query_scalar("SELECT private_key FROM actors WHERE user_id = ?")
        .bind(uid)
        .fetch_one(&db.pool)
        .await
        .unwrap();

    assert!(stored.starts_with("tdenc:v1:"), "the key at rest is ciphertext");
    assert!(!stored.contains("BEGIN PRIVATE KEY"), "and no part of the PEM survives in it");
    assert_ne!(stored, actor.private_key);

    // The published half is *not* sealed: it is published.
    let public: String = sqlx::query_scalar("SELECT public_key FROM actors WHERE user_id = ?")
        .bind(uid)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(public, actor.public_key);
}

/// **Phrased about the answer, not about the query.**
///
/// These are the only unauthenticated read paths on the instance besides
/// the now-playing widget, so anything that tells "no such person" apart
/// from "that person is not published" turns a private, invite-only server
/// into a membership oracle. A later rewrite that splits the two cases
/// apart is a reasonable-looking change and a leak, which is why the
/// assertion is that the three outcomes are *equal* rather than that each
/// is `None`.
#[tokio::test]
async fn an_undiscoverable_actor_and_an_unknown_one_are_the_same_answer() {
    let db = testdb().await;
    let quiet = db.create_user("ash", None, "pw", "user").await.unwrap();
    let gone = db.create_user("kim", None, "pw", "user").await.unwrap();
    db.set_federation_enabled(gone, true).await.unwrap();
    sqlx::query("UPDATE users SET disabled = 1 WHERE id = ?")
        .bind(gone)
        .execute(&db.pool)
        .await
        .unwrap();

    let unknown = db.discoverable_user_id("nobody-here").await.unwrap();
    let not_published = db.discoverable_user_id("ash").await.unwrap();
    let disabled = db.discoverable_user_id("kim").await.unwrap();

    assert_eq!(not_published, unknown, "an account that has not switched federation on must be indistinguishable from one that does not exist");
    assert_eq!(disabled, unknown, "and so must a disabled one");

    // And the switch really is the only thing standing between them.
    db.set_federation_enabled(quiet, true).await.unwrap();
    assert_eq!(db.discoverable_user_id("ash").await.unwrap(), Some(quiet));
    // Case-insensitive, because a handle typed into another server's search
    // box arrives however the person typed it.
    assert_eq!(db.discoverable_user_id("ASH").await.unwrap(), Some(quiet));
}

/// Nobody is published by their operator upgrading a binary.
#[tokio::test]
async fn federation_is_off_until_someone_turns_it_on() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();

    let on: i64 = sqlx::query_scalar("SELECT federation_enabled FROM users WHERE id = ?")
        .bind(uid)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(on, 0, "a new account is not discoverable");
    assert_eq!(db.discoverable_user_id("ash").await.unwrap(), None);

    db.set_federation_enabled(uid, true).await.unwrap();
    assert_eq!(db.discoverable_user_id("ash").await.unwrap(), Some(uid));
    db.set_federation_enabled(uid, false).await.unwrap();
    assert_eq!(db.discoverable_user_id("ash").await.unwrap(), None, "and it can be taken back");
}

/// The first stamp is the true one. Re-stamping would move a date that
/// other servers' copies of this identity are dated against.
#[tokio::test]
async fn the_username_freeze_records_the_first_moment_and_not_the_latest() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    db.actor_for_user(uid, "https://deck.example").await.unwrap();

    assert!(!db.username_is_frozen(uid).await.unwrap());

    db.freeze_actor_username(uid).await.unwrap();
    assert!(db.username_is_frozen(uid).await.unwrap());
    let first: Option<i64> = sqlx::query_scalar("SELECT frozen_at FROM actors WHERE user_id = ?")
        .bind(uid)
        .fetch_one(&db.pool)
        .await
        .unwrap();

    db.freeze_actor_username(uid).await.unwrap();
    let after: Option<i64> = sqlx::query_scalar("SELECT frozen_at FROM actors WHERE user_id = ?")
        .bind(uid)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(after, first, "freezing twice must not move the date");

    // A user with no actor at all is not frozen, and asking does not error.
    let other = db.create_user("kim", None, "pw", "user").await.unwrap();
    assert!(!db.username_is_frozen(other).await.unwrap());
}

/// Senders retry. A redelivery is the *same* activity, and acting on one
/// Follow twice is how one follower becomes two — so the second arrival is
/// a no-op rather than a second row or an error.
#[tokio::test]
async fn a_redelivered_activity_is_filed_once() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    let remote = db
        .upsert_remote_actor(
            "https://them.example/users/kim",
            Some("kim@them.example"),
            Some("Kim"),
            "https://them.example/users/kim/inbox",
            None,
            Some("-----BEGIN PUBLIC KEY-----\nx\n-----END PUBLIC KEY-----\n"),
            None,
        )
        .await
        .unwrap();

    let file = || {
        db.record_inbox_activity(
            uid,
            remote.id,
            "https://them.example/activities/1",
            Some("Follow"),
            Some("https://deck.example/users/ash"),
            r#"{"type":"Follow"}"#,
        )
    };

    assert!(file().await.unwrap(), "the first delivery is new");
    assert!(!file().await.unwrap(), "a redelivery is not");

    let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM inbox_activities")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(n, 1);
}

/// Re-fetching an actor updates it; it does not accumulate copies. The
/// interesting half is the key: this is the path a rotation arrives on, and
/// leaving the old key would make the peer permanently unable to talk to us.
#[tokio::test]
async fn refetching_an_actor_updates_it_including_the_key() {
    let db = testdb().await;
    let put = |key: &'static str, name: &'static str| {
        db.upsert_remote_actor(
            "https://them.example/users/kim",
            Some("kim@them.example"),
            Some(name),
            "https://them.example/users/kim/inbox",
            Some("https://them.example/inbox"),
            Some(key),
            None,
        )
    };

    let first = put("KEY-ONE", "Kim").await.unwrap();
    let second = put("KEY-TWO", "Kim Renamed").await.unwrap();

    assert_eq!(first.id, second.id, "one row per actor URI");
    assert_eq!(second.public_key.as_deref(), Some("KEY-TWO"), "a rotated key replaces the old one");
    assert_eq!(second.name.as_deref(), Some("Kim Renamed"));
    assert_eq!(second.shared_inbox.as_deref(), Some("https://them.example/inbox"));

    let n: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM remote_actors").fetch_one(&db.pool).await.unwrap();
    assert_eq!(n, 1);
}

/// **An outbox is fetched by strangers with no credential**, so the
/// visibility filter is the whole of the access control — and it is in the
/// query rather than in the handler because nothing downstream would notice
/// a private activity arriving in a public collection.
#[tokio::test]
async fn an_outbox_publishes_only_what_is_public() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    let other = db.create_user("kim", None, "pw", "user").await.unwrap();

    for (owner, uuid, visibility, published) in [
        (uid, "a-public", "public", 300),
        (uid, "a-patched", "patched", 200),
        (uid, "a-private", "private", 100),
        (other, "somebody-elses", "public", 400),
    ] {
        sqlx::query(
            "INSERT INTO activities (uuid, user_id, kind, payload, published, visibility)
                 VALUES (?, ?, 'Create', ?, ?, ?)",
        )
        .bind(uuid)
        .bind(owner)
        .bind(format!(r#"{{"id":"{uuid}"}}"#))
        .bind(published)
        .bind(visibility)
        .execute(&db.pool)
        .await
        .unwrap();
    }

    let (total, items) = db.public_outbox(uid, 40).await.unwrap();
    assert_eq!(total, 1, "patched-in and private activities are not published");
    assert_eq!(items.len(), 1);
    assert!(items[0].contains("a-public"));
    assert!(!items.iter().any(|i| i.contains("somebody-elses")), "and neither is anyone else's");

    // Newest first, and empty is a normal state rather than an error.
    assert_eq!(db.public_outbox(other, 40).await.unwrap().0, 1);
    let nobody = db.create_user("sam", None, "pw", "user").await.unwrap();
    assert_eq!(db.public_outbox(nobody, 40).await.unwrap(), (0, vec![]));
}

// ── Patch: patches and the Reel ──────────────────────────

/// Helper: a user with one chain, and a listen through it.
async fn deck_with_listen(
    db: &Database,
    name: &str,
    chain: &str,
    title: &str,
    ts: u64,
) -> (i64, i64) {
    let uid = db.create_user(name, None, "pw", "user").await.unwrap();
    // Closed, stated rather than inherited — see `patched_pair`. This deck
    // exists to test the chain gate, so it must not take whatever
    // `create_user` defaults to.
    db.set_share_all_with_patched(uid, false).await.unwrap();
    let chain_id = sqlx::query_scalar::<_, i64>(
        "INSERT INTO signal_chains (user_id, name, created_at) VALUES (?, ?, ?) RETURNING id",
    )
    .bind(uid)
    .bind(chain)
    .bind(Database::now_secs())
    .fetch_one(&db.pool)
    .await
    .unwrap();

    let p = play(title, "Massive Attack", ts);
    db.save_scrobble(
        uid,
        &p,
        None,
        None,
        Some(chain_id),
        None,
        None,
        None,
        None,
        ListenDisposition::LIVE,
    )
    .await
    .unwrap();
    (uid, chain_id)
}

/// The whole request → accept → read cycle, and the states it passes
/// through. **A patch is a request, not a subscription**, so a pending one
/// must read nothing at all.
#[tokio::test]
async fn a_patch_reads_nothing_until_it_is_accepted() {
    let db = testdb().await;
    let (them, chain) =
        deck_with_listen(&db, "kim", "Study Chain", "Teardrop", 1_760_000_000).await;
    let me = db.create_user("ash", None, "pw", "user").await.unwrap();
    db.set_chain_shared(them, chain, true).await.unwrap();

    // No patch at all.
    assert!(db.reel(me, 40, None, None, None).await.unwrap().is_empty());

    let uuid = db.request_patch(me, them).await.unwrap();
    assert!(
        db.reel(me, 40, None, None, None).await.unwrap().is_empty(),
        "a pending patch reads nothing — that is what makes it a request"
    );

    assert!(db.settle_patch(&uuid, them, true).await.unwrap());
    let reel = db.reel(me, 40, None, None, None).await.unwrap();
    assert_eq!(reel.len(), 1);
    assert_eq!(reel[0].title, "Teardrop");
    assert_eq!(reel[0].username, "kim");
    let row = serde_json::to_string(&reel[0]).unwrap();
    assert!(!row.contains("Study Chain"), "a shared chain is never named: {row}");

    // And withdrawing takes it away again.
    assert!(db.unpatch(me, them).await.unwrap());
    assert!(db.reel(me, 40, None, None, None).await.unwrap().is_empty());
}

/// **The sharing unit is the chain.** A patch into a deck that publishes
/// nothing is accepted and reads empty, which is correct — and a listen
/// through an unshared chain never appears however friendly the patch.
#[tokio::test]
async fn only_a_shared_chain_reaches_the_reel() {
    let db = testdb().await;
    let (them, shared) =
        deck_with_listen(&db, "kim", "Study Chain", "Teardrop", 1_760_000_100).await;
    let me = db.create_user("ash", None, "pw", "user").await.unwrap();

    // A second chain on the same deck, left private.
    let private = sqlx::query_scalar::<_, i64>(
            "INSERT INTO signal_chains (user_id, name, created_at) VALUES (?, 'Bedroom', ?) RETURNING id",
        )
        .bind(them)
        .bind(Database::now_secs())
        .fetch_one(&db.pool)
        .await
        .unwrap();
    let p = play("Angel", "Massive Attack", 1_760_000_200);
    db.save_scrobble(
        them,
        &p,
        None,
        None,
        Some(private),
        None,
        None,
        None,
        None,
        ListenDisposition::LIVE,
    )
    .await
    .unwrap();

    let uuid = db.request_patch(me, them).await.unwrap();
    db.settle_patch(&uuid, them, true).await.unwrap();

    assert!(
        db.reel(me, 40, None, None, None).await.unwrap().is_empty(),
        "nothing is shared until a chain is switched on, even with the patch accepted"
    );

    db.set_chain_shared(them, shared, true).await.unwrap();
    let reel = db.reel(me, 40, None, None, None).await.unwrap();
    assert_eq!(reel.len(), 1, "only the shared chain's listen");
    assert_eq!(reel[0].title, "Teardrop");

    // Switching it back off takes it out again — the switch is the whole
    // control, and it works in both directions.
    db.set_chain_shared(them, shared, false).await.unwrap();
    assert!(db.reel(me, 40, None, None, None).await.unwrap().is_empty());
}

/// **A listen with no chain is never shared**, and this is the clause most
/// likely to be "tidied" into a LEFT JOIN by somebody wondering why
/// unattributed listens are missing. The default has to be exclusion:
/// nobody switched anything on for a listen that ran through nothing.
///
/// A skip is not shown either — stored, never counted, and certainly not
/// published to another person.
#[tokio::test]
async fn a_chainless_listen_and_a_skip_never_reach_the_reel() {
    let db = testdb().await;
    let (them, chain) =
        deck_with_listen(&db, "kim", "Study Chain", "Teardrop", 1_760_000_000).await;
    let me = db.create_user("ash", None, "pw", "user").await.unwrap();
    db.set_chain_shared(them, chain, true).await.unwrap();

    // No chain at all.
    let orphan = play("Unattributed", "Massive Attack", 1_760_000_300);
    db.save_scrobble(
        them,
        &orphan,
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

    // A skip, through the shared chain.
    let skipped = play("Bailed On", "Massive Attack", 1_760_000_400);
    db.save_scrobble(
        them,
        &skipped,
        None,
        None,
        Some(chain),
        None,
        None,
        None,
        None,
        ListenDisposition { imported: false, skipped: true, skip_unknown: false, short: false },
    )
    .await
    .unwrap();

    let uuid = db.request_patch(me, them).await.unwrap();
    db.settle_patch(&uuid, them, true).await.unwrap();

    let titles: Vec<_> =
        db.reel(me, 40, None, None, None).await.unwrap().into_iter().map(|r| r.title).collect();
    assert_eq!(titles, ["Teardrop"], "no chain means not shared; a skip is never published");
}

/// Asking twice must not mint a second edge or disturb an accepted one —
/// and this is the test that catches the partial-index `ON CONFLICT`,
/// which is a runtime failure that compiles perfectly.
#[tokio::test]
async fn asking_again_neither_duplicates_nor_un_approves() {
    let db = testdb().await;
    let me = db.create_user("ash", None, "pw", "user").await.unwrap();
    let them = db.create_user("kim", None, "pw", "user").await.unwrap();

    let first = db.request_patch(me, them).await.unwrap();
    let again = db.request_patch(me, them).await.unwrap();
    assert_eq!(first, again, "one edge per pair, whoever asks how often");

    db.settle_patch(&first, them, true).await.unwrap();
    db.request_patch(me, them).await.unwrap();
    let state: String = sqlx::query_scalar("SELECT state FROM patches WHERE uuid = ?")
        .bind(&first)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(state, "accepted", "asking again must not un-approve a patch already said yes to");

    let n: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM patches").fetch_one(&db.pool).await.unwrap();
    assert_eq!(n, 1);
}

/// **Only the target may settle a patch**, and the check is in the `WHERE`
/// rather than in the handler — this is the one operation that widens who
/// may read somebody's listening, and an authorisation check that lives in
/// a handler is one a second handler can forget.
#[tokio::test]
async fn only_the_target_can_accept_a_patch() {
    let db = testdb().await;
    let me = db.create_user("ash", None, "pw", "user").await.unwrap();
    let them = db.create_user("kim", None, "pw", "user").await.unwrap();
    let bystander = db.create_user("sam", None, "pw", "user").await.unwrap();

    let uuid = db.request_patch(me, them).await.unwrap();

    assert!(
        !db.settle_patch(&uuid, bystander, true).await.unwrap(),
        "a stranger cannot approve it"
    );
    assert!(
        !db.settle_patch(&uuid, me, true).await.unwrap(),
        "and neither can the person who asked"
    );

    let state: String = sqlx::query_scalar("SELECT state FROM patches WHERE uuid = ?")
        .bind(&uuid)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(state, "pending", "nothing moved");

    assert!(db.settle_patch(&uuid, them, true).await.unwrap());
    assert!(!db.settle_patch(&uuid, them, false).await.unwrap(), "and it settles once");
}

/// Accepting is the moment the identity becomes load-bearing for somebody
/// else, which is the trigger `frozen_at` exists for — *not* going public,
/// because in this design following happens while private.
#[tokio::test]
async fn the_first_accepted_patch_freezes_the_username() {
    let db = testdb().await;
    let me = db.create_user("ash", None, "pw", "user").await.unwrap();
    let them = db.create_user("kim", None, "pw", "user").await.unwrap();
    db.actor_for_user(them, "https://deck.example").await.unwrap();

    let uuid = db.request_patch(me, them).await.unwrap();
    assert!(!db.username_is_frozen(them).await.unwrap(), "a request is not a commitment");

    db.settle_patch(&uuid, them, true).await.unwrap();
    assert!(db.username_is_frozen(them).await.unwrap());

    // And a deck that gains its identity *after* being patched into is
    // frozen at that moment — otherwise the rule would depend on the
    // unrelated question of when they switched federation on.
    let late = db.create_user("bo", None, "pw", "user").await.unwrap();
    let yes = db.request_patch(me, late).await.unwrap();
    db.settle_patch(&yes, late, true).await.unwrap();
    assert!(!db.username_is_frozen(late).await.unwrap(), "no actor yet, nothing to freeze");
    db.actor_for_user(late, "https://deck.example").await.unwrap();
    assert!(
        db.username_is_frozen(late).await.unwrap(),
        "an identity minted for a deck that already has followers is born frozen"
    );

    // Rejecting does not freeze: nobody ended up holding the identity.
    let other = db.create_user("sam", None, "pw", "user").await.unwrap();
    db.actor_for_user(other, "https://deck.example").await.unwrap();
    let no = db.request_patch(me, other).await.unwrap();
    db.settle_patch(&no, other, false).await.unwrap();
    assert!(!db.username_is_frozen(other).await.unwrap());
}

/// Both directions of the list, and the shape that tells "not patched"
/// apart from "asked and waiting".
#[tokio::test]
async fn the_two_lists_describe_the_same_people_the_same_way() {
    let db = testdb().await;
    let me = db.create_user("ash", None, "pw", "user").await.unwrap();
    let them = db.create_user("kim", None, "pw", "user").await.unwrap();
    let uuid = db.request_patch(me, them).await.unwrap();

    let out = db.patches_out(me).await.unwrap();
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].username, "kim");
    assert_eq!(out[0].state.as_deref(), Some("pending"));

    let inbound = db.patches_in(them).await.unwrap();
    assert_eq!(inbound.len(), 1);
    assert_eq!(inbound[0].username, "ash");
    assert_eq!(inbound[0].state.as_deref(), Some("pending"));
    assert_eq!(inbound[0].uuid.as_deref(), Some(uuid.as_str()));

    // A deck nobody has asked about carries no edge at all, which is what
    // the UI reads to offer "Patch in" rather than "Pending".
    let decks = db.patchable_decks(me).await.unwrap();
    assert!(decks.iter().all(|d| d.username != "ash"), "you cannot patch into yourself");
    let kim = decks.iter().find(|d| d.username == "kim").expect("kim is patchable");
    assert!(kim.uuid.is_none() && kim.state.is_none());
}

/// A deck cannot patch into itself, and the refusal is at the door rather
/// than left to a UNIQUE constraint to notice.
#[tokio::test]
async fn a_deck_cannot_patch_into_itself() {
    let db = testdb().await;
    let me = db.create_user("ash", None, "pw", "user").await.unwrap();
    assert!(db.request_patch(me, me).await.is_err());
}

/// What the actor's collections count.
///
/// **Accepted patches, not actors.** The obvious version joins `actors` to
/// collect each end's URI and counts those — and a local follower who never
/// switched federation on has no actor row, so a deck with a follower
/// reported zero. That would make the number a fact about who enabled
/// federation rather than about followers, which is meaningless to the
/// remote software that reads it. Caught on a running instance, not here.
#[tokio::test]
async fn the_actor_collections_count_patches_rather_than_identities() {
    let db = testdb().await;
    let me = db.create_user("ash", None, "pw", "user").await.unwrap();
    let them = db.create_user("kim", None, "pw", "user").await.unwrap();
    let quiet = db.create_user("sam", None, "pw", "user").await.unwrap();
    db.actor_for_user(them, "https://deck.example").await.unwrap();
    // Neither `me` nor `quiet` has an actor, on purpose.

    let a = db.request_patch(me, them).await.unwrap();
    db.settle_patch(&a, them, true).await.unwrap();
    let b = db.request_patch(quiet, them).await.unwrap();
    db.settle_patch(&b, them, true).await.unwrap();
    // A third, left pending.
    db.request_patch(me, quiet).await.unwrap();

    assert_eq!(
        db.patch_count(them, true).await.unwrap(),
        2,
        "both followers count, whether or not they have an identity of their own"
    );
    assert_eq!(db.patch_count(me, false).await.unwrap(), 1, "the pending one is not following");
    assert_eq!(db.patch_count(quiet, true).await.unwrap(), 0, "pending is not accepted");
}

/// A rename onto a name you already use fails in a way the server can tell
/// apart from a broken database, so it answers 409 rather than 500 (#115).
/// `pg_live` checks the same on Postgres, which words it differently.
#[tokio::test]
async fn a_rename_onto_a_taken_name_is_a_unique_violation() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    let mut chains = Vec::new();
    for name in ["Desk", "Sofa"] {
        chains.push(
            sqlx::query_scalar::<_, i64>(
                "INSERT INTO signal_chains (user_id, name, created_at) VALUES (?, ?, 0) RETURNING id",
            )
            .bind(uid)
            .bind(name)
            .fetch_one(&db.pool)
            .await
            .unwrap(),
        );
    }
    let e = db.update_chain(uid, chains[0], "Sofa", None, &[], "focused", None).await.unwrap_err();
    assert!(super::is_unique_violation(&e), "{e}");

    let hd650 =
        db.upsert_equipment(uid, "HD 650", "headphones", None, None, 0.0, None).await.unwrap();
    db.upsert_equipment(uid, "SL-1200", "turntable", None, None, 0.0, None).await.unwrap();
    let e = db
        .update_equipment(
            uid,
            hd650,
            "SL-1200",
            "headphones",
            None,
            None,
            None,
            None,
            None,
            Default::default(),
        )
        .await
        .unwrap_err();
    assert!(super::is_unique_violation(&e), "{e}");

    // Anything else that fails is not mistaken for a clash.
    db.pool.close().await;
    let e = db.update_chain(uid, chains[0], "Hall", None, &[], "focused", None).await.unwrap_err();
    assert!(!super::is_unique_violation(&e), "{e}");
}

/// Editing a chain must not un-publish it.
///
/// `update_chain` is a whole-record replace of everything the editor owns,
/// and sharing is not the editor's — it is switched from the drawer or from
/// Patch → Decks. Adding `shared` to that statement would take a chain off
/// the Reel as a side effect of renaming it, which is exactly the shape
/// that silently erased gear notes in v0.50.0. Nothing errors; a chain just
/// stops publishing.
#[tokio::test]
async fn renaming_a_chain_does_not_unshare_it() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    let chain_id = sqlx::query_scalar::<_, i64>(
        "INSERT INTO signal_chains (user_id, name, created_at) VALUES (?, 'Desk', ?) RETURNING id",
    )
    .bind(uid)
    .bind(Database::now_secs())
    .fetch_one(&db.pool)
    .await
    .unwrap();

    db.set_chain_shared(uid, chain_id, true).await.unwrap();
    db.update_chain(uid, chain_id, "Desk Reference", None, &[], "focused", None).await.unwrap();

    let chains = db.get_chains(uid).await.unwrap();
    let c = chains.iter().find(|c| c.id == Some(chain_id)).expect("the chain");
    assert_eq!(c.name, "Desk Reference");
    assert!(c.shared, "renaming a chain must not take it off the Reel");

    // And a brand new chain publishes nothing. Through the real API rather
    // than a raw INSERT: `create_chain` is the path a user takes, and a raw
    // `INSERT … RETURNING` consumed with `fetch_one` is invisible to the
    // read that follows it — which is how this test found the pool
    // visibility bug in the first place.
    let fresh = db
        .create_chain(&SignalChain {
            id: None,
            user_id: uid,
            name: "New".into(),
            description: None,
            components: vec![],
            listening_context: ListeningContext::Unknown,
            icon: None,
            is_active: true,
            shared: false,
            total_hours: 0.0,
            created_at: 0,
        })
        .await
        .unwrap();
    let chains = db.get_chains(uid).await.unwrap();
    assert!(!chains.iter().find(|c| c.id == Some(fresh)).unwrap().shared);
}

/// **A row written with `RETURNING` must be visible to the next read.**
///
/// sqlx steps a statement only as far as the rows the caller asks for, so
/// `fetch_one` / `fetch_optional` on an `INSERT … RETURNING` stops at the
/// first row and never reaches `SQLITE_DONE`. The implicit write
/// transaction stays open until that pooled connection is next used, and
/// until then the row is invisible to every *other* connection in the pool.
///
/// Measured before the fix: **226 of 300** inserts were missing from a read
/// issued immediately afterwards. Nothing is lost — it commits when that
/// connection is reused — but "create it, then read it back" is exactly the
/// shape that misses, and for a freshly minted credential that is a
/// client's first request getting a spurious 401.
///
/// This is phrased about *visibility* rather than about which method is
/// called, so a future `RETURNING` written the tempting way fails here
/// rather than becoming an intermittent bug somebody chases on the Pi.
#[tokio::test]
async fn a_row_written_with_returning_is_visible_immediately() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();

    // Interleaved on purpose: the read has to land on a *different* pool
    // connection than the write for this to bite, and alternating is what
    // makes that happen.
    let mut missing = Vec::new();
    for i in 0..40 {
        let name = format!("con{i}");
        let cred =
            db.create_mcp_connection(uid, &name, "listening:read", None, None).await.unwrap();
        if db.validate_mcp_token(&cred.token).await.unwrap().is_none() {
            missing.push(name);
        }
    }
    assert!(
        missing.is_empty(),
        "{} of 40 credentials could not be used immediately after being minted: {:?}",
        missing.len(),
        missing
    );
}

// ── Patch: Step 3 ────────────────────────────────────────

/// Two decks, patched, with one shared chain each.
async fn patched_pair(db: &Database) -> (i64, i64, i64) {
    let me = db.create_user("ash", None, "pw", "user").await.unwrap();
    let them = db.create_user("kim", None, "pw", "user").await.unwrap();
    let chain = sqlx::query_scalar::<_, i64>(
        "INSERT INTO signal_chains (user_id, name, created_at) VALUES (?, 'Study', ?) RETURNING id",
    )
    .bind(them)
    .bind(Database::now_secs())
    .fetch_all(&db.pool)
    .await
    .unwrap()[0];
    db.set_chain_shared(them, chain, true).await.unwrap();
    // **Closed, stated rather than inherited.** These fixtures are about
    // the gate, and `create_user` now opens a new account to its patched
    // decks — so a fixture that took the default would quietly change
    // meaning with it, and every "nothing unshared reaches this screen"
    // test would start passing for the wrong reason. A test that wants the
    // switch on turns it on.
    db.set_share_all_with_patched(them, false).await.unwrap();
    let uuid = db.request_patch(me, them).await.unwrap();
    db.settle_patch(&uuid, them, true).await.unwrap();
    (me, them, chain)
}

async fn listen(db: &Database, uid: i64, chain: Option<i64>, title: &str, artist: &str, ts: u64) {
    let p = Play::new(title.into(), artist.into(), ts, format!("s-{uid}-{ts}"), "test".into());
    db.save_scrobble(uid, &p, None, None, chain, None, None, None, None, ListenDisposition::LIVE)
        .await
        .unwrap();
}

/// The Artists tab, and the thing that makes it worth opening: the overlap
/// is reported as *your own plays of that artist*, not as a score.
#[tokio::test]
async fn the_artists_tab_shows_overlap_rather_than_a_score() {
    let db = testdb().await;
    let (me, them, chain) = patched_pair(&db).await;

    listen(&db, them, Some(chain), "Teardrop", "Massive Attack", 1_760_000_100).await;
    listen(&db, them, Some(chain), "Angel", "Massive Attack", 1_760_000_200).await;
    listen(&db, them, Some(chain), "Hallogallo", "Neu!", 1_760_000_300).await;
    // My own history — never published, only counted as overlap.
    listen(&db, me, None, "Risingson", "Massive Attack", 1_760_000_400).await;

    let artists = db.patch_artists(me, 20, None).await.unwrap();
    let ma = artists.iter().find(|a| a.name == "Massive Attack").expect("massive attack");
    assert_eq!(ma.plays, 2, "their plays through a shared chain");
    assert_eq!(ma.mine, 1, "and mine, which is the overlap");
    assert_eq!(ma.decks, 1);
    assert_eq!(ma.who.as_deref(), Some("kim"));

    let neu = artists.iter().find(|a| a.name == "Neu!").expect("neu");
    assert_eq!(neu.mine, 0, "an artist only they play still appears, with no overlap");
}

/// Every Step 3 reader narrows exactly like the Reel. A listen through an
/// unshared chain, one with no chain, and a skip are invisible to all of
/// them — and that has to be asserted on the *readouts*, because a filter
/// omitted from one query is the shape this codebase keeps finding.
#[tokio::test]
async fn nothing_unshared_reaches_any_of_the_step_three_screens() {
    let db = testdb().await;
    let (me, them, chain) = patched_pair(&db).await;

    let private = sqlx::query_scalar::<_, i64>(
            "INSERT INTO signal_chains (user_id, name, created_at) VALUES (?, 'Bedroom', ?) RETURNING id",
        )
        .bind(them)
        .bind(Database::now_secs())
        .fetch_all(&db.pool)
        .await
        .unwrap()[0];

    listen(&db, them, Some(chain), "Shared", "Public Artist", 1_760_000_100).await;
    listen(&db, them, Some(private), "Hidden", "Private Artist", 1_760_000_200).await;
    listen(&db, them, None, "Orphan", "Chainless Artist", 1_760_000_300).await;
    let skip = Play::new(
        "Bailed".into(),
        "Skipped Artist".into(),
        1_760_000_400,
        "sk-1".into(),
        "test".into(),
    );
    db.save_scrobble(
        them,
        &skip,
        None,
        None,
        Some(chain),
        None,
        None,
        None,
        None,
        ListenDisposition { imported: false, skipped: true, skip_unknown: false, short: false },
    )
    .await
    .unwrap();

    let names: Vec<String> =
        db.patch_artists(me, 50, None).await.unwrap().into_iter().map(|a| a.name).collect();
    assert_eq!(names, ["Public Artist"], "artists tab");

    let deck = db.deck_view(me, "kim").await.unwrap().expect("the deck");
    assert_eq!(deck.listens, 1, "deck page counts only shared listens");
    let page = serde_json::to_string(&deck).unwrap();
    assert!(!page.contains("Study"), "and never names a chain, shared or not: {page}");

    let pulse = db.instance_pulse(0).await.unwrap();
    let pulse_names: Vec<String> = pulse.artists.iter().map(|a| a.name.clone()).collect();
    assert_eq!(pulse_names, ["Public Artist"], "instance figures");
    assert_eq!(pulse.listens, 1);
}

/// The switch opens the deck up, and the things it must **not** open.
///
/// The sharing unit moved from the chain to the patch on 2026-08-26: a
/// signal chain is a gear configuration, and using it as an access-control
/// list was an odd proxy for consent, where a patch is a decision about a
/// person. So a deck that has opened up shows everything to those it has
/// let in — including listens with no chain at all, which the chain gate
/// could never have shown however many switches were on.
///
/// Three narrowings survive it, and each is here because it protects
/// somebody who did not agree to this:
///
/// * **The Instance tab stays chain-gated.** A patch is consent to one
///   person; there is no patch behind a figure the whole instance reads.
/// * **Skips still never appear**, anywhere, ever.
/// * **The switch is per deck.** Opening yours says nothing about mine.
/// A new account starts open to the decks it lets in; one that predates the
/// switch does not.
///
/// The asymmetry is the whole point and it is easy to "tidy" away in either
/// direction. Flipping the column default would open every existing
/// account, whose patches were accepted on the understanding that an
/// unshared chain published nothing. Leaving the insert alone would keep
/// every *new* account closed for an obligation it never incurred, which is
/// what made the switch look like a feature nobody uses.
#[tokio::test]
async fn a_new_account_starts_open_to_the_decks_it_lets_in() {
    let db = testdb().await;
    let fresh = db.create_user("newcomer", None, "pw", "user").await.unwrap();
    assert!(
        db.share_all_with_patched(fresh).await.unwrap(),
        "an account created under this rule starts open"
    );

    // An account that predates the column: the migration gives it 0, which
    // is what `create_user` is deliberately not relying on.
    sqlx::query(
        "INSERT INTO users (username, password_hash, role, created_at) VALUES \
             ('oldtimer', 'pw', 'user', 0)",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    let old: i64 = sqlx::query_scalar("SELECT id FROM users WHERE username = 'oldtimer'")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert!(
        !db.share_all_with_patched(old).await.unwrap(),
        "an account that predates the switch is left exactly as it was"
    );
}

#[tokio::test]
async fn opening_a_deck_up_shows_every_listen_and_still_spares_the_instance() {
    let db = testdb().await;
    let (me, them, chain) = patched_pair(&db).await;
    let private = sqlx::query_scalar::<_, i64>(
        "INSERT INTO signal_chains (user_id, name, created_at) VALUES (?, 'Bedroom', ?) \
             RETURNING id",
    )
    .bind(them)
    .bind(Database::now_secs())
    .fetch_all(&db.pool)
    .await
    .unwrap()[0];

    listen(&db, them, Some(chain), "Shared", "Public Artist", 1_760_000_100).await;
    listen(&db, them, Some(private), "Hidden", "Private Artist", 1_760_000_200).await;
    listen(&db, them, None, "Orphan", "Chainless Artist", 1_760_000_300).await;
    let skip = Play::new(
        "Bailed".into(),
        "Skipped Artist".into(),
        1_760_000_400,
        "sk-1".into(),
        "test".into(),
    );
    db.save_scrobble(
        them,
        &skip,
        None,
        None,
        Some(private),
        None,
        None,
        None,
        None,
        ListenDisposition { imported: false, skipped: true, skip_unknown: false, short: false },
    )
    .await
    .unwrap();

    db.set_share_all_with_patched(them, true).await.unwrap();

    let reel = db.reel(me, 50, None, None, None).await.unwrap();
    let titles: Vec<&str> = reel.iter().map(|r| r.title.as_str()).collect();
    assert_eq!(
        titles,
        ["Orphan", "Hidden", "Shared"],
        "everything they played, newest first — and never the skip"
    );

    // No chain is named on any row, shared, private or absent.
    let rows = serde_json::to_string(&reel).unwrap();
    assert!(!rows.contains("Study") && !rows.contains("Bedroom"), "no chain is named: {rows}");

    // The rest of the patched screens follow.
    let names: Vec<String> =
        db.patch_artists(me, 50, None).await.unwrap().into_iter().map(|a| a.name).collect();
    assert_eq!(names.len(), 3, "artists tab, got {names:?}");
    let deck = db.deck_view(me, "kim").await.unwrap().expect("the deck");
    assert_eq!(deck.listens, 3, "deck page");
    let page = serde_json::to_string(&deck).unwrap();
    assert!(!page.contains("Study") && !page.contains("Bedroom"), "nor on the deck page: {page}");

    // And the instance does not. This is the assertion that matters most:
    // it is the one place a person who never agreed to any of this is read.
    let pulse = db.instance_pulse(0).await.unwrap();
    assert_eq!(pulse.listens, 1, "instance figures stay chain-gated");
    let pulse_names: Vec<String> = pulse.artists.iter().map(|a| a.name.clone()).collect();
    assert_eq!(pulse_names, ["Public Artist"]);
}

/// The switch is one deck's own, and closing it closes everything again.
#[tokio::test]
async fn the_switch_is_per_deck_and_reverses() {
    let db = testdb().await;
    let (me, them, chain) = patched_pair(&db).await;
    let mine = sqlx::query_scalar::<_, i64>(
        "INSERT INTO signal_chains (user_id, name, created_at) VALUES (?, 'Mine', ?) \
             RETURNING id",
    )
    .bind(me)
    .bind(Database::now_secs())
    .fetch_all(&db.pool)
    .await
    .unwrap()[0];

    listen(&db, them, None, "Theirs", "Their Artist", 1_760_000_100).await;
    listen(&db, me, Some(mine), "Mine", "My Artist", 1_760_000_200).await;

    // I open *mine*. Theirs is untouched, so their chainless listen stays
    // hidden from me — the switch is not a setting on the relationship.
    db.set_share_all_with_patched(me, true).await.unwrap();
    assert!(db.reel(me, 50, None, None, None).await.unwrap().is_empty(), "mine is not theirs");

    db.set_share_all_with_patched(them, true).await.unwrap();
    assert_eq!(db.reel(me, 50, None, None, None).await.unwrap().len(), 1);

    // Nothing was ever handed over, so closing it takes it back completely.
    db.set_share_all_with_patched(them, false).await.unwrap();
    assert!(db.reel(me, 50, None, None, None).await.unwrap().is_empty(), "and it reverses");
    assert_eq!(chain, chain);
}

/// A deck page is readable only through an accepted patch, and the check
/// is in the query rather than the handler.
#[tokio::test]
async fn a_deck_page_needs_an_accepted_patch() {
    let db = testdb().await;
    let (me, them, _) = patched_pair(&db).await;
    let stranger = db.create_user("sam", None, "pw", "user").await.unwrap();

    assert!(db.deck_view(me, "kim").await.unwrap().is_some());
    assert!(db.deck_view(stranger, "kim").await.unwrap().is_none(), "no patch, no page");

    // Withdrawing closes it again.
    db.unpatch(me, them).await.unwrap();
    assert!(db.deck_view(me, "kim").await.unwrap().is_none());
}

/// A dub is a crate row that came from a person, and it carries the two
/// guards the crate already has.
#[tokio::test]
async fn a_dub_travels_along_a_patch_and_keeps_the_crate_s_guards() {
    let db = testdb().await;
    let (me, them, _) = patched_pair(&db).await;
    let stranger = db.create_user("sam", None, "pw", "user").await.unwrap();

    let rec = NewRecommendation {
        kind: "album".into(),
        artist: "Talk Talk".into(),
        name: Some("Laughing Stock".into()),
        mbid: None,
        reason: Some("the one to start with".into()),
        because: Some("you play a lot of Bark Psychosis".into()),
    };

    // Not patched with a stranger.
    assert!(db.dub(them, stranger, &rec, "kim").await.is_err());

    // Along the patch, either direction.
    let id = db.dub(them, me, &rec, "kim").await.unwrap();
    assert!(id > 0);

    let dubs = db.dubs_for(me).await.unwrap();
    assert_eq!(dubs.len(), 1);
    assert_eq!(dubs[0].from_username, "kim");
    assert_eq!(dubs[0].artist, "Talk Talk");
    assert_eq!(dubs[0].because.as_deref(), Some("you play a lot of Bark Psychosis"));

    // It is a crate row, on the page they already visit — not a second
    // table and not a second page.
    let crate_rows = db.list_crate(me).await.unwrap();
    assert_eq!(crate_rows.len(), 1);
    assert_eq!(crate_rows[0].rec.artist, "Talk Talk");

    // And a model suggestion is still distinguishable from a person's.
    assert!(db.dubs_for(them).await.unwrap().is_empty());
}

/// A sitting may only be opened onto decks you are patched with.
///
/// An invitation puts a banner on somebody's Patch page, so being able to
/// aim one at a stranger is a way to reach them without their consent —
/// the rule `dub` already carries. Phrased about the *refusal and its
/// consequence*: the sitting must not half-start with the stranger
/// quietly dropped, which is the version somebody would reach for when
/// "fixing" this by filtering the list instead of refusing it.
#[tokio::test]
async fn a_sitting_cannot_be_opened_onto_a_deck_you_are_not_patched_with() {
    let db = testdb().await;
    let (me, them, _) = patched_pair(&db).await;
    let stranger = db.create_user("sam", None, "pw", "user").await.unwrap();

    // Along the patch, either direction.
    assert!(db.start_spool(me, None, &[them], &[]).await.is_ok());
    db.end_spool(&db.active_spool(me).await.unwrap().unwrap().uuid, me).await.unwrap();

    assert!(db.start_spool(me, None, &[stranger], &[]).await.is_err());
    // And nothing was written on the way to refusing.
    assert!(db.active_spool(me).await.unwrap().is_none());
    assert!(db.active_spool(stranger).await.unwrap().is_none());

    // One stranger in the guest list refuses the whole sitting rather than
    // opening it without them.
    assert!(db.start_spool(me, None, &[them, stranger], &[]).await.is_err());
    assert!(db.active_spool(me).await.unwrap().is_none());
}

/// "Who else here plays them" is instance-wide, shared-chain only, and
/// says whether you can open their deck.
///
/// The instance-wide part is the deliberate reversal the Instance tab
/// makes, so the thing worth pinning is the *limiter*: an unshared chain
/// contributes nothing, however much of the artist it holds.
#[tokio::test]
async fn who_else_plays_them_counts_shared_chains_only() {
    let db = testdb().await;
    let (me, them, shared) = patched_pair(&db).await;
    let stranger = db.create_user("sam", None, "pw", "user").await.unwrap();
    async fn chain(db: &Database, uid: i64, name: &str, shared: bool) -> i64 {
        let id = sqlx::query_scalar::<_, i64>(
            "INSERT INTO signal_chains (user_id, name, created_at) VALUES (?, ?, ?) \
                 RETURNING id",
        )
        .bind(uid)
        .bind(name)
        .bind(Database::now_secs())
        .fetch_all(&db.pool)
        .await
        .unwrap()[0];
        if shared {
            db.set_chain_shared(uid, id, true).await.unwrap();
        }
        id
    }
    let sam_open = chain(&db, stranger, "Sam open", true).await;
    let sam_shut = chain(&db, stranger, "Sam shut", false).await;
    let mine = chain(&db, me, "Mine", false).await;

    listen(&db, them, Some(shared), "Angel", "Massive Attack", 1_760_000_100).await;
    listen(&db, stranger, Some(sam_open), "Angel", "Massive Attack", 1_760_000_200).await;
    // Three more from a chain Sam does not share — none of them may count.
    for t in 0..3 {
        listen(&db, stranger, Some(sam_shut), "Teardrop", "Massive Attack", 1_760_000_300 + t)
            .await;
    }
    listen(&db, me, Some(mine), "Angel", "Massive Attack", 1_760_000_400).await;

    let (decks, chains) = db.patch_artist_context(me, "Massive Attack").await.unwrap();

    // Instance-wide: Sam appears without a patch. But only their shared
    // chain's single play counts, not the three behind the private one.
    let sam = decks.iter().find(|d| d.username == "sam").expect("instance-wide");
    assert_eq!(sam.plays, 1, "an unshared chain contributes nothing");
    assert!(!sam.patched, "and the screen must know it cannot open that deck");

    let kim = decks.iter().find(|d| d.username == "kim").expect("the deck I am patched with");
    assert_eq!(kim.plays, 1);
    assert!(kim.patched);

    // Never yourself — the panel is *who else*.
    assert!(!decks.iter().any(|d| d.user_id == me));

    // And your own chains are your own listening, so a private one still
    // counts: what you heard them on is a fact about your setup rather than
    // a publication.
    assert_eq!(chains.len(), 1);
    assert_eq!(chains[0].name, "Mine");
    assert_eq!(chains[0].plays, 1);
}

/// Searching the Reel narrows it and **never widens it**.
///
/// The filters are extra `AND`s on a query whose four narrowing clauses are
/// the whole of what makes the Reel safe, so the thing worth asserting is
/// that a search cannot reach past them — a listen through an unshared
/// chain must stay invisible however precisely it is asked for by name.
#[tokio::test]
async fn searching_the_reel_narrows_it_and_never_widens_it() {
    let db = testdb().await;
    let (me, them, shared) = patched_pair(&db).await;
    let private = sqlx::query_scalar::<_, i64>(
        "INSERT INTO signal_chains (user_id, name, created_at) VALUES (?, 'Private', ?) \
             RETURNING id",
    )
    .bind(them)
    .bind(Database::now_secs())
    .fetch_all(&db.pool)
    .await
    .unwrap()[0];

    listen(&db, them, Some(shared), "Ascension Day", "Talk Talk", 1_760_000_100).await;
    listen(&db, them, Some(shared), "Spoon", "Can", 1_760_000_200).await;
    listen(&db, them, Some(private), "Hidden", "Talk Talk", 1_760_000_300).await;

    let titles = |v: Vec<ReelListen>| -> Vec<String> { v.into_iter().map(|r| r.title).collect() };

    assert_eq!(
        titles(db.reel(me, 40, None, None, None).await.unwrap()).len(),
        2,
        "the unshared listen is not on the Reel to begin with"
    );

    // By track, by artist, by deck — all narrow. Not by chain: a chain is
    // never named to anybody else, so its name must not find anything either.
    assert_eq!(titles(db.reel(me, 40, None, Some("spoon"), None).await.unwrap()), ["Spoon"]);
    assert_eq!(
        titles(db.reel(me, 40, None, Some("talk talk"), None).await.unwrap()),
        ["Ascension Day"]
    );
    assert!(
        titles(db.reel(me, 40, None, Some("study"), None).await.unwrap()).is_empty(),
        "a chain's name is not something the Reel can be searched by"
    );
    assert_eq!(titles(db.reel(me, 40, None, None, Some("kim")).await.unwrap()).len(), 2);
    assert!(titles(db.reel(me, 40, None, None, Some("nobody")).await.unwrap()).is_empty());

    // **The one that matters.** Naming the unshared listen exactly still
    // finds nothing: a search is an extra narrowing, never a way past the
    // four clauses that decide what the Reel may publish.
    assert!(
        titles(db.reel(me, 40, None, Some("Hidden"), None).await.unwrap()).is_empty(),
        "a search must not reach a chain its owner does not share"
    );

    // And a wildcard typed into the box is a literal, not a match-all.
    assert!(titles(db.reel(me, 40, None, Some("%"), None).await.unwrap()).is_empty());
}

/// A live deck is gated exactly as a banked listen is.
///
/// **A signal chain is private by design, shared or not** (Ashwin,
/// 2026-11-06). Sharing a chain hands over the listen's format and transcode
/// details and nothing about the chain: not its name, not its gear, not its
/// hours. Not shared, and the format stays home too.
#[tokio::test]
async fn a_shared_chain_hands_over_the_format_and_never_itself() {
    let db = testdb().await;
    let (me, them, shared) = patched_pair(&db).await;
    sqlx::query("UPDATE signal_chains SET components = ? WHERE id = ?")
        .bind(r#"[{"type":"transducer","name":"Hexa Monitor"}]"#)
        .bind(shared)
        .execute(&db.pool)
        .await
        .unwrap();
    let private = sqlx::query_scalar::<_, i64>(
        "INSERT INTO signal_chains (user_id, name, created_at) VALUES (?, 'Bedroom', ?) \
             RETURNING id",
    )
    .bind(them)
    .bind(Database::now_secs())
    .fetch_all(&db.pool)
    .await
    .unwrap()[0];
    db.set_share_all_with_patched(them, true).await.unwrap();

    let q = AudioQuality {
        format_type: Some("pcm".into()),
        codec: Some("flac".into()),
        sample_rate: Some(96_000),
        bit_depth: Some(24),
        is_lossless: Some(true),
        delivery_codec: Some("aac".into()),
        delivery_bitrate: Some(256),
        is_transcoded: Some(true),
        transcode_reason: Some("bandwidth".into()),
        ..Default::default()
    };
    for (chain, title, ts) in [(shared, "Out", 1_760_000_100u64), (private, "Home", 1_760_000_200)]
    {
        let p = Play::new(title.into(), "Artist".into(), ts, format!("f-{ts}"), "test".into());
        db.save_scrobble(
            them,
            &p,
            Some(&q),
            None,
            Some(chain),
            None,
            None,
            None,
            None,
            ListenDisposition::LIVE,
        )
        .await
        .unwrap();
    }

    let reel = db.reel(me, 50, None, None, None).await.unwrap();
    let out = reel.iter().find(|r| r.title == "Out").expect("shared row");
    assert_eq!(out.format.codec.as_deref(), Some("flac"));
    assert_eq!(out.format.sample_rate, Some(96_000));
    assert_eq!(out.format.delivery_codec.as_deref(), Some("aac"));
    assert_eq!(out.format.is_transcoded, Some(true));
    assert_eq!(out.format.transcode_reason.as_deref(), Some("bandwidth"));
    let home = reel.iter().find(|r| r.title == "Home").expect("private row");
    assert_eq!(home.format.codec, None, "an unshared chain keeps the format home");
    assert_eq!(home.format.delivery_codec, None);

    let rows = serde_json::to_string(&reel).unwrap();
    for leak in ["Study", "Bedroom", "Hexa Monitor", "chain"] {
        assert!(!rows.contains(leak), "{leak:?} reached a patched deck: {rows}");
    }
    // A search cannot probe for a chain by name either.
    assert!(db.reel(me, 50, None, Some("study"), None).await.unwrap().is_empty());
}

/// With the switch **off** — the default, and every account that predates
/// it — that is the shared chain, unchanged. `live_visibility` answers
/// whether the listen shows and whether its format goes with it; it never
/// returns the chain's name (2026-11-06).
#[tokio::test]
async fn a_live_deck_is_gated_on_the_same_shared_chain_a_listen_is() {
    let db = testdb().await;
    let (me, them, shared) = patched_pair(&db).await;
    let private = sqlx::query_scalar::<_, i64>(
        "INSERT INTO signal_chains (user_id, name, created_at) VALUES (?, 'Private', ?) \
             RETURNING id",
    )
    .bind(them)
    .bind(Database::now_secs())
    .fetch_all(&db.pool)
    .await
    .unwrap()[0];

    assert_eq!(
        db.live_visibility(them, Some(shared)).await.unwrap(),
        Visible::Yes { format_shared: true }
    );
    assert_eq!(
        db.live_visibility(them, Some(private)).await.unwrap(),
        Visible::No,
        "with the switch off an unshared chain shows nothing at all"
    );
    assert_eq!(
        db.live_visibility(them, None).await.unwrap(),
        Visible::No,
        "and neither does a source that reports no chain"
    );
    // Somebody else's chain is not yours to publish, whatever its switch
    // says. `me` is open to their patched decks, so the *listen* is visible
    // — what must not happen is their chain's name coming back on it.
    assert_eq!(
        db.live_visibility(me, Some(shared)).await.unwrap(),
        Visible::Yes { format_shared: false },
        "a chain that is not theirs shares nothing on their deck"
    );

    // With the switch on, the track shows and the private chain is simply
    // not named — which is the whole of what changed.
    db.set_share_all_with_patched(them, true).await.unwrap();
    assert_eq!(
        db.live_visibility(them, Some(shared)).await.unwrap(),
        Visible::Yes { format_shared: true },
        "a shared chain still hands over the format"
    );
    assert_eq!(
        db.live_visibility(them, Some(private)).await.unwrap(),
        Visible::Yes { format_shared: false },
        "a private chain shows the track and withholds the format"
    );
    assert_eq!(
        db.live_visibility(them, None).await.unwrap(),
        Visible::Yes { format_shared: false },
        "and a chainless listen shows too — 'all the music they scrobble' means all of it"
    );

    // And the strip only ever looks at decks you actually patched into.
    let peers = db.accepted_patch_targets(me).await.unwrap();
    assert_eq!(peers.len(), 1);
    assert_eq!(peers[0].username, "kim");
    assert!(db.accepted_patch_targets(them).await.unwrap().is_empty(), "a patch has a direction");
}

/// A regroup keeps what a sitting was called, what was written about it,
/// and **the id other people hold**.
///
/// The rebuild used to mint a fresh uuid per group and carry neither title
/// nor notes, so it silently erased every name anybody had written — and
/// since hand-overs point at `sessions.uuid`, it broke those too. Asserted
/// through a hand-over rather than only on the column, because that is the
/// consequence somebody would actually notice.
#[tokio::test]
async fn a_regroup_keeps_what_a_sitting_was_called_and_the_id_others_hold() {
    let db = testdb().await;
    let (me, them, chain) = patched_pair(&db).await;

    listen(&db, them, Some(chain), "One", "Talk Talk", 1_760_000_100).await;
    listen(&db, them, Some(chain), "Two", "Talk Talk", 1_760_000_200).await;
    // A second sitting, hours later, so the gap really separates them.
    listen(&db, them, Some(chain), "Later", "Bark Psychosis", 1_760_090_000).await;
    db.rebuild_sessions(them, 1800).await.unwrap();

    let before: Vec<(i64, String)> =
        sqlx::query_as("SELECT id, uuid FROM sessions WHERE user_id = ? ORDER BY started_at")
            .bind(them)
            .fetch_all(&db.pool)
            .await
            .unwrap();
    assert_eq!(before.len(), 2);
    let (first_id, first_uuid) = before[0].clone();

    db.set_session_title(them, first_id, Some("Sunday morning")).await.unwrap();
    db.set_session_notes(them, first_id, Some("new cartridge")).await.unwrap();
    let handed = db.hand_over_session(them, &first_uuid, me, Some("have a look")).await.unwrap();
    assert_eq!(db.handed_sitting(&handed, me).await.unwrap().unwrap().listens.len(), 2);

    // The thing that used to wipe all of it.
    db.rebuild_sessions(them, 1800).await.unwrap();

    let after: Vec<(String, Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT uuid, title, notes FROM sessions WHERE user_id = ? ORDER BY started_at",
    )
    .bind(them)
    .fetch_all(&db.pool)
    .await
    .unwrap();
    assert_eq!(after.len(), 2);
    assert_eq!(after[0].0, first_uuid, "the id other people hold survives a regroup");
    assert_eq!(after[0].1.as_deref(), Some("Sunday morning"));
    assert_eq!(after[0].2.as_deref(), Some("new cartridge"));

    // And the hand-over still resolves, rather than reading as a sitting
    // that has been regrouped out of existence.
    let doc = db.handed_sitting(&handed, me).await.unwrap().unwrap();
    assert!(!doc.gone, "a regroup must not break a sitting somebody was handed");
    assert_eq!(doc.listens.len(), 2);

    // A widened gap folds the two together: the earliest one's identity is
    // what survives, the same rule `merge_sessions` follows.
    db.rebuild_sessions(them, 200_000).await.unwrap();
    let folded: Vec<(String, Option<String>)> =
        sqlx::query_as("SELECT uuid, title FROM sessions WHERE user_id = ?")
            .bind(them)
            .fetch_all(&db.pool)
            .await
            .unwrap();
    assert_eq!(folded.len(), 1);
    assert_eq!(folded[0].0, first_uuid);
    assert_eq!(folded[0].1.as_deref(), Some("Sunday morning"));
}

/// **The spool you forgot to start.** The other gesture entirely.
///
/// They were in the room, so the plays are offered as ordinary captures and
/// reach their history on the same accept a live sitting uses. Asserted
/// against the *recipient's history*, because that is the whole difference
/// from a recommendation and the thing the original design got backwards.
#[tokio::test]
async fn a_sitting_reconstructed_late_reaches_the_history_a_live_one_would_have() {
    let db = testdb().await;
    let (me, them, chain) = patched_pair(&db).await;
    let stranger = db.create_user("sam", None, "pw", "user").await.unwrap();
    let private = sqlx::query_scalar::<_, i64>(
        "INSERT INTO signal_chains (user_id, name, created_at) VALUES (?, 'Private', ?) \
             RETURNING id",
    )
    .bind(them)
    .bind(Database::now_secs())
    .fetch_all(&db.pool)
    .await
    .unwrap()[0];

    listen(&db, them, Some(chain), "Together", "Talk Talk", 1_760_000_100).await;
    listen(&db, them, Some(private), "Withheld", "Talk Talk", 1_760_000_200).await;
    db.rebuild_sessions(them, 1800).await.unwrap();
    let sitting: String = sqlx::query_scalar("SELECT uuid FROM sessions WHERE user_id = ? LIMIT 1")
        .bind(them)
        .fetch_one(&db.pool)
        .await
        .unwrap();

    assert!(db.retro_spool_from_session(them, &sitting, stranger).await.is_err());

    let (spool, offered, withheld) = db.retro_spool_from_session(them, &sitting, me).await.unwrap();
    assert_eq!(offered, 2, "every play of the sitting, the private chain's included");
    assert_eq!(withheld, 0, "a sitting made late captures what one made on time would have");

    // It arrives in the ordinary capture inbox — indistinguishable, from
    // the recipient's side, from a live sitting.
    let caps: Vec<_> = db
        .spool_captures(me)
        .await
        .unwrap()
        .into_iter()
        .filter(|c| c.title == "Together")
        .collect();
    assert_eq!(db.spool_captures(me).await.unwrap().len(), 2);
    assert_eq!(caps.len(), 1);
    assert_eq!(caps[0].title, "Together");
    assert_eq!(caps[0].state, "pending");

    // And still nothing until they say yes.
    let before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM scrobbles WHERE user_id = ?")
        .bind(me)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(before, 0);

    assert_eq!(db.settle_captures(me, &[caps[0].id], true).await.unwrap(), (1, 0));
    let landed: Vec<(String, String, Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT title, status, joint_session_id, company FROM scrobbles WHERE user_id = ?",
    )
    .bind(me)
    .fetch_all(&db.pool)
    .await
    .unwrap();
    assert_eq!(landed.len(), 1, "this one really does enter their history");
    assert_eq!(landed[0].0, "Together");
    assert_eq!(landed[0].1, "imported", "and is never forwarded onward");
    assert_eq!(landed[0].2.as_deref(), Some(spool.as_str()));
    assert_eq!(landed[0].3.as_deref(), Some("kim"), "heard with the person who played it");

    // The host's own copy learns it too.
    let hosts: Option<String> = sqlx::query_scalar(
        "SELECT company FROM scrobbles WHERE user_id = ? AND title = 'Together'",
    )
    .bind(them)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(hosts.as_deref(), Some("ash"));

    // Doing it again is idempotent, and adding a second person joins the
    // sitting that exists rather than minting a parallel one.
    let (again, offered2, _) = db.retro_spool_from_session(them, &sitting, me).await.unwrap();
    assert_eq!(again, spool, "one sitting, however many people were in it");
    assert_eq!(offered2, 0, "and no duplicate offers");
}

/// A play already offered by a live sitting is not offered a second time by
/// a reconstruction of the same evening.
///
/// Found on a running instance rather than here: `spool_captures`' unique
/// constraint is per spool, so two sittings covering the same plays each
/// insert happily and the track appears twice in one inbox.
#[tokio::test]
async fn reconstructing_an_evening_does_not_re_offer_what_a_live_sitting_already_did() {
    let db = testdb().await;
    let (me, them, chain) = patched_pair(&db).await;

    let live = db.start_spool(them, None, &[me], &[]).await.unwrap();
    assert!(db.set_spool_membership(&live, me, true).await.unwrap().is_some());
    listen(&db, them, Some(chain), "Both", "Talk Talk", 1_760_000_100).await;
    assert_eq!(db.spool_captures(me).await.unwrap().len(), 1, "the live sitting offered it");

    db.rebuild_sessions(them, 1800).await.unwrap();
    let sitting: String = sqlx::query_scalar("SELECT uuid FROM sessions WHERE user_id = ? LIMIT 1")
        .bind(them)
        .fetch_one(&db.pool)
        .await
        .unwrap();

    let (_, offered, _) = db.retro_spool_from_session(them, &sitting, me).await.unwrap();
    assert_eq!(offered, 0, "already offered by the live sitting");
    assert_eq!(
        db.spool_captures(me).await.unwrap().len(),
        1,
        "one play, one offer, whatever route it arrived by"
    );
}

/// Handing over a past sitting: a document, never captures.
///
/// Asserts the three things that separate it from a Shared Spool — nothing
/// reaches the recipient's history, only shared-chain listens are shown,
/// and what is withheld is **counted and reported** rather than silently
/// dropped. That last one is the version somebody would "tidy up" by just
/// filtering, which would leave a document misrepresenting the evening
/// with no way for the reader to tell.
#[tokio::test]
async fn a_handed_over_sitting_is_a_document_and_says_what_it_is_not_showing() {
    let db = testdb().await;
    let (me, them, chain) = patched_pair(&db).await;
    let stranger = db.create_user("sam", None, "pw", "user").await.unwrap();
    let private = sqlx::query_scalar::<_, i64>(
        "INSERT INTO signal_chains (user_id, name, created_at) VALUES (?, 'Private', ?) \
             RETURNING id",
    )
    .bind(them)
    .bind(Database::now_secs())
    .fetch_all(&db.pool)
    .await
    .unwrap()[0];

    listen(&db, them, Some(chain), "Shown", "Talk Talk", 1_760_000_100).await;
    listen(&db, them, Some(private), "Withheld", "Talk Talk", 1_760_000_200).await;
    db.rebuild_sessions(them, 1800).await.unwrap();
    let sitting: String = sqlx::query_scalar("SELECT uuid FROM sessions WHERE user_id = ? LIMIT 1")
        .bind(them)
        .fetch_one(&db.pool)
        .await
        .unwrap();

    // A stranger cannot be handed one — the guard `dub` and `start_spool`
    // both carry, for the same reason: it puts a document on their screen.
    assert!(db.hand_over_session(them, &sitting, stranger, None).await.is_err());
    // Nor can somebody hand over a sitting that is not theirs.
    assert!(db.hand_over_session(me, &sitting, them, None).await.is_err());

    let handed =
        db.hand_over_session(them, &sitting, me, Some("the good half of Sunday")).await.unwrap();

    // Nothing entered my history.
    let mine: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM scrobbles WHERE user_id = ?")
        .bind(me)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(mine, 0, "a handed-over sitting is a document, not captures");

    let doc = db.handed_sitting(&handed, me).await.unwrap().expect("readable by the recipient");
    let titles: Vec<&str> = doc.listens.iter().map(|l| l.title.as_str()).collect();
    assert_eq!(titles, ["Shown"], "only shared chains are published, hand-over or not");
    assert_eq!(doc.omitted, 1, "and what is not shown is said, never silently dropped");
    assert_eq!(doc.note.as_deref(), Some("the good half of Sunday"));

    // A stranger cannot read it even holding the uuid.
    assert!(db.handed_sitting(&handed, stranger).await.unwrap().is_none());

    // It is a reference, not a snapshot: un-sharing takes the listen back
    // out on the next read. That is right locally and must become a
    // snapshot once this federates.
    db.set_chain_shared(them, chain, false).await.unwrap();
    let after = db.handed_sitting(&handed, me).await.unwrap().unwrap();
    assert!(after.listens.is_empty(), "un-sharing a chain really does withdraw it");
    assert_eq!(after.omitted, 2);

    // Withdrawing is real, because nothing was ever copied.
    assert!(db.withdraw_session(&handed, me).await.unwrap() == false, "not mine to withdraw");
    assert!(db.withdraw_session(&handed, them).await.unwrap());
    assert!(db.handed_sitting(&handed, me).await.unwrap().is_none());
}

/// **Being in company is a fact about your own listening, not a
/// publication.**
///
/// The stamp used to sit inside the gated block, so a host who shared no
/// chain had none of their own listens marked as social — though they were
/// demonstrably hosting a sitting. Asserted about both halves at once,
/// because the fix is only right if the *fan-out* stays gated: the tag
/// widens and the publishing does not.
#[tokio::test]
async fn an_unshared_chain_still_knows_you_were_not_alone() {
    let db = testdb().await;
    let (me, them, chain) = patched_pair(&db).await;
    // `chain` belongs to `them` and is shared. Give them a private one too.
    let private = sqlx::query_scalar::<_, i64>(
        "INSERT INTO signal_chains (user_id, name, created_at) VALUES (?, 'Private', ?) \
             RETURNING id",
    )
    .bind(them)
    .bind(Database::now_secs())
    .fetch_all(&db.pool)
    .await
    .unwrap()[0];

    let spool = db.start_spool(them, None, &[me], &[]).await.unwrap();
    assert!(db.set_spool_membership(&spool, me, true).await.unwrap().is_some());

    listen(&db, them, Some(private), "Unshared", "Talk Talk", 1_760_000_100).await;
    listen(&db, them, Some(chain), "Shared", "Talk Talk", 1_760_000_200).await;

    let rows: Vec<(String, Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT title, joint_session_id, company FROM scrobbles WHERE user_id = ? \
             ORDER BY timestamp",
    )
    .bind(them)
    .fetch_all(&db.pool)
    .await
    .unwrap();
    assert_eq!(rows.len(), 2);
    for (title, joint, company) in &rows {
        assert_eq!(
            joint.as_deref(),
            Some(spool.as_str()),
            "{title}: the sitting is a fact about this listening whatever it publishes"
        );
        assert_eq!(company.as_deref(), Some("ash"), "{title}: and it names who was there");
    }

    // And both were offered to the room: a sitting hands over every play,
    // whatever chain it ran through (2026-11-11).
    let mut offered: Vec<String> =
        db.spool_captures(me).await.unwrap().into_iter().map(|c| c.title).collect();
    offered.sort();
    assert_eq!(offered, ["Shared", "Unshared"], "the room heard both");
}

/// Company is stored per listen, names who was actually in the room, and
/// survives the one operation that rewrites every session.
#[tokio::test]
async fn company_is_marked_on_the_listen_and_survives_a_session_rebuild() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    listen(&db, uid, None, "Alone", "Burial", 1_760_000_100).await;
    listen(&db, uid, None, "Together", "Burial", 1_760_000_200).await;

    let id: i64 = sqlx::query_scalar("SELECT id FROM scrobbles WHERE title = 'Together'")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(db.bulk_set_scrobble_company(uid, &[id], Some("Kim")).await.unwrap(), 1);

    // The filter reads the mark, and unmarked listening is not claimed as
    // solitary anywhere — it is simply the other side of the filter.
    let social = db
        .get_recent_scrobbles(uid, 10, 0, None, None, None, None, None, Some(true))
        .await
        .unwrap();
    assert_eq!(social.len(), 1);
    assert_eq!(social[0].title, "Together");
    assert_eq!(social[0].company.as_deref(), Some("Kim"));
    let rest = db
        .get_recent_scrobbles(uid, 10, 0, None, None, None, None, None, Some(false))
        .await
        .unwrap();
    assert_eq!(rest.len(), 1);
    assert_eq!(rest[0].title, "Alone");
    let all =
        db.get_recent_scrobbles(uid, 10, 0, None, None, None, None, None, None).await.unwrap();
    assert_eq!(all.len(), 2, "no filter means no filter");
    // The History total is the same filter counted, not the page length.
    assert_eq!(db.count_scrobbles(uid, None, None, None, None, None, None).await.unwrap(), 2);
    assert_eq!(db.count_scrobbles(uid, None, None, None, None, None, Some(true)).await.unwrap(), 1);
    assert_eq!(
        db.count_scrobbles(uid, None, None, None, Some(1_760_000_150), None, None).await.unwrap(),
        1,
        "jump-to-date counts what is newer through `after`"
    );
    assert_eq!(
        db.get_recent_scrobbles(uid, 1, 1, None, None, None, None, None, None).await.unwrap()[0]
            .title,
        "Alone",
        "offset pages through the same ordering the count covers"
    );

    // **The reason it is not on `sessions`.** A rebuild deletes every
    // session row and re-inserts it, so anything held there is erased by a
    // regroup with nothing to say so.
    db.rebuild_sessions(uid, 1800).await.unwrap();
    let after: Option<String> =
        sqlx::query_scalar("SELECT company FROM scrobbles WHERE title = 'Together'")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(after.as_deref(), Some("Kim"), "a regroup must not erase who you were with");

    // Unmarking is explicit, and does not invent a sitting on the way.
    assert_eq!(db.bulk_set_scrobble_company(uid, &[id], None).await.unwrap(), 1);
    let (company, joint): (Option<String>, Option<String>) =
        sqlx::query_as("SELECT company, joint_session_id FROM scrobbles WHERE id = ?")
            .bind(id)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert!(company.is_none());
    assert!(joint.is_none(), "a hand edit must never mint a joint listen");
}

/// The whole sitting: start, join, play, offer, accept.
///
/// **Nothing enters a history until it is accepted** — the rule that makes
/// captures a separate table rather than rows in `scrobbles` behind a flag.
#[tokio::test]
async fn a_spool_offers_plays_and_nothing_lands_until_it_is_accepted() {
    let db = testdb().await;
    let (me, them, chain) = patched_pair(&db).await;

    let spool = db.start_spool(them, Some("Sunday listening"), &[me], &[]).await.unwrap();

    // Invited, not joined: a sitting must not write onto somebody's deck
    // before they have said they are in it.
    listen(&db, them, Some(chain), "Before", "Massive Attack", 1_760_000_100).await;
    assert!(db.spool_captures(me).await.unwrap().is_empty(), "an invitation is not attendance");

    // **Joining offers the sitting's backlog, not only what follows.**
    // This assertion used to be the other way round, and that was the bug
    // behind "I forgot to press Join and lost the evening": nothing on the
    // wire distinguishes somebody who was in the room all along and only
    // answered late — which is the common case, and the whole of it when
    // the sitting has already ended — from somebody who genuinely walked in
    // partway. Offering the earlier plays costs the second person a decline
    // and gives the first person their evening back; withholding them gave
    // the first person nothing and no way to ask again.
    //
    // The invariant is untouched: nothing was offered until the yes, and
    // nothing enters a history until each play is accepted on its own.
    assert_eq!(
        db.set_spool_membership(&spool, me, true).await.unwrap(),
        Some(("joined".into(), 1))
    );
    listen(&db, them, Some(chain), "During", "Massive Attack", 1_760_000_200).await;

    let caps = db.spool_captures(me).await.unwrap();
    let titles: Vec<&str> = caps.iter().map(|c| c.title.as_str()).collect();
    assert_eq!(titles, ["During", "Before"], "newest first, and the backlog is in it");
    assert_eq!(caps[0].from_username, "kim");
    assert_eq!(caps[0].state, "pending");

    // Still nothing in my history.
    let mine: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM scrobbles WHERE user_id = ?")
        .bind(me)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(mine, 0, "a capture is an offer, not a listen");

    assert_eq!(db.settle_captures(me, &[caps[0].id], true).await.unwrap(), (1, 0));

    let landed: Vec<(String, String, Option<String>)> =
        sqlx::query_as("SELECT title, status, joint_session_id FROM scrobbles WHERE user_id = ?")
            .bind(me)
            .fetch_all(&db.pool)
            .await
            .unwrap();
    assert_eq!(landed.len(), 1);
    assert_eq!(landed[0].0, "During");
    assert_eq!(
        landed[0].1, "imported",
        "somebody else's deck played it — it must never be forwarded to a public record"
    );
    assert_eq!(
        landed[0].2.as_deref(),
        Some(spool.as_str()),
        "N rows sharing one joint_session_id is what makes it a joint listen"
    );

    // The host's own copy carries the same sitting.
    let hosts: Option<String> = sqlx::query_scalar(
        "SELECT joint_session_id FROM scrobbles WHERE user_id = ? AND title = 'During'",
    )
    .bind(them)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(hosts.as_deref(), Some(spool.as_str()));

    // Settling twice does nothing, and declining leaves no listen.
    assert_eq!(db.settle_captures(me, &[caps[0].id], true).await.unwrap(), (0, 0));
}

/// An import must not fan out. A backfill is not a sitting, and twenty
/// thousand rows would become twenty thousand offers.
#[tokio::test]
async fn an_import_and_a_skip_are_never_captured() {
    let db = testdb().await;
    let (me, them, chain) = patched_pair(&db).await;
    let spool = db.start_spool(them, None, &[me], &[]).await.unwrap();
    db.set_spool_membership(&spool, me, true).await.unwrap();

    for (i, disp) in [
        ListenDisposition { imported: true, skipped: false, skip_unknown: false, short: false },
        ListenDisposition { imported: false, skipped: true, skip_unknown: false, short: false },
    ]
    .into_iter()
    .enumerate()
    {
        let p = Play::new(
            format!("T{i}"),
            "Massive Attack".into(),
            1_760_000_100 + i as u64,
            format!("x-{i}"),
            "test".into(),
        );
        db.save_scrobble(them, &p, None, None, Some(chain), None, None, None, None, disp)
            .await
            .unwrap();
    }

    assert!(
        db.spool_captures(me).await.unwrap().is_empty(),
        "neither an imported listen nor a skip is offered to the room"
    );
}

/// **Forgetting to press Join does not lose the evening.**
///
/// Reported by Ashwin: somebody was invited, never answered, and the host
/// ended the sitting — at which point the invitation vanished off their
/// screen and the plays were gone with it. Three separate refusals were
/// stacked on top of each other, so this asserts on the *outcome a person
/// gets* rather than on any one of them: the invitation is still there, it
/// can still be answered, and answering it offers what the sitting held.
///
/// The shared-chain limiter is asserted in the same test on purpose. A
/// backlog read out of `joint_session_id` sees the private-chain listens
/// too — that column is stamped before the gate — so the fix is only
/// correct if joining late publishes no more than joining on time would
/// have, and a version of this test that only counted rows would pass
/// against a backfill that leaked every one of them.
#[tokio::test]
async fn an_unanswered_invitation_outlives_the_sitting_and_still_carries_its_plays() {
    let db = testdb().await;
    let (me, them, shared) = patched_pair(&db).await;
    let private = sqlx::query_scalar::<_, i64>(
            "INSERT INTO signal_chains (user_id, name, created_at) VALUES (?, 'Bedroom', ?) RETURNING id",
        )
        .bind(them)
        .bind(Database::now_secs())
        .fetch_all(&db.pool)
        .await
        .unwrap()[0];

    let spool = db.start_spool(them, Some("Sunday"), &[me], &[]).await.unwrap();

    // The whole evening plays out with the guest never having answered, so
    // not one capture is written for them as it happens.
    listen(&db, them, Some(shared), "Shared", "Talk Talk", 1_760_000_100).await;
    listen(&db, them, Some(private), "Private", "Talk Talk", 1_760_000_200).await;
    listen(&db, them, None, "Chainless", "Talk Talk", 1_760_000_300).await;
    assert!(db.spool_captures(me).await.unwrap().is_empty(), "nothing offered before joining");

    assert!(db.end_spool(&spool, them).await.unwrap());

    // The invitation survives the room closing, because closing it is not
    // an answer.
    let view = db.active_spool(me).await.unwrap().expect("the invitation is still there");
    assert_eq!(view.uuid, spool);
    assert_eq!(view.my_state, "invited");
    assert!(view.ended_at.is_some(), "and the screen can tell it is over");

    // And answering it now is what it always should have been.
    assert_eq!(
        db.set_spool_membership(&spool, me, true).await.unwrap(),
        Some(("joined".into(), 3)),
        "joining late offers every play of the sitting, exactly as joining on time would have"
    );
    let titles: Vec<String> =
        db.spool_captures(me).await.unwrap().into_iter().map(|c| c.title).collect();
    assert_eq!(titles.len(), 3, "{titles:?}");
    assert!(titles.contains(&"Shared".to_string()));

    // Answered, so it stops asking.
    assert!(db.active_spool(me).await.unwrap().is_none());

    // Joining twice does not offer the same play twice — the rule
    // `retro_spool_from_session` already carries, which this shares.
    assert_eq!(
        db.set_spool_membership(&spool, me, true).await.unwrap(),
        Some(("joined".into(), 0))
    );
    assert_eq!(db.spool_captures(me).await.unwrap().len(), 3);
}

/// **A play out of a sitting is forwarded only if its owner asked for it,
/// and only if it is recent.**
///
/// Both gates, in one test, because each covers the other's blind spot and
/// a version asserting only the switch would pass against a build that
/// relayed a sitting reconstructed out of 2019 — one Accept rewriting a
/// year of somebody's public Last.fm history, which is not recoverable.
///
/// Phrased about `status`, which is the thing that actually decides:
/// `flush_pending` reads `'pending'` and nothing else, so this asserts on
/// what the flush loop will pick up rather than on the flag that led there.
#[tokio::test]
async fn a_spool_play_is_forwarded_only_if_asked_for_and_only_if_recent() {
    let db = testdb().await;
    let (me, them, chain) = patched_pair(&db).await;
    let spool = db.start_spool(them, None, &[me], &[]).await.unwrap();
    db.set_spool_membership(&spool, me, true).await.unwrap();

    let status_of = |title: &'static str| {
        let db = &db;
        async move {
            sqlx::query_scalar::<_, String>(
                "SELECT status FROM scrobbles WHERE user_id = ? AND title = ?",
            )
            .bind(me)
            .bind(title)
            .fetch_one(&db.pool)
            .await
            .unwrap()
        }
    };
    // Each play gets its own second: `listen` derives its `source_id` from
    // (user, timestamp), so two at the same instant are one listen as far
    // as `exists` is concerned — which reads as the capture never having
    // been made.
    let offer = |title: &'static str, at: i64| {
        let db = &db;
        async move {
            listen(db, them, Some(chain), title, "Talk Talk", at as u64).await;
            let caps = db.spool_captures(me).await.unwrap();
            caps.iter().find(|c| c.title == title).expect("offered").id
        }
    };

    let now = Database::now_secs();

    // Off by default: it shipped never-forwarded, and an upgrade must not
    // start writing to somebody's public record on its own.
    assert!(!db.forward_spool_listens(me).await.unwrap());
    let a = offer("Default off", now - 60).await;
    assert_eq!(db.settle_captures(me, &[a], true).await.unwrap(), (1, 0));
    assert_eq!(status_of("Default off").await, "imported");

    db.set_forward_spool_listens(me, true).await.unwrap();

    // On, and tonight: relayed.
    let b = offer("Tonight", now - 120).await;
    assert_eq!(db.settle_captures(me, &[b], true).await.unwrap(), (1, 1));
    assert_eq!(status_of("Tonight").await, "pending");

    // On, but a sitting reconstructed out of years ago: stored, never
    // relayed. This is the gate that stops one click rewriting a history.
    let c = offer("Long ago", now - 400 * 86_400).await;
    assert_eq!(db.settle_captures(me, &[c], true).await.unwrap(), (1, 0));
    assert_eq!(status_of("Long ago").await, "imported");

    // And a clock running badly fast is not a way past it.
    let d = offer("Next year", now + 400 * 86_400).await;
    assert_eq!(db.settle_captures(me, &[d], true).await.unwrap(), (1, 0));
    assert_eq!(status_of("Next year").await, "imported");
}

/// The window is what separates a sitting from a reconstruction, so its
/// edges are pinned rather than left to the constant nobody re-reads.
#[test]
fn the_spool_forward_window_admits_a_late_accept_and_refuses_a_backfill() {
    let now = 1_760_000_000;
    assert!(spool_forward_is_live(now, now), "tonight");
    assert!(spool_forward_is_live(now - 13 * 86_400, now), "an inbox nobody opened for a week");
    assert!(!spool_forward_is_live(now - 15 * 86_400, now), "past what Last.fm would take");
    assert!(spool_forward_is_live(now + 600, now), "ten minutes of clock skew is not a backfill");
    assert!(!spool_forward_is_live(now + 7200, now), "two hours ahead is a broken clock");
}

/// Declining is what makes an invitation go away.
#[tokio::test]
async fn no_thanks_dismisses_an_invitation_for_good() {
    let db = testdb().await;
    let (me, them, _) = patched_pair(&db).await;
    let spool = db.start_spool(them, None, &[me], &[]).await.unwrap();
    assert!(db.end_spool(&spool, them).await.unwrap());

    assert!(db.active_spool(me).await.unwrap().is_some());
    // Saying no to an invitation is `declined`, not `left` — nobody who was
    // never in the room went home from it.
    assert_eq!(
        db.set_spool_membership(&spool, me, false).await.unwrap(),
        Some(("declined".into(), 0))
    );
    assert!(db.active_spool(me).await.unwrap().is_none());
}

/// Leaving a sitting that is still going takes it off the screen.
///
/// The reported bug, and it read as *"I cannot leave a Shared Spool"* because
/// the leaving worked perfectly: `set_spool_membership` wrote `left`, and the
/// banner — which narrowed on the sitting being open and never on the member's
/// own state — came straight back with its Leave button. Pressing it again
/// wrote `left` over `left`.
///
/// Note where its sibling above could not have caught this: that test declines
/// an invitation into a sitting the host has already **ended**, which is the
/// one case where `m.state = 'invited'` was the only reason the banner
/// appeared, so answering removed it whatever the rest of the clause said.
/// Both ways out are asserted here against a room that is still open.
#[tokio::test]
async fn answering_a_live_sitting_takes_its_banner_away() {
    let db = testdb().await;
    let (me, them, _) = patched_pair(&db).await;

    let spool = db.start_spool(them, None, &[me], &[]).await.unwrap();
    db.set_spool_membership(&spool, me, true).await.unwrap();
    assert!(db.active_spool(me).await.unwrap().is_some(), "in the room, so the banner is right");

    assert_eq!(db.set_spool_membership(&spool, me, false).await.unwrap(), Some(("left".into(), 0)));
    assert!(db.active_spool(me).await.unwrap().is_none(), "went home, and the room is still open");

    // The host is still in it, and leaving is one person's decision.
    assert!(db.active_spool(them).await.unwrap().is_some());

    // And the same for somebody who never joined: declining an invitation into
    // a room that is still open is an answer, so it dismisses it too.
    let third = db.create_user("noor", None, "pw", "user").await.unwrap();
    let uuid = db.request_patch(third, them).await.unwrap();
    db.settle_patch(&uuid, them, true).await.unwrap();
    db.add_spool_members(&spool, them, &[third], None).await.unwrap();
    assert!(db.active_spool(third).await.unwrap().is_some(), "invited");
    assert_eq!(
        db.set_spool_membership(&spool, third, false).await.unwrap(),
        Some(("declined".into(), 0))
    );
    assert!(db.active_spool(third).await.unwrap().is_none());
}

/// **A sitting hands over every play, whatever chain it ran through.**
///
/// Until v0.131 it did not: a capture was treated as publishing, so a play
/// through an unshared chain, or through none, reached nobody. On the
/// household instance that was a whole evening (2026-11-08: a spool started,
/// thirty-three Navidrome-plugin plays, nothing in anybody's inbox). Ashwin
/// reversed it on 2026-11-11 — starting or joining a sitting is the consent.
/// The chain switch still decides the Reel; see
/// `a_private_chain_still_stays_off_the_reel_during_a_sitting`.
#[tokio::test]
async fn a_sitting_hands_over_every_play_whatever_chain_it_ran_through() {
    let db = testdb().await;
    let (me, them, shared) = patched_pair(&db).await;
    let private = sqlx::query_scalar::<_, i64>(
            "INSERT INTO signal_chains (user_id, name, created_at) VALUES (?, 'Bedroom', ?) RETURNING id",
        )
        .bind(them)
        .bind(Database::now_secs())
        .fetch_all(&db.pool)
        .await
        .unwrap()[0];

    let spool = db.start_spool(them, None, &[me], &[]).await.unwrap();
    db.set_spool_membership(&spool, me, true).await.unwrap();

    listen(&db, them, Some(private), "Private", "Talk Talk", 1_760_000_100).await;
    listen(&db, them, None, "Chainless", "Talk Talk", 1_760_000_200).await;
    listen(&db, them, Some(shared), "Shared", "Talk Talk", 1_760_000_300).await;

    let titles: Vec<String> =
        db.spool_captures(me).await.unwrap().into_iter().map(|c| c.title).collect();
    assert_eq!(
        titles,
        ["Shared", "Chainless", "Private"],
        "the private chain's play and the chainless one are offered like any other"
    );
    // Offered, not delivered: nothing is in the history until it is accepted.
    assert_eq!(db.total_plays(me).await.unwrap(), 0);
}

/// What a sitting hands over, it hands to the room — not to the Reel.
///
/// The switch that a sitting no longer consults is still the only thing that
/// puts a listen in front of somebody who was *not* invited into a room.
#[tokio::test]
async fn a_private_chain_still_stays_off_the_reel_during_a_sitting() {
    let db = testdb().await;
    let (me, them, shared) = patched_pair(&db).await;
    let private = sqlx::query_scalar::<_, i64>(
        "INSERT INTO signal_chains (user_id, name, created_at) VALUES (?, 'Bedroom', ?) RETURNING id",
    )
    .bind(them)
    .bind(Database::now_secs())
    .fetch_all(&db.pool)
    .await
    .unwrap()[0];
    let spool = db.start_spool(them, None, &[me], &[]).await.unwrap();
    db.set_spool_membership(&spool, me, true).await.unwrap();
    let now = Database::now_secs();
    listen(&db, them, Some(private), "Private", "Talk Talk", (now - 200) as u64).await;
    listen(&db, them, Some(shared), "Shared", "Talk Talk", (now - 100) as u64).await;

    assert_eq!(db.spool_captures(me).await.unwrap().len(), 2, "the room gets both");
    let reel: Vec<String> =
        db.reel(me, 50, None, None, None).await.unwrap().into_iter().map(|l| l.title).collect();
    assert_eq!(reel, ["Shared"], "and the Reel still shows only the shared chain's");
}

/// One running sitting per host, enforced by the index rather than by a
/// check somebody could race.
#[tokio::test]
async fn a_deck_hosts_one_sitting_at_a_time() {
    let db = testdb().await;
    let (me, them, _) = patched_pair(&db).await;

    let first = db.start_spool(them, Some("One"), &[me], &[]).await.unwrap();
    assert!(db.start_spool(them, Some("Two"), &[me], &[]).await.is_err(), "two rooms at once");

    assert!(db.end_spool(&first, me).await.unwrap() == false, "only the host may end it");
    assert!(db.end_spool(&first, them).await.unwrap());
    assert!(db.active_spool(them).await.unwrap().is_none());

    // And now a second one is fine.
    assert!(db.start_spool(them, Some("Two"), &[me], &[]).await.is_ok());
}

/// **Promotion is a relabelling, and this is how you know.**
///
/// Every piece of gear's hours are compared either side. If the other
/// variants were not re-expressed against the new base, the 2M Red's hours
/// would move to the Microlinear — a stylus that was never in the headshell
/// for those listens — and nothing would error.
#[tokio::test]
async fn promoting_a_variant_moves_no_hours() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();

    // Four boxes: a source, two cartridges, two sets of speakers.
    let mut gear = std::collections::HashMap::new();
    for (name, kind) in [
        ("Node", "streamer"),
        ("2M Red", "cartridge"),
        ("Microlinear", "cartridge"),
        ("LS50", "speakers"),
        ("Harbeth", "speakers"),
    ] {
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO equipment (user_id, name, type) VALUES (?, ?, ?) RETURNING id",
        )
        .bind(uid)
        .bind(name)
        .bind(kind)
        .fetch_all(&db.pool)
        .await
        .unwrap()[0];
        gear.insert(name, id);
    }
    let g = |n: &str| *gear.get(n).unwrap();

    let comp = |name: &str, id: i64| ChainComponent {
        component_type: ComponentType::Transducer,
        name: name.into(),
        detail: None,
        since: None,
        equipment_id: Some(id),
        options: None,
        slot_name: None,
    };

    let chain_id = db
        .create_chain(&SignalChain {
            id: None,
            user_id: uid,
            name: "Vinyl".into(),
            description: None,
            components: vec![
                comp("Node", g("Node")),
                comp("2M Red", g("2M Red")),
                comp("LS50", g("LS50")),
            ],
            listening_context: ListeningContext::Unknown,
            icon: None,
            is_active: true,
            shared: false,
            total_hours: 0.0,
            created_at: 0,
        })
        .await
        .unwrap();

    let micro = db
        .create_variant(
            uid,
            chain_id,
            "Microlinear",
            &[VariantOverride {
                position: 1,
                equipment_id: Some(g("Microlinear")),
                name: Some("Microlinear".into()),
            }],
        )
        .await
        .unwrap();
    let harbeth = db
        .create_variant(
            uid,
            chain_id,
            "Harbeths",
            &[VariantOverride {
                position: 2,
                equipment_id: Some(g("Harbeth")),
                name: Some("Harbeth".into()),
            }],
        )
        .await
        .unwrap();

    // An hour on each of the three setups.
    for (i, variant) in [None, Some(micro), Some(harbeth)].into_iter().enumerate() {
        let mut p = play(&format!("t{i}"), "Burial", 1_760_000_000 + i as u64 * 10_000);
        p.duration = Some(3600);
        db.save_scrobble(
            uid,
            &p,
            None,
            None,
            Some(chain_id),
            variant,
            None,
            None,
            None,
            ListenDisposition::LIVE,
        )
        .await
        .unwrap();
    }

    let before = db.equipment_seconds(uid).await.unwrap().0;
    assert_eq!(before.get(&g("2M Red")), Some(&7200), "base + Harbeths ran the 2M Red");
    assert_eq!(before.get(&g("Microlinear")), Some(&3600));
    assert_eq!(before.get(&g("LS50")), Some(&7200));
    assert_eq!(before.get(&g("Harbeth")), Some(&3600));
    assert_eq!(before.get(&g("Node")), Some(&10800), "every setup ran the Node");

    db.promote_variant(uid, micro, Some("2M Red days")).await.unwrap();

    let after = db.equipment_seconds(uid).await.unwrap().0;
    assert_eq!(after, before, "promotion must not move a single second");

    // And the chain really did change.
    let chain =
        db.get_chains(uid).await.unwrap().into_iter().find(|c| c.id == Some(chain_id)).unwrap();
    assert_eq!(
        chain.components.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
        ["Node", "Microlinear", "LS50"]
    );

    // The promoted variant is gone — it is the chain now — and the old base
    // is a variant that restores it.
    let variants = db.list_variants(uid).await.unwrap();
    assert!(!variants.iter().any(|v| v.id == micro), "the promoted setup is the chain");
    let old = variants.iter().find(|v| v.name == "2M Red days").expect("the old base");
    assert_eq!(old.overrides.len(), 1);
    assert_eq!(old.overrides[0].position, 1);
    assert_eq!(old.overrides[0].equipment_id, Some(g("2M Red")));

    // **The other variant had to grow an override**, or it would have
    // silently inherited the Microlinear.
    let h = variants.iter().find(|v| v.id == harbeth).expect("the Harbeths");
    assert!(
        h.overrides.iter().any(|o| o.position == 1 && o.equipment_id == Some(g("2M Red"))),
        "the Harbeths setup must now pin the cartridge it was relying on the base for"
    );
}

/// The listens move with it: what was on the chain is now on the old-base
/// variant, and what was on the promoted variant is now on the chain.
#[tokio::test]
async fn promoting_repoints_the_listens_both_ways() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    let chain_id = db
        .create_chain(&SignalChain {
            id: None,
            user_id: uid,
            name: "Desk".into(),
            description: None,
            components: vec![ChainComponent {
                component_type: ComponentType::Transducer,
                name: "HD 650".into(),
                detail: None,
                since: None,
                equipment_id: None,
                options: None,
                slot_name: None,
            }],
            listening_context: ListeningContext::Unknown,
            icon: None,
            is_active: true,
            shared: false,
            total_hours: 0.0,
            created_at: 0,
        })
        .await
        .unwrap();
    let v = db
        .create_variant(
            uid,
            chain_id,
            "Hexa",
            &[VariantOverride { position: 0, equipment_id: None, name: Some("Hexa".into()) }],
        )
        .await
        .unwrap();

    for (i, variant) in [None, Some(v)].into_iter().enumerate() {
        let p = play(&format!("t{i}"), "Burial", 1_760_000_000 + i as u64 * 10_000);
        db.save_scrobble(
            uid,
            &p,
            None,
            None,
            Some(chain_id),
            variant,
            None,
            None,
            None,
            ListenDisposition::LIVE,
        )
        .await
        .unwrap();
    }

    let old_id = db.promote_variant(uid, v, Some("HD 650")).await.unwrap();

    let rows: Vec<(String, Option<i64>)> = sqlx::query_as(
        "SELECT title, chain_variant_id FROM scrobbles WHERE user_id = ? ORDER BY title",
    )
    .bind(uid)
    .fetch_all(&db.pool)
    .await
    .unwrap();
    assert_eq!(rows[0].1, Some(old_id), "the listen that was on the chain is on the old base");
    assert_eq!(rows[1].1, None, "and the one on the promoted setup is now on the chain");

    // Unnamed, the old wiring takes a free name: the second promotion of a
    // chain used to fail on the first one's "Previous wiring".
    let first = db.promote_variant(uid, old_id, None).await.unwrap();
    let second = db.promote_variant(uid, first, None).await.unwrap();
    let names: Vec<(i64, String)> =
        db.list_variants(uid).await.unwrap().into_iter().map(|v| (v.id, v.name)).collect();
    assert_eq!(names, vec![(second, "Previous wiring 2".to_string())]);
    let third = db
        .create_variant(
            uid,
            chain_id,
            "Aria",
            &[VariantOverride { position: 0, equipment_id: None, name: Some("Aria".into()) }],
        )
        .await
        .unwrap();
    let fourth = db.promote_variant(uid, third, None).await.unwrap();
    let kept = db.list_variants(uid).await.unwrap();
    assert!(kept.iter().any(|v| v.id == fourth && v.name == "Previous wiring"));
}

/// Retagging a listen's chain must rewrite its variant, or the listen keeps
/// a setup belonging to a chain it is no longer on — components that were
/// never fitted together. `equipment_seconds` ignores such a pairing, so
/// the hours stay right and only the displayed setup is wrong, which is the
/// kind of wrongness nobody notices.
#[tokio::test]
async fn retagging_a_listen_s_chain_does_not_leave_a_stale_setup() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();

    let mk = |name: &str| SignalChain {
        id: None,
        user_id: uid,
        name: name.into(),
        description: None,
        components: vec![ChainComponent {
            component_type: ComponentType::Transducer,
            name: "Cans".into(),
            detail: None,
            since: None,
            equipment_id: None,
            options: None,
            slot_name: None,
        }],
        listening_context: ListeningContext::Unknown,
        icon: None,
        is_active: true,
        shared: false,
        total_hours: 0.0,
        created_at: 0,
    };
    let a = db.create_chain(&mk("A")).await.unwrap();
    let b = db.create_chain(&mk("B")).await.unwrap();
    let va = db
        .create_variant(
            uid,
            a,
            "A's setup",
            &[VariantOverride { position: 0, equipment_id: None, name: Some("Other".into()) }],
        )
        .await
        .unwrap();

    let p = play("t", "Burial", 1_760_000_000);
    db.save_scrobble(
        uid,
        &p,
        None,
        None,
        Some(a),
        Some(va),
        None,
        None,
        None,
        ListenDisposition::LIVE,
    )
    .await
    .unwrap();
    let id: i64 = sqlx::query_scalar("SELECT id FROM scrobbles WHERE user_id = ?")
        .bind(uid)
        .fetch_one(&db.pool)
        .await
        .unwrap();

    // Move it to chain B, naming no setup.
    db.update_scrobble(uid, id, None, None, None, None, None, Some(b), None, None, None, None)
        .await
        .unwrap();
    let variant: Option<i64> =
        sqlx::query_scalar("SELECT chain_variant_id FROM scrobbles WHERE id = ?")
            .bind(id)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(variant, None, "A's setup must not survive a move to chain B");

    // The bulk path has to do the same.
    db.bulk_set_scrobble_chain(uid, &[id], Some(a), Some(va)).await.unwrap();
    db.bulk_set_scrobble_chain(uid, &[id], Some(b), None).await.unwrap();
    let variant: Option<i64> =
        sqlx::query_scalar("SELECT chain_variant_id FROM scrobbles WHERE id = ?")
            .bind(id)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(variant, None, "and neither may it survive a bulk retag");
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
        sqlx::query(
            "INSERT INTO scrobbles
                   (user_id, title, artist, album, duration, language, skipped,
                    timestamp, source_id, source_name, status)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 'test', 'imported')",
        )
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
        sqlx::query_as(&old_sql).bind(50i64).fetch_all(&db.pool).await.unwrap();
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
            sqlx::query_as(&format!("EXPLAIN QUERY PLAN {sql}"))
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
            sqlx::query_as(&format!("EXPLAIN QUERY PLAN {sql}"))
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

/// The overlap has to keep *working*, not just be fast — the rewrite folds
/// two grouped scans in Rust instead of asking SQLite, and a fold that
/// silently matches nothing would look exactly like "you have nothing in
/// common".
#[tokio::test]
async fn the_overlap_still_finds_what_you_both_play() {
    let db = testdb().await;
    let (me, them, chain) = patched_pair(&db).await;

    listen(&db, them, Some(chain), "Teardrop", "Massive Attack", 1_760_000_100).await;
    listen(&db, them, Some(chain), "Hallogallo", "Neu!", 1_760_000_200).await;
    // Mine, spelled differently — the fold is the point.
    listen(&db, me, None, "Risingson", "  massive attack ", 1_760_000_300).await;

    let artists = db.patch_artists(me, 50, None).await.unwrap();
    let ma = artists.iter().find(|a| a.name == "Massive Attack").expect("massive attack");
    assert_eq!(ma.mine, 1, "case and spacing must not stop the overlap being found");
    assert_eq!(artists.iter().find(|a| a.name == "Neu!").unwrap().mine, 0);

    let deck = db.deck_view(me, "kim").await.unwrap().expect("deck");
    assert_eq!(deck.both_play, ["Massive Attack"]);

    let decks = db.discover_decks(me).await.unwrap();
    let kim = decks.iter().find(|d| d.username == "kim").expect("kim");
    assert_eq!(kim.overlap, "Massive Attack");
    assert!(!decks.iter().any(|d| d.user_id == me), "you are not a deck to discover");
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
            sqlx::query(ddl).execute(&pool).await.unwrap();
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
            sqlx::query(ddl).execute(&pool).await.unwrap();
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

/// A pin is one note per line, edited in place — and it does not collide
/// with a pin on a *different* line of the same track, or with the same
/// line of a different track.
///
/// The prefix match in `pins_for_track` is the part worth pinning: keying
/// on the track without the trailing separator would let "Archangel" match
/// "Archangel (Live)", which is a different recording with different words.
#[tokio::test]
async fn a_pin_is_one_note_per_line_and_does_not_bleed_between_tracks() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();

    let twelve = NoteTarget::line("Burial", "Archangel", 12).unwrap();
    db.upsert_note(uid, &twelve, "first thought", "private").await.unwrap();
    db.upsert_note(uid, &twelve, "second thought", "private").await.unwrap();

    let pins = db.pins_for_track(uid, "Burial", "Archangel").await.unwrap();
    assert_eq!(pins.len(), 1, "the second write edits the first, as every other target does");
    assert_eq!(pins[0].body_md, "second thought");
    assert_eq!(
        db.note_revisions(uid, pins[0].id).await.unwrap().len(),
        1,
        "and what it said before is kept"
    );

    // A second line of the same track is a second pin.
    db.upsert_note(uid, &NoteTarget::line("Burial", "Archangel", 24).unwrap(), "later", "private")
        .await
        .unwrap();
    assert_eq!(db.pins_for_track(uid, "Burial", "Archangel").await.unwrap().len(), 2);

    // The same line number on a track whose title merely *starts* the same
    // is not this track's pin.
    db.upsert_note(
        uid,
        &NoteTarget::line("Burial", "Archangel (Live)", 12).unwrap(),
        "the live one",
        "private",
    )
    .await
    .unwrap();
    let pins = db.pins_for_track(uid, "Burial", "Archangel").await.unwrap();
    assert_eq!(pins.len(), 2, "a prefix of a title is a different track");

    // And nothing malformed reaches the table at all.
    assert!(NoteTarget::line("Burial", "Archangel", 0).is_none(), "line zero is not a line");
    assert!(NoteTarget::line("", "Archangel", 3).is_none());
    assert!(NoteTarget::line("Burial", "   ", 3).is_none());
}

/// A pin rolls up under the record it is on, and under nothing else.
///
/// The footnote form is the design's third rendering, and the thing worth
/// pinning is its **scope**: a record's note gathers the pins on tracks of
/// that record, and a pin on some other record must not appear under it.
/// Getting that wrong is not a visual bug — it puts a footnote about one
/// evening's listening under an unrelated piece of writing.
#[tokio::test]
async fn a_pin_rolls_up_under_its_own_record_and_no_other() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();

    // Two records, each with a track that has been played — the tracklist a
    // note's footnotes are gathered from is the *listening*, not a provider.
    for (title, album, ts) in [
        ("Archangel", "Untrue", 1_700_000_100),
        ("Shell of Light", "Untrue", 1_700_000_200),
        ("Ghost Hardware", "Burial", 1_700_000_300),
    ] {
        let mut p = play(title, "Burial", ts);
        p.album = Some(album.into());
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

    for (title, n) in [("Archangel", 12), ("Shell of Light", 4), ("Ghost Hardware", 7)] {
        let t = NoteTarget::line("Burial", title, n).unwrap();
        db.upsert_note(uid, &t, &format!("about {title} line {n}"), "private").await.unwrap();
    }

    // Everything is in the one place the roll-up reads from...
    let all = db.line_notes(uid, 500).await.unwrap();
    assert_eq!(all.len(), 3);

    // ...and the scope is what narrows it. Folded here the way the handler
    // folds it, which is the half that decides where a footnote lands.
    let untrue: Vec<String> = db
        .album_track_list(uid, "Burial", "Untrue")
        .await
        .unwrap()
        .into_iter()
        .map(|(t, ..)| t.trim().to_lowercase())
        .collect();
    let under_untrue: Vec<&str> = all
        .iter()
        .filter(|n| {
            let label = n.line_label.as_deref().unwrap();
            let (_, title) = NoteTarget::line_names(label).unwrap();
            untrue.contains(&title.trim().to_lowercase())
        })
        .map(|n| n.body_md.as_str())
        .collect();

    assert_eq!(under_untrue.len(), 2, "both Untrue pins, and only those");
    assert!(under_untrue.iter().all(|b| !b.contains("Ghost Hardware")));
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
            sqlx::query(ddl).execute(&pool).await.unwrap();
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

/// Every path that writes a listen has to link its credits, and an import
/// is the one that does not go through `save_scrobble`.
///
/// This does not degrade gracefully. A listen with no row in
/// `scrobble_artists` is invisible to every artist page and every chart,
/// because those fan out over that table — and the startup backfill only
/// covers what was already stored, so an import run after the upgrade would
/// produce listens that appear nowhere at all.
#[tokio::test]
async fn an_imported_listen_is_credited_too() {
    let db = testdb().await;
    let uid = db.create_user("mira", None, "x", "user").await.unwrap();

    let mut p = play("Gymnopédie No. 1", "Erik Satie", 1_000);
    p.artists = Some(vec!["Erik Satie".into(), "Aldo Ciccolini".into()]);
    db.import_listen_flagged(uid, &p, false).await.unwrap();

    assert_eq!(db.artist_plays(uid, "Erik Satie").await.unwrap(), 1);
    assert_eq!(db.artist_plays(uid, "Aldo Ciccolini").await.unwrap(), 1);
    assert!(db.artist_summary(uid, "Aldo Ciccolini").await.unwrap().is_some());

    // And it reaches the chart, which is the readout that would silently
    // have been short a listen.
    let chart = db.chart(uid, "artists", None, 10, false).await.unwrap();
    assert!(chart.iter().any(|r| r.name == "Erik Satie"));
}

/// The credit has been collected in `artist_credit` since v0.17.0 and read
/// by almost nothing, so an existing history already holds the answer — the
/// join was all that was missing. A backfill that only worked for new
/// listens would read as broken for everybody except a new user.
#[tokio::test]
async fn the_backfill_credits_a_history_that_already_exists() {
    let db = testdb().await;
    let uid = db.create_user("lena", None, "x", "user").await.unwrap();

    let mut p = play("Clair de lune", "Claude Debussy", 1_000);
    p.artists = Some(vec!["Claude Debussy".into(), "Pascal Rogé".into()]);
    db.save_scrobble(uid, &p, None, None, None, None, None, None, None, ListenDisposition::LIVE)
        .await
        .unwrap();

    // Wind it back to the state a pre-v0.61 database is in: the credit
    // string is there, the join rows are not.
    sqlx::query("DELETE FROM scrobble_artists").execute(&db.pool).await.unwrap();
    assert_eq!(db.artist_plays(uid, "Pascal Rogé").await.unwrap(), 0);

    db.backfill_scrobble_artists().await.unwrap();

    assert_eq!(db.artist_plays(uid, "Pascal Rogé").await.unwrap(), 1);
    assert_eq!(db.artist_plays(uid, "Claude Debussy").await.unwrap(), 1);

    // Idempotent — it runs at startup, and a second pass must not double
    // anybody's listening.
    db.backfill_scrobble_artists().await.unwrap();
    assert_eq!(db.artist_plays(uid, "Pascal Rogé").await.unwrap(), 1);
}

#[tokio::test]
async fn a_period_is_the_third_thing_a_note_can_be_about() {
    let db = testdb().await;
    let uid = db.create_user("juno", None, "x", "user").await.unwrap();

    let august = NoteTarget::period("month", "2026-08").expect("a real month");
    let id = db.upsert_note(uid, &august, "the month of Untrue", "private").await.unwrap();

    let found = db.note_for_period(uid, "month:2026-08").await.unwrap().expect("stored");
    assert_eq!(found.id, id);
    assert_eq!(found.body_md, "the month of Untrue");
    assert!(found.entity_id.is_none() && found.scrobble_id.is_none());

    // One note per period per user: the second write edits the first.
    db.upsert_note(uid, &august, "the month of Untrue, mostly", "private").await.unwrap();
    assert_eq!(db.list_notes(uid).await.unwrap().len(), 1);
    assert_eq!(db.note_revisions(uid, id).await.unwrap().len(), 1, "the edit was archived");

    // The three units do not collide, even where their keys could be read
    // as one another.
    let year = NoteTarget::period("year", "2026").expect("a real year");
    db.upsert_note(uid, &year, "the year of it", "private").await.unwrap();
    let week = NoteTarget::period("week", "2026-W32").expect("a real week");
    db.upsert_note(uid, &week, "that week", "private").await.unwrap();
    assert_eq!(db.list_notes(uid).await.unwrap().len(), 3);

    // Its own key is searchable, which is what a note with no entity and no
    // listen has to be found by.
    let hits = db.search_notes(uid, "2026-W32", "", "updated").await.unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].period_key.as_deref(), Some("week:2026-W32"));

    // And the kind filter separates them from records and listens.
    assert_eq!(db.search_notes(uid, "", "period", "updated").await.unwrap().len(), 3);
    assert_eq!(db.search_notes(uid, "", "release", "updated").await.unwrap().len(), 0);

    // Shapes Reports does not produce are refused rather than stored.
    for (unit, key) in [
        ("month", "2026-13"), // no such month
        ("month", "2026-8"),  // unpadded
        ("week", "2026-W54"), // past the longest ISO year
        ("week", "2026-32"),  // missing the W
        ("year", "26"),       // not four digits
        ("decade", "2020"),   // not a unit Reports has
    ] {
        assert!(NoteTarget::period(unit, key).is_none(), "{unit} {key} should not be a period");
    }
}

#[tokio::test]
async fn a_record_and_one_playing_of_it_hold_separate_notes() {
    let db = testdb().await;
    let uid = db.create_user("bo", None, "x", "user").await.unwrap();
    db.save_scrobble(
        uid,
        &play("Xtal", "Aphex Twin", 1000),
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
    let listen = db
        .get_recent_scrobbles(uid, 1, 0, None, None, None, None, None, None)
        .await
        .unwrap()
        .remove(0);
    let e = db.upsert_entity("recording", "Xtal", "Aphex Twin", None).await.unwrap();

    db.upsert_note(uid, &NoteTarget::Entity(e), "about the record", "private").await.unwrap();
    db.upsert_note(uid, &NoteTarget::Listen(listen.id), "heard this on the train", "private")
        .await
        .unwrap();

    assert_eq!(db.list_notes(uid).await.unwrap().len(), 2);
    assert_eq!(db.note_for_entity(uid, e).await.unwrap().unwrap().body_md, "about the record");
    assert_eq!(
        db.note_for_scrobble(uid, listen.id).await.unwrap().unwrap().body_md,
        "heard this on the train"
    );

    // Deleting the listen takes its note with it — foreign keys are on, so
    // without that cleanup the delete would fail outright — and leaves the
    // note about the record alone.
    assert!(db.delete_scrobble(uid, listen.id).await.unwrap());
    assert_eq!(db.list_notes(uid).await.unwrap().len(), 1);
    assert!(db.note_for_entity(uid, e).await.unwrap().is_some());
}

/// A delete that fails part way leaves everything: the note and the credits go
/// first, and they went for good while the listen stayed.
#[tokio::test]
async fn a_delete_that_fails_keeps_the_listen_its_note_and_its_artists() {
    let db = testdb().await;
    let uid = db.create_user("kit", None, "x", "user").await.unwrap();
    save_live(&db, uid, &play("Xtal", "Aphex Twin", 1000)).await;
    let id: i64 = sqlx::query_scalar("SELECT id FROM scrobbles").fetch_one(&db.pool).await.unwrap();
    // Twice: the second version puts the first among the note's revisions.
    for body in ["heard this on the train", "heard this on the night train"] {
        db.upsert_note(uid, &NoteTarget::Listen(id), body, "private").await.unwrap();
    }
    let kept = || async {
        sqlx::query_as::<_, (i64, i64, i64, i64)>(
            "SELECT (SELECT COUNT(*) FROM scrobbles), (SELECT COUNT(*) FROM notes),
                    (SELECT COUNT(*) FROM note_revisions), (SELECT COUNT(*) FROM scrobble_artists)",
        )
        .fetch_one(&db.pool)
        .await
        .unwrap()
    };
    let before = kept().await;
    assert_eq!((before.0, before.1, before.3), (1, 1, 1));
    assert!(before.2 >= 1);

    sqlx::query(
        "CREATE TRIGGER refuse BEFORE DELETE ON scrobbles
         BEGIN SELECT RAISE(ABORT, 'database is locked'); END",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    assert!(db.delete_scrobble(uid, id).await.is_err());
    assert_eq!(kept().await, before, "deleting one listen");
    assert!(db.clear_scrobbles(uid).await.is_err());
    assert_eq!(kept().await, before, "deleting them all");

    sqlx::query("DROP TRIGGER refuse").execute(&db.pool).await.unwrap();
    assert!(db.delete_scrobble(uid, id).await.unwrap());
    assert_eq!(kept().await, (0, 0, 0, 0));
}

#[tokio::test]
async fn searching_notes_looks_at_the_body_and_the_subject_both() {
    let db = testdb().await;
    let uid = db.create_user("kit", None, "x", "user").await.unwrap();
    let other = db.create_user("nell", None, "x", "user").await.unwrap();

    let record = db.upsert_entity("release", "Untrue", "Burial", None).await.unwrap();
    let artist = db.upsert_entity("artist", "Aphex Twin", "", None).await.unwrap();
    db.upsert_note(uid, &NoteTarget::Entity(record), "the rain on this one", "private")
        .await
        .unwrap();
    db.upsert_note(
        uid,
        &NoteTarget::Entity(artist),
        "everything after Untrue owes this",
        "private",
    )
    .await
    .unwrap();
    // Someone else's note mentioning the same word must never come back.
    let theirs = db.upsert_entity("release", "Untrue", "Burial", None).await.unwrap();
    db.upsert_note(other, &NoteTarget::Entity(theirs), "not yours", "private").await.unwrap();

    // The subject matches for one, the body for the other — a search that
    // only did one of those would find half of what was asked for.
    let hits = db.search_notes(uid, "untrue", "", "updated").await.unwrap();
    assert_eq!(hits.len(), 2, "the record by name, the artist by its body");

    let by_body = db.search_notes(uid, "rain", "", "updated").await.unwrap();
    assert_eq!(by_body.len(), 1);
    assert_eq!(by_body[0].body_md, "the rain on this one");

    // ASCII case folding is what SQLite's LIKE gives, and it is the case
    // people actually type.
    assert_eq!(db.search_notes(uid, "BURIAL", "", "updated").await.unwrap().len(), 1);

    // The kind filter, and an unrecognised one meaning "no filter" rather
    // than "nothing" — a stale bookmark should not look like an empty
    // account.
    assert_eq!(db.search_notes(uid, "", "artist", "updated").await.unwrap().len(), 1);
    assert_eq!(db.search_notes(uid, "", "release", "updated").await.unwrap().len(), 1);
    assert_eq!(db.search_notes(uid, "", "listen", "updated").await.unwrap().len(), 0);
    assert_eq!(db.search_notes(uid, "", "nonsense", "updated").await.unwrap().len(), 2);

    // A wildcard typed into the box is a literal, not a pattern matching
    // everything.
    assert_eq!(db.search_notes(uid, "%", "", "updated").await.unwrap().len(), 0);
    assert_eq!(db.search_notes(uid, "_", "", "updated").await.unwrap().len(), 0);

    // Alphabetical sorts by subject, which is not the same order as by edit.
    let titled = db.search_notes(uid, "", "", "title").await.unwrap();
    assert_eq!(titled.len(), 2);
    assert_eq!(titled[0].entity_id, Some(artist), "Aphex Twin before Untrue");
}

#[tokio::test]
async fn notes_and_revisions_are_scoped_to_their_owner() {
    let db = testdb().await;
    let ann = db.create_user("ann2", None, "x", "user").await.unwrap();
    let bob = db.create_user("bob2", None, "x", "user").await.unwrap();
    let e = db.upsert_entity("artist", "Aphex Twin", "", None).await.unwrap();

    let id = db.upsert_note(ann, &NoteTarget::Entity(e), "mine", "public").await.unwrap();
    db.upsert_note(ann, &NoteTarget::Entity(e), "mine, edited", "public").await.unwrap();

    // Even a `public` note isn't served to anyone else yet — patches don't
    // exist, so every read path is still self-only.
    assert!(db.get_note(bob, id).await.unwrap().is_none());
    assert!(db.note_for_entity(bob, e).await.unwrap().is_none());
    assert!(db.note_revisions(bob, id).await.unwrap().is_empty());
    assert!(!db.delete_note(bob, id).await.unwrap());
    assert!(db.get_note(ann, id).await.unwrap().is_some());

    // Both users can annotate the same entity without colliding.
    let bobs = db.upsert_note(bob, &NoteTarget::Entity(e), "his", "private").await.unwrap();
    assert_ne!(id, bobs);
}

#[tokio::test]
async fn shortcodes_resolve_through_the_listening_history() {
    let db = testdb().await;
    let uid = db.create_user("cy", None, "x", "user").await.unwrap();

    let mut p = play("Ageispolis", "Aphex Twin", 1000);
    p.album = Some("SAW 85-92".into());
    p.track_number = Some(3);
    db.save_scrobble(uid, &p, None, None, None, None, None, None, None, ListenDisposition::LIVE)
        .await
        .unwrap();

    // A named track with nothing annotated yet still resolves, because the
    // user has actually played it.
    let (id, label) = db
        .resolve_reference(uid, "recording", "ageispolis", None, Some("Aphex Twin"), None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(label, "Ageispolis");

    // [[track:3]] means the third track of the record in context, and
    // renders with its real title rather than the number.
    let (pos_id, pos_label) = db
        .resolve_reference(uid, "recording", "3", Some(3), Some("Aphex Twin"), Some("SAW 85-92"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(pos_label, "Ageispolis");
    assert_eq!(pos_id, id);

    // A position with no album in scope, and a track nobody has heard,
    // resolve to nothing — which renders as plain text, not an error.
    assert!(db
        .resolve_reference(uid, "recording", "3", Some(3), None, None)
        .await
        .unwrap()
        .is_none());
    assert!(db
        .resolve_reference(uid, "recording", "Windowlicker", None, None, None)
        .await
        .unwrap()
        .is_none());

    // Another user's history is not a resolution source.
    let other = db.create_user("dee", None, "x", "user").await.unwrap();
    assert!(db
        .resolve_reference(other, "release", "SAW 85-92", None, None, None)
        .await
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn loves_toggle_and_stay_per_user() {
    let db = testdb().await;
    let ann = db.create_user("ann3", None, "x", "user").await.unwrap();
    let bob = db.create_user("bob3", None, "x", "user").await.unwrap();
    let e = db.upsert_entity("recording", "Xtal", "Aphex Twin", None).await.unwrap();

    db.set_love(ann, e, true).await.unwrap();
    // Loving twice is not two loves.
    db.set_love(ann, e, true).await.unwrap();
    assert!(db.is_loved(ann, e).await.unwrap());
    assert!(!db.is_loved(bob, e).await.unwrap());
    assert_eq!(db.list_loves(ann).await.unwrap().len(), 1);
    assert!(db.list_loves(bob).await.unwrap().is_empty());

    db.set_love(ann, e, false).await.unwrap();
    assert!(!db.is_loved(ann, e).await.unwrap());
}

/// A fidelity share is of the listens whose format is known, and the mix's
/// `Unknown` bucket is exactly the rest.
///
/// The bug this pins: `is_lossless` is nullable and an imported listen has
/// nothing in it — 97.4% of a real 21,390-listen export carries no format
/// at all — so dividing by every play scored "never knew" as "not
/// lossless". Someone who has only ever played FLAC read 2%. Nothing
/// errored; the number was just a measure of how much history they had
/// imported.
///
/// It asserts on the *readouts* and on the two agreeing, not on the SQL,
/// because the failure mode is a third fidelity query written later beside
/// these two — the same reason `a_skip_reaches_no_counting_readout` is
/// written the way it is.
#[tokio::test]
async fn a_fidelity_share_ignores_listens_of_unknown_format() {
    let db = testdb().await;
    let uid = db.create_user("fid", None, "pw", "user").await.unwrap();
    let now = Database::now_secs();

    let flac = AudioQuality {
        codec: Some("flac".into()),
        is_lossless: Some(true),
        format_type: Some("pcm".into()),
        ..Default::default()
    };
    let mp3 = AudioQuality {
        codec: Some("mp3".into()),
        is_lossless: Some(false),
        format_type: Some("pcm".into()),
        ..Default::default()
    };

    // Three listens Tapedeck saw the format of: two lossless, one not.
    // Separately titled and spaced an hour apart so `fuzzy_exists` reads
    // them as three plays rather than one play reported three times.
    for (i, q) in [(0i64, &flac), (1, &flac), (2, &mp3)] {
        let p = play(&format!("Known {i}"), "A", (now - 3600 * (i + 1)) as u64);
        db.save_scrobble(
            uid,
            &p,
            Some(q),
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
    // And ninety-seven with no format at all, which is roughly the ratio a
    // real imported history has.
    for i in 0..97i64 {
        let p = play(&format!("Imported {i}"), "A", (now - 400_000 - 3600 * i) as u64);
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

    let dash = serde_json::to_value(db.get_dashboard_stats(uid, chrono_tz::UTC, 1).await.unwrap())
        .unwrap();
    assert_eq!(dash["total"], 100);
    assert_eq!(dash["fidelity_known"], 3);
    // Two of the three known, not two of a hundred.
    assert_eq!(dash["lossless_pct"], 67);

    let ranged = serde_json::to_value(
        db.get_ranged_stats(uid, None, false, &Default::default()).await.unwrap(),
    )
    .unwrap();
    assert_eq!(ranged["totals"]["fidelity_known"], 3);
    assert_eq!(ranged["totals"]["lossless_pct"], 67);

    // The mix and the share must split the same rows the same way, or the
    // page contradicts itself: `Unknown` is defined as the complement of
    // the share's population, so everything else has to add up to it.
    let mix = ranged["fidelity"].as_array().unwrap();
    let named = |n: &str| {
        mix.iter().find(|r| r["name"] == n).map(|r| r["plays"].as_i64().unwrap()).unwrap_or(0)
    };
    assert_eq!(named("Unknown"), 97);
    assert_eq!(named("Lossless") + named("Lossy") + named("DSD"), 3);
}

/// A hand-set cover is for a *release*, and only a release.
///
/// An artist's picture lives on the `artists` row — shared by name, and
/// what the library proxy and the portrait backfill both address. If this
/// query could write an artist entity's `image_url` too, the same artist
/// would have two places to be pictured from and no rule about which wins,
/// and nothing would error to say so.
#[tokio::test]
async fn a_cover_override_is_release_only_and_clearable() {
    let db = testdb().await;
    let album = db.upsert_entity("release", "Untrue", "Burial", None).await.unwrap();
    let artist = db.upsert_entity("artist", "Burial", "", None).await.unwrap();

    assert!(db.entity_image(album).await.unwrap().is_none());

    assert!(db.set_entity_image(album, Some("https://example.test/untrue.jpg")).await.unwrap());
    assert_eq!(
        db.entity_image(album).await.unwrap().as_deref(),
        Some("https://example.test/untrue.jpg")
    );

    // Refused, and reported as refused rather than quietly doing nothing.
    assert!(!db.set_entity_image(artist, Some("https://example.test/nope.jpg")).await.unwrap());
    assert!(db.entity_image(artist).await.unwrap().is_none());

    // Clearing restores "no override", which is what puts the cover derived
    // from the listens back on the page.
    assert!(db.set_entity_image(album, None).await.unwrap());
    assert!(db.entity_image(album).await.unwrap().is_none());
}
/// Build a chain of `(name, equipment_id)` steps.
async fn chain_of(db: &Database, uid: i64, name: &str, steps: &[(&str, i64)]) -> i64 {
    db.create_chain(&SignalChain {
        id: None,
        user_id: uid,
        name: name.into(),
        description: None,
        components: steps
            .iter()
            .map(|(n, g)| ChainComponent {
                component_type: ComponentType::Transducer,
                name: (*n).into(),
                detail: None,
                since: None,
                equipment_id: Some(*g),
                options: None,
                slot_name: None,
            })
            .collect(),
        listening_context: ListeningContext::Active,
        icon: None,
        is_active: true,
        shared: false,
        total_hours: 0.0,
        created_at: 0,
    })
    .await
    .unwrap()
}

/// An hour of listening on a chain.
async fn hour_on(db: &Database, uid: i64, chain: i64, ts: u64) {
    let mut p = play(&format!("t{ts}"), "x", ts);
    p.duration = Some(3600);
    db.save_scrobble(
        uid,
        &p,
        None,
        None,
        Some(chain),
        None,
        None,
        None,
        None,
        ListenDisposition::LIVE,
    )
    .await
    .unwrap();
}

/// The reported bug: a subwoofer bought on Tuesday reporting a year of use.
///
/// Chain hours are derived from the listens, which is right — assigning a chain
/// to an old listen really does mean it ran through that chain. What it cannot
/// mean is that every *box* the chain names today was in the path back then,
/// and without a date the two are the same statement.
///
/// Asserted on the **readout** rather than on the stamp, because a `since`
/// written into the blob and ignored by the sum is the same screen as no
/// `since` at all.
#[tokio::test]
async fn gear_added_to_an_old_chain_is_not_credited_with_the_chain_s_past() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();

    let pc = db
        .upsert_equipment(uid, "Dell Precision", "computer", None, None, 0.0, None)
        .await
        .unwrap();
    let dac = db.upsert_equipment(uid, "Mimir", "dac", None, None, 0.0, None).await.unwrap();
    let mon = db.upsert_equipment(uid, "MR4", "speakers", None, None, 0.0, None).await.unwrap();
    let sub =
        db.upsert_equipment(uid, "Eris Sub 8BT", "subwoofer", None, None, 0.0, None).await.unwrap();

    let desk = chain_of(
        &db,
        uid,
        "Casual Desktop",
        &[("Dell Precision", pc), ("Mimir", dac), ("MR4", mon)],
    )
    .await;

    // Two hours long before anybody owned a subwoofer.
    let old = Database::now_secs() as i64 - 400 * 86_400;
    hour_on(&db, uid, desk, old as u64).await;
    hour_on(&db, uid, desk, old as u64 + 3_600).await;

    // It goes in the middle, which is the half a position comparison gets
    // wrong: the monitors move down a slot without changing.
    let step = |name: &str, gear: i64, since: Option<i64>| ChainComponent {
        component_type: ComponentType::Transducer,
        name: name.into(),
        detail: None,
        since,
        equipment_id: Some(gear),
        options: None,
        slot_name: None,
    };
    let with_sub = vec![
        step("Dell Precision", pc, None),
        step("Mimir", dac, None),
        step("Eris Sub 8BT", sub, None),
        step("MR4", mon, None),
    ];
    assert!(db
        .update_chain(uid, desk, "Casual Desktop", None, &with_sub, "active", None)
        .await
        .unwrap());

    let (secs, _) = db.equipment_seconds(uid).await.unwrap();
    assert_eq!(secs.get(&sub), None, "the subwoofer was not in the path for any of it");
    assert_eq!(secs.get(&pc), Some(&7_200), "the computer was there throughout");
    assert_eq!(secs.get(&dac), Some(&7_200));
    assert_eq!(secs.get(&mon), Some(&7_200), "and so were the monitors, one slot down");

    // An hour since, and the subwoofer has it.
    hour_on(&db, uid, desk, Database::now_secs() as u64 + 60).await;
    let (secs, _) = db.equipment_seconds(uid).await.unwrap();
    assert_eq!(secs.get(&sub), Some(&3_600), "everything played since it arrived");
    assert_eq!(secs.get(&mon), Some(&10_800), "the monitors keep all three hours");

    // The stamp is "when this was saved", which is usually a few days after the
    // box actually arrived — so it is correctable, and a correction has to
    // survive the next unrelated edit or it is not a correction.
    let stored = db.get_chains(uid).await.unwrap();
    let mut comps = stored.iter().find(|c| c.id == Some(desk)).unwrap().components.clone();
    let i = comps.iter().position(|c| c.equipment_id == Some(sub)).unwrap();
    assert!(comps[i].since.is_some(), "adding gear dates it");
    comps[i].since = Some(old - 86_400);
    assert!(db.update_chain(uid, desk, "Desk", None, &comps, "active", None).await.unwrap());

    let (secs, _) = db.equipment_seconds(uid).await.unwrap();
    assert_eq!(secs.get(&sub), Some(&10_800), "backdated on purpose, so it has the lot");

    // And clearing it means "it was always here" rather than being re-stamped
    // as new — the chain names it already, so nothing about it is arriving.
    comps[i].since = None;
    assert!(db.update_chain(uid, desk, "Desk", None, &comps, "active", None).await.unwrap());
    let stored = db.get_chains(uid).await.unwrap();
    let c = stored.iter().find(|c| c.id == Some(desk)).unwrap();
    assert!(
        c.components.iter().find(|c| c.equipment_id == Some(sub)).unwrap().since.is_none(),
        "a cleared date stays cleared"
    );
}

/// The complaint this exists for: two chains differing by one box, each
/// holding real hours, with no way to add them up.
///
/// After the fold there is **one** chain with a variant, the listening is
/// all on it, and — the part that matters — the gear hours resolve against
/// what was actually fitted. The shared phone gets both hours; each pair of
/// IEMs gets only its own.
#[tokio::test]
async fn folding_a_near_duplicate_chain_adds_its_hours_up() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();

    let phone = db.upsert_equipment(uid, "Xperia", "dap", None, None, 0.0, None).await.unwrap();
    let hd569 =
        db.upsert_equipment(uid, "HD 569", "headphones", None, None, 0.0, None).await.unwrap();
    let hexa = db.upsert_equipment(uid, "Hexa", "iem", None, None, 0.0, None).await.unwrap();

    let commute =
        chain_of(&db, uid, "Commute Phone", &[("Xperia", phone), ("HD 569", hd569)]).await;
    let summer = chain_of(&db, uid, "Summer Commute", &[("Xperia", phone), ("Hexa", hexa)]).await;

    hour_on(&db, uid, commute, 1_000).await;
    hour_on(&db, uid, commute, 2_000).await;
    hour_on(&db, uid, summer, 3_000).await;

    // Before: two rows, and the phone's hours split across them with no
    // way to see that it is one phone.
    let (secs, _) = db.equipment_seconds(uid).await.unwrap();
    assert_eq!(secs.get(&phone), Some(&10_800), "3h through the phone either way");
    assert_eq!(secs.get(&hd569), Some(&7_200));
    assert_eq!(secs.get(&hexa), Some(&3_600));
    assert_eq!(db.get_chains(uid).await.unwrap().len(), 2);

    let out = db
        .fold_chain_into_variant(uid, summer, commute, FoldTarget::New("Hexa"))
        .await
        .unwrap()
        .expect("the fold is allowed");

    assert!(out.variant_created);
    assert_eq!(out.listens, 1, "the duplicate's listening moved");

    // One chain now, and it carries the whole three hours.
    let chains = db.get_chains(uid).await.unwrap();
    assert_eq!(chains.len(), 1, "the near-duplicate is gone");
    assert_eq!(chains[0].id, Some(commute));
    assert!(
        (chains[0].total_hours - 3.0).abs() < 1e-6,
        "hours added up: {:?}",
        chains[0].total_hours
    );

    // And the gear still reads correctly: the swap really was a swap, so
    // the HD 569 accrues nothing while the Hexa is in.
    let (secs, _) = db.equipment_seconds(uid).await.unwrap();
    assert_eq!(secs.get(&phone), Some(&10_800), "the phone was in the path throughout");
    assert_eq!(secs.get(&hd569), Some(&7_200), "no wear while the other IEMs were in");
    assert_eq!(secs.get(&hexa), Some(&3_600));

    // The variant carries its own share, which is what makes the two
    // readable side by side instead of as two unrelated chains.
    let variants = db.list_variants(uid).await.unwrap();
    assert_eq!(variants.len(), 1);
    assert_eq!(variants[0].name, "Hexa");
    assert!((variants[0].total_hours - 1.0).abs() < 1e-6);
}

/// Folding onto a variant the user built themselves is the case they are
/// actually in — the variant already exists beside the chain it duplicates.
///
/// Also pins the two refusals that keep a fold from crediting gear that was
/// never fitted: a variant belonging to some other chain, and folding a
/// chain into itself.
#[tokio::test]
async fn a_fold_lands_on_an_existing_variant_and_refuses_a_foreign_one() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    let phone = db.upsert_equipment(uid, "Xperia", "dap", None, None, 0.0, None).await.unwrap();
    let hd569 =
        db.upsert_equipment(uid, "HD 569", "headphones", None, None, 0.0, None).await.unwrap();
    let hexa = db.upsert_equipment(uid, "Hexa", "iem", None, None, 0.0, None).await.unwrap();

    let commute =
        chain_of(&db, uid, "Commute Phone", &[("Xperia", phone), ("HD 569", hd569)]).await;
    let summer = chain_of(&db, uid, "Summer Commute", &[("Xperia", phone), ("Hexa", hexa)]).await;
    let desk = chain_of(&db, uid, "Desk", &[("Xperia", phone)]).await;

    // The variant they already built on the chain they mean to keep.
    let v = db
        .create_variant(
            uid,
            commute,
            "Summer",
            &[VariantOverride { position: 1, equipment_id: Some(hexa), name: Some("Hexa".into()) }],
        )
        .await
        .unwrap();
    // A variant of a *different* chain, to be refused.
    let foreign = db.create_variant(uid, desk, "Elsewhere", &[]).await.unwrap();

    hour_on(&db, uid, summer, 1_000).await;

    assert!(db
        .fold_chain_into_variant(uid, summer, commute, FoldTarget::Existing(foreign))
        .await
        .unwrap()
        .is_err());
    assert!(
        db.fold_chain_into_variant(uid, summer, summer, FoldTarget::New("x"))
            .await
            .unwrap()
            .is_err(),
        "a chain cannot be folded into itself"
    );
    // Neither refusal moved anything.
    assert_eq!(db.get_chains(uid).await.unwrap().len(), 3);

    let out = db
        .fold_chain_into_variant(uid, summer, commute, FoldTarget::Existing(v))
        .await
        .unwrap()
        .expect("their own variant of the target chain");
    assert!(!out.variant_created, "it reused the variant they built");
    assert_eq!(out.variant_id, v);
    assert_eq!(out.listens, 1);

    // The hour landed on the Hexa, via the variant they wired.
    let (secs, _) = db.equipment_seconds(uid).await.unwrap();
    assert_eq!(secs.get(&hexa), Some(&3_600));
    assert_eq!(secs.get(&hd569), None, "the base transducer was not fitted");
}

/// A chain carrying variants of its own cannot be the side that folds:
/// their `position`s index into components that folding replaces, so
/// re-deriving them would be a guess about which box was fitted.
///
/// Refused rather than guessed — and `near_duplicate_chains` says so up
/// front, so the choice is never offered in the first place.
#[tokio::test]
async fn a_chain_with_its_own_variants_is_refused_and_flagged_before_it_is_offered() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    let phone = db.upsert_equipment(uid, "Xperia", "dap", None, None, 0.0, None).await.unwrap();
    let hd569 =
        db.upsert_equipment(uid, "HD 569", "headphones", None, None, 0.0, None).await.unwrap();
    let hexa = db.upsert_equipment(uid, "Hexa", "iem", None, None, 0.0, None).await.unwrap();

    let commute =
        chain_of(&db, uid, "Commute Phone", &[("Xperia", phone), ("HD 569", hd569)]).await;
    let summer = chain_of(&db, uid, "Summer Commute", &[("Xperia", phone), ("Hexa", hexa)]).await;

    // The *smaller* chain is the one carrying a variant, so the suggestion
    // would otherwise pick it as the side to fold.
    db.create_variant(uid, summer, "Its own", &[]).await.unwrap();
    hour_on(&db, uid, commute, 1_000).await;

    let err = db
        .fold_chain_into_variant(uid, summer, commute, FoldTarget::New("Hexa"))
        .await
        .unwrap()
        .expect_err("refused");
    assert!(err.contains("variant"), "the message says why: {err}");
    assert_eq!(db.get_chains(uid).await.unwrap().len(), 2, "nothing moved");

    let s = db.near_duplicate_chains(uid).await.unwrap();
    assert_eq!(s.len(), 1);
    assert_eq!(s[0].distance, 1, "one box differs");
    assert_eq!(s[0].base_chain_id, commute, "the bigger history is the base");
    assert_eq!(s[0].fold_chain_id, summer);
    assert!(s[0].fold_blocked_by_variants, "flagged before it is offered");
}

/// The state that prompted all of this: the variant is built, and the old
/// chain is still sitting in the list beside it. The suggestion has to
/// *recognise* that variant rather than offer to create a second one
/// wired identically.
#[tokio::test]
async fn a_variant_that_already_wires_it_that_way_is_recognised() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    let phone = db.upsert_equipment(uid, "Xperia", "dap", None, None, 0.0, None).await.unwrap();
    let hd569 =
        db.upsert_equipment(uid, "HD 569", "headphones", None, None, 0.0, None).await.unwrap();
    let hexa = db.upsert_equipment(uid, "Hexa", "iem", None, None, 0.0, None).await.unwrap();

    let commute =
        chain_of(&db, uid, "Commute Phone", &[("Xperia", phone), ("HD 569", hd569)]).await;
    let summer = chain_of(&db, uid, "Summer Commute", &[("Xperia", phone), ("Hexa", hexa)]).await;
    hour_on(&db, uid, commute, 1_000).await;

    // No variant yet: nothing to recognise.
    let s = db.near_duplicate_chains(uid).await.unwrap();
    assert!(s[0].matching_variant.is_none());
    assert_eq!(s[0].overrides.len(), 1, "what it would become");

    let v = db
        .create_variant(
            uid,
            commute,
            "Summer",
            &[VariantOverride { position: 1, equipment_id: Some(hexa), name: Some("Hexa".into()) }],
        )
        .await
        .unwrap();

    let s = db.near_duplicate_chains(uid).await.unwrap();
    assert_eq!(
        s[0].matching_variant.as_ref().map(|(id, n)| (*id, n.as_str())),
        Some((v, "Summer")),
        "the variant they already built is the one to fold onto"
    );
    assert!(!s[0].fold_blocked_by_variants, "a variant on the *base* does not block");
}

/// Deleting a chain that has a variant used to fail outright with a foreign
/// key violation — `chain_variants.chain_id` is NOT NULL, and `delete_chain`
/// cleared four of the ten tables that reference a chain. So the moment
/// anyone used the feature v0.54.0 shipped, that chain became undeletable,
/// and the error surfaced as a 500 naming nothing.
///
/// The other five references are pinned here too, because each one is the
/// same bug waiting and none of them errors until someone happens to own
/// that combination.
#[tokio::test]
async fn a_chain_can_be_deleted_whatever_still_points_at_it() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    let hexa = db.upsert_equipment(uid, "Hexa", "iem", None, None, 0.0, None).await.unwrap();
    let cid = chain_of(&db, uid, "Commute Phone", &[("Hexa", hexa)]).await;

    let v = db.create_variant(uid, cid, "Summer", &[]).await.unwrap();
    hour_on(&db, uid, cid, 1_000).await;
    // A token pointing at it, and a record on the shelf that lives with it.
    db.create_token(uid, "phone", "submit", Some(cid), false).await.unwrap();
    let rid = db
        .create_physical(
            uid,
            "vinyl",
            "Burial",
            "Untrue",
            Some(2007),
            None,
            None,
            None,
            None,
            None,
            "[]",
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap();
    db.update_physical(uid, rid, None, Some(Some(cid)), None, None, None, None, None, None, None)
        .await
        .unwrap();

    assert!(db.delete_chain(uid, cid).await.unwrap(), "it deletes");
    assert!(db.get_chain(uid, cid).await.unwrap().is_none());
    // The variant went with it — overrides indexed into components that no
    // longer exist are not a degraded row, they are a meaningless one.
    assert!(db.list_variants(uid).await.unwrap().iter().all(|x| x.id != v));
    // The listening survives, having lost only the attribution.
    assert_eq!(
        db.get_recent_scrobbles(uid, 10, 0, None, None, None, None, None, None)
            .await
            .unwrap()
            .len(),
        1
    );
}
/// The reported bug, end to end: a track loved from a Plex listen and then
/// played through a scrobble client, which names its artist differently.
///
/// Plex files a listen under the **record's** artist (`grandparentTitle`)
/// while a client reports what the player displayed, so anything with a
/// feature arrives under two names. The love used to land on one of them and
/// the heart stayed empty on the other, with nothing erroring.
#[tokio::test]
async fn a_love_survives_the_same_song_arriving_from_another_source() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    const MBID: &str = "b1a9c0e9-d987-4042-ae91-78d6a3267d69";

    // Loved from the Plex-shaped listen.
    let plex = db.upsert_entity("recording", "Archangel", "Burial", Some(MBID)).await.unwrap();
    db.set_love(uid, plex, true).await.unwrap();

    // The same recording, as a scrobble client names it. Same MusicBrainz
    // id — which was on both rows all along and never once read back.
    let client = db
        .upsert_entity("recording", "Archangel", "Burial feat. Someone", Some(MBID))
        .await
        .unwrap();
    assert_eq!(client, plex, "one recording is one entity, whatever it was called");
    assert!(db.is_loved(uid, client).await.unwrap(), "the heart is filled from either source");

    // And with no MusicBrainz id anywhere, which is most of a real library:
    // the folded key still recognises it.
    let bare =
        db.upsert_entity("recording", "Archangel", "Burial  feat. Someone", None).await.unwrap();
    assert_eq!(bare, plex);
}

/// The spellings two players disagree about. Every one of these is the same
/// song, and every one of them used to be a separate entity with its own
/// love.
///
/// Built from the two normalisers this codebase already has rather than a
/// third — `normalise_artist` for punctuation, accents and ligatures, and
/// `split_featured` for the credit.
#[tokio::test]
async fn the_ways_two_players_spell_one_song_all_fold_together() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();

    let base =
        db.upsert_entity("recording", "Don't Look Back", "Cœur de pirate", None).await.unwrap();
    db.set_love(uid, base, true).await.unwrap();

    for (artist, title, why) in [
        ("Coeur de pirate", "Don't Look Back", "ligature expanded"),
        ("Cœur de pirate", "Don’t Look Back", "curly apostrophe"),
        ("cœur de pirate", "DON'T LOOK BACK", "case"),
        ("Cœur de pirate feat. Someone", "Don't Look Back", "featured credit"),
        ("  Cœur de pirate  ", " Don't Look Back ", "whitespace"),
    ] {
        let id = db.upsert_entity("recording", title, artist, None).await.unwrap();
        assert_eq!(id, base, "{why}: {artist} — {title}");
        assert!(db.is_loved(uid, id).await.unwrap(), "{why}");
    }
}

/// Folding must not merge things that are genuinely different, or a heart
/// becomes a lie in the other direction.
///
/// A remaster is the deliberate omission: the title is folded but never
/// *shortened*, so a trailing qualifier still separates two recordings —
/// they may really be different, and MusicBrainz ids tell them apart
/// correctly. Merging those is a further decision than this one.
#[tokio::test]
async fn folding_stops_short_of_merging_different_songs() {
    let db = testdb().await;

    let a = db.upsert_entity("recording", "Archangel", "Burial", None).await.unwrap();
    for (artist, title) in [
        ("Burial", "Archangel (Remastered)"),
        ("Burial", "Archangel - Radio Edit"),
        ("Burial", "Arcangel"),
        ("Four Tet", "Archangel"),
        // `&` and `,` are names, not credits — the rule `split_featured`
        // already keeps.
        ("Simon & Garfunkel", "Archangel"),
        ("Simon and Garfunkel", "Archangel"),
    ] {
        assert_ne!(
            db.upsert_entity("recording", title, artist, None).await.unwrap(),
            a,
            "{artist} — {title} is not the same recording"
        );
    }
}

/// A love is published in every form a row could recognise it by, because
/// the client holds this set and matches locally — one request rather than
/// one per listen.
#[tokio::test]
async fn a_love_is_published_in_every_form_a_row_can_match() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    const MBID: &str = "b1a9c0e9-d987-4042-ae91-78d6a3267d69";
    let id = db
        .upsert_entity("recording", "Don't Look Back", "Cœur de pirate", Some(MBID))
        .await
        .unwrap();
    db.set_love(uid, id, true).await.unwrap();

    let keys = db.loved_keys(uid).await.unwrap();
    assert!(keys.contains(&"recording|cœur de pirate|don't look back".to_string()), "{keys:?}");
    assert!(keys.contains(&"recording|coeurdepirate|dontlookback".to_string()), "{keys:?}");
    assert!(keys.contains(&format!("mbid:recording:{MBID}")), "{keys:?}");
}

/// The strings `web/src/lib/loves.ts` has to produce, character for
/// character.
///
/// The client folds a listen row itself — asking the server per row would be
/// one request per listen — so the two implementations have to agree, and if
/// they drift the hearts silently stop filling. This pins the Rust side of
/// that contract so a change here is visible; the mirror is listed in the
/// same order in that file.
#[test]
fn the_folded_key_is_exactly_what_the_client_must_reproduce() {
    for (kind, artist, name, want) in [
        ("recording", "Burial", "Archangel", "recording|burial|archangel"),
        ("recording", "Burial feat. Someone", "Archangel", "recording|burial|archangel"),
        ("recording", "Cœur de pirate", "Don’t Look Back", "recording|coeurdepirate|dontlookback"),
        ("recording", "Beyoncé", "Halo", "recording|beyonce|halo"),
        ("release", "A.R. Rahman", "Roja", "release|arrahman|roja"),
        ("artist", "", "Simon & Garfunkel", "artist||simongarfunkel"),
        ("recording", "Sigur Rós", "Hoppípolla", "recording|sigurros|hoppipolla"),
    ] {
        assert_eq!(Database::match_key(kind, artist, name), want, "{artist} — {name}");
    }
    assert_eq!(
        Database::mbid_key("recording", "B1A9C0E9-D987-4042-AE91-78D6A3267D69"),
        "mbid:recording:b1a9c0e9-d987-4042-ae91-78d6a3267d69"
    );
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
            sqlx::query(ddl).execute(&pool).await.unwrap();
        }
        pool.close().await;
    }

    let db = Database::new(&format!("sqlite:{}", path.display()), Arc::new(SecretBox::test_key()))
        .await
        .expect("an existing database must open");

    // Backfilled, not left null — the rows that were already there are the
    // ones the fold has to recognise.
    let keys: Vec<(i64, Option<String>)> =
        sqlx::query_as("SELECT id, match_key FROM entities ORDER BY id")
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
/// A re-import used to throw away everything the incoming copy knew.
///
/// The stored listen is bare — the way a simple scrobble client reports one
/// — and the archive carries a full mapping. Dropping the duplicate whole
/// meant that metadata was lost and the enrichment backfill then bought the
/// same facts back through a rate-limited MusicBrainz search.
#[tokio::test]
async fn a_duplicate_import_fills_in_what_the_stored_listen_never_knew() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();

    // Bare: no album, no duration, no ids.
    let mut bare = play("Archangel", "Burial", 1_750_000_000);
    assert_eq!(db.import_listen(uid, &bare).await.unwrap(), ImportOutcome::Inserted);

    // The same listen, as an export describes it.
    bare.source_id = "somewhere-else".into();
    let mut rich = bare.clone();
    rich.album = Some("Untrue".into());
    rich.duration = Some(230);
    rich.track_number = Some(2);
    rich.mbid_recording = Some("216ccc30-7b3a-440d-8e6f-1ad304507b87".into());
    rich.mbid_release = Some("4c010fec-e436-4583-a2c8-067b1e15462c".into());
    rich.mbid_artist = Some(vec!["9ddce51c-2b75-4b3e-ac8c-1db09e7c89c6".into()]);
    rich.caa_id = Some(43_788_051_983);
    rich.caa_release_mbid = Some("4c010fec-e436-4583-a2c8-067b1e15462c".into());

    assert_eq!(
        db.import_listen(uid, &rich).await.unwrap(),
        ImportOutcome::Enriched,
        "recognised as already held, and it had something to add"
    );

    let rows =
        db.get_recent_scrobbles(uid, 10, 0, None, None, None, None, None, None).await.unwrap();
    assert_eq!(rows.len(), 1, "still one listen — nothing was duplicated");
    let r = &rows[0];
    assert_eq!(r.album.as_deref(), Some("Untrue"));
    assert_eq!(r.duration, Some(230));
    assert_eq!(r.track_number, Some(2));
    assert_eq!(r.mbid_recording.as_deref(), Some("216ccc30-7b3a-440d-8e6f-1ad304507b87"));
    assert_eq!(r.caa_id, Some(43_788_051_983));

    // Running it a second time has nothing left to do, and must not cost a
    // write per row on a re-import of a whole history.
    assert_eq!(db.import_listen(uid, &rich).await.unwrap(), ImportOutcome::Duplicate);
}

/// **Only ever fills a blank.** An import must not be able to rewrite
/// history you already trust — that is the property which made dropping
/// duplicates safe, and it has to survive them being merged instead.
#[tokio::test]
async fn an_import_can_never_overwrite_what_is_already_there() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();

    let mut held = play("Archangel", "Burial", 1_750_000_000);
    held.album = Some("Untrue".into());
    held.duration = Some(230);
    held.track_number = Some(2);
    held.mbid_recording = Some("the-one-we-already-had".into());
    held.caa_id = Some(111);
    db.import_listen(uid, &held).await.unwrap();

    let mut other = held.clone();
    other.source_id = "elsewhere".into();
    other.album = Some("A Different Album".into());
    other.duration = Some(999);
    other.track_number = Some(9);
    other.mbid_recording = Some("a-different-recording".into());
    other.caa_id = Some(222);

    assert_eq!(
        db.import_listen(uid, &other).await.unwrap(),
        ImportOutcome::Duplicate,
        "nothing to add — every field was already populated"
    );

    let r =
        &db.get_recent_scrobbles(uid, 10, 0, None, None, None, None, None, None).await.unwrap()[0];
    assert_eq!(r.album.as_deref(), Some("Untrue"));
    assert_eq!(r.duration, Some(230));
    assert_eq!(r.track_number, Some(2));
    assert_eq!(r.mbid_recording.as_deref(), Some("the-one-we-already-had"));
    assert_eq!(r.caa_id, Some(111));
}

/// `caa_id = -1` is the "asked the Cover Art Archive, nothing there"
/// tombstone, so it is a blank rather than an answer — an import carrying a
/// real id is exactly what it was standing in for. Getting this wrong is
/// invisible: the row keeps its lettered tile forever.
#[tokio::test]
async fn a_cover_art_tombstone_counts_as_blank() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();

    let mut held = play("Archangel", "Burial", 1_750_000_000);
    held.caa_id = Some(-1);
    db.import_listen(uid, &held).await.unwrap();

    let mut rich = held.clone();
    rich.source_id = "elsewhere".into();
    rich.caa_id = Some(43_788_051_983);
    assert_eq!(db.import_listen(uid, &rich).await.unwrap(), ImportOutcome::Enriched);

    let r =
        &db.get_recent_scrobbles(uid, 10, 0, None, None, None, None, None, None).await.unwrap()[0];
    assert_eq!(r.caa_id, Some(43_788_051_983), "a real id supersedes the tombstone");
}

/// An import that knows nothing extra must cost no read and no write.
///
/// A Rockbox log carries no MBIDs at all, so on a re-import of one this is
/// every single row — and a query per row is the shape that made a session
/// rebuild time out on the real host.
#[tokio::test]
async fn a_duplicate_with_nothing_to_add_is_still_just_a_duplicate() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();

    let mut p = play("Archangel", "Burial", 1_750_000_000);
    db.import_listen(uid, &p).await.unwrap();
    p.source_id = "elsewhere".into();
    assert_eq!(db.import_listen(uid, &p).await.unwrap(), ImportOutcome::Duplicate);
    assert_eq!(
        db.get_recent_scrobbles(uid, 10, 0, None, None, None, None, None, None)
            .await
            .unwrap()
            .len(),
        1
    );
}
/// The session list still reports which variant was fitted, after the
/// query that answers it was rewritten.
///
/// It used to run a correlated subquery per session row — and the *name*
/// re-nested the id lookup inside itself, so one question cost two full
/// scans of the whole history per row. With no index on
/// `scrobbles.session_id` that was a measured **630 seconds** on the real
/// host, holding one of five pool connections for ten minutes while every
/// other request queued.
///
/// A wrong join here returns NULL rather than erroring, so the session card
/// would simply stop saying which IEMs were in. Hence asserting on the
/// value rather than on the plan.
#[tokio::test]
async fn a_session_still_reports_the_variant_that_was_fitted() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    let gear = db.upsert_equipment(uid, "Hexa", "iem", None, None, 0.0, None).await.unwrap();
    let cid = chain_of(&db, uid, "Commute", &[("Xperia", gear)]).await;
    let vid = db
        .create_variant(
            uid,
            cid,
            "Summer",
            &[VariantOverride { position: 0, equipment_id: Some(gear), name: Some("Hexa".into()) }],
        )
        .await
        .unwrap();

    for i in 0..3u64 {
        let mut p = play(&format!("t{i}"), "Burial", 1_750_000_000 + i * 300);
        p.duration = Some(200);
        db.save_scrobble(
            uid,
            &p,
            None,
            None,
            Some(cid),
            Some(vid),
            None,
            None,
            None,
            ListenDisposition::LIVE,
        )
        .await
        .unwrap();
    }
    db.rebuild_sessions(uid, 1800).await.unwrap();

    let listed = db.list_sessions(uid, 20, 0).await.unwrap();
    assert_eq!(listed.len(), 1, "one sitting");
    assert_eq!(listed[0].chain_variant_id, Some(vid));
    assert_eq!(
        listed[0].chain_variant_name.as_deref(),
        Some("Summer"),
        "the name comes back, not just the id"
    );

    // The single-session query answers the same way — it takes a different
    // shape (a seek rather than a grouped pass) and could disagree.
    let one = db.get_session(uid, listed[0].id).await.unwrap().expect("the session");
    assert_eq!(one.chain_variant_id, Some(vid));
    assert_eq!(one.chain_variant_name.as_deref(), Some("Summer"));

    // A sitting with no variant reports none rather than borrowing another
    // session's — the failure a badly-scoped join would produce.
    let uid2 = db.create_user("bo", None, "pw", "user").await.unwrap();
    let mut p = play("solo", "Burial", 1_750_100_000);
    p.duration = Some(200);
    db.save_scrobble(uid2, &p, None, None, None, None, None, None, None, ListenDisposition::LIVE)
        .await
        .unwrap();
    db.rebuild_sessions(uid2, 1800).await.unwrap();
    let other = db.list_sessions(uid2, 20, 0).await.unwrap();
    assert_eq!(other.len(), 1);
    assert_eq!(other[0].chain_variant_id, None, "no variant, and not someone else's");
    assert_eq!(other[0].chain_variant_name, None);
}
/// A gear total has to be readable as the addition it is.
///
/// Reported as "I think the total hours added up for using the Hexa with my
/// Xperia, but there is no way of knowing it" — the number was right and
/// unverifiable, which for derived arithmetic is most of the way to being
/// useless. The breakdown is the same walk `equipment_seconds` already did
/// and threw away.
///
/// Asserts the parts sum to the whole, because a breakdown that disagrees
/// with the figure above it is worse than none.
#[tokio::test]
async fn a_gear_total_breaks_down_into_the_chains_that_earned_it() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    let phone = db.upsert_equipment(uid, "Xperia", "dap", None, None, 0.0, None).await.unwrap();
    let hd = db.upsert_equipment(uid, "HD 569", "headphones", None, None, 0.0, None).await.unwrap();
    let hexa = db.upsert_equipment(uid, "Hexa", "iem", None, None, 0.0, None).await.unwrap();

    // One chain with a Hexa variant, and a second chain naming the Hexa
    // outright — so the Hexa earns hours two different ways, which is
    // exactly when a bare total stops being checkable.
    let commute = chain_of(&db, uid, "Commute Phone", &[("Xperia", phone), ("HD 569", hd)]).await;
    let summer = chain_of(&db, uid, "Summer Commute", &[("Xperia", phone), ("Hexa", hexa)]).await;
    let v = db
        .create_variant(
            uid,
            commute,
            "Summer",
            &[VariantOverride { position: 1, equipment_id: Some(hexa), name: Some("Hexa".into()) }],
        )
        .await
        .unwrap();

    // 2h base chain, 1h through its variant, 3h through the other chain.
    for (i, (chain, variant)) in [
        (commute, None),
        (commute, None),
        (commute, Some(v)),
        (summer, None),
        (summer, None),
        (summer, None),
    ]
    .into_iter()
    .enumerate()
    {
        let mut p = play(&format!("t{i}"), "Burial", 1_750_000_000 + i as u64 * 4000);
        p.duration = Some(3600);
        db.save_scrobble(
            uid,
            &p,
            None,
            None,
            Some(chain),
            variant,
            None,
            None,
            None,
            ListenDisposition::LIVE,
        )
        .await
        .unwrap();
    }

    let gear = db.get_equipment(uid).await.unwrap();
    let find = |id: i64| gear.iter().find(|g| g.id == id).unwrap();

    // The Hexa: one hour through the variant, three through its own chain.
    let h = find(hexa);
    assert!((h.total_hours - 4.0).abs() < 1e-6, "{}", h.total_hours);
    let summed: f64 = h.sources.iter().map(|s| s.hours).sum();
    assert!((summed - h.total_hours).abs() < 1e-6, "the parts add to the whole");
    assert_eq!(h.sources.len(), 2, "two chains earned it");
    assert_eq!(h.sources[0].chain_name, "Summer Commute", "largest first");
    assert!((h.sources[0].hours - 3.0).abs() < 1e-6);
    assert_eq!(h.sources[0].variant_name, None, "its own chain names it directly");
    assert_eq!(h.sources[1].chain_name, "Commute Phone");
    assert_eq!(
        h.sources[1].variant_name.as_deref(),
        Some("Summer"),
        "and it says which setup, or the row cannot be checked against the chain"
    );

    // The HD 569 accrues nothing while the Hexa is fitted — the whole point
    // of a variant — so its breakdown shows only the base chain.
    let d = find(hd);
    assert!((d.total_hours - 2.0).abs() < 1e-6, "{}", d.total_hours);
    assert_eq!(d.sources.len(), 1);
    assert_eq!(d.sources[0].variant_name, None);

    // The phone was in the path throughout, from both chains.
    let x = find(phone);
    assert!((x.total_hours - 6.0).abs() < 1e-6, "{}", x.total_hours);
    let summed: f64 = x.sources.iter().map(|s| s.hours).sum();
    assert!((summed - x.total_hours).abs() < 1e-6);

    // Gear nothing has logged through says so with an empty list rather
    // than a missing field.
    let spare = db.upsert_equipment(uid, "Spare", "dac", None, None, 0.0, None).await.unwrap();
    let gear = db.get_equipment(uid).await.unwrap();
    assert!(gear.iter().find(|g| g.id == spare).unwrap().sources.is_empty());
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
            sqlx::query(ddl).execute(&pool).await.unwrap();
        }
        pool.close().await;
    }

    let url = format!("sqlite:{}", path.display());
    let db = Database::new(&url, Arc::new(SecretBox::test_key()))
        .await
        .expect("an existing database must open");

    /// Every row's id, in insertion order, with NULLs kept so a gap is visible.
    async fn ids(db: &Database, table: &str) -> Vec<Option<String>> {
        sqlx::query_scalar::<_, Option<String>>(&format!("SELECT uuid FROM {table} ORDER BY id"))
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

/// The timeline is one row per **play**, not one per listen.
///
/// A joint listen is N rows sharing a `joint_session_id` — one per person in
/// the room — so the naive read reports an evening at twice its real length the
/// moment somebody accepts their half of it. This asserts on the *timeline*
/// rather than on the query, because that doubling is not an error anywhere: it
/// is a page confidently describing a two-record evening as four records.
#[tokio::test]
async fn a_sitting_is_one_row_per_play_however_many_decks_were_in_it() {
    let db = testdb().await;
    let (me, them, chain) = patched_pair(&db).await;

    let spool = db.start_spool(them, Some("Sunday"), &[me], &[]).await.unwrap();
    assert_eq!(
        db.set_spool_membership(&spool, me, true).await.unwrap(),
        Some(("joined".into(), 0))
    );

    listen(&db, them, Some(chain), "Teardrop", "Massive Attack", 1_760_000_000).await;
    listen(&db, them, Some(chain), "Angel", "Massive Attack", 1_760_000_400).await;

    let before = db.spool_detail(&spool, me).await.unwrap().unwrap();
    assert_eq!(before.plays.len(), 2, "two records played, so two rows");
    assert!(
        before.plays.iter().all(|p| p.standing == "pending"),
        "they are offers until they are answered"
    );

    // Accepting writes a real listen of mine carrying the same sitting id. The
    // evening did not get longer.
    let ids: Vec<i64> = before.plays.iter().filter_map(|p| p.capture_id).collect();
    assert_eq!(ids.len(), 2);
    db.settle_captures(me, &ids, true).await.unwrap();

    let after = db.spool_detail(&spool, me).await.unwrap().unwrap();
    assert_eq!(
        after.plays.len(),
        2,
        "accepting a play must not put a second copy of it on the timeline — a joint \
         listen is N rows by design, and counting all of them reports the evening at \
         twice the length it was"
    );
    assert!(after.plays.iter().all(|p| p.standing == "accepted"));

    // And the history list counts it the same way.
    let hist = db.spool_history(me, 50).await.unwrap();
    assert_eq!(hist.len(), 1);
    assert_eq!(hist[0].plays, 2);
    assert_eq!(hist[0].pending, 0);
    assert!(hist[0].present.iter().any(|n| n == "kim"), "the other deck was in the room");
    assert!(
        !hist[0].present.iter().any(|n| n == "ash"),
        "and the summary leaves the reader out — it exists to write 'with Kim'"
    );
}

/// A sitting shows everybody in it every play — the private chain's too —
/// and so has nothing to report as withheld.
///
/// It used to show what the sharing switch allowed and count the rest. Since
/// 2026-11-11 a sitting hands over every play, and a page that hid a play
/// its reader had been offered would be the two disagreeing about one evening.
#[tokio::test]
async fn a_sitting_shows_every_play_to_the_people_in_it() {
    let db = testdb().await;
    let (me, them, shared) = patched_pair(&db).await;
    let private = sqlx::query_scalar::<_, i64>(
        "INSERT INTO signal_chains (user_id, name, created_at) VALUES (?, 'Private', ?) RETURNING id",
    )
    .bind(them)
    .bind(Database::now_secs())
    .fetch_all(&db.pool)
    .await
    .unwrap()[0];

    let spool = db.start_spool(them, None, &[me], &[]).await.unwrap();
    db.set_spool_membership(&spool, me, true).await.unwrap();

    listen(&db, them, Some(shared), "Teardrop", "Massive Attack", 1_760_000_000).await;
    listen(&db, them, Some(private), "Karmacoma", "Massive Attack", 1_760_000_400).await;

    let view = db.spool_detail(&spool, me).await.unwrap().unwrap();
    let titles: Vec<&str> = view.plays.iter().map(|p| p.title.as_str()).collect();
    assert_eq!(titles, vec!["Teardrop", "Karmacoma"], "the private chain's play is on the page");
    assert_eq!(view.withheld, 0, "so there is nothing the evening is not showing");
    assert!(view.plays.iter().all(|p| p.standing == "pending"), "each one an offer to answer");
}

/// An accepted play carries what the host's deck said about the file.
///
/// A capture names the play and nothing more, so every accepted copy used to
/// land with no codec — no badge on the guest's history, no place in their
/// fidelity shares — although the room heard exactly that stream. The one
/// field left behind is `dsd_to_pcm_converted`, which comes from the host's
/// chain rather than the file.
#[tokio::test]
async fn an_accepted_play_carries_the_hosts_audio_details() {
    let db = testdb().await;
    let (me, them, chain) = patched_pair(&db).await;
    let spool = db.start_spool(them, None, &[me], &[]).await.unwrap();
    db.set_spool_membership(&spool, me, true).await.unwrap();

    let mut q = AudioQuality {
        codec: Some("FLAC".into()),
        sample_rate: Some(96_000),
        bit_depth: Some(24),
        channels: Some(2),
        is_lossless: Some(true),
        dsd_to_pcm_converted: Some(true),
        ..Default::default()
    };
    q.fill_classification();
    q.compute_score();
    let p = Play::new(
        "Teardrop".into(),
        "Massive Attack".into(),
        1_760_000_000,
        "s-hi".into(),
        "test".into(),
    );
    db.save_scrobble(
        them,
        &p,
        Some(&q),
        None,
        Some(chain),
        None,
        None,
        None,
        None,
        ListenDisposition::LIVE,
    )
    .await
    .unwrap();
    // No audio reported: the copy must not borrow another play's.
    listen(&db, them, Some(chain), "Angel", "Massive Attack", 1_760_000_400).await;

    let ids: Vec<i64> = db.spool_captures(me).await.unwrap().iter().map(|c| c.id).collect();
    assert_eq!(db.settle_captures(me, &ids, true).await.unwrap().0, 2);

    type Audio = (
        Option<String>,
        Option<String>,
        Option<i64>,
        Option<i64>,
        Option<bool>,
        Option<f64>,
        Option<bool>,
    );
    let audio = |uid: i64, title: &'static str| {
        let db = &db;
        async move {
            sqlx::query_as::<_, Audio>(
                "SELECT format_type, codec, sample_rate, bit_depth, is_lossless, quality_score,
                        dsd_to_pcm_converted
                   FROM scrobbles WHERE user_id = ? AND title = ?",
            )
            .bind(uid)
            .bind(title)
            .fetch_one(&db.pool)
            .await
            .unwrap()
        }
    };
    let host = audio(them, "Teardrop").await;
    let copy = audio(me, "Teardrop").await;
    assert!(host.1.is_some() && host.5.is_some(), "the fixture reported a codec and scored it");
    assert_eq!(
        (&copy.0, &copy.1, copy.2, copy.3, copy.4, copy.5),
        (&host.0, &host.1, host.2, host.3, host.4, host.5),
        "the guest's copy says what the room heard"
    );
    assert_eq!(copy.6, None, "a chain-derived fact stays with the host's chain");

    let bare = audio(me, "Angel").await;
    assert_eq!((bare.1, bare.5), (None, None), "nothing reported, nothing copied");
}

/// Being in the room is what shows you a sitting's plays — not a patch, not a
/// chain, and not the *show patched decks every listen* switch.
///
/// The history of this test is the rule's: first the page kept a chain-only
/// rule the Reel had dropped (2026-10-31), then the switch was honoured here
/// too, and on 2026-11-11 the sitting stopped consulting either. A chainless
/// play — every Navidrome-plugin listen — is seen and offered to everyone
/// who joined, including somebody the host never let into their deck.
#[tokio::test]
async fn a_sitting_shows_its_plays_to_everyone_who_joined() {
    let db = testdb().await;
    let (me, them, _) = patched_pair(&db).await;
    // Patched the other way round: `them` follows lou, so lou may be invited,
    // but lou was never let into `them`'s deck.
    let stranger = db.create_user("lou", None, "pw", "user").await.unwrap();
    let ask = db.request_patch(them, stranger).await.unwrap();
    db.settle_patch(&ask, stranger, true).await.unwrap();

    let spool = db.start_spool(them, None, &[me, stranger], &[]).await.unwrap();
    db.set_spool_membership(&spool, me, true).await.unwrap();
    db.set_spool_membership(&spool, stranger, true).await.unwrap();
    // Navidrome-style: no chain at all, and the switch is off.
    listen(&db, them, None, "Teardrop", "Massive Attack", 1_760_000_000).await;

    for who in [me, stranger] {
        let view = db.spool_detail(&spool, who).await.unwrap().unwrap();
        assert_eq!(view.plays.len(), 1, "everyone in the room sees the play");
        assert_eq!(view.withheld, 0);
        assert_eq!(view.plays[0].standing, "pending", "and has it as an offer to answer");
    }
    assert_eq!(db.spool_history(me, 50).await.unwrap()[0].plays, 1, "and the list counts it too");
}

/// Somebody else's play never carries the artwork proxy URL.
///
/// `/api/v1/art/{id}` answers only for the caller's own listens, so the
/// sitting drew the host's Plex plays as lettered tiles on the guest's screen
/// while the host saw covers. Their play goes out with the Cover Art Archive
/// ids alone; your own keeps the proxy.
#[tokio::test]
async fn a_sitting_does_not_hand_out_somebody_elses_artwork_proxy() {
    let db = testdb().await;
    let (me, them, chain) = patched_pair(&db).await;
    let spool = db.start_spool(them, None, &[me], &[]).await.unwrap();
    db.set_spool_membership(&spool, me, true).await.unwrap();
    listen(&db, them, Some(chain), "Teardrop", "Massive Attack", 1_760_000_000).await;

    let id: i64 = sqlx::query_scalar("SELECT id FROM scrobbles WHERE title = 'Teardrop'")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    db.set_scrobble_artwork(id, &format!("/api/v1/art/{id}"), None, None).await.unwrap();

    let theirs = db.spool_detail(&spool, me).await.unwrap().unwrap();
    assert_eq!(theirs.plays[0].artwork_url, None, "a 404 on the guest's screen");
    let own = db.spool_detail(&spool, them).await.unwrap().unwrap();
    assert_eq!(own.plays[0].artwork_url, Some(format!("/api/v1/art/{id}")));
    assert!(
        db.reel(me, 50, None, None, None).await.unwrap().iter().all(|r| r.artwork_url.is_none()),
        "nor on the Reel"
    );
}

#[test]
fn foreign_artwork_drops_the_listen_proxy_and_nothing_else() {
    assert_eq!(foreign_artwork(Some("/api/v1/art/914".into())), None);
    for kept in [
        "/api/v1/art/upload/0123456789abcdef01234567.jpg",
        "https://coverartarchive.org/release/x/1-250.jpg",
    ] {
        assert_eq!(foreign_artwork(Some(kept.into())).as_deref(), Some(kept));
    }
    assert_eq!(foreign_artwork(None), None);
}

/// A sitting stays visible after the patch that made it possible is gone.
///
/// The decision, and it is a deliberate widening rather than an inherited rule:
/// you were in the room, and un-patching afterwards is a choice about what you
/// want to keep seeing *of theirs*. It has no standing to un-happen an evening
/// you attended — and your own accepted listens from it stay in your history
/// regardless, so a vanished sitting would leave rows with nothing to explain
/// them.
#[tokio::test]
async fn un_patching_does_not_un_happen_an_evening_you_were_in() {
    let db = testdb().await;
    let (me, them, chain) = patched_pair(&db).await;

    let spool = db.start_spool(them, Some("Before"), &[me], &[]).await.unwrap();
    db.set_spool_membership(&spool, me, true).await.unwrap();
    listen(&db, them, Some(chain), "Teardrop", "Massive Attack", 1_760_000_000).await;
    assert_eq!(db.spool_history(me, 50).await.unwrap().len(), 1);

    db.unpatch(me, them).await.unwrap();

    let hist = db.spool_history(me, 50).await.unwrap();
    assert_eq!(hist.len(), 1, "the evening happened whatever the patch says now");
    assert!(db.spool_detail(&spool, me).await.unwrap().is_some());

    // The Reel is the thing the patch does gate, and it is untouched by any of
    // this — which is what makes the widening narrow.
    assert!(
        db.reel(me, 50, None, None, None).await.unwrap().is_empty(),
        "un-patching still stops their listening reaching your Reel"
    );
}

/// Saying no to an invitation and going home from a sitting are different
/// answers, and until they were told apart neither could be recorded.
///
/// Both used to write `left`, so the history could not say who had actually
/// been in a sitting and `present_until` had nothing to hang on.
#[tokio::test]
async fn declining_an_invitation_is_not_leaving_a_sitting() {
    let db = testdb().await;
    let (me, them, chain) = patched_pair(&db).await;

    let declined = db.start_spool(them, Some("Not this one"), &[me], &[]).await.unwrap();
    assert_eq!(
        db.set_spool_membership(&declined, me, false).await.unwrap(),
        Some(("declined".into(), 0))
    );
    db.end_spool(&declined, them).await.unwrap();

    let attended = db.start_spool(them, Some("This one"), &[me], &[]).await.unwrap();
    db.set_spool_membership(&attended, me, true).await.unwrap();
    listen(&db, them, Some(chain), "Teardrop", "Massive Attack", 1_760_000_000).await;
    assert_eq!(
        db.set_spool_membership(&attended, me, false).await.unwrap(),
        Some(("left".into(), 0)),
        "leaving a sitting you were in is `left`"
    );

    let hist = db.spool_history(me, 50).await.unwrap();
    let titles: Vec<&str> = hist.iter().filter_map(|s| s.title.as_deref()).collect();
    assert_eq!(titles, vec!["This one"], "an evening you said no to is not an evening you were at");

    // Leaving has a time on it. Declining does not — there is no moment you
    // stopped being in a room you were never in.
    let left_at: Option<i64> = sqlx::query_scalar(
        "SELECT present_until FROM spool_members m JOIN spools sp ON sp.id = m.spool_id
          WHERE sp.uuid = ? AND m.user_id = ?",
    )
    .bind(&attended)
    .bind(me)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert!(left_at.is_some());
    let never: Option<i64> = sqlx::query_scalar(
        "SELECT present_until FROM spool_members m JOIN spools sp ON sp.id = m.spool_id
          WHERE sp.uuid = ? AND m.user_id = ?",
    )
    .bind(&declined)
    .bind(me)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert!(never.is_none());
}

/// Somebody added to a sitting after it started gets the part of the evening
/// they were actually in the room for.
///
/// **Absent `present_from` is the whole evening**, which is the common case: a
/// host adding somebody an hour in has almost always just remembered the person
/// sitting in front of them. A real mid-evening arrival is what the column is
/// for, and it is said rather than inferred from a join time that means
/// something else entirely.
#[tokio::test]
async fn somebody_added_late_gets_the_evening_they_were_there_for() {
    let db = testdb().await;
    let (me, them, chain) = patched_pair(&db).await;
    let spool = db.start_spool(them, None, &[], &[]).await.unwrap();

    listen(&db, them, Some(chain), "Early", "Massive Attack", 1_760_000_000).await;
    listen(&db, them, Some(chain), "Late", "Massive Attack", 1_760_004_000).await;

    // Arrived between the two.
    assert_eq!(db.add_spool_members(&spool, them, &[me], Some(1_760_002_000)).await.unwrap(), 1);
    assert_eq!(
        db.set_spool_membership(&spool, me, true).await.unwrap(),
        Some(("joined".into(), 1)),
        "only the play they were in the room for"
    );
    let waiting: Vec<String> =
        db.spool_captures(me).await.unwrap().into_iter().map(|c| c.title).collect();
    assert_eq!(waiting, vec!["Late".to_string()]);

    // Correcting it to "I was here all along" offers the rest, and offers
    // nothing twice.
    assert_eq!(
        db.set_member_presence(&spool, me, Some(None), None).await.unwrap(),
        Some(1),
        "widening presence offers the plays you have just said you heard"
    );
    let mut waiting: Vec<String> =
        db.spool_captures(me).await.unwrap().into_iter().map(|c| c.title).collect();
    waiting.sort();
    assert_eq!(waiting, vec!["Early".to_string(), "Late".to_string()]);
}

/// An artist's year bars count in the listener's own year, not UTC's.
///
/// 23:30 UTC on New Year's Eve is 00:30 on New Year's Day in Berlin, so it is
/// next year's play there. The query used to bucket with SQLite's `strftime`
/// in UTC, which also has no Postgres translation and failed there silently.
#[tokio::test]
async fn an_artists_years_are_the_listeners_years() {
    let db = testdb().await;
    let uid = db.create_user("yearling", None, "pw", "user").await.unwrap();
    // 2025-12-31T23:30:00Z, and a plain mid-year play.
    listen(&db, uid, None, "Unfinished Sympathy", "Massive Attack", 1_767_223_800).await;
    listen(&db, uid, None, "Teardrop", "Massive Attack", 1_750_000_000).await;

    let utc = db.artist_trend(uid, "Massive Attack", chrono_tz::UTC).await.unwrap();
    assert_eq!(utc, vec![("2025".to_string(), 2)]);
    let berlin = db.artist_trend(uid, "Massive Attack", chrono_tz::Europe::Berlin).await.unwrap();
    assert_eq!(berlin, vec![("2025".to_string(), 1), ("2026".to_string(), 1)]);
}

/// A sitting the old shared-chain rule left short can be handed over again,
/// and only the gap is offered.
///
/// The household case (2026-11-08): the host played through a source that
/// names no chain, the member had joined, and under the rule before
/// 2026-11-11 no capture was written — though the listens were stamped with
/// the sitting. That is reproduced by deleting the captures the new rule
/// writes. Pins four things: the gap is offered; pressing it again offers
/// nothing; a decline stays declined; and the person who *played* a record
/// is never offered it back from somebody else's accepted copy.
#[tokio::test]
async fn a_sitting_left_short_by_the_old_rule_can_be_handed_over_again() {
    let db = testdb().await;
    let (me, them, _chain) = patched_pair(&db).await;
    let stranger = db.create_user("noor", None, "pw", "user").await.unwrap();
    let spool = db.start_spool(them, None, &[me], &[]).await.unwrap();
    assert_eq!(
        db.set_spool_membership(&spool, me, true).await.unwrap(),
        Some(("joined".into(), 0))
    );

    // Through no chain at all, as the Navidrome plugin sends them.
    listen(&db, them, None, "Teardrop", "Massive Attack", 1_760_000_000).await;
    listen(&db, them, None, "Angel", "Massive Attack", 1_760_000_400).await;
    // What the old rule did: the plays carry the sitting, nobody was offered them.
    sqlx::query("DELETE FROM spool_captures WHERE user_id = ?")
        .bind(me)
        .execute(&db.pool)
        .await
        .unwrap();
    assert!(db.spool_captures(me).await.unwrap().is_empty());
    assert!(db.end_spool(&spool, them).await.unwrap());

    // Not in the room: nothing to press.
    assert_eq!(db.reoffer_spool(&spool, stranger).await.unwrap(), None);

    let to = db.reoffer_spool(&spool, me).await.unwrap().expect("a member may ask");
    let mine = to.iter().find(|(_, n)| *n > 0).expect("somebody was offered something");
    assert_eq!(mine.1, 2, "both plays of the gap, to the member who had none");
    assert_eq!(
        to.iter().map(|(_, n)| n).sum::<i64>(),
        2,
        "and nothing to the host, who played them"
    );

    // Again: nothing new.
    let again = db.reoffer_spool(&spool, them).await.unwrap().expect("the host may ask too");
    assert_eq!(
        again.iter().map(|(_, n)| n).sum::<i64>(),
        0,
        "pressing it twice offers nothing twice"
    );

    // Decline one, keep the other. A decline stays a decline, and the kept copy
    // — which carries the sitting's uuid — is not offered back to its player.
    let caps = db.spool_captures(me).await.unwrap();
    let angel = caps.iter().find(|c| c.title == "Angel").unwrap().id;
    let teardrop = caps.iter().find(|c| c.title == "Teardrop").unwrap().id;
    db.settle_captures(me, &[angel], false).await.unwrap();
    db.settle_captures(me, &[teardrop], true).await.unwrap();
    let after = db.reoffer_spool(&spool, me).await.unwrap().unwrap();
    assert_eq!(
        after.iter().map(|(_, n)| n).sum::<i64>(),
        0,
        "no decline re-offered, and no accepted copy offered back to the host"
    );
    let theirs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM spool_captures WHERE user_id = ?")
        .bind(them)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(theirs, 0, "the host was never offered their own record");
}

/// Adding somebody to a sitting carries the consent guard `start_spool` has,
/// and one stranger refuses the whole list rather than being dropped from it.
#[tokio::test]
async fn a_stranger_cannot_be_added_to_a_sitting_either() {
    let db = testdb().await;
    let (me, them, _chain) = patched_pair(&db).await;
    let stranger = db.create_user("noor", None, "pw", "user").await.unwrap();
    let spool = db.start_spool(them, None, &[], &[]).await.unwrap();

    assert!(db.add_spool_members(&spool, them, &[stranger], None).await.is_err());
    assert!(
        db.add_spool_members(&spool, them, &[me, stranger], None).await.is_err(),
        "a mixed list is refused whole"
    );
    let members: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM spool_members m JOIN spools sp ON sp.id = m.spool_id
          WHERE sp.uuid = ?",
    )
    .bind(&spool)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(members, 1, "nothing is written on the way to refusing — only the host");

    // And a guest cannot add anybody at all: it is the host's sitting.
    assert_eq!(db.add_spool_members(&spool, me, &[them], None).await.unwrap(), -1);
}

/// A play accepted out of one sitting is not a play in another.
///
/// Naming a spool chain is what makes this reachable: with a chain set, an
/// accepted capture passes the chain gate, so without the guard, answering last
/// week's inbox while a sitting happens to be running would fan those plays out
/// into tonight's room and stamp them with tonight's uuid.
#[tokio::test]
async fn answering_an_old_inbox_does_not_publish_into_tonights_room() {
    let db = testdb().await;
    let (me, them, chain) = patched_pair(&db).await;

    // My own shared chain, and I file rooms I sit in under it.
    let mine = sqlx::query_scalar::<_, i64>(
        "INSERT INTO signal_chains (user_id, name, created_at) VALUES (?, 'Sofa', ?) RETURNING id",
    )
    .bind(me)
    .bind(Database::now_secs())
    .fetch_all(&db.pool)
    .await
    .unwrap()[0];
    db.set_chain_shared(me, mine, true).await.unwrap();
    assert!(db.set_spool_chain(me, Some(mine)).await.unwrap());

    // **Forwarding on, and a play from this week.** Without both, accepting
    // files the listen as `imported` and the fan-out is never reached at all —
    // so this would be asserting an empty inbox that was empty for a reason
    // having nothing to do with the guard. It was written that way first, and
    // breaking the guard did not fail it.
    db.set_forward_spool_listens(me, true).await.unwrap();
    let recent = Database::now_secs() as u64 - 3600;

    let last_week = db.start_spool(them, Some("Last week"), &[me], &[]).await.unwrap();
    db.set_spool_membership(&last_week, me, true).await.unwrap();
    listen(&db, them, Some(chain), "Teardrop", "Massive Attack", recent).await;
    let waiting: Vec<i64> =
        db.spool_captures(me).await.unwrap().into_iter().map(|c| c.id).collect();
    assert_eq!(waiting.len(), 1);
    db.end_spool(&last_week, them).await.unwrap();

    // Tonight, I am hosting.
    let tonight = db.start_spool(me, Some("Tonight"), &[them], &[]).await.unwrap();
    db.set_spool_membership(&tonight, them, true).await.unwrap();

    let (settled, forwarded) = db.settle_captures(me, &waiting, true).await.unwrap();
    assert_eq!((settled, forwarded), (1, 1), "it relayed, so it was not filed as imported");

    assert_eq!(
        db.spool_captures(them).await.unwrap().len(),
        0,
        "answering an old inbox must not put last week's plays in tonight's room"
    );
    let stamped: Option<String> = sqlx::query_scalar(
        "SELECT joint_session_id FROM scrobbles WHERE user_id = ? AND source_name = 'Shared Spool'",
    )
    .bind(me)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(
        stamped.as_deref(),
        Some(last_week.as_str()),
        "it belongs to the evening it was played in"
    );

    // And the chain really did land, which is the whole point of naming one.
    let filed: Option<i64> = sqlx::query_scalar(
        "SELECT chain_id FROM scrobbles WHERE user_id = ? AND source_name = 'Shared Spool'",
    )
    .bind(me)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(filed, Some(mine), "an accepted play is filed under the room you named");
}

/// A chain named for accepted captures has to be one of yours.
#[tokio::test]
async fn the_room_you_name_has_to_be_a_chain_of_yours() {
    let db = testdb().await;
    let (me, _them, theirs) = patched_pair(&db).await;
    assert!(!db.set_spool_chain(me, Some(theirs)).await.unwrap());
    assert_eq!(db.spool_chain_id(me).await.unwrap(), None);
}

/// Moving a listen keeps what the clock said, and says what it could not reach.
#[tokio::test]
async fn a_time_edit_keeps_the_original_and_states_its_limits() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    listen(&db, uid, None, "Teardrop", "Massive Attack", 1_760_000_000).await;
    let id: i64 = sqlx::query_scalar("SELECT id FROM scrobbles WHERE user_id = ?")
        .bind(uid)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE scrobbles SET status = 'synced' WHERE id = ?")
        .bind(id)
        .execute(&db.pool)
        .await
        .unwrap();

    let edit = db.shift_listen_times(uid, &[id], -3600).await.unwrap();
    assert_eq!(edit.moved, 1);
    assert_eq!(
        edit.already_forwarded, 1,
        "neither Last.fm nor ListenBrainz has an edit API, so a screen that could not \
         say this would let somebody believe they had corrected a public record"
    );

    let (now, was): (i64, Option<i64>) =
        sqlx::query_as("SELECT timestamp, timestamp_original FROM scrobbles WHERE id = ?")
            .bind(id)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(now, 1_760_000_000 - 3600);
    assert_eq!(was, Some(1_760_000_000), "what the clock said is kept");

    // A second correction does not overwrite the first one's record. What is
    // worth keeping is the observation, not the previous guess at it.
    db.shift_listen_times(uid, &[id], 60).await.unwrap();
    let was: Option<i64> =
        sqlx::query_scalar("SELECT timestamp_original FROM scrobbles WHERE id = ?")
            .bind(id)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(was, Some(1_760_000_000));
}

/// A listen is never moved on top of another of the same track.
///
/// Dedup runs at ingest and never again, so a duplicate created by a hand edit
/// is one nothing in the application will ever reconcile — `fuzzy_exists` has
/// already had its chance.
#[tokio::test]
async fn a_time_edit_never_creates_a_duplicate_nothing_will_reconcile() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    listen(&db, uid, None, "Teardrop", "Massive Attack", 1_760_000_000).await;
    listen(&db, uid, None, "Teardrop", "Massive Attack", 1_760_003_600).await;
    listen(&db, uid, None, "Angel", "Massive Attack", 1_760_007_200).await;

    let ids: Vec<i64> =
        sqlx::query_scalar("SELECT id FROM scrobbles WHERE user_id = ? ORDER BY timestamp")
            .bind(uid)
            .fetch_all(&db.pool)
            .await
            .unwrap();

    // Move the second Teardrop back onto the first.
    let edit = db.shift_listen_times(uid, &[ids[1]], -3600).await.unwrap();
    assert_eq!(edit.moved, 0, "it would have landed on the other play of the same track");
    let still: i64 = sqlx::query_scalar("SELECT timestamp FROM scrobbles WHERE id = ?")
        .bind(ids[1])
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(still, 1_760_003_600);

    // A different track over the same ground is fine — it is not a duplicate of
    // anything.
    let edit = db.shift_listen_times(uid, &[ids[2]], -7200).await.unwrap();
    assert_eq!(edit.moved, 1);
}

/// Moving a listen out of its session regroups its own stretch before the
/// answer, and the sitting keeps its identity on the listen it opens with.
#[tokio::test]
async fn a_time_edit_regroups_and_keeps_the_identity() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    for (i, ts) in [1_760_000_000u64, 1_760_000_300, 1_760_000_600].iter().enumerate() {
        listen(&db, uid, None, &format!("T{i}"), "Massive Attack", *ts).await;
    }
    db.settle_sessions_now(uid).await.unwrap();

    let ids: Vec<i64> =
        sqlx::query_scalar("SELECT id FROM scrobbles WHERE user_id = ? ORDER BY timestamp")
            .bind(uid)
            .fetch_all(&db.pool)
            .await
            .unwrap();
    let before = db.list_sessions(uid, 50, 0).await.unwrap();
    assert_eq!(before.len(), 1);

    // Nudging one listen a minute leaves the run contiguous.
    let edit = db.shift_listen_times(uid, &[ids[2]], 60).await.unwrap();
    assert_eq!(edit.sessions_touched, 1);
    assert!(!edit.grouping_stale);
    assert_eq!(db.list_sessions(uid, 50, 0).await.unwrap().len(), 1);

    // Throwing it a day forward gives it a sitting of its own, already.
    let edit = db.shift_listen_times(uid, &[ids[2]], 86_400).await.unwrap();
    assert!(!edit.grouping_stale, "nothing is left stale any more");
    let after = db.list_sessions(uid, 50, 0).await.unwrap();
    assert_eq!(after.len(), 2);
    let kept = after.iter().find(|s| s.id == before[0].id).expect("the opening sitting stays");
    assert_eq!(kept.uuid, before[0].uuid);
    assert_eq!(kept.track_count, 2);
}

/// A sitting can be named and written about afterwards, and the people with no
/// account here are named too.
#[tokio::test]
async fn a_sitting_can_be_named_for_what_it_turned_out_to_be() {
    let db = testdb().await;
    let (me, them, chain) = patched_pair(&db).await;
    let spool = db.start_spool(them, None, &[me], &["Tobias".into(), "  ".into()]).await.unwrap();
    db.set_spool_membership(&spool, me, true).await.unwrap();

    let view = db.spool_detail(&spool, me).await.unwrap().unwrap();
    assert_eq!(view.guests, vec!["Tobias".to_string()], "a blank is not a person");
    assert_eq!(view.title, None);

    assert!(db
        .update_spool(&spool, them, Some(Some("The long one")), Some(Some("Ran to 3am.")), None)
        .await
        .unwrap());
    let view = db.spool_detail(&spool, me).await.unwrap().unwrap();
    assert_eq!(view.title.as_deref(), Some("The long one"));
    assert_eq!(view.notes.as_deref(), Some("Ran to 3am."));

    // Not the guests' — only the host names a sitting.
    assert!(!db.update_spool(&spool, me, Some(Some("Mine now")), None, None).await.unwrap());

    // A guest with no account is company like anybody else.
    listen(&db, them, Some(chain), "Teardrop", "Massive Attack", 1_760_000_000).await;
    let company: Option<String> = sqlx::query_scalar(
        "SELECT company FROM scrobbles WHERE user_id = ? AND title = 'Teardrop'",
    )
    .bind(them)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    let company = company.unwrap();
    assert!(company.contains("Tobias"), "got {company}");
    assert!(company.contains("ash"), "got {company}");
}

/// Correcting a capture's time is the cheapest fix in the application, and it
/// is only ever available while it is still an offer.
#[tokio::test]
async fn a_capture_can_be_re_timed_while_it_is_still_an_offer() {
    let db = testdb().await;
    let (me, them, chain) = patched_pair(&db).await;
    let spool = db.start_spool(them, None, &[me], &[]).await.unwrap();
    db.set_spool_membership(&spool, me, true).await.unwrap();
    listen(&db, them, Some(chain), "Teardrop", "Massive Attack", 1_760_000_000).await;

    let cap = db.spool_captures(me).await.unwrap().remove(0);
    assert_eq!(cap.played_at, 1_760_000_000);
    assert!(db.set_capture_time(me, cap.id, 1_760_003_600).await.unwrap());

    // And it is the corrected time that becomes the listen.
    db.settle_captures(me, &[cap.id], true).await.unwrap();
    let ts: i64 = sqlx::query_scalar(
        "SELECT timestamp FROM scrobbles WHERE user_id = ? AND source_name = 'Shared Spool'",
    )
    .bind(me)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(ts, 1_760_003_600);

    // Settled is past re-timing: it is a listen now, and `shift_listen_times`
    // is what moves one of those.
    assert!(!db.set_capture_time(me, cap.id, 1_760_007_200).await.unwrap());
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
            sqlx::query(ddl).execute(&pool).await.unwrap();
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

/// A capture re-timed still belongs to the play it came from.
///
/// The timeline matched captures to plays on `(played_at, title)`, and
/// `set_capture_time` exists precisely so a host's wrong clock can be
/// corrected — so the moment anybody used it, the offer stopped matching its
/// own play and the row read "not offered" while a Keep button should have
/// been on it. Found by re-timing one on a running instance, which is the only
/// place it could have been found.
#[tokio::test]
async fn re_timing_an_offer_does_not_orphan_it_from_its_play() {
    let db = testdb().await;
    let (me, them, chain) = patched_pair(&db).await;
    let spool = db.start_spool(them, None, &[me], &[]).await.unwrap();
    db.set_spool_membership(&spool, me, true).await.unwrap();
    listen(&db, them, Some(chain), "Teardrop", "Massive Attack", 1_760_000_000).await;

    let cap = db.spool_captures(me).await.unwrap().remove(0);
    assert!(db.set_capture_time(me, cap.id, 1_760_003_600).await.unwrap());

    let view = db.spool_detail(&spool, me).await.unwrap().unwrap();
    assert_eq!(view.plays.len(), 1);
    assert_eq!(
        view.plays[0].standing, "pending",
        "the offer is still yours to answer — correcting its clock said nothing about that"
    );
    assert_eq!(view.plays[0].capture_id, Some(cap.id));
}

/// A re-timed capture is still the offer for its play when the evening is
/// passed over again: "Hand the evening over again", widening someone's
/// presence and joining all run that pass, and it matched "already offered"
/// on the capture's (corrected) time, so it offered the play a second time
/// and accepting both made two listens of one play (#130).
#[tokio::test]
async fn re_timing_a_capture_does_not_make_the_evening_offer_it_again() {
    let db = testdb().await;
    let (me, them, chain) = patched_pair(&db).await;
    let spool = db.start_spool(them, None, &[me], &[]).await.unwrap();
    db.set_spool_membership(&spool, me, true).await.unwrap();
    listen(&db, them, Some(chain), "Teardrop", "Massive Attack", 1_760_000_000).await;

    let cap = db.spool_captures(me).await.unwrap().remove(0);
    assert!(db.set_capture_time(me, cap.id, 1_760_003_600).await.unwrap());
    let passes = db.reoffer_spool(&spool, them).await.unwrap().expect("the host's sitting");
    assert!(passes.iter().all(|(_, n)| *n == 0), "nothing new to offer: {passes:?}");
    assert_eq!(db.spool_captures(me).await.unwrap().len(), 1, "still one offer");

    // A second correction keeps the first original time, so it still matches.
    assert!(db.set_capture_time(me, cap.id, 1_760_007_200).await.unwrap());
    db.reoffer_spool(&spool, them).await.unwrap();
    assert_eq!(db.spool_captures(me).await.unwrap().len(), 1);
}

/// Two plays of one track in an evening take one offer each.
///
/// Nearest-time-wins is what separates them, and claiming each capture once is
/// what stops the second play taking the first's.
#[tokio::test]
async fn a_track_played_twice_gets_an_offer_each() {
    let db = testdb().await;
    let (me, them, chain) = patched_pair(&db).await;
    let spool = db.start_spool(them, None, &[me], &[]).await.unwrap();
    db.set_spool_membership(&spool, me, true).await.unwrap();
    listen(&db, them, Some(chain), "Teardrop", "Massive Attack", 1_760_000_000).await;
    listen(&db, them, Some(chain), "Teardrop", "Massive Attack", 1_760_007_200).await;

    let view = db.spool_detail(&spool, me).await.unwrap().unwrap();
    assert_eq!(view.plays.len(), 2);
    let ids: Vec<Option<i64>> = view.plays.iter().map(|p| p.capture_id).collect();
    assert!(ids.iter().all(Option::is_some), "both were offered");
    assert_ne!(ids[0], ids[1], "and the second play did not take the first's offer");
}

/// An offer re-timed and then accepted is still one row, not two.
///
/// The copy `settle_captures` writes carries the *corrected* time, so it no
/// longer shares a timestamp with the original — and matching the two on time
/// drew both, which is the doubling the whole timeline exists to avoid, in the
/// one case where it is least obvious. Matched on the offer's id instead, which
/// `settle_captures` writes into `source_id`.
#[tokio::test]
async fn a_re_timed_offer_accepted_is_still_one_row() {
    let db = testdb().await;
    let (me, them, chain) = patched_pair(&db).await;
    let spool = db.start_spool(them, None, &[me], &[]).await.unwrap();
    db.set_spool_membership(&spool, me, true).await.unwrap();
    listen(&db, them, Some(chain), "Teardrop", "Massive Attack", 1_760_000_000).await;

    let cap = db.spool_captures(me).await.unwrap().remove(0);
    db.set_capture_time(me, cap.id, 1_760_009_000).await.unwrap();
    db.settle_captures(me, &[cap.id], true).await.unwrap();

    // Two listens, by design — one per person in the room, and they now
    // disagree about the clock because one of them was corrected.
    let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM scrobbles WHERE joint_session_id = ?")
        .bind(&spool)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(rows, 2);

    let view = db.spool_detail(&spool, me).await.unwrap().unwrap();
    assert_eq!(
        view.plays.len(),
        1,
        "one play happened, so one row — the copy is the same play under a corrected clock"
    );
    assert_eq!(view.plays[0].standing, "accepted");
}

/// Saying when you left stops the room going on without you.
///
/// `present_until` was recorded and nothing narrowed on it: `state` said
/// whether you had answered the invitation and the window said when you were
/// actually in the room, and only the first was read. So somebody who had said
/// they left at ten went on being offered plays at eleven, and went on being
/// named in the company of the people still there.
#[tokio::test]
async fn saying_when_you_left_stops_the_captures_and_the_company() {
    let db = testdb().await;
    let (me, them, chain) = patched_pair(&db).await;
    let spool = db.start_spool(them, None, &[me], &[]).await.unwrap();
    db.set_spool_membership(&spool, me, true).await.unwrap();

    let start = Database::now_secs();
    listen(&db, them, Some(chain), "While I was there", "Massive Attack", start as u64 - 60).await;

    // "I went home a moment ago." State is untouched — leaving through the
    // banner is a different gesture, and this is a correction to the record.
    db.set_member_presence(&spool, me, None, Some(Some(start))).await.unwrap();

    listen(&db, them, Some(chain), "After I left", "Massive Attack", start as u64 + 600).await;

    let waiting: Vec<String> =
        db.spool_captures(me).await.unwrap().into_iter().map(|c| c.title).collect();
    assert_eq!(
        waiting,
        vec!["While I was there".to_string()],
        "a play from after you went home is not yours to answer"
    );

    let company: Option<String> = sqlx::query_scalar(
        "SELECT company FROM scrobbles WHERE user_id = ? AND title = 'After I left'",
    )
    .bind(them)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert!(
        !company.unwrap_or_default().contains("ash"),
        "and you are not named in the company of a play you were not there for"
    );

    // The play from while you *were* there still names you, because it was
    // true when it was taken — a company snapshot is a record of the room at
    // the time, not a view onto a list that keeps moving.
    let earlier: Option<String> = sqlx::query_scalar(
        "SELECT company FROM scrobbles WHERE user_id = ? AND title = 'While I was there'",
    )
    .bind(them)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert!(earlier.unwrap_or_default().contains("ash"));
}

/// And your own plays stop belonging to a sitting you have left.
#[tokio::test]
async fn a_play_after_you_went_home_is_not_part_of_the_sitting() {
    let db = testdb().await;
    let (me, them, chain) = patched_pair(&db).await;
    let spool = db.start_spool(them, None, &[me], &[]).await.unwrap();
    db.set_spool_membership(&spool, me, true).await.unwrap();

    let start = Database::now_secs();
    db.set_member_presence(&spool, me, None, Some(Some(start))).await.unwrap();
    listen(&db, me, Some(chain), "On my own now", "Burial", start as u64 + 600).await;

    let stamped: Option<String> = sqlx::query_scalar(
        "SELECT joint_session_id FROM scrobbles WHERE user_id = ? AND title = 'On my own now'",
    )
    .bind(me)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(stamped, None, "you were not in the room, so it was not a joint listen");
}

/// **An identifier a client sent has to reach the row, and nothing was
/// checking that it did.**
///
/// `mbid_release_group` was read three separate ways — out of a submitting
/// client's `additional_info`, out of a ListenBrainz export's `mbid_mapping`,
/// and off a Jellyfin/Emby session's `MusicBrainzReleaseGroup` — carried on
/// `Play`, and then handed to an insert whose column list did not mention it
/// and a table that had no such column. Three sources collecting a field that
/// went nowhere, for months, with nothing erroring to say so; CLAUDE.md
/// meanwhile described Jellyfin's copy as "a rate-limited lookup not made",
/// which it was not.
///
/// That is the shape this asserts against, so it is phrased about the **row**
/// rather than about the insert: a column added to `Play` and forgotten at the
/// bind site produces exactly the original bug and would pass any test that
/// only checked the struct. Reported by the Tapeout plugin's author, who could
/// see the fields going out and not coming back.
#[tokio::test]
async fn every_mbid_a_client_sends_reaches_the_row() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();

    let mut p = play("Kannalane", "A.R. Rahman", Database::now_secs() as u64);
    p.album = Some("Bombay".into());
    p.mbid_recording = Some("rec-1".into());
    p.mbid_release = Some("rel-1".into());
    p.mbid_artist = Some(vec!["art-1".into(), "art-2".into()]);
    p.mbid_release_group = Some("rg-1".into());
    p.mbid_release_track = Some("rt-1".into());
    p.mbid_work = Some("work-1".into());
    p.mbid_album_artist = Some(vec!["aa-1".into()]);
    p.isrc = Some("GBAYE0601498".into());
    let source_id = p.source_id.clone();

    db.save_scrobble(uid, &p, None, None, None, None, None, None, None, ListenDisposition::LIVE)
        .await
        .unwrap();

    let rows =
        db.get_recent_scrobbles(uid, 10, 0, None, None, None, None, None, None).await.unwrap();
    let row = rows.iter().find(|r| r.source_id == source_id).expect("the listen we just wrote");

    assert_eq!(row.mbid_recording.as_deref(), Some("rec-1"));
    assert_eq!(row.mbid_release.as_deref(), Some("rel-1"));
    assert_eq!(row.mbid_release_group.as_deref(), Some("rg-1"), "the one that was discarded");
    assert_eq!(row.mbid_release_track.as_deref(), Some("rt-1"));
    assert_eq!(row.mbid_work.as_deref(), Some("work-1"));
    assert_eq!(row.isrc.as_deref(), Some("GBAYE0601498"));

    // Both artist fields are JSON-encoded arrays, and they are separate facts:
    // on a compilation the record's credit and the track's disagree, which is
    // the whole reason the album artist is not a fallback for the performer.
    let performers: Vec<String> =
        serde_json::from_str(row.mbid_artist.as_deref().unwrap()).unwrap();
    let credited: Vec<String> =
        serde_json::from_str(row.mbid_album_artist.as_deref().unwrap()).unwrap();
    assert_eq!(performers, vec!["art-1", "art-2"]);
    assert_eq!(credited, vec!["aa-1"]);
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
            sqlx::query(ddl).execute(&pool).await.unwrap();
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

/// **Every write path folds the codec, because `save_scrobble` does.**
///
/// Each source quoted whatever its upstream called the format and stored it
/// raw — fooyin says `FLAC`, ffmpeg-derived paths say `flac` — so a history
/// held both spellings and they are two grouping keys. Folding it per source is
/// six places to remember and one to forget, which is why it happens at the
/// chokepoint instead.
///
/// Asserted on the **stored row**, not on `AudioQuality::normalise`, because
/// the failure being guarded is a write path that does not call it.
#[tokio::test]
async fn one_codec_spelling_reaches_the_row_whatever_the_source_said() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();

    let q = AudioQuality {
        // As a media server hands them over, untouched.
        codec: Some("FLAC".into()),
        container: Some("  Ogg  ".into()),
        delivery_codec: Some("AAC".into()),
        format_type: Some("DSD".into()),
        ..Default::default()
    };
    let p = play("Xtal", "Aphex Twin", Database::now_secs() as u64);
    let source_id = p.source_id.clone();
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

    let rows =
        db.get_recent_scrobbles(uid, 10, 0, None, None, None, None, None, None).await.unwrap();
    let row = rows.iter().find(|r| r.source_id == source_id).unwrap();
    assert_eq!(row.codec.as_deref(), Some("flac"));
    assert_eq!(row.container.as_deref(), Some("ogg"), "trimmed as well as folded");
    assert_eq!(row.delivery_codec.as_deref(), Some("aac"));
    // The one that was never merely cosmetic: `FIDELITY_KNOWN` and the badge
    // both compare this to a lowercase literal, so an uppercase spelling was
    // filed as neither DSD nor known.
    assert_eq!(row.format_type.as_deref(), Some("dsd"));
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
    let n = N.fetch_add(1, Ordering::SeqCst);
    let path = std::env::temp_dir().join(format!("td-codeccase-{}-{}.db", std::process::id(), n));
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{}", path.display(), suffix));
    }
    let url = format!("sqlite:{}", path.display());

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
        sqlx::query("UPDATE scrobbles SET codec = 'FLAC' WHERE id = 1")
            .execute(&db.pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM app_settings WHERE key = 'codec_casing_folded'")
            .execute(&db.pool)
            .await
            .unwrap();
        let mixed: (i64,) = sqlx::query_as("SELECT COUNT(DISTINCT codec) FROM scrobbles")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(mixed.0, 2, "two spellings of one format, as an old history holds them");
    }

    // Reopening runs the pass.
    {
        let db = Database::new(&url, Arc::new(SecretBox::test_key())).await.unwrap();
        let spellings: Vec<(String,)> =
            sqlx::query_as("SELECT DISTINCT codec FROM scrobbles WHERE codec IS NOT NULL")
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
    let n = N.fetch_add(1, Ordering::SeqCst);
    let path = std::env::temp_dir().join(format!("td-unclass-{}-{}.db", std::process::id(), n));
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{}", path.display(), suffix));
    }
    let url = format!("sqlite:{}", path.display());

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
        sqlx::query(
            "UPDATE scrobbles SET format_type = NULL, quality_score = 30.0,
                    is_lossless = CASE WHEN title = 'Ageispolis' THEN 0 ELSE NULL END",
        )
        .execute(&db.pool)
        .await
        .unwrap();
        sqlx::query("DELETE FROM app_settings WHERE key = 'ingest_quality_classified'")
            .execute(&db.pool)
            .await
            .unwrap();
    }

    {
        let db = Database::new(&url, Arc::new(SecretBox::test_key())).await.unwrap();
        let rows: Vec<(String, i64, Option<String>, Option<bool>, Option<f64>)> = sqlx::query_as(
            "SELECT title, skipped, format_type, is_lossless, quality_score
               FROM scrobbles ORDER BY timestamp",
        )
        .fetch_all(&db.pool)
        .await
        .unwrap();
        assert_eq!(rows.len(), 3);

        let (_, skipped, fmt, lossless, score) = &rows[0];
        assert_eq!(*skipped, 0);
        assert_eq!(fmt.as_deref(), Some("pcm"));
        assert_eq!(*lossless, Some(true), "derived from the codec");
        assert_eq!(*score, Some(100.0), "16/44.1 lossless, where it was stored as 30");

        let (_, skipped, fmt, _, score) = &rows[1];
        assert_eq!(*skipped, 1, "the skipped one");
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

/// **A cover a player offers fills the listens that have none, and only those.**
///
/// `artwork_url` is the artwork backfill's queue and the album page reads it
/// back, so a sleeve that arrives with the listens is served by the path that
/// already exists. Three rules, and each fails differently:
///
/// * the `artwork_url = ''` **tombstone is overwritten**, which is the point
///   rather than an oversight — it means "asked every provider, nobody had a
///   picture", and the premise here is that the listener's own file does;
/// * a listen that already carries a cover is **left alone**, so a provider's
///   answer, a shelf sleeve or a later upload is not trampled;
/// * and **skips are filled**, because artwork is not a count and a skipped
///   listen showing a lettered tile beside its neighbours would be the odd one
///   out for no reason anybody could see.
#[tokio::test]
async fn a_library_cover_fills_only_the_listens_that_have_none() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    let now = Database::now_secs() as u64;

    // Four listens of one record: nothing, a tombstone, a cover already, and a
    // skip with nothing.
    for (i, (art, skipped)) in
        [(None, false), (Some(""), false), (Some("/held.jpg"), false), (None, true)]
            .into_iter()
            .enumerate()
    {
        let mut p = play("Xtal", "Aphex Twin", now - 900 + i as u64 * 100);
        p.album = Some("Selected Ambient Works".into());
        let source_id = p.source_id.clone();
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
            ListenDisposition { imported: false, skipped, skip_unknown: false, short: false },
        )
        .await
        .unwrap();
        if let Some(a) = art {
            sqlx::query("UPDATE scrobbles SET artwork_url = ? WHERE source_id = ?")
                .bind(a)
                .bind(&source_id)
                .execute(&db.pool)
                .await
                .unwrap();
        }
    }
    // And one of a different record, which must not be touched.
    let mut other = play("Ageispolis", "Aphex Twin", now - 50);
    other.album = Some("Untrue".into());
    db.save_scrobble(
        uid,
        &other,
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

    let n = db
        .set_album_artwork_from_library(
            uid,
            "  aphex twin  ",
            "Selected Ambient Works",
            "/mine.jpg",
        )
        .await
        .unwrap();
    assert_eq!(n, 3, "the empty one, the tombstone and the skip — not the one already covered");

    let rows: Vec<(String, i64, Option<String>)> =
        sqlx::query_as("SELECT title, skipped, artwork_url FROM scrobbles ORDER BY timestamp")
            .fetch_all(&db.pool)
            .await
            .unwrap();
    assert_eq!(rows[0].2.as_deref(), Some("/mine.jpg"));
    assert_eq!(rows[1].2.as_deref(), Some("/mine.jpg"), "the tombstone is not a refusal");
    assert_eq!(rows[2].2.as_deref(), Some("/held.jpg"), "a cover already there wins");
    assert_eq!(rows[3].1, 1);
    assert_eq!(rows[3].2.as_deref(), Some("/mine.jpg"), "a skip carries artwork like any other");
    assert_eq!(rows[4].2, None, "another record entirely");
}

/// **"Do you need this from me" is not "what should I show".**
///
/// The obvious implementation reuses `album_artwork`, which excludes skips
/// because its job is picking a cover to display. An album whose only listens
/// are skips would then answer "nothing held" for ever, and a client that
/// trusts the answer re-uploads the same sleeve on every run.
///
/// A cover set by hand counts too: the album page prefers one of those over
/// everything the listens carry, so answering `false` would invite a picture
/// that would never be shown.
#[tokio::test]
async fn the_held_check_sees_a_skip_and_a_hand_set_cover() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    let now = Database::now_secs() as u64;

    // An album known only from a skip, which does carry a cover.
    let mut p = play("Xtal", "Aphex Twin", now - 500);
    p.album = Some("Selected Ambient Works".into());
    let sid = p.source_id.clone();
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
        ListenDisposition { imported: false, skipped: true, skip_unknown: false, short: false },
    )
    .await
    .unwrap();
    assert!(
        !db.album_art_held(uid, "Aphex Twin", "Selected Ambient Works").await.unwrap(),
        "nothing yet"
    );
    sqlx::query("UPDATE scrobbles SET artwork_url = '/mine.jpg' WHERE source_id = ?")
        .bind(&sid)
        .execute(&db.pool)
        .await
        .unwrap();
    assert!(
        db.album_art_held(uid, "aphex twin", "  selected ambient works ").await.unwrap(),
        "a skip's cover is still a cover — otherwise the same sleeve is sent every run"
    );

    // A record with no listens carrying artwork, but a cover set by hand.
    let mut q = play("Archangel", "Burial", now - 100);
    q.album = Some("Untrue".into());
    db.save_scrobble(uid, &q, None, None, None, None, None, None, None, ListenDisposition::LIVE)
        .await
        .unwrap();
    assert!(!db.album_art_held(uid, "Burial", "Untrue").await.unwrap());
    let e = db.upsert_entity("release", "Untrue", "Burial", None).await.unwrap();
    db.set_entity_image(e, Some("/by-hand.jpg")).await.unwrap();
    assert!(
        db.album_art_held(uid, "Burial", "Untrue").await.unwrap(),
        "the album page prefers a hand-set cover, so a client must not be asked for one"
    );

    // And another user's listens are not this user's answer.
    let other = db.create_user("noor", None, "pw", "user").await.unwrap();
    assert!(!db.album_art_held(other, "Aphex Twin", "Selected Ambient Works").await.unwrap());
}

// ── Library ratings, and the threshold that turns them into loves ──────────

/// A user with a library source and one listen already in the history.
async fn rated_deck(db: &Database) -> (i64, i64) {
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    let source = db
        .create_source(uid, "plex", "Front room", true, "http://plex", "{}", None, None, "{}")
        .await
        .unwrap();
    (uid, source)
}

fn rating(kind: &str, artist: &str, name: &str, value: f32, max: f32) -> IncomingRating {
    IncomingRating {
        kind: kind.into(),
        remote_id: format!("{kind}-{name}"),
        artist: artist.into(),
        name: name.into(),
        album: None,
        mbid: None,
        rating: Some(crate::ratings::Rating::new(value, crate::ratings::SourceScale::new(max))),
        starred: false,
        rated_at: None,
    }
}

/// The number the server gave survives the round trip, and so does what it was
/// out of.
///
/// Storing a normalised value instead would be unrecoverable: a bare `0.8` can
/// no longer say whether the person clicked four stars out of five or eight out
/// of ten, and if the reading of a server's field ever turns out to be wrong
/// there is nothing left to re-derive from. Same call `artist_credit`,
/// `timestamp_original` and `spotify_track_id` all make.
#[tokio::test]
async fn a_rating_is_stored_as_the_server_gave_it_and_not_as_a_fraction() {
    let db = testdb().await;
    let (uid, source) = rated_deck(&db).await;

    db.upsert_library_ratings(
        uid,
        source,
        "plex",
        &[
            rating("recording", "Burial", "Archangel", 7.0, 10.0),
            rating("recording", "Aphex Twin", "Xtal", 4.0, 5.0),
        ],
    )
    .await
    .unwrap();

    let rows = db.list_library_ratings(uid, 50).await.unwrap();
    let arch = rows.iter().find(|r| r.name == "Archangel").expect("Archangel");
    assert_eq!(arch.rating, Some(7.0), "seven, not 0.7 and not three and a half");
    assert_eq!(arch.scale_max, 10.0, "and out of ten, or the seven means nothing");

    let xtal = rows.iter().find(|r| r.name == "Xtal").expect("Xtal");
    assert_eq!(xtal.rating, Some(4.0));
    assert_eq!(xtal.scale_max, 5.0, "a five-point scale is kept as one");

    // Both are the same verdict, and only the fraction says so.
    assert!((arch.fraction() - 0.7).abs() < 0.001);
    assert!((xtal.fraction() - 0.8).abs() < 0.001);
}

/// Re-pulling tracks the server rather than piling up.
///
/// The server is the authority on its own ratings and this table is a copy of
/// them, so a rating raised there is raised here — and a second pull of an
/// unchanged library leaves exactly what the first one did.
#[tokio::test]
async fn a_second_pull_updates_a_rating_rather_than_duplicating_it() {
    let db = testdb().await;
    let (uid, source) = rated_deck(&db).await;

    db.upsert_library_ratings(
        uid,
        source,
        "plex",
        &[rating("recording", "Burial", "Archangel", 4.0, 10.0)],
    )
    .await
    .unwrap();
    db.upsert_library_ratings(
        uid,
        source,
        "plex",
        &[rating("recording", "Burial", "Archangel", 9.0, 10.0)],
    )
    .await
    .unwrap();

    let rows = db.list_library_ratings(uid, 50).await.unwrap();
    assert_eq!(rows.len(), 1, "one row, not two");
    assert_eq!(rows[0].rating, Some(9.0), "and it is what the server says now");
}

/// One threshold means the same thing on a server that counts to ten and one
/// that counts to five.
///
/// This is the whole reason the source's scale is stored beside the number. The
/// two ratings below are both four-out-of-five and both must land; the two
/// beside them are both three-out-of-five and neither may.
#[tokio::test]
async fn one_threshold_reads_the_same_across_servers_that_count_differently() {
    let db = testdb().await;
    let (uid, source) = rated_deck(&db).await;

    // Distinct timestamps, because `listen` derives its `source_id` from one
    // and `save_scrobble` dedups on it — four listens at one second is one
    // listen, which is the dedup working rather than a fixture detail.
    for (i, (artist, title)) in [
        ("Burial", "Archangel"),
        ("Aphex Twin", "Xtal"),
        ("Neu!", "Hallogallo"),
        ("Can", "Vitamin C"),
    ]
    .into_iter()
    .enumerate()
    {
        listen(&db, uid, None, title, artist, 1_760_000_000 + i as u64 * 300).await;
    }
    db.upsert_library_ratings(
        uid,
        source,
        "plex",
        &[
            rating("recording", "Burial", "Archangel", 8.0, 10.0), // 4/5 on a ten-point server
            rating("recording", "Aphex Twin", "Xtal", 4.0, 5.0),   // 4/5 on a five-point one
            rating("recording", "Neu!", "Hallogallo", 6.0, 10.0),  // 3/5
            rating("recording", "Can", "Vitamin C", 3.0, 5.0),     // 3/5
        ],
    )
    .await
    .unwrap();

    let rule = LoveRule::new(crate::ratings::DisplayScale::Five.fraction_of(4.0), false);
    let report = db.apply_rating_loves(uid, rule, false).await.unwrap();
    assert_eq!(report.qualifying, 2, "the two four-star ratings, whatever they were out of");
    assert_eq!(report.loved, 2);

    let loved = db.loves_detailed(uid).await.unwrap();
    let names: std::collections::BTreeSet<&str> = loved.iter().map(|l| l.name.as_str()).collect();
    assert_eq!(names, ["Archangel", "Xtal"].into_iter().collect());
}

/// **The rule everything rests on: a love somebody made by hand is never
/// withdrawn.**
///
/// Moving the threshold is meant to be a knob — try it at four stars, then at
/// five — and every setting withdraws what the last one derived. If that reach
/// extended to a love that was *pressed*, a slider would be quietly deleting
/// statements the person made, and on a recording it would already have been
/// mirrored to Last.fm.
///
/// Two halves, and both are asserted here because either alone passes for the
/// wrong reason: a derived love **is** taken back when its rating stops
/// clearing the bar, and a hand-made one is not, even when its rating says
/// exactly the same thing.
#[tokio::test]
async fn raising_the_threshold_takes_back_only_what_it_gave() {
    let db = testdb().await;
    let (uid, source) = rated_deck(&db).await;

    listen(&db, uid, None, "Archangel", "Burial", 1_760_000_100).await;
    listen(&db, uid, None, "Xtal", "Aphex Twin", 1_760_000_200).await;

    // Loved by hand, and rated the same as the other one. `set_love` is what
    // the loves endpoint calls, so this row carries no source.
    let by_hand = db.upsert_entity("recording", "Xtal", "Aphex Twin", None).await.unwrap();
    db.set_love(uid, by_hand, true).await.unwrap();

    db.upsert_library_ratings(
        uid,
        source,
        "plex",
        &[
            rating("recording", "Burial", "Archangel", 8.0, 10.0),
            rating("recording", "Aphex Twin", "Xtal", 8.0, 10.0),
        ],
    )
    .await
    .unwrap();

    // Four stars: the derived one is made, the hand-made one is left alone.
    let four = LoveRule::new(crate::ratings::DisplayScale::Five.fraction_of(4.0), false);
    let report = db.apply_rating_loves(uid, four, false).await.unwrap();
    assert_eq!(report.loved, 1, "only Archangel is new");
    assert_eq!(report.already, 1, "Xtal was already loved and stays as it was");

    // Now five stars, which neither rating clears.
    let five = LoveRule::new(1.0, false);
    let report = db.apply_rating_loves(uid, five, false).await.unwrap();
    assert_eq!(report.withdrawn, 1, "the derived love goes back");

    let loved = db.loves_detailed(uid).await.unwrap();
    let names: Vec<&str> = loved.iter().map(|l| l.name.as_str()).collect();
    assert_eq!(names, ["Xtal"], "and the one somebody pressed is still there");
}

/// A rating on something never played is kept, and is not a love.
///
/// The rule `loves_pull` already states in as many words: loves point at
/// entities, entities are things you actually listened to, and manufacturing
/// rows for records with no listens behind them puts things on the Loved page
/// that render as a column of zeroes. The rating itself is real data off the
/// user's own library and is kept — what must not happen is it silently going
/// missing from *both* places, so the count comes back as `unmatched`.
#[tokio::test]
async fn a_rating_on_something_never_played_is_kept_and_not_loved() {
    let db = testdb().await;
    let (uid, source) = rated_deck(&db).await;

    listen(&db, uid, None, "Archangel", "Burial", 1_760_000_100).await;
    db.upsert_library_ratings(
        uid,
        source,
        "plex",
        &[
            rating("recording", "Burial", "Archangel", 10.0, 10.0),
            rating("recording", "Someone Else", "Never Played", 10.0, 10.0),
        ],
    )
    .await
    .unwrap();

    let report = db.apply_rating_loves(uid, LoveRule::new(0.8, false), false).await.unwrap();
    assert_eq!(report.qualifying, 2);
    assert_eq!(report.matched, 1);
    assert_eq!(report.unmatched, 1, "stated rather than silently absent");
    assert_eq!(report.loved, 1);

    // And the rating is still on file — it is a fact about their library.
    let rows = db.list_library_ratings(uid, 50).await.unwrap();
    assert_eq!(rows.len(), 2);
}

/// A preview writes nothing at all, including no entities.
///
/// `upsert_entity` *creates*, so a dry run that reached for it would leave rows
/// behind for every rating it was asked to consider. A preview that created
/// things would not be a preview.
#[tokio::test]
async fn a_preview_writes_nothing() {
    let db = testdb().await;
    let (uid, source) = rated_deck(&db).await;

    listen(&db, uid, None, "Archangel", "Burial", 1_760_000_100).await;
    db.upsert_library_ratings(
        uid,
        source,
        "plex",
        &[rating("recording", "Burial", "Archangel", 10.0, 10.0)],
    )
    .await
    .unwrap();

    let before: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM entities").fetch_one(&db.pool).await.unwrap();

    let report = db.apply_rating_loves(uid, LoveRule::new(0.8, false), true).await.unwrap();
    assert!(report.dry_run);
    assert_eq!(report.loved, 1, "it still says what would happen");

    let after: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM entities").fetch_one(&db.pool).await.unwrap();
    assert_eq!(before, after, "and created nothing while saying it");
    assert!(db.loves_detailed(uid).await.unwrap().is_empty(), "and loved nothing");
}

/// A favourite carries no scale, so no threshold applies to it — and its own
/// switch is what governs it.
#[tokio::test]
async fn a_favourite_is_a_love_without_a_threshold() {
    let db = testdb().await;
    let (uid, source) = rated_deck(&db).await;

    listen(&db, uid, None, "Teardrop", "Massive Attack", 1_760_000_100).await;
    let starred = IncomingRating {
        kind: "recording".into(),
        remote_id: "jf-1".into(),
        artist: "Massive Attack".into(),
        name: "Teardrop".into(),
        album: None,
        mbid: None,
        // Jellyfin's usual state: a heart and no number at all.
        rating: None,
        starred: true,
        rated_at: None,
    };
    db.upsert_library_ratings(uid, source, "jellyfin", &[starred]).await.unwrap();

    // Full marks demanded, and it still lands — there is no scale to fall short
    // of.
    let report = db.apply_rating_loves(uid, LoveRule::new(1.0, true), false).await.unwrap();
    assert_eq!(report.loved, 1);

    // And with stars excluded it does not, which is what makes the switch real.
    let report = db.apply_rating_loves(uid, LoveRule::new(1.0, false), false).await.unwrap();
    assert_eq!(report.withdrawn, 1);
    assert!(db.loves_detailed(uid).await.unwrap().is_empty());
}

/// Forgetting the ratings does not un-love anything.
///
/// A love already made is a statement that was made. Taking those back is what
/// raising the threshold and applying does, which is a separate and visible
/// act — and it is the one that reports how many it withdrew.
#[tokio::test]
async fn forgetting_the_ratings_leaves_the_loves_alone() {
    let db = testdb().await;
    let (uid, source) = rated_deck(&db).await;

    listen(&db, uid, None, "Archangel", "Burial", 1_760_000_100).await;
    db.upsert_library_ratings(
        uid,
        source,
        "plex",
        &[rating("recording", "Burial", "Archangel", 10.0, 10.0)],
    )
    .await
    .unwrap();
    db.apply_rating_loves(uid, LoveRule::new(0.8, false), false).await.unwrap();
    assert_eq!(db.loves_detailed(uid).await.unwrap().len(), 1);

    db.clear_library_ratings(uid).await.unwrap();
    assert!(db.list_library_ratings(uid, 50).await.unwrap().is_empty());
    assert_eq!(db.loves_detailed(uid).await.unwrap().len(), 1, "the love is still there");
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
            sqlx::query(ddl).execute(&pool).await.unwrap();
        }
        pool.close().await;
    }

    let db = Database::new(&format!("sqlite:{}", path.display()), Arc::new(SecretBox::test_key()))
        .await
        .expect("an existing database opens");

    // The love that predates the column is still there, and reads NULL — which
    // is the honest value: it was not derived from a rating, so no threshold
    // may ever take it back.
    let source: Option<String> =
        sqlx::query_scalar("SELECT source FROM loves WHERE user_id = 1 AND entity_id = 1")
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

// ── Artist pictures are per person (v0.124.0) ──

/// One person's choice changes what they see and nothing anybody else sees;
/// someone who chose nothing keeps the shared picture the backfill found.
#[tokio::test]
async fn an_artist_picture_choice_is_seen_only_by_whoever_made_it() {
    let db = testdb().await;
    let ash = db.create_user("ash", None, "pw", "admin").await.unwrap();
    let kim = db.create_user("kim", None, "pw", "user").await.unwrap();
    db.upsert_artist("The Marías", Some("https://cdn-images.dzcdn.net/a.jpg"), None).await.unwrap();
    let id = db.artist_row_id("The Marías").await.unwrap().unwrap();
    let names = vec!["The Marías".to_string()];

    let pick = NewArtistPicture {
        source: "link",
        source_ref: None,
        image_key: "https://example.com/mine.jpg",
        provider: None,
        url: "https://example.com/mine.jpg",
    };
    db.set_artist_picture(ash, id, "portrait", &pick).await.unwrap();

    let key = Database::artist_key("The Marías");
    let mine = db.artist_images(ash, &names).await.unwrap();
    let theirs = db.artist_images(kim, &names).await.unwrap();
    assert_eq!(mine.get(&key).map(String::as_str), Some("https://example.com/mine.jpg"));
    assert_eq!(theirs.get(&key).map(String::as_str), Some("https://cdn-images.dzcdn.net/a.jpg"));

    // A portrait choice is not a wide one.
    assert!(db.artist_landscapes(ash, &names).await.unwrap().is_empty());
    db.set_artist_picture(kim, id, "wide", &pick).await.unwrap();
    assert_eq!(db.artist_landscapes(kim, &names).await.unwrap().len(), 1);
    assert!(db.artist_landscapes(ash, &names).await.unwrap().is_empty());

    // Clearing goes back to the shared one, and hands back what it removed.
    let gone = db.clear_artist_picture(ash, id, "portrait").await.unwrap().unwrap();
    assert_eq!(gone.source, "link");
    let mine = db.artist_images(ash, &names).await.unwrap();
    assert_eq!(mine.get(&key).map(String::as_str), Some("https://cdn-images.dzcdn.net/a.jpg"));
}

/// The pictures set by hand on the shared row before v0.124.0 become the
/// admin's, and the row goes back to automatic — while what the backfill wrote
/// (the library proxy, a Deezer link) stays shared.
#[tokio::test]
async fn hand_set_shared_pictures_move_to_the_admin() {
    let db = testdb().await;
    let _member = db.create_user("kim", None, "pw", "user").await.unwrap();
    let admin = db.create_user("ash", None, "pw", "admin").await.unwrap();
    for name in ["Uploaded", "Pasted", "Proxied", "Deezered"] {
        db.upsert_artist(name, None, None).await.unwrap();
    }
    let id = |n: &str| {
        let db = &db;
        let n = n.to_string();
        async move { db.artist_row_id(&n).await.unwrap().unwrap() }
    };
    let (up, pasted, proxied, deezered) =
        (id("Uploaded").await, id("Pasted").await, id("Proxied").await, id("Deezered").await);
    let set = |aid: i64, col: &'static str, url: String| {
        let db = &db;
        async move {
            sqlx::query(&format!("UPDATE artists SET {col} = ? WHERE id = ?"))
                .bind(url)
                .bind(aid)
                .execute(&db.pool)
                .await
                .unwrap();
        }
    };
    set(up, "image_url", "/api/v1/art/upload/0123456789abcdef01234567.jpg".into()).await;
    set(pasted, "image_url", "https://example.com/band.jpg".into()).await;
    set(pasted, "landscape_url", "https://example.com/wide.jpg".into()).await;
    set(proxied, "image_url", format!("/api/v1/artists/img/{proxied}")).await;
    set(
        deezered,
        "image_url",
        "https://e-cdns-images.dzcdn.net/images/artist/x/500x500.jpg".into(),
    )
    .await;

    assert_eq!(db.move_hand_set_artist_pictures().await.unwrap(), Some(3));

    let p = db.artist_picture(admin, up, "portrait").await.unwrap().unwrap();
    assert_eq!(p.source, "upload");
    let p = db.artist_picture(admin, pasted, "portrait").await.unwrap().unwrap();
    assert_eq!((p.source.as_str(), p.url.as_str()), ("link", "https://example.com/band.jpg"));
    assert!(db.artist_picture(admin, pasted, "wide").await.unwrap().is_some());
    assert!(db.artist_picture(admin, proxied, "portrait").await.unwrap().is_none());
    assert!(db.artist_picture(admin, deezered, "portrait").await.unwrap().is_none());

    // The moved ones are gone from the shared row; the automatic ones stay.
    let urls = |aid| db.artist_picture_urls(aid);
    assert_eq!(urls(up).await.unwrap().unwrap(), (None, None));
    assert_eq!(urls(pasted).await.unwrap().unwrap(), (None, None));
    assert!(urls(proxied).await.unwrap().unwrap().0.is_some());
    assert!(urls(deezered).await.unwrap().unwrap().0.is_some());

    // Running again moves nothing.
    assert_eq!(db.move_hand_set_artist_pictures().await.unwrap(), Some(0));
}

#[tokio::test]
async fn with_no_admin_yet_nothing_moves() {
    let db = testdb().await;
    db.upsert_artist("Pasted", Some("https://example.com/band.jpg"), None).await.unwrap();
    assert_eq!(db.move_hand_set_artist_pictures().await.unwrap(), None);
}

/// A picture chosen from a server goes when the server does — the proxy could
/// only ever answer it with a fallback.
#[tokio::test]
async fn deleting_a_source_clears_the_pictures_chosen_from_it() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "admin").await.unwrap();
    let src = db
        .create_source(
            uid,
            "plex",
            "Den",
            true,
            "http://plex",
            r#"{"token":"t"}"#,
            None,
            None,
            "{}",
        )
        .await
        .unwrap();
    db.upsert_artist("Arca", None, None).await.unwrap();
    let id = db.artist_row_id("Arca").await.unwrap().unwrap();
    let pick = NewArtistPicture {
        source: "plex",
        source_ref: Some(src),
        image_key: "/library/metadata/1/thumb/2",
        provider: None,
        url: "/api/v1/artists/1/pictures/portrait?v=1",
    };
    db.set_artist_picture(uid, id, "portrait", &pick).await.unwrap();
    assert!(db.delete_source(uid, src).await.unwrap());
    assert!(db.artist_picture(uid, id, "portrait").await.unwrap().is_none());
}

#[test]
fn what_counts_as_a_hand_set_picture() {
    use super::pictures::hand_set_source;
    assert_eq!(hand_set_source("portrait", "/api/v1/art/upload/ab.jpg"), Some("upload"));
    assert_eq!(hand_set_source("portrait", "https://example.com/a.jpg"), Some("link"));
    assert_eq!(hand_set_source("portrait", "/api/v1/art/914"), Some("link"));
    assert_eq!(hand_set_source("portrait", "/api/v1/artists/img/12"), None);
    assert_eq!(hand_set_source("portrait", "https://cdn-images.dzcdn.net/images/a.jpg"), None);
    assert_eq!(hand_set_source("portrait", "https://dzcdn.net.evil.example/a.jpg"), Some("link"));
    assert_eq!(hand_set_source("portrait", "  "), None);
    // Nothing fills a wide picture automatically, so every one was a choice.
    assert_eq!(hand_set_source("wide", "https://cdn-images.dzcdn.net/images/a.jpg"), Some("link"));
}

/// `with` cuts a credit only as "(with …)", and `vs.` never does: both are
/// inside real names.
#[test]
fn a_bracketed_with_is_a_credit_and_a_bare_one_is_a_name() {
    for (sent, want) in [
        ("Silk City (with Dua Lipa)", vec!["Silk City", "Dua Lipa"]),
        ("Silk City (With Dua Lipa)", vec!["Silk City", "Dua Lipa"]),
        ("A (with B) feat. C", vec!["A", "B", "C"]),
        ("A (with B (UK))", vec!["A", "B (UK)"]),
        // `&` is not cut, so the guests stay one name, as after "feat.".
        ("A (with B & C)", vec!["A", "B & C"]),
        ("Dancing with Ghosts", vec!["Dancing with Ghosts"]),
        ("A (without B)", vec!["A (without B)"]),
        ("House vs. Hurricane", vec!["House vs. Hurricane"]),
    ] {
        assert_eq!(split_credit(sent), want, "{sent}");
    }
}

/// A joined credit is stored as one primary plus everyone credited, and still
/// forwarded as the client named it.
///
/// This is the Navidrome-plugin shape: `artist_name` is the display string
/// "Lady Gaga, Bruno Mars" and `artist_names` the real list. Before
/// `normalise_credit` the display string became `scrobbles.artist`, so the
/// history, search and the album grouping showed one artist who does not
/// exist, and `scrobble_artists` credited that phantom first.
#[tokio::test]
async fn a_joined_credit_stores_a_primary_and_forwards_the_original() {
    let db = testdb().await;
    let uid = db.create_user("kit", None, "x", "user").await.unwrap();

    let mut listed = play("Die With A Smile", "Lady Gaga, Bruno Mars", 1_000);
    listed.artists = Some(vec!["Lady Gaga".into(), "Bruno Mars".into()]);
    let split = play("Get Lucky", "Daft Punk feat. Pharrell Williams", 2_000);
    let band = play("Mrs. Robinson", "Simon & Garfunkel", 3_000);
    for p in [&listed, &split, &band] {
        db.save_scrobble(uid, p, None, None, None, None, None, None, None, ListenDisposition::LIVE)
            .await
            .unwrap();
    }

    let stored: Vec<(String, Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT artist, artist_display, artist_credit FROM scrobbles ORDER BY timestamp",
    )
    .fetch_all(&db.pool)
    .await
    .unwrap();
    assert_eq!(
        stored,
        vec![
            (
                "Lady Gaga".into(),
                Some("Lady Gaga, Bruno Mars".into()),
                Some("Lady Gaga; Bruno Mars".into())
            ),
            (
                "Daft Punk".into(),
                Some("Daft Punk feat. Pharrell Williams".into()),
                Some("Daft Punk; Pharrell Williams".into())
            ),
            ("Simon & Garfunkel".into(), None, None),
        ]
    );

    // Both are credited, and nobody called "Lady Gaga, Bruno Mars" is.
    assert_eq!(db.artist_plays(uid, "Bruno Mars").await.unwrap(), 1);
    assert_eq!(db.artist_plays(uid, "Lady Gaga").await.unwrap(), 1);
    assert_eq!(db.artist_plays(uid, "Lady Gaga, Bruno Mars").await.unwrap(), 0);

    // A featured artist is still findable: search offers both real names
    // and never the joined string, and the history filter matches the credit.
    let (found, _, _) = db.search_library(uid, "bruno", 10).await.unwrap();
    assert_eq!(found.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(), ["Bruno Mars"]);
    for who in ["Bruno Mars", "pharrell"] {
        let rows = db
            .get_recent_scrobbles(uid, 10, 0, Some(who), None, None, None, None, None)
            .await
            .unwrap();
        assert_eq!(rows.len(), 1, "history filtered by {who}");
    }

    // Forwarding is unchanged: Last.fm gets the string it always got.
    let pending: Vec<String> =
        db.get_pending_scrobbles().await.unwrap().into_iter().map(|p| p.play.artist).collect();
    assert_eq!(
        pending,
        ["Lady Gaga, Bruno Mars", "Daft Punk feat. Pharrell Williams", "Simon & Garfunkel"]
    );
}

/// The history pass: listens stored before `normalise_credit` existed get the
/// split a new listen would, and are re-credited so the phantom joined artist
/// disappears from the charts.
#[tokio::test]
async fn the_sanitiser_splits_joined_credits_already_in_the_history() {
    let db = testdb().await;
    let uid = db.create_user("kit", None, "x", "user").await.unwrap();

    // Written the way the old insert did: the joined string is the artist and
    // is credited in `scrobble_artists` as if it were a person.
    let old = |title: &str, artist: &str, credit: Option<&str>, ts: i64| {
        let (db, title, artist, credit) =
            (&db, title.to_string(), artist.to_string(), credit.map(str::to_string));
        async move {
            sqlx::query(
                "INSERT INTO scrobbles (user_id, title, artist, artist_credit, timestamp,
                                        source_id, source_name, status)
                 VALUES (?, ?, ?, ?, ?, ?, 'old', 'pending')",
            )
            .bind(uid)
            .bind(&title)
            .bind(&artist)
            .bind(&credit)
            .bind(ts)
            .bind(format!("old-{ts}"))
            .execute(&db.pool)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO scrobble_artists (scrobble_id, artist_key, name, position)
                 SELECT id, LOWER(artist), artist, 0 FROM scrobbles WHERE source_id = ?",
            )
            .bind(format!("old-{ts}"))
            .execute(&db.pool)
            .await
            .unwrap();
        }
    };
    old("Die With A Smile", "Lady Gaga, Bruno Mars", Some("Lady Gaga; Bruno Mars"), 1).await;
    old("Die With A Smile", "Lady Gaga, Bruno Mars", Some("Lady Gaga; Bruno Mars"), 2).await;
    old("Get Lucky", "Daft Punk feat. Pharrell Williams", None, 3).await;
    old("Mrs. Robinson", "Simon & Garfunkel", None, 4).await;
    old("Xtal", "Aphex Twin", None, 5).await;
    // What the older featured-credit fold left behind: the primary already
    // in `artist`, the whole string in the credit, credited as a phantom.
    old("One More Time", "Daft Punk", Some("Daft Punk feat. Romanthony"), 6).await;
    sqlx::query("UPDATE scrobble_artists SET artist_key = 'daft punk feat. romanthony', name = 'Daft Punk feat. Romanthony' WHERE scrobble_id = (SELECT id FROM scrobbles WHERE source_id = 'old-6')")
        .execute(&db.pool).await.unwrap();

    let preview = db.joined_artist_credits(uid).await.unwrap();
    let mut shape: Vec<(&str, Vec<&str>, i64)> = preview
        .iter()
        .map(|j| (j.artist.as_str(), j.names.iter().map(String::as_str).collect(), j.plays))
        .collect();
    // Ordered by plays; ties are in no particular order.
    shape.sort_by(|a, b| b.2.cmp(&a.2).then(a.0.cmp(b.0)));
    assert_eq!(
        shape,
        vec![
            ("Lady Gaga, Bruno Mars", vec!["Lady Gaga", "Bruno Mars"], 2),
            ("Daft Punk", vec!["Daft Punk", "Romanthony"], 1),
            ("Daft Punk feat. Pharrell Williams", vec!["Daft Punk", "Pharrell Williams"], 1),
            // Offered for a hand split, with nothing proposed.
            ("Simon & Garfunkel", vec![], 1),
        ]
    );

    for j in preview.iter().filter(|j| !j.names.is_empty()) {
        db.split_artist_credit(uid, &j.artist, j.credit.as_deref(), &j.names).await.unwrap();
    }

    assert_eq!(db.artist_plays(uid, "Lady Gaga").await.unwrap(), 2);
    assert_eq!(db.artist_plays(uid, "Bruno Mars").await.unwrap(), 2);
    assert_eq!(db.artist_plays(uid, "Pharrell Williams").await.unwrap(), 1);
    assert_eq!(db.artist_plays(uid, "Lady Gaga, Bruno Mars").await.unwrap(), 0);
    assert_eq!(db.artist_plays(uid, "Simon & Garfunkel").await.unwrap(), 1, "left alone");
    assert_eq!(db.artist_plays(uid, "Romanthony").await.unwrap(), 1);
    assert_eq!(db.artist_plays(uid, "Daft Punk feat. Romanthony").await.unwrap(), 0);

    // Still forwarded exactly as it was written.
    let pending: Vec<String> =
        db.get_pending_scrobbles().await.unwrap().into_iter().map(|p| p.play.artist).collect();
    assert_eq!(pending[0], "Lady Gaga, Bruno Mars");
    assert_eq!(pending[2], "Daft Punk feat. Pharrell Williams");

    // And once split, nothing is offered again.
    let again = db.joined_artist_credits(uid).await.unwrap();
    assert_eq!(again.iter().map(|j| j.artist.as_str()).collect::<Vec<_>>(), ["Simon & Garfunkel"]);
}

/// A joined listen is the same listen whichever spelling each copy is in.
///
/// Found testing the branch against a household export (2026-11-02): a
/// "Rihanna, Britney Spears" listen re-sent with `artist_names` was stored as
/// "Rihanna", never met the unsplit row already held, and was banked twice.
/// The same copy without the list was caught. Neither side has a recording
/// MBID here, so only the artist comparison can catch them.
#[tokio::test]
async fn a_joined_listen_dedups_against_either_spelling() {
    let db = testdb().await;
    let uid = db.create_user("kit", None, "x", "user").await.unwrap();
    let count = |title: &'static str| {
        let db = &db;
        async move {
            let (n,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM scrobbles WHERE title = ?")
                .bind(title)
                .fetch_one(&db.pool)
                .await
                .unwrap();
            n
        }
    };

    // Stored before `normalise_credit`: the joined string is the artist.
    sqlx::query(
        "INSERT INTO scrobbles (user_id, title, artist, timestamp, source_id, source_name, status)
         VALUES (?, 'S&M Remix', 'Rihanna, Britney Spears', 1000, 'spotify-1', 'spotify', 'imported')",
    )
    .bind(uid)
    .execute(&db.pool)
    .await
    .unwrap();
    let mut listed = play("S&M Remix", "Rihanna, Britney Spears", 1_005);
    listed.artists = Some(vec!["Rihanna".into(), "Britney Spears".into()]);
    let saved = db
        .save_scrobble(
            uid,
            &listed,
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
    assert!(!saved, "a listed copy is the unsplit listen already held");
    let mut imported = listed.clone();
    imported.source_id = "lb-1".into();
    imported.timestamp = 1_003;
    assert_ne!(db.import_listen(uid, &imported).await.unwrap(), ImportOutcome::Inserted);
    assert_eq!(count("S&M Remix").await, 1);

    // The other way round: stored split, the copy arrives without a list.
    let mut first = play("Die With A Smile", "Lady Gaga, Bruno Mars", 2_000);
    first.artists = Some(vec!["Lady Gaga".into(), "Bruno Mars".into()]);
    db.save_scrobble(
        uid,
        &first,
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
    let bare = play("Die With A Smile", "Lady Gaga, Bruno Mars", 2_004);
    let saved = db
        .save_scrobble(
            uid,
            &bare,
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
    assert!(!saved, "a list-less copy matches the split row's artist_display");
    assert_eq!(count("Die With A Smile").await, 1);

    // A different artist with the same title is still a different listen.
    let cover = play("Die With A Smile", "Some Cover Band", 2_006);
    assert!(db
        .save_scrobble(
            uid,
            &cover,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            ListenDisposition::LIVE
        )
        .await
        .unwrap());
}

/// A split that leaves a part still joined is never proposed, and a row an
/// earlier split left that way comes back for a hand split against its whole
/// credit.
#[tokio::test]
async fn a_split_that_leaves_a_joined_part_goes_to_the_hand_list() {
    let db = testdb().await;
    let uid = db.create_user("kit", None, "x", "user").await.unwrap();
    let insert = |artist: &str, credit: Option<&str>, ts: i64| {
        let (db, artist, credit) = (&db, artist.to_string(), credit.map(str::to_string));
        async move {
            sqlx::query(
                "INSERT INTO scrobbles (user_id, title, artist, artist_credit, timestamp,
                                        source_id, source_name, status)
                 VALUES (?, 't', ?, ?, ?, ?, 'old', 'imported')",
            )
            .bind(uid)
            .bind(&artist)
            .bind(&credit)
            .bind(ts)
            .bind(format!("old-{ts}"))
            .execute(&db.pool)
            .await
            .unwrap();
        }
    };
    // Cut on `;`, the second half would be four composers filed as one.
    insert("Yuja Wang; Kapustin, Schumann, Tchaikovsky, Prokofiev", None, 1).await;
    // What applying that kind of split used to leave behind.
    insert("Aftab Darvishi, Unsuk Chin", Some("Aftab Darvishi, Unsuk Chin; Anne-Sophie Mutter"), 2)
        .await;
    // A clean `;` split is still proposed.
    insert("Bach; Hilary Hahn", None, 3).await;

    let preview = db.joined_artist_credits(uid).await.unwrap();
    let yuja = preview.iter().find(|j| j.artist.starts_with("Yuja Wang")).unwrap();
    assert!(yuja.names.is_empty(), "not proposed");
    let stuck = preview.iter().find(|j| j.artist.starts_with("Aftab Darvishi")).unwrap();
    assert!(stuck.names.is_empty(), "offered again, by hand");
    assert_eq!(stuck.subject(), "Aftab Darvishi, Unsuk Chin; Anne-Sophie Mutter");
    let bach = preview.iter().find(|j| j.artist.starts_with("Bach")).unwrap();
    assert_eq!(bach.names, ["Bach", "Hilary Hahn"]);

    // The hand split is checked against the whole credit, so it cannot drop
    // the soloist the earlier split had kept.
    assert!(!credit_covers(stuck.subject(), &["Aftab Darvishi", "Unsuk Chin"]));
    let all = ["Aftab Darvishi", "Unsuk Chin", "Anne-Sophie Mutter"];
    assert!(credit_covers(stuck.subject(), &all));
    let names: Vec<String> = all.iter().map(|s| s.to_string()).collect();
    db.split_artist_credit(uid, &stuck.artist, stuck.credit.as_deref(), &names).await.unwrap();
    assert_eq!(db.artist_plays(uid, "Unsuk Chin").await.unwrap(), 1);
    assert_eq!(db.artist_plays(uid, "Anne-Sophie Mutter").await.unwrap(), 1);
    assert!(db
        .joined_artist_credits(uid)
        .await
        .unwrap()
        .iter()
        .all(|j| !j.artist.starts_with("Aftab")));
}

/// Every surface that names a track's artist can name all of them, and search
/// finds a record by anyone credited on it.
///
/// The case Ashwin raised (2026-11-03): searching "hilary hahn" must find the
/// concerto she plays on a record filed under its composer, and each line must
/// name everyone rather than reading as if the record's artist were her.
#[tokio::test]
async fn credits_reach_charts_albums_and_search() {
    let db = testdb().await;
    let uid = db.create_user("kit", None, "x", "user").await.unwrap();
    for ts in [1_000u64, 2_000] {
        let mut p = play("Violin Concerto", "Felix Mendelssohn", ts);
        p.album = Some("Mendelssohn & Shostakovich".into());
        p.artists = Some(vec!["Felix Mendelssohn".into(), "Hilary Hahn".into()]);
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
    let mut solo = play("Partita No. 2", "Johann Sebastian Bach", 3_000);
    solo.album = Some("Bach Partitas".into());
    db.save_scrobble(uid, &solo, None, None, None, None, None, None, None, ListenDisposition::LIVE)
        .await
        .unwrap();

    // The tracks chart carries the credit beside the primary.
    let chart = db.chart(uid, "tracks", None, 10, false).await.unwrap();
    let concerto = chart.iter().find(|r| r.name == "Violin Concerto").unwrap();
    assert_eq!(concerto.sub.as_deref(), Some("Felix Mendelssohn"));
    assert_eq!(concerto.artist_credit.as_deref(), Some("Felix Mendelssohn; Hilary Hahn"));

    // The album names everyone, its own artist first, and so does its tracklist.
    let credited =
        db.album_credits(uid, "Felix Mendelssohn", "Mendelssohn & Shostakovich", 10).await.unwrap();
    assert_eq!(credited, ["Felix Mendelssohn", "Hilary Hahn"]);
    let tracks =
        db.album_tracks(uid, "Felix Mendelssohn", "Mendelssohn & Shostakovich").await.unwrap();
    assert_eq!(tracks[0].artist_credit.as_deref(), Some("Felix Mendelssohn; Hilary Hahn"));

    // Her artist page opens the record under the artist it is filed under.
    let top = db.artist_top_tracks(uid, "Hilary Hahn", 10).await.unwrap();
    assert_eq!(top[0].artist.as_deref(), Some("Felix Mendelssohn"));

    // Search: her name finds the album and the track filed under Mendelssohn,
    // and never the Bach record she is not on.
    let (artists, albums, tracks) = db.search_library(uid, "hilary hahn", 10).await.unwrap();
    assert_eq!(artists.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(), ["Hilary Hahn"]);
    assert_eq!(albums.len(), 1);
    assert_eq!(albums[0].0, "Mendelssohn & Shostakovich");
    assert_eq!(albums[0].3, ["Felix Mendelssohn", "Hilary Hahn"]);
    assert_eq!(tracks.len(), 1);
    assert_eq!(tracks[0].3.as_deref(), Some("Felix Mendelssohn; Hilary Hahn"));
}

/// A sanitiser split keeps the credit it overwrote, so it can be undone.
#[tokio::test]
async fn a_split_keeps_the_credit_it_replaced() {
    let db = testdb().await;
    let uid = db.create_user("kit", None, "x", "user").await.unwrap();
    for (ts, artist, credit) in
        [(1, "Daft Punk", Some("Daft Punk feat. Romanthony")), (2, "Lady Gaga, Bruno Mars", None)]
    {
        sqlx::query(
            "INSERT INTO scrobbles (user_id, title, artist, artist_credit, timestamp,
                                    source_id, source_name, status)
             VALUES (?, 't', ?, ?, ?, ?, 'old', 'imported')",
        )
        .bind(uid)
        .bind(artist)
        .bind(credit)
        .bind(ts)
        .bind(format!("old-{ts}"))
        .execute(&db.pool)
        .await
        .unwrap();
    }
    let names = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    db.split_artist_credit(
        uid,
        "Daft Punk",
        Some("Daft Punk feat. Romanthony"),
        &names(&["Daft Punk", "Romanthony"]),
    )
    .await
    .unwrap();
    db.split_artist_credit(
        uid,
        "Lady Gaga, Bruno Mars",
        None,
        &names(&["Lady Gaga", "Bruno Mars"]),
    )
    .await
    .unwrap();
    // A second split of the same row keeps the first record of what was there.
    db.split_artist_credit(
        uid,
        "Lady Gaga",
        Some("Lady Gaga; Bruno Mars"),
        &names(&["Bruno Mars", "Lady Gaga"]),
    )
    .await
    .unwrap();

    let rows: Vec<(String, Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT artist_display, previous_artist_credit, artist_credit FROM scrobbles
          ORDER BY timestamp",
    )
    .fetch_all(&db.pool)
    .await
    .unwrap();
    assert_eq!(
        rows,
        vec![
            (
                "Daft Punk".into(),
                Some("Daft Punk feat. Romanthony".into()),
                Some("Daft Punk; Romanthony".into())
            ),
            (
                "Lady Gaga, Bruno Mars".into(),
                Some(String::new()),
                Some("Bruno Mars; Lady Gaga".into())
            ),
        ]
    );
}

/// Patch's two visibility fragments are one rule: the credits form only adds
/// the fan-out join. A change to who may see a listen has to land in both.
#[test]
fn patch_visibility_is_one_rule() {
    let tail = |f: &str| f.split_once("JOIN users").map(|(_, t)| t.to_string()).unwrap();
    assert_eq!(tail(Database::PATCH_VISIBLE_LISTENS), tail(Database::PATCH_VISIBLE_CREDITS));
    assert!(Database::PATCH_VISIBLE_CREDITS
        .contains("JOIN scrobble_artists sa ON sa.scrobble_id = s.id"));
}

/// A soundtrack or a box set is one album under its album artist, whoever
/// performs each track — and a listen stored before there was an album artist
/// still groups exactly as it did.
#[tokio::test]
async fn an_album_is_filed_under_its_album_artist() {
    let db = testdb().await;
    let uid = db.create_user("kit", None, "x", "user").await.unwrap();
    for (ts, title, artist) in [
        (1_000u64, "Partita No. 2", "Johann Sebastian Bach"),
        (2_000, "Violin Concerto", "Felix Mendelssohn"),
    ] {
        let mut p = play(title, artist, ts);
        p.album = Some("The Complete Sony Recordings".into());
        p.album_artist = Some("Hilary Hahn".into());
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
    // Written the old way: no filing, so it groups by its artist as before.
    sqlx::query(
        "INSERT INTO scrobbles (user_id, title, artist, album, timestamp, source_id, source_name, status)
         VALUES (?, 'Xtal', 'Aphex Twin', 'Selected Ambient Works', 3000, 'old-1', 'old', 'imported')",
    )
    .bind(uid)
    .execute(&db.pool)
    .await
    .unwrap();

    let albums = db.chart(uid, "albums", None, 10, false).await.unwrap();
    let box_set = albums.iter().find(|r| r.name == "The Complete Sony Recordings").unwrap();
    assert_eq!(box_set.sub.as_deref(), Some("Hilary Hahn"));
    assert_eq!(box_set.plays, 2, "one album, not one per composer");
    let old = albums.iter().find(|r| r.name == "Selected Ambient Works").unwrap();
    assert_eq!(old.sub.as_deref(), Some("Aphex Twin"));

    let tracks = db.album_tracks(uid, "Hilary Hahn", "The Complete Sony Recordings").await.unwrap();
    assert_eq!(tracks.len(), 2);
    assert_eq!(
        db.album_tracks(uid, "Aphex Twin", "Selected Ambient Works").await.unwrap().len(),
        1
    );
}

/// Re-crediting a track to its performer never moves its album; a release's
/// credit files a listen only when the listen is on that record.
#[tokio::test]
async fn credits_never_move_an_album_and_a_release_files_only_its_own_tracks() {
    use crate::musicbrainz::{CreditedArtist, RecordingCredits, ReleaseInfo};
    let db = testdb().await;
    let uid = db.create_user("kit", None, "x", "user").await.unwrap();
    let a = |name: &str, mbid: &str| CreditedArtist {
        name: name.into(),
        mbid: mbid.into(),
        join: String::new(),
        credited_as: name.into(),
    };
    let insert = |title: &str, artist: &str, album: &str, rec: &str, rel: &str, ts: i64| {
        let (db, title, artist, album, rec, rel) = (
            &db,
            title.to_string(),
            artist.to_string(),
            album.to_string(),
            rec.to_string(),
            rel.to_string(),
        );
        async move {
            sqlx::query(
                "INSERT INTO scrobbles (user_id, title, artist, album, timestamp, source_id,
                                        source_name, status, mbid_recording, mbid_release)
                 VALUES (?, ?, ?, ?, ?, ?, 'old', 'imported', ?, ?)",
            )
            .bind(uid)
            .bind(&title)
            .bind(&artist)
            .bind(&album)
            .bind(ts)
            .bind(format!("old-{ts}"))
            .bind(&rec)
            .bind(&rel)
            .execute(&db.pool)
            .await
            .unwrap();
        }
    };
    insert("Violin Concerto", "Felix Mendelssohn", "Violin Concertos", "rec-1", "rel-vc", 1).await;
    insert(
        "Partita No. 2",
        "Johann Sebastian Bach",
        "The Complete Sony Recordings",
        "rec-2",
        "rel-bach",
        2,
    )
    .await;

    let concerto = RecordingCredits {
        artists: vec![a("Hilary Hahn", "hahn")],
        composers: vec![a("Felix Mendelssohn", "fm")],
    };
    db.apply_recording_credits("rec-1", &concerto).await.unwrap();
    let (artist, filed): (String, Option<String>) = sqlx::query_as(
        "SELECT artist, album_filed_under FROM scrobbles WHERE mbid_recording = 'rec-1'",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(artist, "Hilary Hahn", "filed under the performer by default");
    assert_eq!(filed.as_deref(), Some("Felix Mendelssohn"), "the album stays where it was");

    // The release title matches this listen's album: its credit files it.
    let vc = ReleaseInfo {
        title: "Violin Concertos".into(),
        artists: vec![a("Hilary Hahn", "hahn")],
        release_group: Some("rg-vc".into()),
    };
    assert_eq!(db.apply_release_info("rel-vc", &vc).await.unwrap(), 1);
    // A box-set track mapped to the album it first came out on: not filed.
    let bach = ReleaseInfo {
        title: "Hilary Hahn plays Bach".into(),
        artists: vec![a("Bach", "bach"), a("Hilary Hahn", "hahn")],
        release_group: Some("rg-bach".into()),
    };
    assert_eq!(db.apply_release_info("rel-bach", &bach).await.unwrap(), 0);

    let rows: Vec<(String, Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT title, album_filed_under, mbid_release_group FROM scrobbles ORDER BY timestamp",
    )
    .fetch_all(&db.pool)
    .await
    .unwrap();
    assert_eq!(
        rows[0],
        ("Violin Concerto".into(), Some("Hilary Hahn".into()), Some("rg-vc".into()))
    );
    assert_eq!(
        rows[1],
        ("Partita No. 2".into(), None, Some("rg-bach".into())),
        "the group is kept all the same"
    );
}

/// A love on an album follows the album onto its album artist and keeps
/// answering to its old key.
#[tokio::test]
async fn an_album_love_moves_with_its_album_and_keeps_its_old_key() {
    let db = testdb().await;
    let uid = db.create_user("kit", None, "x", "user").await.unwrap();
    let mut p = play("Kadhal Aasai", "Sid Sriram", 1_000);
    p.album = Some("Anjaan".into());
    db.save_scrobble(uid, &p, None, None, None, None, None, None, None, ListenDisposition::LIVE)
        .await
        .unwrap();
    let id = db.upsert_entity("release", "Anjaan", "Sid Sriram", None).await.unwrap();
    db.set_love(uid, id, true).await.unwrap();

    // The album artist becomes known.
    sqlx::query("UPDATE scrobbles SET album_artist = 'Yuvan Shankar Raja', album_filed_under = 'Yuvan Shankar Raja'")
        .execute(&db.pool)
        .await
        .unwrap();
    let (moved, left) = db.migrate_album_entities().await.unwrap();
    assert_eq!((moved, left.len()), (1, 0));

    let e = db.get_entity(id).await.unwrap().unwrap();
    assert_eq!(e.artist_name, "Yuvan Shankar Raja");
    // The old key still finds the same entity, and still fills the heart.
    assert_eq!(db.upsert_entity("release", "Anjaan", "Sid Sriram", None).await.unwrap(), id);
    let keys = db.loved_keys(uid).await.unwrap();
    assert!(keys.contains(&"release|yuvan shankar raja|anjaan".to_string()));
    assert!(keys.contains(&"release|sid sriram|anjaan".to_string()));
    // Run again, nothing more to do.
    assert_eq!(db.migrate_album_entities().await.unwrap().0, 0);
}

/// An MBID shared by two different names folds neither — the box-set listen
/// filed under Shostakovich that carried the set's MBIDs was folded into Bach
/// (2026-11-04). Two spellings of one name under one MBID still fold.
#[tokio::test]
async fn a_shared_mbid_folds_only_spellings_of_one_name() {
    let db = testdb().await;
    let uid = db.create_user("sam", None, "x", "user").await.unwrap();
    let hahn = "93dbb52a-3d19-4f64-adc6-524f1921765b";
    let mut n = 0u64;
    let mut save = |title: &str, artist: &str, mbids: Vec<&str>| {
        n += 1;
        let mut p = play(title, artist, 1_000 + n * 1_000);
        p.album = Some("Hilary Hahn: The Complete Sony Recordings".into());
        p.mbid_artist = Some(mbids.into_iter().map(String::from).collect());
        p
    };
    let plays = vec![
        save("Partita No. 2", "Johann Sebastian Bach", vec![hahn]),
        save("Partita No. 3", "Johann Sebastian Bach", vec![hahn]),
        save("Violin Concerto No. 1", "Dmitri Shostakovich", vec![hahn, "b", "c"]),
        save("Let's Get It Started", "The Black Eyed Peas", vec!["bep"]),
        save("Pump It", "The Black Eyed Peas", vec!["bep"]),
        save("Where Is the Love", "Black Eyed Peas", vec!["bep"]),
        save("Vogue", "Madonna", vec!["mad"]),
        save("Frozen", "Madonna", vec!["mad"]),
        save("Popular", "Madonna & Sabrina Carpenter", vec!["mad"]),
    ];
    for p in &plays {
        db.save_scrobble(uid, p, None, None, None, None, None, None, None, ListenDisposition::LIVE)
            .await
            .unwrap();
    }
    // Simulate a row written under the old positional rule: Shostakovich with
    // Hahn's MBID.
    sqlx::query("UPDATE scrobble_artists SET mbid = ? WHERE artist_key = 'dmitri shostakovich'")
        .bind(hahn)
        .execute(&db.pool)
        .await
        .unwrap();

    db.unify_artist_spellings().await.unwrap();

    let names: Vec<(String, String)> = sqlx::query_as(
        "SELECT s.title, sa.name FROM scrobble_artists sa JOIN scrobbles s ON s.id = sa.scrobble_id
          ORDER BY s.timestamp",
    )
    .fetch_all(&db.pool)
    .await
    .unwrap();
    let by =
        |t: &str| names.iter().filter(|(x, _)| x == t).map(|(_, n)| n.clone()).collect::<Vec<_>>();
    assert_eq!(by("Violin Concerto No. 1"), vec!["Dmitri Shostakovich"], "never folded into Bach");
    assert_eq!(by("Where Is the Love"), vec!["The Black Eyed Peas"], "a spelling folds");
    assert_eq!(
        by("Popular"),
        vec!["Madonna & Sabrina Carpenter"],
        "a joined credit is not a spelling"
    );

    // The folded spelling still opens the artist; one with credits of its own
    // is left as it is.
    assert_eq!(
        db.credited_spelling(uid, "Black Eyed Peas").await.unwrap().as_deref(),
        Some("The Black Eyed Peas")
    );
    assert_eq!(db.credited_spelling(uid, "Dmitri Shostakovich").await.unwrap(), None);
    assert_eq!(db.credited_spelling(uid, "Nobody At All").await.unwrap(), None);
}

/// A name gets an MBID only when the source's list lines up with the MBIDs.
#[test]
fn credit_mbids_attach_only_when_the_lists_line_up() {
    let mut p = play("Violin Concerto No. 1", "Dmitri Shostakovich", 1);
    p.mbid_artist = Some(vec!["hahn".into(), "b".into(), "c".into()]);
    assert_eq!(credited_artists(&p), vec![("Dmitri Shostakovich".to_string(), None)]);

    let mut p = play("Dans la nuit", "Cœur de pirate", 1);
    p.artists = Some(vec!["Cœur de pirate".into(), "Loud".into()]);
    p.mbid_artist = Some(vec!["cdp".into(), "loud".into()]);
    assert_eq!(
        credited_artists(&p),
        vec![
            ("Cœur de pirate".to_string(), Some("cdp".to_string())),
            ("Loud".to_string(), Some("loud".to_string()))
        ]
    );

    // Primary first, MBIDs still by the source's own order.
    let mut p = play("Concerto", "Hilary Hahn", 1);
    p.artists = Some(vec!["Felix Mendelssohn".into(), "Hilary Hahn".into()]);
    p.mbid_artist = Some(vec!["mendelssohn".into(), "hahn".into()]);
    assert_eq!(
        credited_artists(&p),
        vec![
            ("Hilary Hahn".to_string(), Some("hahn".to_string())),
            ("Felix Mendelssohn".to_string(), Some("mendelssohn".to_string()))
        ]
    );
}

/// The Victorious case end to end, on MusicBrainz's real answers (captured
/// 2026-11-04): Spotify sent "Victorious Cast" with the singers in the title
/// and no recording MBID. The album lookup finds the recordings through the
/// cast's release; the credits pass then credits the singers, keeps the cast
/// last, and files the album under the cast.
#[tokio::test]
async fn a_cast_album_is_found_through_its_release_and_credits_its_singers() {
    use crate::musicbrainz::{parse_recording_credits, parse_release_tracks, RecordingCredits};
    let db = testdb().await;
    let uid = db.create_user("vic", None, "x", "user").await.unwrap();
    let album = "Victorious: Music From The Hit TV Show (feat. Victoria Justice)";
    let vj = "4ce94c22-acbc-4535-a0e4-b8a8d002887e";
    let mut give =
        play("Give It Up (feat. Elizabeth Gillies & Ariana Grande)", "Victorious Cast", 10_000);
    give.album = Some(album.into());
    let mut freak = play("Freak The Freak Out (feat. Victoria Justice)", "Victorious Cast", 20_000);
    freak.album = Some(album.into());
    freak.mbid_artist = Some(vec![vj.into()]);
    let mut stray = play("A Song Not On It", "Victorious Cast", 30_000);
    stray.album = Some(album.into());
    for p in [&give, &freak, &stray] {
        db.save_scrobble(uid, p, None, None, None, None, None, None, None, ListenDisposition::LIVE)
            .await
            .unwrap();
    }

    assert_eq!(
        db.albums_needing_lookup(10).await.unwrap(),
        vec![("Victorious Cast".to_string(), album.to_string())]
    );
    let release: serde_json::Value =
        serde_json::from_str(include_str!("../fixtures/mb_release_victorious_bh.json")).unwrap();
    let release = parse_release_tracks(&release);
    let titles = db.album_lookup_titles("Victorious Cast", album).await.unwrap();
    assert_eq!(crate::db::tracks_matched(&titles, &release), 2);
    assert_eq!(
        db.apply_album_lookup("Victorious Cast", album, Some(&release)).await.unwrap(),
        (2, 1)
    );
    assert!(db.albums_needing_lookup(10).await.unwrap().is_empty(), "nothing asked twice");

    // The release filed the album under the cast, by its title with the
    // "(feat. …)" aside.
    let filed: Vec<(String, Option<String>, Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT title, album_filed_under, credit_source, mbid_release_group FROM scrobbles ORDER BY timestamp",
    )
    .fetch_all(&db.pool)
    .await
    .unwrap();
    assert_eq!(filed[0].1.as_deref(), Some("Victorious Cast"));
    assert_eq!(filed[0].2.as_deref(), Some("album-matched"));
    assert_eq!(filed[0].3.as_deref(), Some("17278767-3c89-4c6c-8d56-b835e5eb6ffa"));
    assert_eq!(filed[2].2.as_deref(), Some("album-miss"));

    // The credits pass.
    let mut queued = db.recordings_needing_credits(10).await.unwrap();
    queued.sort();
    assert_eq!(queued.len(), 2);
    let give_credits: serde_json::Value =
        serde_json::from_str(include_str!("../fixtures/mb_recording_victorious_give_it_up.json"))
            .unwrap();
    let give_rec = release.tracks[6].recording.clone();
    db.apply_recording_credits(&give_rec, &parse_recording_credits(&give_credits)).await.unwrap();
    let freak_rec = release.tracks[1].recording.clone();
    let freak_credits = RecordingCredits {
        artists: vec![crate::musicbrainz::CreditedArtist {
            name: "Victoria Justice".into(),
            mbid: vj.into(),
            join: String::new(),
            credited_as: "Victoria Justice".into(),
        }],
        composers: vec![],
    };
    db.apply_recording_credits(&freak_rec, &freak_credits).await.unwrap();

    let rows: Vec<(String, String, Option<String>, Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT title, artist, artist_credit, album_filed_under, credit_source FROM scrobbles ORDER BY timestamp",
    )
    .fetch_all(&db.pool)
    .await
    .unwrap();
    // MusicBrainz's canonical name; the recording credits her as "Elizabeth".
    assert_eq!(rows[0].1, "Liz Gillies");
    assert_eq!(rows[0].2.as_deref(), Some("Liz Gillies; Ariana Grande; Victorious Cast"));
    assert_eq!(rows[0].3.as_deref(), Some("Victorious Cast"), "the album stays under the cast");
    assert_eq!(rows[0].4.as_deref(), Some("musicbrainz-album"));
    assert_eq!(rows[1].1, "Victoria Justice");
    assert_eq!(rows[1].2.as_deref(), Some("Victoria Justice; Victorious Cast"));
    assert_eq!(rows[2].1, "Victorious Cast", "the stray listen is left as it was");

    // The cast is counted on both, and each singer on their own.
    let credited: Vec<(String,)> =
        sqlx::query_as("SELECT name FROM scrobble_artists WHERE artist_key = 'victorious cast'")
            .fetch_all(&db.pool)
            .await
            .unwrap();
    assert_eq!(credited.len(), 3);

    // Switching the setting requeues them under the same provenance.
    db.set_credit_primary(uid, "composer").await.unwrap();
    let sources: Vec<(Option<String>,)> =
        sqlx::query_as("SELECT credit_source FROM scrobbles ORDER BY timestamp")
            .fetch_all(&db.pool)
            .await
            .unwrap();
    assert_eq!(sources[0].0.as_deref(), Some("album-matched"));
    assert_eq!(sources[1].0.as_deref(), Some("album-matched"));
}

/// A recording MBID from anywhere but the album lookup never takes the
/// album-artist rule — a wrong ListenBrainz mapping is refused as before, even
/// when the sent artist and the album artist agree.
#[tokio::test]
async fn the_album_artist_rule_never_rescues_a_mapped_recording() {
    use crate::musicbrainz::{CreditedArtist, RecordingCredits};
    let db = testdb().await;
    let uid = db.create_user("map", None, "x", "user").await.unwrap();
    let mut p = play("On Bended Knee", "Boyz II Men", 1_000);
    p.album = Some("II".into());
    p.album_artist = Some("Boyz II Men".into());
    p.mbid_recording = Some("wrong-rec".into());
    db.save_scrobble(uid, &p, None, None, None, None, None, None, None, ListenDisposition::LIVE)
        .await
        .unwrap();
    let wrong = RecordingCredits {
        artists: vec![CreditedArtist {
            name: "An Orchestra".into(),
            mbid: "orch".into(),
            join: String::new(),
            credited_as: "An Orchestra".into(),
        }],
        composers: vec![],
    };
    assert_eq!(db.apply_recording_credits("wrong-rec", &wrong).await.unwrap(), (0, 1));
    let (artist, source): (String, Option<String>) =
        sqlx::query_as("SELECT artist, credit_source FROM scrobbles")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!((artist.as_str(), source.as_deref()), ("Boyz II Men", Some("refused")));
}

/// Spellings only spacing and punctuation tell apart fold onto the most
/// credited one, with or without MBIDs — "A. R. Rahman" charted at #81 beside
/// "A.R. Rahman" at #10 (2026-11-04). Short acronyms and spellings whose MBIDs
/// disagree are left apart.
#[tokio::test]
async fn spellings_apart_only_by_punctuation_fold() {
    let db = testdb().await;
    let uid = db.create_user("arr", None, "x", "user").await.unwrap();
    let mut n = 0u64;
    let mut save = |title: &str, artist: &str, mbid: Option<&str>| {
        n += 1;
        let mut p = play(title, artist, 1_000 + n * 1_000);
        p.mbid_artist = mbid.map(|m| vec![m.to_string()]);
        p
    };
    let plays = vec![
        save("New York Nagaram", "A.R. Rahman", Some("rahman")),
        save("Munbe Vaa", "A.R. Rahman", None),
        save("Kilimanjaro", "A.R. Rahman", None),
        save("Irumbile Oru Idhaiyam", "A. R. Rahman", None),
        save("Mannipaaya", "A. R. Rahman", Some("rahman")),
        save("Paper Planes", "M.I.A.", None),
        save("Some Song", "Mia", None),
        save("September", "Earth, Wind & Fire", None),
        save("Let's Groove", "Earth, Wind & Fire", None),
        save("Boogie Wonderland", "Earth Wind & Fire", None),
        save("Thunderstruck", "AC/DC", None),
        save("Highway to Hell", "ACDC", None),
        save("Song A", "Jo Smith", Some("jo-1")),
        save("Song B", "Jo Smith", Some("jo-1")),
        save("Song C", "Jo-Smith", Some("jo-2")),
    ];
    for p in &plays {
        db.save_scrobble(uid, p, None, None, None, None, None, None, None, ListenDisposition::LIVE)
            .await
            .unwrap();
    }

    db.unify_artist_spellings().await.unwrap();

    let names: Vec<(String, i64)> = sqlx::query_as(
        "SELECT name, COUNT(*) FROM scrobble_artists GROUP BY artist_key ORDER BY name",
    )
    .fetch_all(&db.pool)
    .await
    .unwrap();
    let count = |name: &str| names.iter().find(|(n, _)| n == name).map(|(_, c)| *c);
    assert_eq!(count("A.R. Rahman"), Some(5), "with and without MBIDs");
    assert_eq!(count("A. R. Rahman"), None);
    assert_eq!(count("Earth, Wind & Fire"), Some(3));
    // Four letters: under the floor, so left to MusicBrainz like "M.I.A.".
    assert_eq!((count("AC/DC"), count("ACDC")), (Some(1), Some(1)));
    assert_eq!(count("M.I.A."), Some(1), "too short to fold on");
    assert_eq!(count("Mia"), Some(1));
    assert_eq!(count("Jo Smith"), Some(2), "different MBIDs stay apart");
    assert_eq!(count("Jo-Smith"), Some(1));

    // Both spellings open the one artist.
    assert_eq!(
        db.credited_spelling(uid, "A. R. Rahman").await.unwrap().as_deref(),
        Some("A.R. Rahman")
    );
    // Folding twice changes nothing.
    assert_eq!(db.unify_artist_spellings().await.unwrap(), 0);
}

/// An album MusicBrainz lacks is listed for its owner and can be queued for
/// another lookup once someone adds it — a miss is otherwise never re-asked.
#[tokio::test]
async fn a_musicbrainz_miss_is_listed_and_can_be_asked_again() {
    let db = testdb().await;
    let me = db.create_user("ash", None, "x", "user").await.unwrap();
    let other = db.create_user("kit", None, "x", "user").await.unwrap();
    for (uid, t, ts) in
        [(me, "Mandram Vandha", 1_000), (me, "Sundari", 2_000), (other, "Sundari", 3_000)]
    {
        let mut p = play(t, "Ilaiyaraaja", ts);
        p.album = Some("Ilayaraja Love bites".into());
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
    assert_eq!(
        db.apply_album_lookup("Ilaiyaraaja", "Ilayaraja Love bites", None).await.unwrap(),
        (0, 3)
    );

    let misses = db.musicbrainz_misses(me).await.unwrap();
    assert_eq!(misses.len(), 1);
    assert_eq!(
        (misses[0].0.as_str(), misses[0].1.as_str(), misses[0].2),
        ("Ilaiyaraaja", "Ilayaraja Love bites", 2)
    );
    assert!(db.albums_needing_lookup(10).await.unwrap().is_empty());

    // Only my listens go back on the queue.
    assert_eq!(db.retry_album_lookup(me, "ilaiyaraaja", "ILAYARAJA LOVE BITES").await.unwrap(), 2);
    assert!(db.musicbrainz_misses(me).await.unwrap().is_empty());
    assert_eq!(db.musicbrainz_misses(other).await.unwrap().len(), 1);
    assert_eq!(db.albums_needing_lookup(10).await.unwrap().len(), 1);
}

/// An output carries a setup, not only a chain — and the setup stays true to
/// the gear through every operation that rewrites variants.
///
/// The signal-chain rework (v0.127.0): a dongle the Hexa is always plugged
/// into is "Commute Phone with the Hexa in", and saying only "Commute Phone"
/// credited the HD 569 for every listen through it.
#[tokio::test]
async fn an_output_bound_to_a_setup_keeps_naming_the_gear_it_names() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();

    let phone = db.upsert_equipment(uid, "Xperia", "dap", None, None, 0.0, None).await.unwrap();
    let hd569 =
        db.upsert_equipment(uid, "HD 569", "headphones", None, None, 0.0, None).await.unwrap();
    let hexa = db.upsert_equipment(uid, "Hexa", "iem", None, None, 0.0, None).await.unwrap();
    let commute =
        chain_of(&db, uid, "Commute Phone", &[("Xperia", phone), ("HD 569", hd569)]).await;
    let desk = chain_of(&db, uid, "Desk", &[("Xperia", phone)]).await;
    let summer = db
        .create_variant(
            uid,
            commute,
            "Summer",
            &[VariantOverride { position: 1, equipment_id: Some(hexa), name: Some("Hexa".into()) }],
        )
        .await
        .unwrap();

    db.record_output(uid, "Moondrop dongle", Some("usb")).await.unwrap();
    db.set_binding(uid, "Moondrop dongle", Some(commute), Some(summer)).await.unwrap();
    assert_eq!(
        db.resolve_binding(uid, "Moondrop dongle").await.unwrap(),
        Some((commute, Some(summer))),
        "the setup comes back with the chain"
    );
    let row = db.list_bindings(uid).await.unwrap().into_iter().next().unwrap();
    assert_eq!(row.chain_variant_id, Some(summer), "and the list shows it");

    // Clearing the chain clears the setup, whatever the caller sent.
    db.set_binding(uid, "Moondrop dongle", None, Some(summer)).await.unwrap();
    assert_eq!(db.resolve_binding(uid, "Moondrop dongle").await.unwrap(), None);
    let row = db.list_bindings(uid).await.unwrap().into_iter().next().unwrap();
    assert_eq!(row.chain_variant_id, None, "no setup is left behind without its chain");

    // Promoting the setup makes it the chain: the output now carries the
    // chain as wired, which *is* the Hexa — still the same gear.
    db.set_binding(uid, "Moondrop dongle", Some(commute), Some(summer)).await.unwrap();
    db.record_output(uid, "Laptop jack", None).await.unwrap();
    db.set_binding(uid, "Laptop jack", Some(commute), None).await.unwrap();
    let old_base = db.promote_variant(uid, summer, Some("HD 569")).await.unwrap();
    assert_eq!(
        db.resolve_binding(uid, "Moondrop dongle").await.unwrap(),
        Some((commute, None)),
        "the promoted setup is the chain now"
    );
    assert_eq!(
        db.resolve_binding(uid, "Laptop jack").await.unwrap(),
        Some((commute, Some(old_base))),
        "the output on the old wiring follows it into its new setup"
    );

    // Deleting a setup leaves the output on the chain as wired.
    assert!(db.delete_variant(uid, old_base).await.unwrap());
    assert_eq!(db.resolve_binding(uid, "Laptop jack").await.unwrap(), Some((commute, None)));

    // Folding a chain in as a setup moves its outputs onto that setup.
    db.record_output(uid, "Desk DAC", None).await.unwrap();
    db.set_binding(uid, "Desk DAC", Some(desk), None).await.unwrap();
    let out = db
        .fold_chain_into_variant(uid, desk, commute, FoldTarget::New("Desk"))
        .await
        .unwrap()
        .expect("the fold is allowed");
    assert_eq!(out.bindings, 1);
    assert_eq!(
        db.resolve_binding(uid, "Desk DAC").await.unwrap(),
        Some((commute, Some(out.variant_id))),
        "the folded chain's output lands on the setup it became"
    );

    // Deleting the chain lets go of the setup and the chain both.
    assert!(db.delete_chain(uid, commute).await.unwrap());
    assert_eq!(db.resolve_binding(uid, "Desk DAC").await.unwrap(), None);
    let rows = db.list_bindings(uid).await.unwrap();
    assert!(rows.iter().all(|b| b.chain_id.is_none() && b.chain_variant_id.is_none()));
}

/// "Last used" on the Signal Chains list: the newest listen through each chain,
/// never a skip, and nothing for a chain nothing has played through.
#[tokio::test]
async fn a_chain_is_last_used_at_its_newest_listen_not_its_newest_skip() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    let mk = |name: &'static str| {
        sqlx::query_scalar::<_, i64>(
            "INSERT INTO signal_chains (user_id, name, created_at) VALUES (?, ?, ?) RETURNING id",
        )
        .bind(uid)
        .bind(name)
        .bind(Database::now_secs())
    };
    let desk = mk("Desk").fetch_one(&db.pool).await.unwrap();
    let idle = mk("Idle").fetch_one(&db.pool).await.unwrap();

    listen(&db, uid, Some(desk), "One", "A", 1_760_000_100).await;
    listen(&db, uid, Some(desk), "Two", "A", 1_760_000_200).await;
    let skip = Play::new("Bailed".into(), "A".into(), 1_760_000_900, "sk-1".into(), "test".into());
    db.save_scrobble(
        uid,
        &skip,
        None,
        None,
        Some(desk),
        None,
        None,
        None,
        None,
        ListenDisposition { imported: false, skipped: true, skip_unknown: false, short: false },
    )
    .await
    .unwrap();

    let last = db.chain_last_used(uid).await.unwrap();
    assert_eq!(last.get(&desk), Some(&1_760_000_200), "the newest listen, not the skip after it");
    assert_eq!(last.get(&idle), None, "a chain nothing played through has no last use");
}

// ── Rooms ──

fn room_of(rooms: &[Room], name: &str) -> Room {
    rooms.iter().find(|r| r.name == name).unwrap_or_else(|| panic!("no room {name}")).clone()
}

/// A room is a person's own: one name each (ignoring case), never usable by
/// anybody else, and "On the go" is there without anybody making it.
#[tokio::test]
async fn rooms_are_one_persons_and_named_once() {
    let db = testdb().await;
    let ash = db.create_user("ash", None, "pw", "user").await.unwrap();
    let kim = db.create_user("kim", None, "pw", "user").await.unwrap();

    let study = db.create_room(ash, "  Study  ", Some("desk")).await.unwrap().unwrap();
    assert_eq!(db.create_room(ash, "study", None).await.unwrap(), Err(RoomRefusal::Duplicate));
    assert_eq!(db.create_room(ash, "   ", None).await.unwrap(), Err(RoomRefusal::BadName));
    assert_eq!(
        db.create_room(ash, &"x".repeat(61), None).await.unwrap(),
        Err(RoomRefusal::BadName)
    );
    // Somebody else may have a Study of their own.
    assert!(db.create_room(kim, "Study", None).await.unwrap().is_ok());

    let rooms = db.list_rooms(ash).await.unwrap();
    assert_eq!(room_of(&rooms, "Study").icon.as_deref(), Some("desk"), "whitespace collapsed");
    assert_eq!(room_of(&rooms, "On the go").kind, "portable", "the built-in arrives on its own");
    assert_eq!(rooms.len(), 2);
    // Asking again does not make a second one.
    assert_eq!(db.list_rooms(ash).await.unwrap().len(), 2);

    // kim cannot touch ash's room, and cannot put a chain of theirs in it.
    assert_eq!(
        db.update_room(kim, study, Some("Mine"), None, None).await.unwrap(),
        Err(RoomRefusal::NotFound)
    );
    assert_eq!(db.delete_room(kim, study).await.unwrap(), Err(RoomRefusal::NotFound));
    let kims = chain_of(&db, kim, "Desk", &[]).await;
    assert_eq!(db.set_chain_rooms(kim, kims, &[study]).await.unwrap(), Err(RoomRefusal::NotFound));
    let ashs = chain_of(&db, ash, "Desk", &[]).await;
    assert_eq!(
        db.set_chain_rooms(kim, ashs, &[]).await.unwrap(),
        Err(RoomRefusal::NotFound),
        "nor change which rooms ash's chain is in"
    );
}

/// A chain may live in several rooms, and taking either side away is clean:
/// deleting a room never deletes a chain, deleting a chain never deletes a room.
#[tokio::test]
async fn a_chain_lives_in_several_rooms_and_either_side_can_go() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    let study = db.create_room(uid, "Study", None).await.unwrap().unwrap();
    let kitchen = db.create_room(uid, "Kitchen", None).await.unwrap().unwrap();
    let speaker = chain_of(&db, uid, "BT speaker", &[]).await;
    let desk = chain_of(&db, uid, "Desk", &[]).await;

    db.set_chain_rooms(uid, speaker, &[study, kitchen, study]).await.unwrap().unwrap();
    db.set_chain_rooms(uid, desk, &[study]).await.unwrap().unwrap();
    let rooms = db.list_rooms(uid).await.unwrap();
    assert_eq!(room_of(&rooms, "Study").chain_ids, vec![speaker.min(desk), speaker.max(desk)]);
    assert_eq!(room_of(&rooms, "Kitchen").chain_ids, vec![speaker], "a repeat is one link");

    // The room goes; both chains stay, and the speaker is still in the Study.
    db.delete_room(uid, study).await.unwrap().unwrap();
    assert_eq!(db.get_chains(uid).await.unwrap().len(), 2);
    let rooms = db.list_rooms(uid).await.unwrap();
    assert_eq!(room_of(&rooms, "Kitchen").chain_ids, vec![speaker]);

    // The chain goes; the room stays, empty.
    assert!(db.delete_chain(uid, speaker).await.unwrap());
    let rooms = db.list_rooms(uid).await.unwrap();
    assert!(room_of(&rooms, "Kitchen").chain_ids.is_empty());

    // [] takes a chain out of every room.
    db.set_chain_rooms(uid, desk, &[kitchen]).await.unwrap().unwrap();
    db.set_chain_rooms(uid, desk, &[]).await.unwrap().unwrap();
    assert!(db.list_rooms(uid).await.unwrap().iter().all(|r| r.chain_ids.is_empty()));
}

/// The built-ins can be reordered, not renamed or deleted; and a room of your
/// own already called "On the go" becomes the built-in rather than a clash.
#[tokio::test]
async fn built_in_rooms_keep_their_names() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    let mine = db.create_room(uid, "On the go", Some("car")).await.unwrap().unwrap();
    let rooms = db.list_rooms(uid).await.unwrap();
    assert_eq!(rooms.len(), 1, "adopted, not duplicated");
    assert_eq!(room_of(&rooms, "On the go").id, mine);
    assert_eq!(room_of(&rooms, "On the go").kind, "portable");

    assert_eq!(
        db.update_room(uid, mine, Some("Car"), None, None).await.unwrap(),
        Err(RoomRefusal::BuiltIn)
    );
    assert_eq!(db.delete_room(uid, mine).await.unwrap(), Err(RoomRefusal::BuiltIn));
    db.update_room(uid, mine, None, Some(None), Some(5)).await.unwrap().unwrap();
    let r = room_of(&db.list_rooms(uid).await.unwrap(), "On the go");
    assert_eq!((r.icon, r.sort), (None, 5), "an icon and a place in the order may change");
}

/// Folding a chain into another carries its rooms over, and deleting the
/// person takes their rooms with them.
#[tokio::test]
async fn rooms_follow_a_fold_and_go_with_their_owner() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    let phone = db.upsert_equipment(uid, "Xperia", "dap", None, None, 0.0, None).await.unwrap();
    let hd569 =
        db.upsert_equipment(uid, "HD 569", "headphones", None, None, 0.0, None).await.unwrap();
    let hexa = db.upsert_equipment(uid, "Hexa", "iem", None, None, 0.0, None).await.unwrap();
    let commute =
        chain_of(&db, uid, "Commute Phone", &[("Xperia", phone), ("HD 569", hd569)]).await;
    let summer = chain_of(&db, uid, "Summer Commute", &[("Xperia", phone), ("Hexa", hexa)]).await;
    let car = db.create_room(uid, "Car", None).await.unwrap().unwrap();
    let go = db.ensure_builtin_room(uid, "portable").await.unwrap();
    db.set_chain_rooms(uid, commute, &[go]).await.unwrap().unwrap();
    db.set_chain_rooms(uid, summer, &[go, car]).await.unwrap().unwrap();

    db.fold_chain_into_variant(uid, summer, commute, FoldTarget::New("Hexa"))
        .await
        .unwrap()
        .expect("the fold is allowed");
    let rooms = db.list_rooms(uid).await.unwrap();
    assert_eq!(
        room_of(&rooms, "Car").chain_ids,
        vec![commute],
        "the folded chain's room carries over"
    );
    assert_eq!(room_of(&rooms, "On the go").chain_ids, vec![commute], "once, not twice");

    assert!(db.delete_user(uid).await.unwrap(), "rooms must not block deleting their owner");
    let left: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM rooms").fetch_one(&db.pool).await.unwrap();
    assert_eq!(left, 0);
}

/// Deleting a person who has used the chain features fully: a setup, a mapped
/// output carrying it, a machine with a default chain, a pairing in flight and
/// a room. Each of those used to block the delete on a foreign key.
#[tokio::test]
async fn deleting_a_person_with_setups_outputs_machines_and_rooms_succeeds() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    let hd = db.upsert_equipment(uid, "HD 569", "headphones", None, None, 0.0, None).await.unwrap();
    let hexa = db.upsert_equipment(uid, "Hexa", "iem", None, None, 0.0, None).await.unwrap();
    let chain = chain_of(&db, uid, "Commute", &[("HD 569", hd)]).await;
    let v = db
        .create_variant(
            uid,
            chain,
            "Summer",
            &[VariantOverride { position: 0, equipment_id: Some(hexa), name: Some("Hexa".into()) }],
        )
        .await
        .unwrap();
    db.record_output(uid, "Bluetooth", None).await.unwrap();
    db.set_binding(uid, "Bluetooth", Some(chain), Some(v)).await.unwrap();
    let dev = db.upsert_device(uid, "m-1", Some("Phone"), None, None).await.unwrap();
    sqlx::query("UPDATE devices SET default_chain_id = ? WHERE id = ?")
        .bind(chain)
        .bind(dev)
        .execute(&db.pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO pairing_requests (device_code_hash, user_code, client_name, scopes, \
         user_id, default_chain_id, created_at, expires_at) VALUES ('h', 'C', 'x', 'submit', ?, ?, 0, 9e9)",
    )
    .bind(uid)
    .bind(chain)
    .execute(&db.pool)
    .await
    .unwrap();
    let room = db.create_room(uid, "Study", None).await.unwrap().unwrap();
    db.set_chain_rooms(uid, chain, &[room]).await.unwrap().unwrap();

    assert!(db.delete_user(uid).await.unwrap());
    for table in ["chain_variants", "signal_chains", "chain_bindings", "devices", "rooms"] {
        let n: i64 = sqlx::query_scalar(&format!("SELECT COUNT(*) FROM {table}"))
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(n, 0, "{table} left behind");
    }
}

/// A new room goes after the person's own rooms and before the built-ins,
/// even after a reorder has moved a built-in up the list.
#[tokio::test]
async fn a_new_room_lands_before_the_built_ins() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    let go = db.ensure_builtin_room(uid, "portable").await.unwrap();
    let study = db.create_room(uid, "Study", None).await.unwrap().unwrap();
    let names = |rs: Vec<Room>| rs.into_iter().map(|r| r.name).collect::<Vec<_>>();
    assert_eq!(names(db.list_rooms(uid).await.unwrap()), ["Study", "On the go"]);

    // The way the Rooms page reorders: every position rewritten.
    db.update_room(uid, study, None, None, Some(0)).await.unwrap().unwrap();
    db.update_room(uid, go, None, None, Some(1)).await.unwrap().unwrap();
    db.create_room(uid, "Garden", None).await.unwrap().unwrap();
    assert_eq!(names(db.list_rooms(uid).await.unwrap()), ["Study", "Garden", "On the go"]);
}

// ── Phase 2: where listens come from, boxes, the inbox ──

/// A listen saved with no chain, from a device and/or token and/or output, the
/// way ingest records it.
async fn unfiled(
    db: &Database,
    uid: i64,
    ts: i64,
    device: Option<i64>,
    token: Option<i64>,
    output: Option<&str>,
    source: &str,
    skipped: bool,
) {
    let p = Play::new(format!("T{ts}"), "A".into(), ts as u64, format!("u-{ts}"), source.into());
    db.save_scrobble(
        uid,
        &p,
        None,
        device,
        None,
        None,
        None,
        None,
        None,
        ListenDisposition { imported: false, skipped, skip_unknown: false, short: false },
    )
    .await
    .unwrap();
    db.set_listen_origin(
        uid,
        &p.source_id,
        source,
        &ListenOrigin { token_id: token, output, chain_source: "none" },
    )
    .await
    .unwrap();
}

async fn token_id_named(db: &Database, uid: i64, name: &str) -> i64 {
    db.create_token(uid, name, "submit", None, false).await.unwrap();
    sqlx::query_scalar("SELECT id FROM tokens WHERE user_id = ? AND name = ?")
        .bind(uid)
        .bind(name)
        .fetch_one(&db.pool)
        .await
        .unwrap()
}

/// Two phones both report "Phone speaker". Once their reporters are tied to
/// boxes, each box's output is its own and outranks the old by-name mapping.
#[tokio::test]
async fn an_output_learned_per_box_outranks_the_same_name_from_anything() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    let xperia = db.upsert_equipment(uid, "Xperia", "phone", None, None, 0.0, None).await.unwrap();
    let pixel = db.upsert_equipment(uid, "Pixel", "phone", None, None, 0.0, None).await.unwrap();
    let commute = chain_of(&db, uid, "Commute", &[]).await;
    let kitchen = chain_of(&db, uid, "Kitchen", &[]).await;

    // The old world: one row per name, so both phones share it.
    db.record_output(uid, "Phone speaker", None).await.unwrap();
    db.set_binding(uid, "Phone speaker", Some(kitchen), None).await.unwrap();

    let dev = db.upsert_device(uid, "m-x", Some("TIDAL on XQ-DQ54"), None, None).await.unwrap();
    assert_eq!(db.source_equipment(uid, Some(dev), None).await.unwrap(), None);
    db.tie_reporters(uid, Some(xperia), &[dev], &[]).await.unwrap();
    assert_eq!(db.source_equipment(uid, Some(dev), None).await.unwrap(), Some(xperia));

    db.record_device_output(uid, xperia, "Phone speaker", Some("speaker")).await.unwrap();
    assert_eq!(
        db.resolve_device_binding(uid, xperia, "Phone speaker").await.unwrap(),
        None,
        "seen, not mapped"
    );
    db.set_device_binding(uid, xperia, "Phone speaker", Some(commute), None).await.unwrap();
    assert_eq!(
        db.resolve_device_binding(uid, xperia, "Phone speaker").await.unwrap(),
        Some((commute, None))
    );
    assert_eq!(
        db.resolve_device_binding(uid, pixel, "Phone speaker").await.unwrap(),
        None,
        "the other phone's is its own"
    );
    assert_eq!(
        db.resolve_binding(uid, "Phone speaker").await.unwrap(),
        Some((kitchen, None)),
        "the old rung still answers"
    );

    // Deleting the chain lets go of the box's output; deleting the box takes
    // its outputs and frees its reporters.
    assert!(db.delete_chain(uid, commute).await.unwrap());
    assert_eq!(db.resolve_device_binding(uid, xperia, "Phone speaker").await.unwrap(), None);
    assert!(db.delete_equipment(uid, xperia).await.unwrap());
    assert!(db.list_device_bindings(uid).await.unwrap().is_empty());
    assert_eq!(db.source_equipment(uid, Some(dev), None).await.unwrap(), None);
}

/// The inbox asks only about unfiled, unskipped plays from the last 30 days,
/// suggests a box only by a name it carries, and asks which box when nothing
/// matches. "Not now" hides a question.
#[tokio::test]
async fn the_inbox_asks_about_unfiled_plays_and_suggests_boxes_by_name() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    let now = Database::now_secs();
    let xperia = db
        .upsert_equipment(uid, "Xperia 1 V", "phone", Some("Sony"), Some("XQ-DQ54"), 0.0, None)
        .await
        .unwrap();
    let tidal = db
        .upsert_device(uid, "m-t", Some("TIDAL on XQ-DQ54"), Some("Android"), None)
        .await
        .unwrap();
    let navi = db.upsert_device(uid, "m-n", Some("NavidromeUI"), Some("Web"), None).await.unwrap();
    let tok = token_id_named(&db, uid, "xperia 1 v").await;

    unfiled(&db, uid, now - 3600, Some(tidal), None, Some("Bluetooth"), "ingest", false).await;
    unfiled(&db, uid, now - 3500, Some(tidal), None, Some("Bluetooth"), "ingest", false).await;
    unfiled(&db, uid, now - 3400, Some(navi), None, None, "ingest", false).await;
    unfiled(&db, uid, now - 3300, Some(navi), None, None, "ingest", true).await; // a skip: never asked
    unfiled(&db, uid, now - 40 * 86_400, Some(navi), None, None, "ingest", false).await; // too old
    unfiled(&db, uid, now - 3200, None, None, None, "Navidrome", false).await;

    let qs = db.chain_inbox(uid).await.unwrap();
    let kinds: Vec<&str> = qs.iter().map(|q| q.kind).collect();
    assert_eq!(
        kinds,
        ["same_box", "which_box", "where", "where", "where"],
        "boxes first: {kinds:?}"
    );

    let same = &qs[0];
    assert_eq!(same.equipment_id, Some(xperia));
    let named: Vec<&str> = same.reporters.iter().map(|r| r.name.as_str()).collect();
    assert!(
        named.contains(&"TIDAL on XQ-DQ54") && named.contains(&"xperia 1 v"),
        "the model number and the name both match: {named:?}"
    );
    assert!(!named.contains(&"NavidromeUI"));
    assert_eq!(qs[1].reporters[0].name, "NavidromeUI", "nothing matches, so it asks which box");

    let tidal_q = qs.iter().find(|q| q.device.as_ref().is_some_and(|d| d.id == tidal)).unwrap();
    assert_eq!((tidal_q.plays, tidal_q.rule), (Some(2), Some("output")));
    let navi_q = qs.iter().find(|q| q.device.as_ref().is_some_and(|d| d.id == navi)).unwrap();
    assert_eq!(
        (navi_q.plays, navi_q.rule),
        (Some(1), Some("device")),
        "the skip and the old play are not counted"
    );
    let bare = qs.iter().find(|q| q.source_name.as_deref() == Some("Navidrome")).unwrap();
    assert_eq!(bare.rule, Some("none"), "nothing identifies it, so nothing can be remembered");

    // Tie the phone's reporters; its question goes and its output rule becomes
    // the box's own.
    db.tie_reporters(uid, Some(xperia), &[tidal], &[tok]).await.unwrap();
    db.dismiss_inbox(uid, &qs[1].key).await.unwrap();
    let qs = db.chain_inbox(uid).await.unwrap();
    assert!(qs.iter().all(|q| q.kind == "where"), "both box questions answered or put off");
    let tidal_q = qs.iter().find(|q| q.device.as_ref().is_some_and(|d| d.id == tidal)).unwrap();
    assert_eq!(tidal_q.rule, Some("device_output"));
    let _ = tok;
}

/// Answering "where were you?" writes the rule future plays follow and files
/// exactly the plays it counted: not the skip, not the one from before the
/// window, not one from another output.
#[tokio::test]
async fn answering_where_files_exactly_what_was_counted() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    let now = Database::now_secs();
    let phone = db.upsert_equipment(uid, "Xperia", "phone", None, None, 0.0, None).await.unwrap();
    let dev = db.upsert_device(uid, "m-x", Some("Phone"), None, None).await.unwrap();
    db.tie_reporters(uid, Some(phone), &[dev], &[]).await.unwrap();
    let commute = chain_of(&db, uid, "Commute", &[]).await;

    unfiled(&db, uid, now - 100, Some(dev), None, Some("Bluetooth"), "ingest", false).await;
    unfiled(&db, uid, now - 90, Some(dev), None, Some("Bluetooth"), "ingest", false).await;
    unfiled(&db, uid, now - 80, Some(dev), None, Some("Bluetooth"), "ingest", true).await;
    unfiled(&db, uid, now - 70, Some(dev), None, Some("Jack"), "ingest", false).await;
    unfiled(&db, uid, now - 40 * 86_400, Some(dev), None, Some("Bluetooth"), "ingest", false).await;

    let q = db
        .chain_inbox(uid)
        .await
        .unwrap()
        .into_iter()
        .find(|q| q.output.as_deref() == Some("Bluetooth"))
        .unwrap();
    assert_eq!(q.plays, Some(2));
    let done = db
        .answer_where(
            uid,
            Some(dev),
            None,
            Some("Bluetooth"),
            "ingest",
            q.since.unwrap(),
            commute,
            None,
            true,
        )
        .await
        .unwrap();
    assert_eq!(
        (done.rule, done.moved),
        ("device_output", 2),
        "the number on the button is the number that moves"
    );
    assert_eq!(
        db.resolve_device_binding(uid, phone, "Bluetooth").await.unwrap(),
        Some((commute, None))
    );

    let filed: Vec<(i64, Option<i64>)> = sqlx::query_as(
        "SELECT timestamp, chain_id FROM scrobbles WHERE user_id = ? ORDER BY timestamp",
    )
    .bind(uid)
    .fetch_all(&db.pool)
    .await
    .unwrap();
    let chain_at = |ts: i64| filed.iter().find(|(t, _)| *t == ts).unwrap().1;
    assert_eq!(chain_at(now - 100), Some(commute));
    assert_eq!(chain_at(now - 90), Some(commute));
    assert_eq!(chain_at(now - 80), None, "a skip is not filed");
    assert_eq!(chain_at(now - 70), None, "another output is another question");
    assert_eq!(chain_at(now - 40 * 86_400), None, "older than what was counted");

    // A token rung, without backfill: the rule only.
    let tok = token_id_named(&db, uid, "laptop").await;
    let done = db
        .answer_where(uid, None, Some(tok), None, "ingest", now - 86_400, commute, None, false)
        .await
        .unwrap();
    assert_eq!((done.rule, done.moved), ("token", 0));
    let default: Option<i64> =
        sqlx::query_scalar("SELECT default_chain_id FROM tokens WHERE id = ?")
            .bind(tok)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(default, Some(commute));
}

/// An alias is remembered once, ignoring case and punctuation, and a reporter
/// carrying it is suggested as that box.
#[tokio::test]
async fn an_alias_is_remembered_once_and_suggests_the_box() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    let now = Database::now_secs();
    let phone = db.upsert_equipment(uid, "Phone", "phone", None, None, 0.0, None).await.unwrap();
    db.add_alias(uid, phone, "XQ-DQ54").await.unwrap();
    db.add_alias(uid, phone, "xq dq54").await.unwrap();
    db.add_alias(uid, phone, "   ").await.unwrap();
    let gear = db.get_equipment(uid).await.unwrap();
    assert_eq!(gear.iter().find(|g| g.id == phone).unwrap().aliases, vec!["XQ-DQ54".to_string()]);

    let chrome = db.upsert_device(uid, "m-c", Some("Chrome on xq-dq54"), None, None).await.unwrap();
    unfiled(&db, uid, now - 60, Some(chrome), None, None, "ingest", false).await;
    let qs = db.chain_inbox(uid).await.unwrap();
    assert_eq!(qs[0].kind, "same_box");
    assert_eq!(qs[0].equipment_id, Some(phone));

    db.tie_reporters(uid, Some(phone), &[chrome], &[]).await.unwrap();
    let gear = db.get_equipment(uid).await.unwrap();
    assert_eq!(
        gear.iter().find(|g| g.id == phone).unwrap().reporters,
        vec!["Chrome on xq-dq54".to_string()]
    );
}

/// Gear that has left (#165) keeps every hour, drops out of the inbox's
/// suggestions, and its dates follow its status: a date the status has no use
/// for is cleared, a date not mentioned is kept.
#[tokio::test]
async fn gear_that_has_left_keeps_its_hours_and_leaves_the_suggestions() {
    use crate::db::gear::GearDates;
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    let now = Database::now_secs();
    let phone = db.upsert_equipment(uid, "Pixel", "phone", None, None, 0.0, None).await.unwrap();
    let cid = db
        .create_chain(&SignalChain {
            id: None,
            user_id: uid,
            name: "Commute".into(),
            description: None,
            components: vec![ChainComponent {
                component_type: ComponentType::Source,
                name: "Pixel".into(),
                detail: None,
                since: None,
                equipment_id: Some(phone),
                options: None,
                slot_name: None,
            }],
            listening_context: ListeningContext::Active,
            icon: None,
            is_active: true,
            shared: false,
            total_hours: 0.0,
            created_at: 0,
        })
        .await
        .unwrap();
    let mut p = play("a", "x", (now - 7_200) as u64);
    p.duration = Some(3600);
    db.save_scrobble(uid, &p, None, None, None, None, None, None, None, ListenDisposition::LIVE)
        .await
        .unwrap();
    let ids: Vec<i64> = db.get_all_scrobbles(uid).await.unwrap().iter().map(|r| r.id).collect();
    db.bulk_set_scrobble_chain(uid, &ids, Some(cid), None).await.unwrap();
    let row = |gear: Vec<EquipmentRow>| gear.into_iter().find(|g| g.id == phone).unwrap();
    let hours = |g: &EquipmentRow| (g.total_hours * 100.0).round() / 100.0;
    assert_eq!(hours(&row(db.get_equipment(uid).await.unwrap())), 1.0);

    // A reporter by the same name is suggested as this box while it is ours.
    let dev = db.upsert_device(uid, "m-p", Some("Pixel"), None, None).await.unwrap();
    unfiled(&db, uid, now - 60, Some(dev), None, None, "ingest", false).await;
    let qs = db.chain_inbox(uid).await.unwrap();
    assert!(qs.iter().any(|q| q.kind == "same_box" && q.equipment_id == Some(phone)));

    let set = |status: Option<&'static str>, dates: GearDates| {
        let db = &db;
        async move {
            assert!(db
                .update_equipment(
                    uid, phone, "Pixel", "phone", None, None, None, None, status, dates
                )
                .await
                .unwrap());
            row(db.get_equipment(uid).await.unwrap())
        }
    };

    // Sold: the date is kept, every hour stays, and the inbox stops asking.
    let sold =
        set(Some("sold"), GearDates { left_at: Some(Some(1_762_000_000)), due_back: None }).await;
    assert_eq!((sold.status.as_deref(), sold.left_at), (Some("sold"), Some(1_762_000_000)));
    assert_eq!(hours(&sold), 1.0, "a status never changes a count");
    assert_eq!(
        db.get_chain(uid, cid).await.unwrap().unwrap().components[0].equipment_id,
        Some(phone),
        "the chain still names it"
    );
    let qs = db.chain_inbox(uid).await.unwrap();
    assert!(!qs.iter().any(|q| q.equipment_id == Some(phone)), "gone gear is never suggested");

    // Re-saved without the date (an older editor): kept.
    let again = set(Some("retired"), GearDates::default()).await;
    assert_eq!(again.left_at, Some(1_762_000_000));

    // Back in use: the leaving date goes, since it is no longer true.
    let back = set(Some("spare"), GearDates::default()).await;
    assert_eq!((back.left_at, back.due_back), (None, None));

    // On loan with a date; lent keeps it when not mentioned; nothing clears it.
    let due = now + 12 * 86_400;
    let lent =
        set(Some("on_loan"), GearDates { left_at: Some(Some(5)), due_back: Some(Some(due)) }).await;
    assert_eq!((lent.left_at, lent.due_back), (None, Some(due)), "a loan has no leaving date");
    assert_eq!(set(Some("lent"), GearDates::default()).await.due_back, Some(due));
    assert_eq!(set(None, GearDates::default()).await.due_back, None);
}

// ── What's on now (phase 3) ──

fn step_of(t: ComponentType, name: &str, gear: i64, options: Option<Vec<i64>>) -> ChainComponent {
    ChainComponent {
        component_type: t,
        name: name.into(),
        detail: None,
        since: None,
        equipment_id: Some(gear),
        options,
        slot_name: None,
    }
}

async fn chain_with(db: &Database, uid: i64, name: &str, steps: Vec<ChainComponent>) -> i64 {
    db.create_chain(&SignalChain {
        id: None,
        user_id: uid,
        name: name.into(),
        description: None,
        components: steps,
        listening_context: ListeningContext::Active,
        icon: None,
        is_active: true,
        shared: false,
        total_hours: 0.0,
        created_at: 0,
    })
    .await
    .unwrap()
}

/// An hour's play through a chain, filed however `save_scrobble` decides
/// unless `variant` names one.
async fn played(db: &Database, uid: i64, chain: i64, ts: i64, variant: Option<i64>) {
    let mut p = Play::new(format!("T{ts}"), "A".into(), ts as u64, format!("p-{ts}"), "t".into());
    p.duration = Some(3600);
    db.save_scrobble(
        uid,
        &p,
        None,
        None,
        Some(chain),
        variant,
        None,
        None,
        None,
        ListenDisposition::LIVE,
    )
    .await
    .unwrap();
}

async fn variant_at(db: &Database, uid: i64, ts: i64) -> Option<i64> {
    sqlx::query_scalar("SELECT chain_variant_id FROM scrobbles WHERE user_id = ? AND timestamp = ?")
        .bind(uid)
        .bind(ts)
        .fetch_one(&db.pool)
        .await
        .unwrap()
}

/// Gear seconds as a sorted list, for comparing before and after.
async fn gear_secs(db: &Database, uid: i64) -> Vec<(i64, i64)> {
    let mut v: Vec<(i64, i64)> = db.equipment_seconds(uid).await.unwrap().0.into_iter().collect();
    v.sort();
    v
}

/// A switch files plays from its moment on. A backdated one stops at the next
/// recorded switch of the same step and leaves it standing, and a play an
/// output picked by itself never moves.
#[tokio::test]
async fn a_backdated_switch_moves_plays_up_to_the_next_switch_of_that_step() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    let gear = |n: &'static str| {
        let db = &db;
        async move { db.upsert_equipment(uid, n, "headphones", None, None, 0.0, None).await.unwrap() }
    };
    let xperia = db.upsert_equipment(uid, "Xperia", "phone", None, None, 0.0, None).await.unwrap();
    let (hd569, hexa, s08, tw4) =
        (gear("HD 569").await, gear("Hexa").await, gear("S08").await, gear("TW4").await);
    let chain = chain_with(
        &db,
        uid,
        "Commute",
        vec![
            step_of(ComponentType::Source, "Xperia", xperia, None),
            step_of(ComponentType::Transducer, "HD 569", hd569, Some(vec![hexa, s08, tw4, hd569])),
        ],
    )
    .await;
    let opts = db.get_chain(uid, chain).await.unwrap().unwrap().components[1].options.clone();
    assert_eq!(opts, Some(vec![hd569, hexa, s08, tw4]), "the wired gear first");

    let day = 86_400;
    let t0 = Database::now_secs() - 100 * day;
    let d = |n: i64| t0 + n * day;
    for n in [1, 10, 20, 30, 40] {
        played(&db, uid, chain, d(n), None).await;
    }
    // TW4 over Bluetooth: an output that picks the earbuds by itself.
    let tw4_v = db
        .create_variant(
            uid,
            chain,
            "bt",
            &[VariantOverride { position: 1, equipment_id: Some(tw4), name: None }],
        )
        .await
        .unwrap();
    played(&db, uid, chain, d(35), Some(tw4_v)).await;

    // S08 since day 15: nothing recorded after, so up to now.
    let s = db.fit(uid, chain, 1, s08, Some(d(15)), false).await.unwrap().unwrap();
    assert_eq!(
        (s.moved, s.until, s.now_on),
        (3, None, true),
        "days 20, 30 and 40; not the TW4 play"
    );

    // Hexa since day 5: stops at the S08 switch, which stays.
    let preview = db.fit(uid, chain, 1, hexa, Some(d(5)), true).await.unwrap().unwrap();
    assert_eq!((preview.moved, preview.until, preview.now_on), (1, Some(d(15)), false));
    assert_eq!(variant_at(&db, uid, d(10)).await, None, "a dry run writes nothing");
    let h = db.fit(uid, chain, 1, hexa, Some(d(5)), false).await.unwrap().unwrap();
    assert_eq!(h.moved, preview.moved, "the count shown is the count moved");

    let on = db.whats_on(uid, chain).await.unwrap().unwrap();
    assert_eq!((on.slots[0].on, on.slots[0].on_since), (s08, Some(d(15))), "S08 is still on");
    assert_eq!(variant_at(&db, uid, d(1)).await, None, "before any switch: as wired");
    let hexa_v = variant_at(&db, uid, d(10)).await;
    let s08_v = variant_at(&db, uid, d(20)).await;
    assert!(hexa_v.is_some() && s08_v.is_some() && hexa_v != s08_v);
    assert_eq!(variant_at(&db, uid, d(35)).await, Some(tw4_v), "the output's pick stays");
    let hexa_opt = on.slots[0].options.iter().find(|o| o.equipment_id == hexa).unwrap();
    assert_eq!(hexa_opt.first_play, Some(d(10)));

    // A new play takes what is on at its time.
    played(&db, uid, chain, d(99), None).await;
    assert_eq!(variant_at(&db, uid, d(99)).await, s08_v);

    // Hexa again since day 25, inside the S08 stretch: up to now.
    let h2 = db.fit(uid, chain, 1, hexa, Some(d(25)), false).await.unwrap().unwrap();
    assert_eq!((h2.moved, h2.now_on), (3, true), "days 30, 40 and 99");
    assert_eq!(variant_at(&db, uid, d(20)).await, s08_v, "before the moment stays");
    assert_eq!(variant_at(&db, uid, d(30)).await, hexa_v, "one variant per set of picks");
    assert_eq!(variant_at(&db, uid, d(35)).await, Some(tw4_v));

    // And the gear hours follow the plays.
    let secs: HashMap<i64, i64> = gear_secs(&db, uid).await.into_iter().collect();
    assert_eq!(secs.get(&hd569), Some(&3600));
    assert_eq!(secs.get(&hexa), Some(&(4 * 3600)));
    assert_eq!(secs.get(&s08), Some(&3600));
    assert_eq!(secs.get(&tw4), Some(&3600));
    assert_eq!(secs.get(&xperia), Some(&(7 * 3600)));

    assert_eq!(db.fit(uid, chain, 0, xperia, None, true).await.unwrap(), Err(FitRefusal::NotASlot));
    assert_eq!(
        db.fit(uid, chain, 1, xperia, None, true).await.unwrap(),
        Err(FitRefusal::NotAnOption)
    );
    assert_eq!(
        db.fit(uid, chain, 1, hexa, Some(Database::now_secs() + day), true).await.unwrap(),
        Err(FitRefusal::InFuture)
    );
    // Deleting the chain clears its history first.
    assert!(db.delete_chain(uid, chain).await.unwrap());
}

/// Named setups that swap gear become slot options with no hour moving;
/// setups that change no gear become sitting titles; and a save that leaves
/// `options` out keeps them.
#[tokio::test]
async fn named_setups_become_options_and_moods_become_session_titles() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    let other = db.create_user("kim", None, "pw", "user").await.unwrap();
    let xperia = db.upsert_equipment(uid, "Xperia", "phone", None, None, 0.0, None).await.unwrap();
    let hd569 =
        db.upsert_equipment(uid, "HD 569", "headphones", None, None, 0.0, None).await.unwrap();
    let hexa = db.upsert_equipment(uid, "Hexa", "iem", None, None, 0.0, None).await.unwrap();
    let theirs = db.upsert_equipment(other, "Theirs", "iem", None, None, 0.0, None).await.unwrap();
    let steps = vec![
        step_of(ComponentType::Source, "Xperia", xperia, None),
        step_of(ComponentType::Transducer, "HD 569", hd569, None),
    ];
    let chain = chain_with(&db, uid, "Commute", steps.clone()).await;
    let summer = db
        .create_variant(
            uid,
            chain,
            "Summer Commute",
            &[VariantOverride { position: 1, equipment_id: Some(hexa), name: Some("Hexa".into()) }],
        )
        .await
        .unwrap();
    let casual = db.create_variant(uid, chain, "Casual Play", &[]).await.unwrap();
    let t = Database::now_secs() - 10 * 86_400;
    played(&db, uid, chain, t, Some(summer)).await;
    played(&db, uid, chain, t + 4000, Some(summer)).await;
    played(&db, uid, chain, t + 9000, None).await;
    played(&db, uid, chain, t + 20_000, Some(casual)).await;
    played(&db, uid, chain, t + 30_000, Some(casual)).await;
    // Two sittings for the mood plays; one already titled.
    for (ts, title) in [(t + 20_000, None::<&str>), (t + 30_000, Some("Late one"))] {
        let sid: i64 = sqlx::query_scalar(
            "INSERT INTO sessions (user_id, chain_id, started_at, ended_at, title) VALUES (?, ?, ?, ?, ?) RETURNING id",
        )
        .bind(uid)
        .bind(chain)
        .bind(ts)
        .bind(ts + 3600)
        .bind(title)
        .fetch_one(&db.pool)
        .await
        .unwrap();
        sqlx::query("UPDATE scrobbles SET session_id = ? WHERE user_id = ? AND timestamp = ?")
            .bind(sid)
            .bind(uid)
            .bind(ts)
            .execute(&db.pool)
            .await
            .unwrap();
    }
    let before = gear_secs(&db, uid).await;

    assert_eq!(
        db.adopt_setups(uid).await.unwrap(),
        1,
        "Summer Commute; Casual Play changes no gear"
    );
    assert_eq!(db.adopt_setups(uid).await.unwrap(), 0, "once");
    assert_eq!(gear_secs(&db, uid).await, before, "no hour moves");
    let comps = db.get_chain(uid, chain).await.unwrap().unwrap().components;
    assert_eq!(comps[1].options, Some(vec![hd569, hexa]));
    assert_eq!(db.current_picks(uid).await.unwrap()[&chain][&1], hd569, "nothing switched yet");
    // A Hexa switch reuses the adopted setup rather than making another.
    db.fit(uid, chain, 1, hexa, Some(t + 9000), false).await.unwrap().unwrap();
    assert_eq!(variant_at(&db, uid, t + 9000).await, Some(summer));
    let before = gear_secs(&db, uid).await;

    // The route editor saves without `options`: they stay. Foreign gear is
    // dropped, and `[]` ends the slot.
    let mut edited = steps.clone();
    db.update_chain(uid, chain, "Commute", None, &edited, "active", None).await.unwrap();
    assert_eq!(
        db.get_chain(uid, chain).await.unwrap().unwrap().components[1].options,
        Some(vec![hd569, hexa])
    );
    edited[1].options = Some(vec![theirs, hexa, hexa]);
    db.update_chain(uid, chain, "Commute", None, &edited, "active", None).await.unwrap();
    assert_eq!(
        db.get_chain(uid, chain).await.unwrap().unwrap().components[1].options,
        Some(vec![hd569, hexa])
    );

    let moods = db.mood_setups(uid).await.unwrap();
    assert_eq!(moods.len(), 1);
    assert_eq!(
        (moods[0].id, moods[0].plays, moods[0].sessions),
        (casual, 1, 1),
        "the titled sitting is not counted"
    );
    let q = db.slot_questions(uid).await.unwrap();
    assert!(q.iter().any(|q| q.kind == "moods"));
    let done = db.retire_mood_setups(uid, &[casual, summer]).await.unwrap();
    assert_eq!((done.sessions_titled, done.removed), (1, 1), "Summer Commute is not a mood");
    let titles: Vec<Option<String>> =
        sqlx::query_scalar("SELECT title FROM sessions WHERE user_id = ? ORDER BY started_at")
            .bind(uid)
            .fetch_all(&db.pool)
            .await
            .unwrap();
    assert_eq!(titles, vec![Some("Casual Play".into()), Some("Late one".into())]);
    assert_eq!(variant_at(&db, uid, t + 20_000).await, None, "the play keeps its chain, as wired");
    assert_eq!(gear_secs(&db, uid).await, before);

    edited[1].options = Some(vec![]);
    db.update_chain(uid, chain, "Commute", None, &edited, "active", None).await.unwrap();
    assert_eq!(db.get_chain(uid, chain).await.unwrap().unwrap().components[1].options, None);
    // Deleting the person clears the switch history too.
    db.delete_user(uid).await.unwrap();
}

/// Two chains that swap one box past the player become one chain with an
/// option there; a chain on another player is not offered.
#[tokio::test]
async fn a_chain_that_swaps_one_box_merges_in_as_an_option() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    let xperia = db.upsert_equipment(uid, "Xperia", "phone", None, None, 0.0, None).await.unwrap();
    let walkman = db.upsert_equipment(uid, "Walkman", "dap", None, None, 0.0, None).await.unwrap();
    let hd569 =
        db.upsert_equipment(uid, "HD 569", "headphones", None, None, 0.0, None).await.unwrap();
    let hexa = db.upsert_equipment(uid, "Hexa", "iem", None, None, 0.0, None).await.unwrap();
    let src = |g: i64| step_of(ComponentType::Source, "src", g, None);
    let phone = chain_with(
        &db,
        uid,
        "Commute Phone",
        vec![src(xperia), step_of(ComponentType::Transducer, "HD 569", hd569, None)],
    )
    .await;
    let summer = chain_with(
        &db,
        uid,
        "Summer Commute",
        vec![src(xperia), step_of(ComponentType::Transducer, "Hexa", hexa, None)],
    )
    .await;
    let walk = chain_with(
        &db,
        uid,
        "Commute Walkman",
        vec![src(walkman), step_of(ComponentType::Transducer, "HD 569", hd569, None)],
    )
    .await;
    let t = Database::now_secs() - 5 * 86_400;
    played(&db, uid, phone, t, None).await;
    played(&db, uid, phone, t + 4000, None).await;
    played(&db, uid, summer, t + 8000, None).await;
    played(&db, uid, walk, t + 12_000, None).await;
    let before = gear_secs(&db, uid).await;

    let m = db.merge_candidates(uid).await.unwrap();
    assert_eq!(m.len(), 1, "the Walkman chain differs at the player: {m:?}");
    assert_eq!((m[0].chain_id, m[0].other_chain_id, m[0].position), (phone, summer, 1));
    assert!(db.slot_questions(uid).await.unwrap().iter().any(|q| q.kind == "merge"));

    assert!(db.merge_as_option(uid, phone, walk).await.unwrap().is_err());
    let out = db.merge_as_option(uid, phone, summer).await.unwrap().unwrap();
    assert_eq!(out.listens, 1);
    assert!(db.get_chain(uid, summer).await.unwrap().is_none());
    let comps = db.get_chain(uid, phone).await.unwrap().unwrap().components;
    assert_eq!(comps[1].options, Some(vec![hd569, hexa]));
    assert_eq!(gear_secs(&db, uid).await, before, "the Hexa hour stays on the Hexa");
    assert!(db.merge_candidates(uid).await.unwrap().is_empty());
}

// ── The route editor (phase 4) ──

/// "From now on": the old route stays on every play already logged, what is
/// on now carries over by gear, an output's own pick keeps picking, and a
/// switch cannot reach back past the change.
#[tokio::test]
async fn a_route_saved_from_now_on_leaves_past_plays_on_the_old_route() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    let g = |n: &'static str, t: &'static str| {
        let db = &db;
        async move { db.upsert_equipment(uid, n, t, None, None, 0.0, None).await.unwrap() }
    };
    let (dell, mimir, dawn) =
        (g("Dell", "computer").await, g("Mimir", "dac").await, g("Dawn", "dac").await);
    let (hd650, hexa) = (g("HD 650", "headphones").await, g("Hexa", "iem").await);
    let steps = |dac: (i64, &str)| {
        vec![
            step_of(ComponentType::Source, "Dell", dell, None),
            step_of(ComponentType::Dac, dac.1, dac.0, None),
            step_of(ComponentType::Transducer, "HD 650", hd650, Some(vec![hd650, hexa])),
        ]
    };
    let chain = chain_with(&db, uid, "Desk", steps((mimir, "Mimir"))).await;
    let day = 86_400;
    let t0 = Database::now_secs() - 30 * day;
    played(&db, uid, chain, t0, None).await;
    played(&db, uid, chain, t0 + day, None).await;
    db.fit(uid, chain, 2, hexa, Some(t0 + 2 * day), false).await.unwrap().unwrap();
    played(&db, uid, chain, t0 + 3 * day, None).await;
    // An output that puts the Hexa on by itself.
    let hexa_v = variant_at(&db, uid, t0 + 3 * day).await.unwrap();
    db.set_binding(uid, "Bluetooth", Some(chain), Some(hexa_v)).await.unwrap();
    let before = gear_secs(&db, uid).await;

    let out = db.save_route(uid, chain, &steps((dawn, "Dawn")), true).await.unwrap().unwrap();
    assert_eq!((out.past, out.kept, out.unchanged), ("keep", 2, false));
    assert_eq!(gear_secs(&db, uid).await, before, "no hour moves");

    // A new play runs through the new route with the Hexa still on.
    let now = Database::now_secs();
    played(&db, uid, chain, now + 5, None).await;
    let secs: HashMap<i64, i64> = gear_secs(&db, uid).await.into_iter().collect();
    assert_eq!(secs.get(&dawn), Some(&3600));
    assert_eq!(secs.get(&mimir), Some(&(3 * 3600)));
    assert_eq!(secs.get(&hexa), Some(&(2 * 3600)));
    let on = db.whats_on(uid, chain).await.unwrap().unwrap();
    assert_eq!(on.slots[0].on, hexa);

    // The output still picks the Hexa, now on the new route.
    let (bound, v) = db.resolve_binding(uid, "Bluetooth").await.unwrap().unwrap();
    assert_eq!(bound, chain);
    let v = v.unwrap();
    assert_ne!(v, hexa_v);
    let resolved = {
        let vs = db.list_variants(uid).await.unwrap();
        let c = db.get_chain(uid, chain).await.unwrap().unwrap();
        crate::models::resolve_variant(
            &c.components,
            &vs.iter().find(|x| x.id == v).unwrap().overrides,
        )
    };
    let gear: Vec<Option<i64>> = resolved.iter().map(|c| c.equipment_id).collect();
    assert_eq!(gear, vec![Some(dell), Some(dawn), Some(hexa)]);

    // A switch cannot be backdated across the route change.
    assert_eq!(
        db.fit(uid, chain, 2, hd650, Some(t0 + day), true).await.unwrap(),
        Err(FitRefusal::BeforeRouteChange)
    );
    // Switching now works on the new route.
    db.fit(uid, chain, 2, hd650, None, false).await.unwrap().unwrap();
    assert!(db.delete_chain(uid, chain).await.unwrap());
}

/// "Rewrite past plays too": every play is read through the new route, and
/// a swap follows its gear to wherever it sits now.
#[tokio::test]
async fn a_rewritten_route_moves_the_hours_and_swaps_follow_their_gear() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    let dell = db.upsert_equipment(uid, "Dell", "computer", None, None, 0.0, None).await.unwrap();
    let mimir = db.upsert_equipment(uid, "Mimir", "dac", None, None, 0.0, None).await.unwrap();
    let amp = db.upsert_equipment(uid, "Midgaard", "amp", None, None, 0.0, None).await.unwrap();
    let hd650 =
        db.upsert_equipment(uid, "HD 650", "headphones", None, None, 0.0, None).await.unwrap();
    let hexa = db.upsert_equipment(uid, "Hexa", "iem", None, None, 0.0, None).await.unwrap();
    let chain = chain_with(
        &db,
        uid,
        "Desk",
        vec![
            step_of(ComponentType::Source, "Dell", dell, None),
            step_of(ComponentType::Transducer, "HD 650", hd650, Some(vec![hd650, hexa])),
        ],
    )
    .await;
    let t = Database::now_secs() - 10 * 86_400;
    played(&db, uid, chain, t, None).await;
    db.fit(uid, chain, 1, hexa, Some(t + 100), false).await.unwrap().unwrap();
    played(&db, uid, chain, t + 4000, None).await;

    // A DAC and an amp go in between: the headphones move from 1 to 3.
    let new = vec![
        step_of(ComponentType::Source, "Dell", dell, None),
        step_of(ComponentType::Dac, "Mimir", mimir, None),
        step_of(ComponentType::Amp, "Midgaard", amp, None),
        step_of(ComponentType::Transducer, "HD 650", hd650, None),
    ];
    let out = db.save_route(uid, chain, &new, false).await.unwrap().unwrap();
    assert_eq!((out.past, out.unchanged), ("rewrite", false));
    let comps = db.get_chain(uid, chain).await.unwrap().unwrap().components;
    assert_eq!(comps[3].options, Some(vec![hd650, hexa]), "options carried by gear");
    let secs: HashMap<i64, i64> = gear_secs(&db, uid).await.into_iter().collect();
    assert_eq!(secs.get(&mimir), Some(&(2 * 3600)), "every past play runs through the new boxes");
    assert_eq!(secs.get(&hexa), Some(&3600), "the Hexa swap followed the headphones to step 3");
    assert_eq!(secs.get(&hd650), Some(&3600));

    // The same wiring again is no change at all.
    let again = db.save_route(uid, chain, &comps, true).await.unwrap().unwrap();
    assert!(again.unchanged);
    // Gear that is not yours is refused.
    let other = db.create_user("kim", None, "pw", "user").await.unwrap();
    let theirs = db.upsert_equipment(other, "Theirs", "dac", None, None, 0.0, None).await.unwrap();
    let mut bad = comps.clone();
    bad[1].equipment_id = Some(theirs);
    assert!(db.save_route(uid, chain, &bad, true).await.unwrap().is_err());
}

// ── At a friend's (phase 5) ──

/// An accepted Shared Spool play lands At a friend's, made on first use in
/// the Elsewhere room with no steps and shared with nobody; a chain named
/// the old way still wins.
#[tokio::test]
async fn an_accepted_spool_play_lands_at_a_friends_unless_a_chain_was_named() {
    let db = testdb().await;
    let (me, them, chain) = patched_pair(&db).await;
    let spool = db.start_spool(them, Some("Sunday"), &[me], &[]).await.unwrap();
    db.set_spool_membership(&spool, me, true).await.unwrap();
    listen(&db, them, Some(chain), "One", "Massive Attack", 1_760_000_100).await;
    listen(&db, them, Some(chain), "Two", "Massive Attack", 1_760_000_400).await;
    assert_eq!(db.friend_chain(me).await.unwrap(), None, "made only when needed");

    let caps = db.spool_captures(me).await.unwrap();
    let one = caps.iter().find(|c| c.title == "One").unwrap().id;
    let two = caps.iter().find(|c| c.title == "Two").unwrap().id;
    db.settle_captures(me, &[one], true).await.unwrap();
    let friend = db.friend_chain(me).await.unwrap().expect("made on the first accept");
    let c = db.get_chain(me, friend).await.unwrap().unwrap();
    assert!(c.components.is_empty() && !c.shared, "no gear, and Only me");
    let rooms = db.list_rooms(me).await.unwrap();
    let elsewhere = rooms.iter().find(|r| r.kind == "elsewhere").expect("the Elsewhere room");
    assert_eq!(elsewhere.chain_ids, vec![friend]);
    let landed: Option<i64> =
        sqlx::query_scalar("SELECT chain_id FROM scrobbles WHERE user_id = ? AND title = 'One'")
            .bind(me)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(landed, Some(friend));

    // A chain named the old way is honoured.
    let mine = chain_of(&db, me, "Living room", &[]).await;
    assert!(db.set_spool_chain(me, Some(mine)).await.unwrap());
    db.settle_captures(me, &[two], true).await.unwrap();
    let landed: Option<i64> =
        sqlx::query_scalar("SELECT chain_id FROM scrobbles WHERE user_id = ? AND title = 'Two'")
            .bind(me)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(landed, Some(mine));

    // The friend chain has no route to edit.
    assert!(db.save_route(me, friend, &[], true).await.unwrap().is_err());
    // Made once.
    assert_eq!(db.ensure_friend_chain(me).await.unwrap(), friend);
}

/// Spool plays accepted before At a friend's existed are asked about once
/// and filed together.
#[tokio::test]
async fn spool_plays_on_no_chain_are_asked_about_and_filed_at_a_friends() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    for (i, skipped) in [(0, false), (1, false), (2, true)] {
        let p = Play::new(
            format!("S{i}"),
            "A".into(),
            1_760_000_000 + i * 300,
            format!("spool-x-{i}"),
            super::friend::SPOOL_SOURCE.into(),
        );
        db.save_scrobble(
            uid,
            &p,
            None,
            None,
            None,
            None,
            None,
            Some(super::friend::SPOOL_SOURCE),
            None,
            ListenDisposition { imported: true, skipped, skip_unknown: false, short: false },
        )
        .await
        .unwrap();
    }
    let q = db.slot_questions(uid).await.unwrap();
    let spool = q.iter().find(|q| q.kind == "spool").expect("asked");
    assert_eq!(spool.spool.as_ref().unwrap().plays, 2, "skips are not counted");
    assert!(db
        .chain_inbox(uid)
        .await
        .unwrap()
        .iter()
        .all(|q| q.source_name.as_deref() != Some(super::friend::SPOOL_SOURCE)));

    let (moved, chain) = db.file_spool_plays(uid, None).await.unwrap().unwrap();
    assert_eq!(moved, 2);
    assert_eq!(Some(chain), db.friend_chain(uid).await.unwrap());
    let left: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM scrobbles WHERE user_id = ? AND chain_id IS NULL")
            .bind(uid)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(left, 0, "the skip goes with them, as stored");
    assert!(db.slot_questions(uid).await.unwrap().iter().all(|q| q.kind != "spool"));
    assert!(db.file_spool_plays(uid, Some(99_999)).await.unwrap().is_err());
}

/// Classical, score and Christmas, end to end over listens that carry names
/// only — the Pano Scrobbler and Starling case, which needs no lookup at all.
#[tokio::test]
async fn kinds_of_listen_leave_top_charts_and_fill_their_own_tabs() {
    use crate::classify::{self, CHRISTMAS, CLASSICAL, SCORE};
    let db = testdb().await;
    let uid = db.create_user("ines", None, "x", "user").await.unwrap();
    let mut t = 1_700_000_000;
    let mut save = |title: &str, artist: &str, album: Option<&str>| {
        t += 600;
        let mut p = play(title, artist, t);
        p.album = album.map(str::to_string);
        p
    };
    for p in [
        save(
            "Swan Lake",
            "London Symphony Orchestra, Pyotr Ilyich Tchaikovsky",
            Some("Classical Chillout"),
        ),
        save(
            "Swan Lake",
            "London Symphony Orchestra, Pyotr Ilyich Tchaikovsky",
            Some("Classical Chillout"),
        ),
        save("Last Christmas", "Wham!", Some("Last Christmas")),
        save("Toxic", "Britney Spears", Some("In the Zone")),
        save("Main Title", "Hans Zimmer", Some("Interstellar (Original Motion Picture Score)")),
    ] {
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

    // A client that may not ask the API: a placeholder contact refuses.
    let mb = crate::musicbrainz::MusicBrainzClient::new(Default::default(), db.pool.clone())
        .await
        .unwrap();
    mb.initialize_schema().await.unwrap();
    assert_eq!(classify::backfill::backfill(&db, &mb, 100, 8).await, 5);
    assert_eq!(db.facets_pending(uid, classify::VERSION).await.unwrap(), 0);

    // Top Charts without classical and score; everything with them.
    let top = db.top_chart(uid, "tracks", None, 10, false, CLASSICAL | SCORE).await.unwrap();
    let names: Vec<&str> = top.iter().map(|r| r.name.as_str()).collect();
    assert!(names.contains(&"Toxic") && names.contains(&"Last Christmas"), "{names:?}");
    assert!(!names.contains(&"Swan Lake") && !names.contains(&"Main Title"), "{names:?}");
    assert_eq!(db.split_out(uid, None, CLASSICAL | SCORE).await.unwrap(), 3);
    assert_eq!(
        db.chart(uid, "tracks", None, 10, false).await.unwrap().len(),
        4,
        "the collective view keeps all"
    );

    // The composer's dates come from the canon list, without a lookup.
    let rows = db.classical_stat_rows(uid, &InsightFilter::default()).await.unwrap();
    assert_eq!(rows.len(), 2);
    assert!(
        rows.iter().all(|r| r.born.as_deref().is_some_and(|b| b.starts_with("1840"))),
        "{rows:?}"
    );
    assert!(rows.iter().all(|r| r.country.as_deref() == Some("RU")));

    // Classical: the piece, its composer, and the orchestra inferred from its name.
    let f = InsightFilter::default();
    let pieces = db.classical_chart(uid, "pieces", &f, false, 10).await.unwrap();
    assert_eq!(pieces.len(), 1);
    assert_eq!((pieces[0].name.as_str(), pieces[0].plays), ("Swan Lake", 2));
    assert_eq!(pieces[0].sub.as_deref(), Some("Pyotr Ilyich Tchaikovsky"));
    let orchestras = db.classical_chart(uid, "orchestra", &f, false, 10).await.unwrap();
    assert_eq!(orchestras[0].name, "London Symphony Orchestra");
    assert_eq!(orchestras[0].inferred, Some(1));

    // The Christmas lens counts it; an override takes it back out, at once.
    let songs = db.lens_songs(uid, CHRISTMAS, &f, false, 10).await.unwrap();
    assert_eq!(songs[0].name, "Last Christmas");
    let key = songs[0].key.clone();
    db.set_facet_override(uid, "work", &key, CHRISTMAS, Some(false)).await.unwrap();
    classify::backfill::refresh_user(&db, &mb, uid).await;
    assert!(db.lens_songs(uid, CHRISTMAS, &f, false, 10).await.unwrap().is_empty());
    // Removing the override returns to what Tapedeck decided.
    db.set_facet_override(uid, "work", &key, CHRISTMAS, None).await.unwrap();
    classify::backfill::refresh_user(&db, &mb, uid).await;
    assert_eq!(db.lens_songs(uid, CHRISTMAS, &f, false, 10).await.unwrap().len(), 1);

    // An artist override moves everything they are credited on — the
    // neoclassical-pianist case no rule can place.
    db.set_facet_override(uid, "artist", "britney spears", CLASSICAL, Some(true)).await.unwrap();
    classify::backfill::refresh_user(&db, &mb, uid).await;
    let top = db.top_chart(uid, "tracks", None, 10, false, CLASSICAL | SCORE).await.unwrap();
    assert!(!top.iter().any(|r| r.name == "Toxic"), "moved to Classical");
    assert_eq!(
        db.facet_overrides_on(uid, "artist", "britney spears").await.unwrap(),
        vec![(CLASSICAL, true)]
    );

    // A member's overrides go with them.
    db.delete_user(uid).await.unwrap();
}

/// "Loved, but hardly ever played" lists a loved track with its plays and
/// the cover its listens carried.
///
/// The query read `artwork_url`, `caa_id` and `caa_release_mbid` from a CTE
/// that only holds the packed `cover_pick`, so it failed on every call, and
/// the Rediscovery handler's `unwrap_or_default()` turned that into an empty
/// card. Found while porting the grouped queries to Postgres (v0.132.3).
#[tokio::test]
async fn loved_but_unplayed_lists_a_loved_track_with_its_cover() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    let mut p = play("Avril 14th", "Aphex Twin", 1_700_000_000);
    p.album = Some("Drukqs".into());
    db.save_scrobble(uid, &p, None, None, None, None, None, None, None, Default::default())
        .await
        .unwrap();
    sqlx::query("UPDATE scrobbles SET artwork_url = 'https://covers.test/drukqs.jpg'")
        .execute(&db.pool)
        .await
        .unwrap();
    let e = db.upsert_entity("recording", "Avril 14th", "Aphex Twin", None).await.unwrap();
    db.set_love(uid, e, true).await.unwrap();

    let rows = db.loved_but_unplayed(uid, 10).await.expect("the query runs");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].plays, 1);
    assert_eq!(rows[0].album.as_deref(), Some("Drukqs"));
    assert_eq!(rows[0].artwork_url.as_deref(), Some("https://covers.test/drukqs.jpg"));
}

/// Tied chart rows rank by their key, so a rank does not depend on the
/// `LIMIT` — the API's fourth row and the page's fourth row are one artist.
/// `pg_live::chart_ties_rank_the_same_at_any_limit` holds Postgres to it.
#[tokio::test]
async fn chart_ties_rank_by_key_at_any_limit() {
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    for (i, artist) in ["Hh", "Bb", "Gg", "Aa", "Ff", "Cc", "Ee", "Dd"].iter().enumerate() {
        let p = play("One", artist, 1_700_000_000 + i as u64 * 60);
        db.save_scrobble(uid, &p, None, None, None, None, None, None, None, Default::default())
            .await
            .unwrap();
    }
    let names = |rows: Vec<ChartRow>| -> Vec<String> { rows.into_iter().map(|r| r.name).collect() };
    let short = names(db.top_chart(uid, "artists", None, 4, false, 0).await.unwrap());
    let long = names(db.top_chart(uid, "artists", None, 50, false, 0).await.unwrap());
    assert_eq!(short, long[..4]);
    assert_eq!(long, ["Aa", "Bb", "Cc", "Dd", "Ee", "Ff", "Gg", "Hh"]);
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
        sqlx::query(stmt).execute(&mut *conn).await.unwrap();
    }
    sqlx::query(
        "INSERT INTO radio_presets (user_id, station_id, name, band, dial, position, created_at)
         VALUES (?, 'de0.d3c3', 'MDR KULTUR', 'fm', '94.4', 1, 1000)",
    )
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

/// Two songs stored twice on 2026-12-25, once by an app and once by the WiiM
/// it was heard on: the WiiM joins the artists in one string, and a song moved
/// to it partway through is only seen from there on.
#[tokio::test]
async fn an_app_and_the_renderer_it_plays_on_are_one_listen() {
    let db = testdb().await;
    let uid = db.create_user("two-routes", None, "pw", "user").await.unwrap();
    let t0 = 1_700_000_000u64;
    let app = |title: &str, artist: &str, at: u64| {
        let mut p = Play { duration: Some(221), ..play(title, artist, at) };
        p.source_name = "ingest:Sonora".into();
        p.source_id = format!("ingest-1-{at}-{title}");
        p
    };
    let wiim = |title: &str, artist: &str, at: u64, tag: &str| {
        let mut p = app(title, artist, at);
        p.source_name = "upnp".into();
        p.source_id = format!("upnp-uuid:FF98-8DF4-{tag}-{at}");
        p
    };
    let save = |p: Play| {
        let db = &db;
        async move {
            let d = ListenDisposition::LIVE;
            db.save_scrobble(uid, &p, None, None, None, None, None, None, None, d).await.unwrap()
        }
    };
    // Whichever comes first is kept, and the other is the same play.
    assert!(save(app("One", "Epik High", t0)).await);
    assert!(!save(wiim("One", "Epik High, Younha", t0 + 4, "scrobble")).await);
    assert!(save(wiim("Two", "Epik High, Younha", t0 + 1_000, "scrobble")).await);
    assert!(!save(app("Two", "Epik High", t0 + 996)).await);
    // Moved to the WiiM 83 s in, reported in either order.
    assert!(save(app("Three", "Epitone Project", t0 + 2_000)).await);
    assert!(!save(wiim("Three", "Epitone Project, Jinwoo Lee", t0 + 2_083, "joined")).await);
    assert!(save(wiim("Four", "Epitone Project", t0 + 3_083, "joined")).await);
    assert!(!save(app("Four", "Epitone Project", t0 + 3_000)).await);

    // Another song of the same name, by somebody the credit doesn't lead with.
    assert!(save(app("One", "Epik", t0 + 10)).await);
    assert!(save(app("One", "Younha", t0 + 12)).await);
    assert!(save(app("Same", "100%", t0 + 4_000)).await);
    assert!(save(app("Same", "100 Gecs, Others", t0 + 4_005)).await);
    // Seen from its start, so 83 s later is another play.
    assert!(save(app("Five", "A", t0 + 5_000)).await);
    assert!(save(wiim("Five", "A", t0 + 5_083, "scrobble")).await);
    // Under way, but after the first play was over.
    assert!(save(app("Six", "A", t0 + 6_000)).await);
    assert!(save(wiim("Six", "A", t0 + 6_230, "joined")).await);
    // And the WiiM's own two plays are two, however it found the second.
    assert!(save(wiim("Seven", "A", t0 + 7_000, "scrobble")).await);
    assert!(save(wiim("Seven", "A", t0 + 7_150, "joined")).await);
}

/// The same play from two paths — a scrobbling app and the Plex server it
/// streams from — where the app's copy landed first with no format. The
/// server's copy is still a duplicate, but its format fills the kept row
/// instead of being thrown away with it.
/// The same song cast from a server to a renderer is one listen: the server's
/// copy was stored first, and learns from the renderer's where it was heard.
#[tokio::test]
async fn a_cast_learns_its_room_from_the_renderer() {
    let db = testdb().await;
    let uid = db.create_user("cast", None, "pw", "user").await.unwrap();
    let device = db.upsert_device(uid, "uuid:r", Some("Den"), None, None).await.unwrap();
    let chain = chain_of(&db, uid, "Den stereo", &[]).await;
    let first = Play { duration: Some(200), ..play("T", "A", 1_700_000_000) };
    let save = |p: Play| {
        let db = &db;
        async move {
            let d = ListenDisposition::LIVE;
            db.save_scrobble(uid, &p, None, None, None, None, None, None, None, d).await.unwrap()
        }
    };
    assert!(save(first.clone()).await);
    let mut second = first.clone();
    second.timestamp += 4;
    second.source_name = "upnp".into();
    second.source_id = "upnp-uuid:r-scrobble-1700000004".into();
    assert!(!save(second.clone()).await, "one listen, not two");
    assert!(db.fill_where_blanks(uid, &second, Some(device), Some(chain), None).await.unwrap());
    let rows =
        db.get_recent_scrobbles(uid, 10, 0, None, None, None, None, None, None).await.unwrap();
    let kept = &rows[0];
    assert_eq!((kept.device_id, kept.chain_id), (Some(device), Some(chain)));
    // And only what was blank.
    assert!(!db.fill_where_blanks(uid, &second, Some(device), None, None).await.unwrap());
}

#[tokio::test]
async fn a_duplicate_fills_the_kept_listens_missing_format() {
    let db = testdb().await;
    let me = db.setup_admin("tester", None, "x").await.unwrap();
    let start = 1_796_181_431u64;

    let mut app = play("dual existence", "fripSide", start);
    app.duration = Some(265);
    app.source_id = "ingest-1-dual".into();
    app.source_name = "ingest:Sonora".into();
    assert!(db
        .save_scrobble(me, &app, None, None, None, None, None, None, None, Default::default())
        .await
        .unwrap());

    let flac = AudioQuality {
        format_type: Some("PCM".into()),
        codec: Some("FLAC".into()),
        bit_depth: Some(24),
        sample_rate: Some(48_000),
        is_lossless: Some(true),
        quality_score: Some(82.0),
        ..Default::default()
    };
    let mut server = app.clone();
    server.timestamp = start + 4;
    server.source_id = "plex-1234".into();
    server.source_name = "plex".into();
    let stored = db
        .save_scrobble(
            me,
            &server,
            Some(&flac),
            None,
            None,
            None,
            None,
            None,
            None,
            Default::default(),
        )
        .await
        .unwrap();
    assert!(!stored, "still a duplicate: one play, one row");

    let (count,): (i64,) =
        sqlx::query_as("SELECT COUNT(*) FROM scrobbles").fetch_one(&db.pool).await.unwrap();
    assert_eq!(count, 1);
    let (source, codec): (String, Option<String>) =
        sqlx::query_as("SELECT source_name, codec FROM scrobbles")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(source, "ingest:Sonora", "the first copy is the one kept");
    assert_eq!(codec.as_deref(), Some("flac"), "folded like any other write");
    let format: (Option<i32>, Option<i32>, Option<f64>) =
        sqlx::query_as("SELECT bit_depth, sample_rate, quality_score FROM scrobbles")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(format, (Some(24), Some(48_000), Some(82.0)));

    // Blanks only: a third copy with another format changes nothing.
    let mut third = server.clone();
    third.source_id = "jellyfin-1".into();
    third.source_name = "jellyfin".into();
    let mp3 = AudioQuality {
        codec: Some("mp3".into()),
        bitrate: Some(320),
        is_lossless: Some(false),
        quality_score: Some(40.0),
        ..Default::default()
    };
    db.save_scrobble(
        me,
        &third,
        Some(&mp3),
        None,
        None,
        None,
        None,
        None,
        None,
        Default::default(),
    )
    .await
    .unwrap();
    let (codec,): (Option<String>,) =
        sqlx::query_as("SELECT codec FROM scrobbles").fetch_one(&db.pool).await.unwrap();
    assert_eq!(codec.as_deref(), Some("flac"), "a format already on the row was overwritten");
}

/// All or nothing: a row with part of a format keeps exactly that part.
#[tokio::test]
async fn a_partial_format_is_never_completed_from_another_copy() {
    let db = testdb().await;
    let me = db.setup_admin("tester", None, "x").await.unwrap();
    let mut first = play("Xtal", "Aphex Twin", 1_700_000_000);
    first.duration = Some(290);
    let bare_rate = AudioQuality { sample_rate: Some(44_100), ..Default::default() };
    db.save_scrobble(
        me,
        &first,
        Some(&bare_rate),
        None,
        None,
        None,
        None,
        None,
        None,
        Default::default(),
    )
    .await
    .unwrap();
    let id: (i64,) = sqlx::query_as("SELECT id FROM scrobbles").fetch_one(&db.pool).await.unwrap();

    let flac = AudioQuality {
        codec: Some("flac".into()),
        bit_depth: Some(24),
        sample_rate: Some(96_000),
        ..Default::default()
    };
    assert!(!db.fill_quality_blanks(me, id.0, &flac).await.unwrap());
    let (codec, rate): (Option<String>, Option<i32>) =
        sqlx::query_as("SELECT codec, sample_rate FROM scrobbles")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!((codec, rate), (None, Some(44_100)));

    // And another user's id is not this user's row.
    let them = db.create_user("other", None, "y", "user").await.unwrap();
    let mut bare = play("Tha", "Aphex Twin", 1_700_001_000);
    bare.source_id = "bare".into();
    db.save_scrobble(me, &bare, None, None, None, None, None, None, None, Default::default())
        .await
        .unwrap();
    let (bare_id,): (i64,) = sqlx::query_as("SELECT id FROM scrobbles WHERE source_id = 'bare'")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert!(!db.fill_quality_blanks(them, bare_id, &flac).await.unwrap());
}

/// The same listen sent again by the same source (same `source_id`) fills
/// the stored copy's format blanks too, not just a copy from another path; a
/// row holding any one quality column is never written over; and the
/// listen's session average learns the new score (#66).
#[tokio::test]
async fn an_exact_duplicate_fills_blanks_and_the_session_follows() {
    let db = testdb().await;
    let me = db.setup_admin("tester", None, "x").await.unwrap();
    let save = |p: Play, q: Option<AudioQuality>| {
        let db = &db;
        async move {
            db.save_scrobble(
                me,
                &p,
                q.as_ref(),
                None,
                None,
                None,
                None,
                None,
                None,
                Default::default(),
            )
            .await
            .unwrap()
        }
    };
    let mut first = play("Xtal", "Aphex Twin", 1_700_000_000);
    first.duration = Some(290);
    assert!(save(first.clone(), None).await);
    let (id,): (i64,) =
        sqlx::query_as("SELECT id FROM scrobbles").fetch_one(&db.pool).await.unwrap();
    // A session holding just this listen, its average unknown.
    let (sid,): (i64,) = sqlx::query_as(
        "INSERT INTO sessions (user_id, started_at, ended_at, track_count, total_duration, updated_at)
         VALUES (?, 1700000000, 1700000290, 1, 290, 0) RETURNING id",
    )
    .bind(me)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    sqlx::query("UPDATE scrobbles SET session_id = ? WHERE id = ?")
        .bind(sid)
        .bind(id)
        .execute(&db.pool)
        .await
        .unwrap();

    let flac = AudioQuality {
        codec: Some("flac".into()),
        bit_depth: Some(24),
        sample_rate: Some(96_000),
        is_lossless: Some(true),
        quality_score: Some(90.0),
        ..Default::default()
    };
    assert!(!save(first.clone(), Some(flac.clone())).await, "still a duplicate");
    let (codec,): (Option<String>,) = sqlx::query_as("SELECT codec FROM scrobbles WHERE id = ?")
        .bind(id)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(codec.as_deref(), Some("flac"), "the exact copy filled the blanks");
    let (avg,): (Option<f64>,) =
        sqlx::query_as("SELECT avg_quality_score FROM sessions WHERE id = ?")
            .bind(sid)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(avg, Some(90.0), "the session's average followed");

    // A row with only a channel count (or a delivery codec, or is_lossless)
    // keeps it: every column the fill writes must be blank.
    for (n, (col, val)) in [("channels", "2"), ("delivery_codec", "'opus'"), ("is_lossless", "0")]
        .into_iter()
        .enumerate()
    {
        let mut p = play("Tha", "Aphex Twin", 1_700_010_000 + 10_000 * n as u64);
        p.source_id = format!("partial-{col}");
        assert!(save(p.clone(), None).await);
        let (pid,): (i64,) = sqlx::query_as("SELECT id FROM scrobbles WHERE source_id = ?")
            .bind(&p.source_id)
            .fetch_one(&db.pool)
            .await
            .unwrap();
        sqlx::query(&format!("UPDATE scrobbles SET {col} = {val} WHERE id = ?"))
            .bind(pid)
            .execute(&db.pool)
            .await
            .unwrap();
        assert!(!db.fill_quality_blanks(me, pid, &flac).await.unwrap(), "{col}");
        let (codec,): (Option<String>,) =
            sqlx::query_as("SELECT codec FROM scrobbles WHERE id = ?")
                .bind(pid)
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(codec, None, "{col} kept the row from being filled");
    }
}

/// Anonymous OAuth clients nothing came of are forgotten after a day; one a
/// person connected through, one with a code pending, one identified by its
/// own URL, and a fresh one all stay (#73).
#[tokio::test]
async fn unclaimed_oauth_clients_are_purged_and_claimed_ones_kept() {
    let db = testdb().await;
    let me = db.create_user("ashwin", None, "x", "admin").await.unwrap();
    for id in ["tdc_stale", "tdc_connected", "tdc_pending", "tdc_fresh"] {
        db.register_oauth_client(id, "e2e", "[\"https://c.example/cb\"]", false).await.unwrap();
    }
    db.register_oauth_client("https://c.example/meta.json", "cimd", "[]", true).await.unwrap();
    // Everything but the fresh one was registered two days ago.
    sqlx::query(
        "UPDATE oauth_clients SET created_at = created_at - 172800 WHERE client_id <> 'tdc_fresh'",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    db.create_mcp_connection(me, "claude", "read", Some("tdc_connected"), None).await.unwrap();
    db.create_oauth_code("tdc_pending", me, "https://c.example/cb", "read", "x", None, 600)
        .await
        .unwrap();
    assert_eq!(db.count_unclaimed_oauth_clients().await.unwrap(), 3, "stale, pending, fresh");

    let cutoff = Database::now_secs() - 86_400;
    assert_eq!(db.purge_unclaimed_oauth_clients(cutoff).await.unwrap(), 1);
    assert!(db.get_oauth_client("tdc_stale").await.unwrap().is_none());
    for kept in ["tdc_connected", "tdc_pending", "tdc_fresh", "https://c.example/meta.json"] {
        assert!(db.get_oauth_client(kept).await.unwrap().is_some(), "{kept}");
    }
    assert_eq!(db.count_unclaimed_oauth_clients().await.unwrap(), 2);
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
        sqlx::query(stmt).execute(&mut *conn).await.unwrap();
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
    sqlx::query("DROP TABLE radio_presets_new").execute(&db.pool).await.unwrap();
    db.migrate().await.unwrap();
    assert!(db.web_presets_supported().await);
    assert!(db.add_web_preset(me, &web).await.unwrap().is_some());
    assert_eq!(db.radio_presets(me).await.unwrap().len(), 2, "the FM preset came through");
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
        sqlx::query("SELECT 1 FROM radio_presets LIMIT 1").execute(&mut **c).await.unwrap();
    }
    sqlx::query("DROP TABLE radio_presets").execute(&mut *a).await.unwrap();
    sqlx::query("CREATE TABLE radio_presets (id INTEGER PRIMARY KEY, user_id INTEGER, station_id TEXT, band TEXT)")
        .execute(&mut *a)
        .await
        .unwrap();
    let index = "idx_radio_presets_station ON radio_presets(user_id, station_id, band)";
    let plain = sqlx::query(&format!("CREATE UNIQUE INDEX {index}")).execute(&mut *b).await;
    assert!(plain.is_err_and(|e| e.to_string().contains("already exists")));
    sqlx::query(&format!("CREATE UNIQUE INDEX IF NOT EXISTS {index}"))
        .execute(&mut *b)
        .await
        .unwrap();
    let (n,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM sqlite_master WHERE name = 'idx_radio_presets_station'",
    )
    .fetch_one(&mut *a)
    .await
    .unwrap();
    assert_eq!(n, 1, "IF NOT EXISTS created it on the new table");
}

/// A preset edit writes only the fields it names (#64). It used to read the
/// row and write every field back, so a rename overlapping a logo change put
/// the old logo back. A trigger records every write to a column, whatever the
/// value, which is what makes "never touched" observable.
#[tokio::test]
async fn a_preset_edit_writes_only_the_fields_it_names() {
    let db = testdb().await;
    let me = db.create_user("ashwin", None, "x", "admin").await.unwrap();
    let web = db
        .add_web_preset(
            me,
            &NewWebStation {
                station_id: "web-0123456789ab",
                name: "Groove Salad",
                stream_url: "https://a.example/s",
                homepage: Some("https://soma.example"),
                logo: Some("https://soma.example/logo.png"),
            },
        )
        .await
        .unwrap()
        .unwrap();
    let fm = db
        .add_radio_preset(me, "de0.d3c3", "MDR KULTUR", None, "fm", Some("94.4"), Some("Leipzig"))
        .await
        .unwrap()
        .unwrap();
    let mut conn = db.pool.acquire().await.unwrap();
    for stmt in [
        "CREATE TABLE preset_writes (col TEXT)",
        "CREATE TRIGGER w_name AFTER UPDATE OF name ON radio_presets BEGIN INSERT INTO preset_writes VALUES ('name'); END",
        "CREATE TRIGGER w_home AFTER UPDATE OF homepage ON radio_presets BEGIN INSERT INTO preset_writes VALUES ('homepage'); END",
        "CREATE TRIGGER w_logo AFTER UPDATE OF logo ON radio_presets BEGIN INSERT INTO preset_writes VALUES ('logo'); END",
        "CREATE TRIGGER w_dial AFTER UPDATE OF dial ON radio_presets BEGIN INSERT INTO preset_writes VALUES ('dial'); END",
        "CREATE TRIGGER w_city AFTER UPDATE OF city ON radio_presets BEGIN INSERT INTO preset_writes VALUES ('city'); END",
        "CREATE TRIGGER w_pos AFTER UPDATE OF position ON radio_presets BEGIN INSERT INTO preset_writes VALUES ('position'); END",
    ] {
        sqlx::query(stmt).execute(&mut *conn).await.unwrap();
    }
    drop(conn);
    let writes = || async {
        let rows: Vec<(String,)> =
            sqlx::query_as("SELECT col FROM preset_writes").fetch_all(&db.pool).await.unwrap();
        sqlx::query("DELETE FROM preset_writes").execute(&db.pool).await.unwrap();
        rows.into_iter().map(|(c,)| c).collect::<Vec<_>>()
    };

    let rename =
        WebStationChange { name: Some("Groove Salad (SomaFM)"), homepage: None, logo: None };
    assert!(db.update_web_preset(me, web.id, &rename).await.unwrap());
    assert_eq!(writes().await, ["name"]);

    let clear_logo = WebStationChange { name: None, homepage: None, logo: Some(None) };
    assert!(db.update_web_preset(me, web.id, &clear_logo).await.unwrap());
    assert_eq!(writes().await, ["logo"]);
    let now = db.radio_preset(me, web.id).await.unwrap().unwrap();
    assert_eq!(now.name, "Groove Salad (SomaFM)");
    assert_eq!(now.homepage.as_deref(), Some("https://soma.example"));
    assert_eq!(now.logo, None);

    assert!(db.update_radio_preset(me, fm.id, None, None, Some(7)).await.unwrap());
    assert_eq!(writes().await, ["position"]);
    assert!(db.update_radio_preset(me, fm.id, Some(Some("95.8")), None, None).await.unwrap());
    assert_eq!(writes().await, ["dial"]);
    let fm = db.radio_preset(me, fm.id).await.unwrap().unwrap();
    assert_eq!(
        (fm.dial.as_deref(), fm.city.as_deref(), fm.position),
        (Some("95.8"), Some("Leipzig"), 7)
    );

    // An FM preset is not a web preset; another user's preset is nobody's.
    assert!(!db.update_web_preset(me, fm.id, &rename).await.unwrap());
    assert!(!db.update_radio_preset(me + 1, fm.id, None, None, Some(1)).await.unwrap());
    assert!(writes().await.is_empty());
}

/// A listen's client report fills blanks, never overwrites, and what a
/// ListenBrainz sink passes on comes from it (#105).
#[tokio::test]
async fn a_client_report_fills_blanks_and_is_forwarded() {
    let db = testdb().await;
    let uid = db.setup_admin("tester", None, "x").await.unwrap();
    let p = play("Song", "Artist", 1_700_000_000);
    db.save_scrobble(uid, &p, None, None, None, None, None, None, None, Default::default())
        .await
        .unwrap();

    let first = crate::models::ClientReport::from_additional_info(&serde_json::json!({
        "music_service": "spotify.com",
        "origin_url": "https://open.spotify.com/track/abc",
        "media_player": "Pano Scrobbler"
    }));
    db.set_listen_client(uid, &p.source_id, &p.source_name, &first).await.unwrap();
    // A second report never changes what the first one said, only adds.
    let second = crate::models::ClientReport::from_additional_info(&serde_json::json!({
        "music_service": "deezer.com",
        "music_service_name": "Spotify",
        "media_player": "Other"
    }));
    db.set_listen_client(uid, &p.source_id, &p.source_name, &second).await.unwrap();

    let stored: ScrobbleRecord =
        sqlx::query_as("SELECT * FROM scrobbles WHERE user_id = ? AND title = ?")
            .bind(uid)
            .bind("Song")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(stored.music_service.as_deref(), Some("spotify.com"));
    assert_eq!(stored.music_service_name.as_deref(), Some("Spotify"), "a blank is filled");
    assert_eq!(stored.media_player.as_deref(), Some("Pano Scrobbler"));
    assert_eq!(stored.origin_url.as_deref(), Some("https://open.spotify.com/track/abc"));
    assert!(stored.additional_info.as_deref().unwrap().contains("Pano Scrobbler"));

    // Another user's listen with the same source id is not touched.
    let other = db.create_user("other", None, "y", "user").await.unwrap();
    db.set_listen_client(other, &p.source_id, &p.source_name, &second).await.unwrap();

    let pending = db.get_pending_scrobbles().await.unwrap();
    let mine = pending.iter().find(|ps| ps.user_id == uid).expect("the listen is pending");
    assert_eq!(mine.forward.get("music_service"), Some(&serde_json::json!("spotify.com")));
    assert_eq!(
        mine.forward.get("origin_url"),
        Some(&serde_json::json!("https://open.spotify.com/track/abc"))
    );
    assert_eq!(mine.forward.get("media_player"), Some(&serde_json::json!("Pano Scrobbler")));
}

/// "Where you listened" counts the listens whose client named a service or a
/// player, never skips, and each share is of its own known count (#105).
#[tokio::test]
async fn where_listened_shares_are_of_the_listens_that_said() {
    let db = testdb().await;
    let uid = db.setup_admin("tester", None, "x").await.unwrap();
    let report = |svc: Option<&str>, name: Option<&str>, player: Option<&str>| {
        let mut m = serde_json::Map::new();
        if let Some(s) = svc {
            m.insert("music_service".into(), s.into());
        }
        if let Some(s) = name {
            m.insert("music_service_name".into(), s.into());
        }
        if let Some(s) = player {
            m.insert("media_player".into(), s.into());
        }
        crate::models::ClientReport::from_additional_info(&serde_json::Value::Object(m))
    };
    let listens = [
        (1_700_000_000u64, report(Some("spotify.com"), Some("Spotify"), Some("Pano"))),
        (1_700_000_400, report(Some("Spotify.com "), None, Some("Pano"))),
        (1_700_000_800, report(Some("youtube.com"), Some("YouTube"), None)),
        (1_700_001_200, report(None, None, None)),
        (1_700_001_600, report(Some("youtube.com"), None, Some("Web"))),
    ];
    for (i, (ts, r)) in listens.iter().enumerate() {
        let mut p = play(&format!("t{i}"), "Artist", *ts);
        p.duration = Some(180);
        db.save_scrobble(uid, &p, None, None, None, None, None, None, None, Default::default())
            .await
            .unwrap();
        db.set_listen_client(uid, &p.source_id, &p.source_name, r).await.unwrap();
    }
    // The last one was skipped: stored, never counted.
    sqlx::query("UPDATE scrobbles SET skipped = TRUE WHERE user_id = ? AND title = 't4'")
        .bind(uid)
        .execute(&db.pool)
        .await
        .unwrap();

    let w = db.where_listened(uid, None, &Default::default()).await.unwrap();
    assert_eq!(w.service_known, 3);
    let names: Vec<(&str, i64, i64)> =
        w.services.iter().map(|s| (s.name.as_str(), s.plays, s.pct)).collect();
    assert_eq!(names, vec![("Spotify", 2, 67), ("YouTube", 1, 33)], "one row per domain, named");
    assert_eq!(w.services[0].hours, 0.1);
    assert_eq!(w.player_known, 2);
    assert_eq!(w.players.len(), 1);
    assert_eq!((w.players[0].name.as_str(), w.players[0].pct), ("Pano", 100));

    // A range that starts after them all has nothing to say.
    let later = db.where_listened(uid, Some(1_800_000_000), &Default::default()).await.unwrap();
    assert_eq!((later.service_known, later.services.len()), (0, 0));
}

/// A provider that answers from a script and counts what it was asked.
struct ScriptedArt {
    answer: Option<&'static str>,
    fail: bool,
    asked: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

#[async_trait::async_trait]
impl crate::metadata::ArtworkProvider for ScriptedArt {
    fn name(&self) -> &'static str {
        "scripted"
    }
    async fn lookup(
        &self,
        _artist: &str,
        _title: &str,
        _album: Option<&str>,
    ) -> Result<Option<crate::metadata::TrackArtwork>, Box<dyn std::error::Error + Send + Sync>>
    {
        self.asked.fetch_add(1, Ordering::SeqCst);
        if self.fail {
            return Err("rate limited".into());
        }
        Ok(self.answer.map(|u| crate::metadata::TrackArtwork {
            image_url: Some(u.to_string()),
            provider: "scripted",
            ..Default::default()
        }))
    }
}

async fn art_setup() -> (Database, i64, crate::musicbrainz::MusicBrainzClient) {
    let db = testdb().await;
    let uid = db.setup_admin("tester", None, "x").await.unwrap();
    // A client that may not ask the API: no contact, so it refuses — the
    // instance #106 was reported from.
    let mb = crate::musicbrainz::MusicBrainzClient::new(Default::default(), db.pool.clone())
        .await
        .unwrap();
    mb.initialize_schema().await.unwrap();
    (db, uid, mb)
}

async fn listen_on(db: &Database, uid: i64, title: &str, album: &str, ts: u64) {
    let mut p = play(title, "The White Stripes", ts);
    p.album = Some(album.into());
    db.save_scrobble(uid, &p, None, None, None, None, None, None, None, Default::default())
        .await
        .unwrap();
}

async fn artwork_of(db: &Database, title: &str) -> Option<String> {
    sqlx::query_scalar("SELECT artwork_url FROM scrobbles WHERE title = ?")
        .bind(title)
        .fetch_one(&db.pool)
        .await
        .unwrap()
}

fn scripted(
    answer: Option<&'static str>,
    fail: bool,
) -> (Vec<Box<dyn crate::metadata::ArtworkProvider>>, std::sync::Arc<std::sync::atomic::AtomicUsize>)
{
    let asked = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    (vec![Box::new(ScriptedArt { answer, fail, asked: asked.clone() })], asked)
}

/// One lookup per release, not per listen; the answer reaches every listen
/// of it (#106).
#[tokio::test]
async fn artwork_is_looked_up_once_per_release() {
    let (db, uid, mb) = art_setup().await;
    for (i, t) in ["Seven Nation Army", "Black Math", "Ball and Biscuit"].iter().enumerate() {
        listen_on(&db, uid, t, "Elephant", 1_700_000_000 + i as u64 * 300).await;
    }
    listen_on(&db, uid, "Seven Nation Army", "elephant ", 1_700_001_000).await;
    let (providers, asked) = scripted(Some("https://cdn.example/elephant.jpg"), false);
    assert_eq!(crate::enrich::backfill_artwork(&db, &mb, &providers, 50, 0).await, 4);
    assert_eq!(asked.load(Ordering::SeqCst), 1, "one release, one question");
    let urls: Vec<Option<String>> =
        sqlx::query_scalar("SELECT artwork_url FROM scrobbles").fetch_all(&db.pool).await.unwrap();
    assert!(
        urls.iter().all(|u| u.as_deref() == Some("https://cdn.example/elephant.jpg")),
        "{urls:?}"
    );

    // A later listen of it reads the answer without asking.
    listen_on(&db, uid, "The Hardest Button to Button", "Elephant", 1_700_002_000).await;
    crate::enrich::backfill_artwork(&db, &mb, &providers, 50, 0).await;
    assert_eq!(asked.load(Ordering::SeqCst), 1);
    assert!(artwork_of(&db, "The Hardest Button to Button").await.is_some());
}

/// A miss is remembered, and a refused MusicBrainz is not an answer: the
/// listen stays in the queue rather than being marked "nothing anywhere".
#[tokio::test]
async fn a_miss_is_remembered_and_a_refusal_is_not_a_tombstone() {
    let (db, uid, mb) = art_setup().await;
    listen_on(&db, uid, "Seven Nation Army", "Elephant", 1_700_000_000).await;
    let (providers, asked) = scripted(None, false);

    crate::enrich::backfill_artwork(&db, &mb, &providers, 50, 8).await;
    assert_eq!(asked.load(Ordering::SeqCst), 1);
    assert_eq!(artwork_of(&db, "Seven Nation Army").await, None, "refused is not a tombstone");

    // Both providers wait out their retry dates now: nothing is asked again,
    // and the listen is not even picked.
    let now = chrono::Utc::now().timestamp();
    assert!(db.scrobbles_needing_artwork(50, now, true).await.unwrap().is_empty());
    crate::enrich::backfill_artwork(&db, &mb, &providers, 50, 8).await;
    assert_eq!(asked.load(Ordering::SeqCst), 1, "the miss is remembered");
    let known =
        db.artwork_lookup("the white stripes", "elephant").await.unwrap().expect("remembered");
    assert_eq!(known.url, None);
    assert!(known.deezer_after.unwrap() > now + 20 * 86_400, "a miss waits weeks");
    assert!(known.musicbrainz_after.unwrap() < now + 86_400, "a refusal waits hours");

    // Asking by hand forgets the waits.
    assert_eq!(db.forget_artwork_misses().await.unwrap(), 1);
    crate::enrich::backfill_artwork(&db, &mb, &providers, 50, 0).await;
    assert_eq!(asked.load(Ordering::SeqCst), 2);
}

/// #150: the "no cover" marks made while the local MusicBrainz database
/// skipped the Cover Art Archive are forgotten once, and only once.
#[tokio::test]
async fn old_no_cover_marks_are_forgotten_once() {
    let (db, uid, _mb) = art_setup().await;
    listen_on(&db, uid, "Seven Nation Army", "Elephant", 1_700_000_000).await;
    listen_on(&db, uid, "Ball and Biscuit", "Elephant", 1_700_000_300).await;
    let ids: Vec<i64> = sqlx::query_scalar("SELECT id FROM scrobbles ORDER BY id")
        .fetch_all(&db.pool)
        .await
        .unwrap();
    db.set_scrobble_artwork(ids[0], "", None, None).await.unwrap();
    db.set_scrobble_artwork(ids[1], "https://cdn.example/elephant.jpg", None, None).await.unwrap();
    let none = crate::db::ArtworkLookup { url: Some(String::new()), ..Default::default() };
    db.remember_artwork("the white stripes", "elephant", &none).await.unwrap();

    assert_eq!(db.forget_artwork_tombstones_once("test").await.unwrap(), Some(1));
    assert_eq!(artwork_of(&db, "Seven Nation Army").await, None, "asked again");
    assert_eq!(
        artwork_of(&db, "Ball and Biscuit").await.as_deref(),
        Some("https://cdn.example/elephant.jpg"),
        "a found cover is kept"
    );
    assert!(db.artwork_lookup("the white stripes", "elephant").await.unwrap().is_none());

    // A second start leaves a new "no cover" alone.
    db.set_scrobble_artwork(ids[0], "", None, None).await.unwrap();
    assert_eq!(db.forget_artwork_tombstones_once("test").await.unwrap(), None);
    assert_eq!(artwork_of(&db, "Seven Nation Army").await.as_deref(), Some(""));
}

/// A provider that failed is asked again within the hour, not in a month.
#[tokio::test]
async fn a_failed_provider_is_not_a_miss() {
    let (db, uid, mb) = art_setup().await;
    listen_on(&db, uid, "Seven Nation Army", "Elephant", 1_700_000_000).await;
    let (providers, _) = scripted(None, true);
    crate::enrich::backfill_artwork(&db, &mb, &providers, 50, 0).await;
    let known = db.artwork_lookup("the white stripes", "elephant").await.unwrap().unwrap();
    let now = chrono::Utc::now().timestamp();
    assert!(known.deezer_after.unwrap() <= now + 3_600);
}

/// Switched off, nothing is asked of anyone, and what needs no request still
/// fills in.
#[tokio::test]
async fn switched_off_asks_nobody() {
    let (db, uid, mb) = art_setup().await;
    listen_on(&db, uid, "Seven Nation Army", "Elephant", 1_700_000_000).await;
    let mut p = play("Library track", "Someone", 1_700_000_500);
    p.source_name = "navidrome".into();
    db.save_scrobble(uid, &p, None, None, None, None, None, None, None, Default::default())
        .await
        .unwrap();
    db.set_app_setting(crate::metadata::LOOKUPS_SETTING, "off").await.unwrap();
    assert!(!crate::metadata::lookups_enabled(&db).await);

    let (providers, asked) = scripted(Some("https://cdn.example/x.jpg"), false);
    assert_eq!(crate::enrich::backfill_artwork(&db, &mb, &providers, 50, 8).await, 1);
    assert_eq!(asked.load(Ordering::SeqCst), 0);
    assert!(artwork_of(&db, "Library track").await.unwrap().starts_with("/api/v1/art/"));
    assert_eq!(artwork_of(&db, "Seven Nation Army").await, None);

    db.set_app_setting(crate::metadata::LOOKUPS_SETTING, "").await.unwrap();
    assert!(crate::metadata::lookups_enabled(&db).await);
}

/// "With artwork" counts covers, not the "nothing anywhere" tombstone; and
/// the tombstones go back in the queue once, because some were written when
/// MusicBrainz had refused rather than answered (#106).
#[tokio::test]
async fn tombstones_are_not_artwork_and_are_requeued_once() {
    let (db, uid, _) = art_setup().await;
    for (i, t) in ["a", "b", "c"].iter().enumerate() {
        listen_on(&db, uid, t, "R", 1_700_000_000 + i as u64).await;
    }
    sqlx::query("UPDATE scrobbles SET artwork_url = '' WHERE title IN ('a', 'b')")
        .execute(&db.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE scrobbles SET artwork_url = 'https://x/c.jpg' WHERE title = 'c'")
        .execute(&db.pool)
        .await
        .unwrap();
    assert_eq!(db.artwork_coverage(uid).await.unwrap(), (3, 1, 2));

    // A fresh database ran the step already and set its marker.
    db.requeue_artwork_tombstones_once().await;
    assert_eq!(db.artwork_coverage(uid).await.unwrap(), (3, 1, 2), "once per database");
    db.set_app_setting("artwork_tombstones_requeued", "").await.unwrap();
    db.requeue_artwork_tombstones_once().await;
    assert_eq!(db.artwork_coverage(uid).await.unwrap(), (3, 1, 0));
}

/// The Operations heartbeats' queue counts: listens with no recording ID, and
/// listens whose artwork was never looked up — a tombstone is looked up, and
/// a skip is never counted (v0.139.0).
#[tokio::test]
async fn the_enrichment_queues_count_what_is_waiting_and_never_a_skip() {
    let (db, uid, _) = art_setup().await;
    for (i, t) in ["a", "b", "c", "d"].iter().enumerate() {
        listen_on(&db, uid, t, "R", 1_700_000_000 + i as u64).await;
    }
    sqlx::query("UPDATE scrobbles SET artwork_url = '' WHERE title = 'a'")
        .execute(&db.pool)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE scrobbles SET artwork_url = 'https://x/b.jpg', \
         mbid_recording = '11111111-1111-4111-8111-111111111111' WHERE title = 'b'",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    sqlx::query("UPDATE scrobbles SET skipped = TRUE WHERE title = 'd'")
        .execute(&db.pool)
        .await
        .unwrap();
    // a: no ID, tombstoned. b: both. c: neither. d: a skip.
    assert_eq!(db.enrichment_queues().await.unwrap(), (2, 1));
}

/// A portrait miss waits; the artists below it get their turn (#106).
#[tokio::test]
async fn a_portrait_miss_waits_and_lets_the_next_artist_through() {
    let db = testdb().await;
    let uid = db.setup_admin("tester", None, "x").await.unwrap();
    for (i, artist) in ["Often", "Often", "Often", "Seldom"].iter().enumerate() {
        db.save_scrobble(
            uid,
            &play(&format!("t{i}"), artist, 1_700_000_000 + i as u64),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            Default::default(),
        )
        .await
        .unwrap();
    }
    let now = 1_800_000_000;
    assert_eq!(db.artists_without_images(uid, 1, now).await.unwrap(), vec!["Often".to_string()]);
    let id = db.artist_row_id("Often").await.unwrap().unwrap();
    db.set_artist_image_retry(id, now + 86_400).await.unwrap();
    assert_eq!(db.artists_without_images(uid, 1, now).await.unwrap(), vec!["Seldom".to_string()]);
    let later = db.artists_without_images(uid, 5, now + 86_400).await.unwrap();
    assert!(later.contains(&"Often".to_string()), "{later:?}");
}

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

/// Moving a listen never takes it out of the calendar.
#[tokio::test]
async fn a_listen_is_not_moved_before_1970() {
    let db = testdb().await;
    let uid = db.create_user("wes", None, "x", "user").await.unwrap();
    listen(&db, uid, None, "t", "A", 100).await;
    let id: i64 = sqlx::query_scalar("SELECT id FROM scrobbles").fetch_one(&db.pool).await.unwrap();
    assert_eq!(db.shift_listen_times(uid, &[id], -101).await.unwrap().moved, 0);
    assert_eq!(db.shift_listen_times(uid, &[id], -100).await.unwrap().moved, 1);
}

/// A sitting that crosses an hour line settles, and stays settled: the two
/// hours' marks used to re-mark each other for ever, because the sitting lies
/// wholly inside one stretch while neither hour does. Found by settling the
/// household export (2026-12-11).
#[tokio::test]
async fn a_sitting_across_an_hour_line_settles_once() {
    let db = testdb().await;
    let uid = db.create_user("wes", None, "x", "user").await.unwrap();
    let h = 479_170u64 * 3600;
    // Three listens either side of the hour line, a fourth 38 minutes on.
    for (i, (ts, dur)) in
        [(h - 116, 201u64), (h + 86, 216), (h + 301, 216), (h + 2_816, 216)].iter().enumerate()
    {
        let mut p = play(&format!("t{i}"), "A", *ts);
        p.duration = Some(*dur);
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
    db.settle_sessions_now(uid).await.unwrap();
    assert_eq!(db.unsettled_session_hours(uid).await.unwrap(), 0);
    // A second look finds nothing to do, and marks nothing.
    db.mark_session_hours(uid, &[(h - 116) as i64]).await.unwrap();
    db.settle_sessions(uid, 200, None).await.unwrap();
    assert_eq!(db.unsettled_session_hours(uid).await.unwrap(), 0, "the hours re-marked each other");
    let s = db.list_sessions(uid, 50, 0).await.unwrap();
    assert_eq!(s.iter().map(|s| s.track_count).collect::<Vec<_>>(), vec![1, 3]);
}

/// Fix IDs (#163) end to end on the captured Victorious release: the chosen
/// release goes on this user's listens of the album and nobody else's, the
/// credit pass then re-credits them from it, and one undo puts every column
/// and artist row back exactly as it was before — the credits included.
#[tokio::test]
async fn fix_ids_writes_the_release_and_one_undo_puts_everything_back() {
    use crate::musicbrainz::{parse_recording_credits, parse_release_tracks};
    let db = testdb().await;
    let uid = db.create_user("fix", None, "x", "user").await.unwrap();
    let other = db.create_user("other", None, "x", "user").await.unwrap();
    let album = "Victorious: Music from the Hit TV Show";
    let mut give = play("Give It Up - Remastered 2012", "Victorious Cast", 10_000);
    give.album = Some(album.into());
    give.mbid_recording = Some("00000000-0000-0000-0000-000000000001".into());
    let mut stray = play("A Song Not On It", "Victorious Cast", 20_000);
    stray.album = Some(album.into());
    for (u, p) in [(uid, &give), (uid, &stray), (other, &give)] {
        db.save_scrobble(u, p, None, None, None, None, None, None, None, ListenDisposition::LIVE)
            .await
            .unwrap();
    }
    let state = |db: &Database, user: i64| {
        let pool = db.pool.clone();
        async move {
            let rows: Vec<(
                String,
                String,
                Option<String>,
                Option<String>,
                Option<String>,
                Option<String>,
            )> = sqlx::query_as(
                "SELECT title, artist, artist_credit, credit_source, mbid_recording, mbid_release
                       FROM scrobbles WHERE user_id = ? ORDER BY timestamp",
            )
            .bind(user)
            .fetch_all(&pool)
            .await
            .unwrap();
            let artists: Vec<(i64, String, i64)> = sqlx::query_as(
                "SELECT a.scrobble_id, a.name, a.position FROM scrobble_artists a
                   JOIN scrobbles s ON s.id = a.scrobble_id WHERE s.user_id = ?
                  ORDER BY a.scrobble_id, a.position",
            )
            .bind(user)
            .fetch_all(&pool)
            .await
            .unwrap();
            (rows, artists)
        }
    };
    let before = state(&db, uid).await;
    let others_before = state(&db, other).await;

    let release: serde_json::Value =
        serde_json::from_str(include_str!("../fixtures/mb_release_victorious_bh.json")).unwrap();
    let release = parse_release_tracks(&release);
    let give_rec = release.tracks[6].recording.clone();

    // The preview names what would happen, title by title, and writes nothing.
    let plan = db.plan_album_ids(uid, "Victorious Cast", album, &release, &[]).await.unwrap();
    let on = plan.iter().find(|t| t.title.starts_with("Give It Up")).unwrap();
    assert_eq!(on.recording.as_deref(), Some(give_rec.as_str()), "the remaster suffix aside");
    assert!(plan.iter().find(|t| t.title == "A Song Not On It").unwrap().recording.is_none());
    assert_eq!(state(&db, uid).await, before);

    let (batch, set, left) = db
        .set_album_ids(uid, "Victorious Cast", album, &release, "Fix IDs: test", false, &[])
        .await
        .unwrap();
    assert_eq!((set, left), (1, 1));
    let after = state(&db, uid).await;
    assert_eq!(after.0[0].4.as_deref(), Some(give_rec.as_str()), "a wrong recording is replaced");
    assert_eq!(after.0[0].5.as_deref(), Some(release.id.as_str()));
    assert_eq!(after.0[0].3.as_deref(), Some("album-matched"));
    assert_eq!(after.0[1], before.0[1], "a title not on the release is left alone");
    assert_eq!(state(&db, other).await, others_before, "never another user's listens");

    // The credit pass reads the new IDs and re-credits the listen.
    let give_credits: serde_json::Value =
        serde_json::from_str(include_str!("../fixtures/mb_recording_victorious_give_it_up.json"))
            .unwrap();
    db.apply_recording_credits(&give_rec, &parse_recording_credits(&give_credits)).await.unwrap();
    assert_eq!(state(&db, uid).await.0[0].1, "Liz Gillies");

    // One undo: all of it, credits and artist rows included.
    assert!(db.undo_mbid_batch(other, &batch).await.unwrap().is_none(), "not theirs to undo");
    let undone = db.undo_mbid_batch(uid, &batch).await.unwrap().unwrap();
    assert_eq!((undone.restored, undone.changed_since), (1, 0));
    assert_eq!(state(&db, uid).await, before);
    assert!(db.undo_mbid_batch(uid, &batch).await.unwrap().is_none(), "once");
    let batches = db.mbid_edit_batches(uid, 10).await.unwrap();
    assert_eq!(batches.len(), 1);

    // #174: a title the match can't place, paired by hand with a release
    // track. The preview says so, both listens get IDs, and one undo takes
    // the pairing back with the rest.
    let shine = release.tracks[0].recording.clone();
    let pairs = [("A Song Not On It".to_string(), shine.clone())];
    let plan = db.plan_album_ids(uid, "Victorious Cast", album, &release, &pairs).await.unwrap();
    let paired = plan.iter().find(|t| t.title == "A Song Not On It").unwrap();
    assert_eq!((paired.recording.as_deref(), paired.paired), (Some(shine.as_str()), true));
    let (batch, set, left) = db
        .set_album_ids(uid, "Victorious Cast", album, &release, "Fix IDs: test", false, &pairs)
        .await
        .unwrap();
    assert_eq!((set, left), (2, 0));
    assert_eq!(state(&db, uid).await.0[1].4.as_deref(), Some(shine.as_str()));
    db.undo_mbid_batch(uid, &batch).await.unwrap().unwrap();
    assert_eq!(state(&db, uid).await, before, "the pairing undoes like the rest");
    assert!(batches[0].undone_at.is_some());
}

/// A close-but-unsure album waits for a person: its listens are parked, it is
/// listed for the users whose listens wait on it, and accepting writes only
/// theirs; "none of these" sends another user's to "Not on MusicBrainz".
#[tokio::test]
async fn an_unsure_album_waits_for_review_and_each_user_decides_their_own() {
    use crate::db::reviews::ReviewCandidate;
    use crate::musicbrainz::parse_release_tracks;
    let db = testdb().await;
    let a = db.create_user("a", None, "x", "user").await.unwrap();
    let b = db.create_user("b", None, "x", "user").await.unwrap();
    let album = "Victorious (Deluxe Edition)";
    let mut give = play("Give It Up", "Victorious Cast", 10_000);
    give.album = Some(album.into());
    for u in [a, b] {
        db.save_scrobble(
            u,
            &give,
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
    let release: serde_json::Value =
        serde_json::from_str(include_str!("../fixtures/mb_release_victorious_bh.json")).unwrap();
    let release = parse_release_tracks(&release);
    let candidate = ReviewCandidate {
        mbid: release.id.clone(),
        title: "Victorious: Music from the Hit TV Show".into(),
        artist: "Victorious Cast".into(),
        album: None,
        release_mbid: None,
        date: Some("2012".into()),
        country: Some("XE".into()),
        format: Some("CD".into()),
        track_count: Some(13),
        length_secs: None,
        score: 0.7,
        why: vec!["title differs".into()],
    };
    let id = db
        .upsert_match_review("release", "Victorious Cast", Some(album), None, &[candidate.clone()])
        .await
        .unwrap();
    assert_eq!(db.mark_album_review("Victorious Cast", album).await.unwrap(), 2);
    assert!(db.albums_needing_lookup(10).await.unwrap().is_empty(), "parked, not asked again");
    assert!(db.musicbrainz_misses(a).await.unwrap().is_empty(), "a review is not a miss");

    let listed = db.match_reviews(a, 0, 25).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!((listed[0].id, listed[0].plays), (id, 1));
    assert_eq!(listed[0].candidates, vec![candidate]);
    assert_eq!(
        db.upsert_match_review("release", "victorious cast ", Some(album), None, &[])
            .await
            .unwrap(),
        id,
        "one review per album, whatever the spelling's case"
    );

    let (_, set, _) =
        db.set_album_ids(a, "Victorious Cast", album, &release, "Review", true, &[]).await.unwrap();
    assert_eq!(set, 1);
    assert!(db.match_reviews(a, 0, 25).await.unwrap().is_empty(), "decided");
    assert_eq!(db.match_reviews(b, 0, 25).await.unwrap().len(), 1, "b still decides theirs");

    let review = db.match_review(id).await.unwrap().unwrap();
    assert_eq!(db.dismiss_match_review(b, &review).await.unwrap(), 1);
    assert!(db.match_reviews(b, 0, 25).await.unwrap().is_empty());
    assert_eq!(db.musicbrainz_misses(b).await.unwrap().len(), 1, "b's album is a miss now");
}

/// #153: a score of 1 is the love a heart sets, -1 is a stored hate that
/// withdraws a love, 0 clears both; feedback naming a recording no listen
/// carries yet waits, and is tied up once one does; deck feedback (names
/// only) picks up the recording's MBID once a listen of it has one.
#[tokio::test]
async fn recording_feedback_loves_hates_clears_and_reconciles() {
    let db = testdb().await;
    let uid = db.setup_admin("tester", None, "x").await.unwrap();
    let mbid = "68dfb551-6462-4f77-a2cb-71271f4733d2";

    // A recording no listen names: kept, not attached.
    let a = db.apply_feedback(uid, None, Some(mbid), None, 1, "listenbrainz").await.unwrap();
    assert!(a.pending && a.entity_id.is_none() && a.love_changed.is_none());
    assert!(db.reconcile_feedback().await.unwrap().is_empty());

    // A listen arrives carrying it; the next reconcile (an hour on) places the love.
    let mut p = play("La Grenade", "Clara Luciani", 1_700_000_000);
    p.mbid_recording = Some(mbid.into());
    db.save_scrobble(uid, &p, None, None, None, None, None, None, None, Default::default())
        .await
        .unwrap();
    sqlx::query("UPDATE recording_feedback SET checked_at = 0").execute(&db.pool).await.unwrap();
    let placed = db.reconcile_feedback().await.unwrap();
    assert_eq!(placed.len(), 1);
    let entity = placed[0].1;
    assert_eq!(db.feedback_score(uid, entity).await.unwrap(), 1);
    assert!(db.is_loved(uid, entity).await.unwrap());

    // A hate withdraws the love and is stored; saying it twice is one row.
    let h = db.apply_feedback(uid, None, Some(mbid), None, -1, "listenbrainz").await.unwrap();
    assert_eq!((h.entity_id, h.love_changed, h.pending), (Some(entity), Some(false), false));
    db.apply_feedback(uid, Some(entity), None, None, -1, "now-playing").await.unwrap();
    assert_eq!(db.feedback_score(uid, entity).await.unwrap(), -1);
    let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM recording_feedback")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(rows, 1);

    // A heart (the ordinary love) takes the hate back, then a hate again.
    db.set_love(uid, entity, true).await.unwrap();
    assert_eq!(db.feedback_score(uid, entity).await.unwrap(), 1);
    db.apply_feedback(uid, Some(entity), None, None, -1, "now-playing").await.unwrap();

    // 0 clears.
    let c = db.apply_feedback(uid, Some(entity), None, None, 0, "now-playing").await.unwrap();
    assert_eq!(c.love_changed, None, "nothing was loved, so nothing to withdraw");
    assert_eq!(db.feedback_score(uid, entity).await.unwrap(), 0);

    // The deck knows names only; the hate gets the MBID once a listen has one.
    let deck = db.upsert_entity("recording", "Fell in Love", "Seven Hills", None).await.unwrap();
    db.apply_feedback(uid, Some(deck), None, None, -1, "now-playing").await.unwrap();
    let mut q = play("Fell in Love", "Seven Hills", 1_700_000_100);
    q.mbid_recording = Some("11111111-1111-4111-8111-111111111111".into());
    db.save_scrobble(uid, &q, None, None, None, None, None, None, None, Default::default())
        .await
        .unwrap();
    db.reconcile_feedback().await.unwrap();
    let got: Option<String> =
        sqlx::query_scalar("SELECT recording_mbid FROM recording_feedback WHERE entity_id = ?")
            .bind(deck)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(got.as_deref(), Some("11111111-1111-4111-8111-111111111111"));
    assert_eq!(
        db.get_entity(deck).await.unwrap().unwrap().mbid.as_deref(),
        Some("11111111-1111-4111-8111-111111111111")
    );
}

/// #171: an album can be "not for me" too. It takes back the album's love,
/// a love takes it back, it is listed beside a track's, and the reconciler
/// never gives it a recording MBID — even when a track shares its title.
#[tokio::test]
async fn an_album_can_be_not_for_me() {
    let db = testdb().await;
    let uid = db.setup_admin("tester", None, "x").await.unwrap();
    let other = db.create_user("other", None, "x", "user").await.unwrap();
    // The title track: a recording named as the album is, with an MBID.
    let mut p = play("Golden Hour", "Kacey Musgraves", 1_700_000_000);
    p.album = Some("Golden Hour".into());
    p.mbid_recording = Some("22222222-2222-4222-8222-222222222222".into());
    db.save_scrobble(uid, &p, None, None, None, None, None, None, None, Default::default())
        .await
        .unwrap();

    let album = db.upsert_entity("release", "Golden Hour", "Kacey Musgraves", None).await.unwrap();
    db.set_love(uid, album, true).await.unwrap();
    let a = db.apply_feedback(uid, Some(album), None, None, -1, "web").await.unwrap();
    assert_eq!(a.love_changed, Some(false), "the mark takes the love back");
    assert_eq!(db.feedback_score(uid, album).await.unwrap(), -1);

    let track = db.upsert_entity("recording", "Slow Burn", "Kacey Musgraves", None).await.unwrap();
    db.apply_feedback(uid, Some(track), None, None, -1, "web").await.unwrap();
    let listed = db.not_for_me(uid).await.unwrap();
    let kinds: Vec<_> = listed.iter().map(|n| (n.kind.as_str(), n.name.as_str())).collect();
    assert_eq!(kinds.len(), 2);
    assert!(
        kinds.contains(&("release", "Golden Hour")) && kinds.contains(&("recording", "Slow Burn"))
    );
    assert!(db.not_for_me(other).await.unwrap().is_empty(), "scoped to the user");

    sqlx::query("UPDATE recording_feedback SET checked_at = NULL").execute(&db.pool).await.unwrap();
    db.reconcile_feedback().await.unwrap();
    let mbid: Option<String> =
        sqlx::query_scalar("SELECT recording_mbid FROM recording_feedback WHERE entity_id = ?")
            .bind(album)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(mbid, None, "an album has no recording MBID");
    assert_eq!(db.get_entity(album).await.unwrap().unwrap().mbid, None);

    db.set_love(uid, album, true).await.unwrap();
    assert_eq!(db.feedback_score(uid, album).await.unwrap(), 1, "a love takes the mark back");
    assert_eq!(db.not_for_me(uid).await.unwrap().len(), 1);
}

/// #184: an artist can be "not for me" as well, on the same terms, and it says
/// nothing about their records.
#[tokio::test]
async fn an_artist_can_be_not_for_me() {
    let db = testdb().await;
    let uid = db.setup_admin("tester", None, "x").await.unwrap();
    let artist = db.upsert_entity("artist", "Ilse Varga", "Ilse Varga", None).await.unwrap();
    let album = db.upsert_entity("release", "Garten", "Ilse Varga", None).await.unwrap();
    db.set_love(uid, artist, true).await.unwrap();
    db.set_love(uid, album, true).await.unwrap();

    let a = db.apply_feedback(uid, Some(artist), None, None, -1, "web").await.unwrap();
    assert_eq!(a.love_changed, Some(false), "the mark takes the love back");
    let listed = db.not_for_me(uid).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!((listed[0].kind.as_str(), listed[0].name.as_str()), ("artist", "Ilse Varga"));
    assert!(db.is_loved(uid, album).await.unwrap(), "their record keeps its love");

    db.set_love(uid, artist, true).await.unwrap();
    assert!(db.not_for_me(uid).await.unwrap().is_empty(), "a love takes the mark back");
}

async fn retag_save(db: &Database, uid: i64, title: &str, ts: u64) {
    db.save_scrobble(
        uid,
        &play(title, "Ilse Varga", ts),
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        Default::default(),
    )
    .await
    .unwrap();
}

async fn retag_chain_of(db: &Database, ts: i64) -> Option<i64> {
    sqlx::query_scalar("SELECT chain_id FROM scrobbles WHERE timestamp = ?")
        .bind(ts)
        .fetch_one(&db.pool)
        .await
        .unwrap()
}

/// #153: a chain picked for the deck's track files its listen once it lands
/// (and at once if it already has), never an earlier play of the same
/// track, and an unused one is dropped after it expires. "Delete my last N"
/// offers listens, never skips.
#[tokio::test]
async fn a_deck_retag_files_the_listen_when_it_lands_and_only_that_one() {
    let db = testdb().await;
    let uid = db.setup_admin("tester", None, "x").await.unwrap();
    let chain = SignalChain {
        id: None,
        user_id: uid,
        name: "Hi-fi".into(),
        description: None,
        components: vec![],
        listening_context: ListeningContext::Active,
        icon: None,
        is_active: true,
        shared: false,
        total_hours: 0.0,
        created_at: 0,
    };
    let cid = db.create_chain(&chain).await.unwrap();
    let now = Database::now_secs();
    let at = (now - 30) as u64; // the deck's listen, landing in its window
    retag_save(&db, uid, "Glasswing", 1_700_000_000).await; // an earlier play

    let r = crate::db::deck::DeckRetag {
        artist: "Ilse Varga",
        title: "glasswing",
        chain_id: cid,
        chain_variant_id: None,
        since: now - 120,
        expires_at: now + 600,
    };
    assert_eq!(db.set_deck_retag(uid, &r).await.unwrap(), 0, "nothing has landed yet");
    retag_save(&db, uid, "Glasswing", at).await;
    assert_eq!(db.apply_deck_retags().await.unwrap(), 1);
    assert_eq!(retag_chain_of(&db, at as i64).await, Some(cid));
    assert_eq!(retag_chain_of(&db, 1_700_000_000).await, None, "the earlier play is not this one");
    let left: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM deck_retags").fetch_one(&db.pool).await.unwrap();
    assert_eq!(left, 0, "applied, then dropped");

    // An unused one waits, then goes once its window is past.
    db.set_deck_retag(uid, &crate::db::deck::DeckRetag { title: "Lumen", ..r }).await.unwrap();
    let left: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM deck_retags").fetch_one(&db.pool).await.unwrap();
    assert_eq!(left, 1, "still waiting for its listen");
    sqlx::query("UPDATE deck_retags SET expires_at = 1").execute(&db.pool).await.unwrap();
    db.apply_deck_retags().await.unwrap();
    let left: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM deck_retags").fetch_one(&db.pool).await.unwrap();
    assert_eq!(left, 0);

    // Delete-last offers listens, newest first, and never a skip.
    sqlx::query("UPDATE scrobbles SET skipped = TRUE WHERE timestamp > 1700000000")
        .execute(&db.pool)
        .await
        .unwrap();
    let last = db.latest_listens(uid, 5).await.unwrap();
    assert_eq!(last.len(), 1);
    assert_eq!(last[0].4, 1_700_000_000);
}

/// #155: History narrows by service, player, client and free text; the
/// facets list what there is; "assign all N matching" files exactly the
/// matching listens — never a skip, never another person's.
#[tokio::test]
async fn history_filters_facets_and_assign_all_matching() {
    use crate::db::HistoryFilter;
    let db = testdb().await;
    let uid = db.setup_admin("tester", None, "x").await.unwrap();
    let other = db.create_user("other", None, "y", "user").await.unwrap();
    for (i, (title, artist, svc, name, player, client)) in [
        (
            "Glasswing",
            "Ilse Varga",
            Some("spotify.com"),
            Some("Spotify"),
            Some("Pano"),
            Some("Pano Scrobbler"),
        ),
        (
            "Lumen",
            "Ilse Varga",
            Some("spotify.com"),
            None,
            Some("Poweramp"),
            Some("Pano Scrobbler"),
        ),
        ("Fieldwork", "The Ostrander Trio", None, None, Some("Pano"), Some("Navidrome")),
        (
            "Skipped One",
            "Ilse Varga",
            Some("spotify.com"),
            Some("Spotify"),
            Some("Pano"),
            Some("Pano Scrobbler"),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let ts = 1_760_000_000 + i as u64 * 600;
        db.save_scrobble(
            uid,
            &play(title, artist, ts),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            Default::default(),
        )
        .await
        .unwrap();
        sqlx::query(
            "UPDATE scrobbles SET music_service = ?, music_service_name = ?, media_player = ?, submission_client = ?
              WHERE timestamp = ?",
        )
        .bind(svc)
        .bind(name)
        .bind(player)
        .bind(client)
        .bind(ts as i64)
        .execute(&db.pool)
        .await
        .unwrap();
    }
    sqlx::query("UPDATE scrobbles SET skipped = TRUE WHERE title = 'Skipped One'")
        .execute(&db.pool)
        .await
        .unwrap();
    db.save_scrobble(
        other,
        &play("Glasswing", "Ilse Varga", 1_760_009_000),
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        Default::default(),
    )
    .await
    .unwrap();

    let count = |f: HistoryFilter| {
        let db = &db;
        async move { db.history_count(uid, &f).await.unwrap() }
    };
    // The name the client sent, else the domain.
    assert_eq!(
        count(HistoryFilter { music_service: Some("Spotify".into()), ..Default::default() }).await,
        1
    );
    assert_eq!(
        count(HistoryFilter { music_service: Some("spotify.com".into()), ..Default::default() })
            .await,
        1
    );
    assert_eq!(
        count(HistoryFilter { media_player: Some("Pano".into()), ..Default::default() }).await,
        2
    );
    assert_eq!(
        count(HistoryFilter { submission_client: Some("Navidrome".into()), ..Default::default() })
            .await,
        1
    );
    // Free text over title, release and credits; blank means no filter.
    assert_eq!(count(HistoryFilter { q: Some("ostrander".into()), ..Default::default() }).await, 1);
    assert_eq!(count(HistoryFilter { q: Some("  ".into()), ..Default::default() }).await, 3);
    // Part of a title finds it; the whole of one is only that track.
    let part = |t: &str| HistoryFilter { track: Some(t.into()), ..Default::default() };
    assert_eq!(count(part("glass")).await, 1);
    let whole = |artist: &str, track: &str| HistoryFilter {
        is_artist: Some(artist.into()),
        is_track: Some(track.into()),
        ..Default::default()
    };
    assert_eq!(count(whole("ilse varga", "GLASSWING")).await, 1);
    assert_eq!(count(whole("Ilse Varga", "Glass")).await, 0);
    assert_eq!(count(whole("Varga", "Glasswing")).await, 0);
    let page = db
        .history_page(uid, &HistoryFilter { q: Some("varga".into()), ..Default::default() }, 25, 0)
        .await
        .unwrap();
    assert_eq!(page.iter().map(|r| r.title.as_str()).collect::<Vec<_>>(), ["Lumen", "Glasswing"]);

    let facets = db.history_facets(uid).await.unwrap();
    assert!(facets.contains(&("media_player".into(), "Pano".into(), 2)), "{facets:?}");
    assert!(facets.contains(&("music_service".into(), "Spotify".into(), 1)));
    assert!(
        facets.contains(&("submission_client".into(), "Pano Scrobbler".into(), 2)),
        "the skip is not counted"
    );

    let chain = SignalChain {
        id: None,
        user_id: uid,
        name: "Phone".into(),
        description: None,
        components: vec![],
        listening_context: ListeningContext::Active,
        icon: None,
        is_active: true,
        shared: false,
        total_hours: 0.0,
        created_at: 0,
    };
    let cid = db.create_chain(&chain).await.unwrap();
    let f = HistoryFilter { media_player: Some("Pano".into()), ..Default::default() };
    assert_eq!(db.history_set_chain(uid, &f, Some(cid), None).await.unwrap(), 2);
    let filed: Vec<(String, Option<i64>)> =
        sqlx::query_as("SELECT title, chain_id FROM scrobbles ORDER BY id")
            .fetch_all(&db.pool)
            .await
            .unwrap();
    assert_eq!(
        filed,
        [
            ("Glasswing".into(), Some(cid)),
            ("Lumen".into(), None),
            ("Fieldwork".into(), Some(cid)),
            ("Skipped One".into(), None),
            ("Glasswing".into(), None),
        ]
    );
}

/// #155: a rule for both beats the player's, which beats the service's; the
/// chain and the format are chosen apart; and v0.139.0's rules are carried once.
#[tokio::test]
async fn listen_rules_pick_the_closest_for_the_chain_and_the_format() {
    let db = testdb().await;
    let uid = db.setup_admin("tester", None, "x").await.unwrap();
    let mk = |name: &str| SignalChain {
        id: None,
        user_id: uid,
        name: name.into(),
        description: None,
        components: vec![],
        listening_context: ListeningContext::Active,
        icon: None,
        is_active: true,
        shared: false,
        total_hours: 0.0,
        created_at: 0,
    };
    let phone = db.create_chain(&mk("Phone")).await.unwrap();
    let desk = db.create_chain(&mk("Desk")).await.unwrap();
    db.put_listen_rule(uid, "", "YouTube Music", Some(phone), Some("opus-128")).await.unwrap();
    db.put_listen_rule(uid, "Sonora", "", Some(desk), None).await.unwrap();
    let both =
        db.put_listen_rule(uid, "Sonora", "Tidal", None, Some("flac-16-44100")).await.unwrap();

    let by = |p: Option<&'static str>, n: Option<&'static str>, d: Option<&'static str>| {
        let db = &db;
        async move {
            let r = db.rules_for(uid, p, n, d).await.unwrap();
            (r.chain, r.preset.map(|(p, _)| p))
        }
    };
    let some = |s: &str| Some(s.to_string());
    assert_eq!(by(Some("sonora"), Some("Tidal"), None).await, (Some(desk), some("flac-16-44100")));
    assert_eq!(by(Some("Other"), Some("Tidal"), None).await, (None, None), "both must match");
    assert_eq!(
        by(Some("Sonora"), Some("youtube music"), None).await,
        (Some(desk), some("opus-128")),
        "the player's chain, the service's format"
    );
    assert_eq!(by(None, None, Some("YouTube Music")).await, (Some(phone), some("opus-128")));
    assert_eq!(by(Some(" "), None, None).await, (None, None));

    // Set again: one rule, changed.
    let again = db.put_listen_rule(uid, "Sonora", "Tidal", Some(phone), None).await.unwrap();
    assert_eq!(again, both);
    assert_eq!(db.listen_rules(uid).await.unwrap().len(), 3);
    // A chain goes: a rule that only named it is no rule any more.
    db.delete_chain(uid, desk).await.unwrap();
    assert_eq!(db.listen_rules(uid).await.unwrap().len(), 2);

    // The old table's rules, once.
    sqlx::query("DELETE FROM app_settings WHERE key = 'chain_rules_carried'")
        .execute(&db.pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO chain_rules (user_id, field, value, chain_id, created_at)
         VALUES (?, 'media_player', 'Poweramp', ?, 1), (?, 'music_service', 'YouTube Music', ?, 1)",
    )
    .bind(uid)
    .bind(phone)
    .bind(uid)
    .bind(phone)
    .execute(&db.pool)
    .await
    .unwrap();
    db.carry_chain_rules_once().await.unwrap();
    assert_eq!(by(Some("Poweramp"), None, None).await.0, Some(phone));
    let rules = db.listen_rules(uid).await.unwrap();
    let old = rules.iter().find(|r| r.media_player == "Poweramp").unwrap();
    db.delete_listen_rule(uid, old.id).await.unwrap();
    db.carry_chain_rules_once().await.unwrap();
    assert_eq!(by(Some("Poweramp"), None, None).await.0, None, "a removed rule stays removed");
}

/// #155: a declared format only fills a listen nothing reported one for, is
/// outside every fidelity share, follows the profile of the time it was
/// played, gives way to a reported one, and can be taken back.
#[tokio::test]
async fn a_declared_format_is_never_counted_as_a_reported_one() {
    let db = testdb().await;
    let uid = db.setup_admin("tester", None, "x").await.unwrap();
    let now = Database::now_secs();
    let play = |n: u64, at: i64| {
        let title = format!("Track {n}");
        Play::new(title, "Ilse Varga".into(), at as u64, format!("d-{n}"), "ingest".into())
    };
    let save = |p: Play, q: Option<AudioQuality>| {
        let db = &db;
        async move {
            db.save_scrobble(
                uid,
                &p,
                q.as_ref(),
                None,
                None,
                None,
                None,
                None,
                None,
                ListenDisposition::LIVE,
            )
            .await
            .unwrap()
        }
    };
    let said = |n: u64| {
        let db = &db;
        async move {
            let r: (Option<String>, Option<String>) = sqlx::query_as(
                "SELECT declared_format, declared_by FROM scrobbles WHERE source_id = ?",
            )
            .bind(format!("d-{n}"))
            .fetch_one(&db.pool)
            .await
            .unwrap();
            r
        }
    };
    let flac = AudioQuality {
        codec: Some("flac".into()),
        format_type: Some("pcm".into()),
        is_lossless: Some(true),
        ..Default::default()
    };

    let profile = db.add_listening_profile(uid, "Tidal", "flac-24-96000").await.unwrap();
    assert!(!db.switch_listening_profile(uid, Some(profile + 9), now).await.unwrap());
    assert!(db.switch_listening_profile(uid, Some(profile), now - 5000).await.unwrap());
    assert!(db.switch_listening_profile(uid, None, now - 3000).await.unwrap());

    save(play(1, now - 4000), None).await;
    save(play(2, now - 2000), None).await;
    save(play(3, now - 4500), Some(flac.clone())).await;
    let (format, by) = said(1).await;
    assert!(format.unwrap().contains("96000"), "sent late, the profile of when it was played");
    assert_eq!(by, Some(format!("profile:{profile}")));
    assert_eq!(said(2).await, (None, None), "the profile was off by then");
    assert_eq!(said(3).await, (None, None), "the player said");

    // A rule over what is already here.
    sqlx::query("UPDATE scrobbles SET media_player = 'Pano'").execute(&db.pool).await.unwrap();
    let id = db.put_listen_rule(uid, "pano", "", None, Some("opus-128")).await.unwrap();
    let rule = db.listen_rules(uid).await.unwrap().remove(0);
    let opus = db.format_preset(uid, "opus-128").await.unwrap().unwrap().format;
    assert_eq!(db.apply_rule_format(uid, &rule, &opus, true).await.unwrap(), 1);
    assert_eq!(db.apply_rule_format(uid, &rule, &opus, false).await.unwrap(), 1);
    assert_eq!(said(2).await.1, Some(format!("rule:{id}")));

    let stats = db.get_ranged_stats(uid, None, false, &Default::default()).await.unwrap();
    let mix = serde_json::to_value(&stats).unwrap();
    assert_eq!(mix["totals"]["fidelity_known"], 1, "{mix}");
    assert_eq!(mix["totals"]["lossless_pct"], 100);
    let declared = mix["fidelity"].as_array().unwrap().iter().find(|f| f["name"] == "Declared");
    assert_eq!(declared.unwrap()["plays"], 2);

    // The player's own report arrives after all.
    let two = sqlx::query_scalar("SELECT id FROM scrobbles WHERE source_id = 'd-2'")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert!(db.fill_quality_blanks(uid, two, &flac).await.unwrap());
    assert_eq!(said(2).await, (None, None), "a reported format replaces a declared one");

    assert_eq!(db.clear_rule_formats(uid, id).await.unwrap(), 0);
    // A preset in use stays; an unused one goes.
    let f = crate::formats::Format {
        codec: "opus".into(),
        bitrate: Some(510),
        sample_rate: None,
        bit_depth: None,
    };
    let own = db.add_format_preset(uid, "Mine", &f).await.unwrap();
    db.put_listen_rule(uid, "pano", "", None, Some(&own)).await.unwrap();
    assert_eq!(db.delete_format_preset(uid, &own).await.unwrap(), Some(1));
    db.delete_listen_rule(uid, id).await.unwrap();
    assert_eq!(db.delete_format_preset(uid, &own).await.unwrap(), Some(0));
    assert_eq!(db.delete_format_preset(uid, "opus-128").await.unwrap(), None);
}

/// #155: Statistics for one service or player. Every figure on the screen is
/// over the same listens, and a scope nothing matches is zeroes, not all.
#[tokio::test]
async fn statistics_narrow_to_a_service_and_a_player() {
    let db = testdb().await;
    let uid = db.setup_admin("tester", None, "x").await.unwrap();
    let now = Database::now_secs();
    for (n, artist, service, domain, player) in [
        (1, "Ilse Varga", Some("Tidal"), Some("tidal.com"), Some("Sonora")),
        (2, "Ilse Varga", None, Some("tidal.com"), Some("Sonora")),
        (3, "Joren Bly", Some("Tidal"), Some("tidal.com"), Some("Pano")),
        (4, "Mette Aas", None, None, None),
    ] {
        let p = play(&format!("Track {n}"), artist, (now - 1000 * n) as u64);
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
        sqlx::query(
            "UPDATE scrobbles SET music_service_name = ?, music_service = ?, media_player = ?,
                    duration = 200, genres = '[\"folk\"]' WHERE source_id = ?",
        )
        .bind(service)
        .bind(domain)
        .bind(player)
        .bind(&p.source_id)
        .execute(&db.pool)
        .await
        .unwrap();
    }
    let src = |s: Option<&str>, p: Option<&str>| ChartSource {
        music_service: s.map(Into::into),
        media_player: p.map(Into::into),
        ..Default::default()
    };
    let cases = [
        (src(None, None), 4),
        (src(Some("Tidal"), None), 2),
        (src(Some("tidal.com"), None), 1),
        (src(None, Some("Sonora")), 2),
        (src(Some("Tidal"), Some("Sonora")), 1),
        (src(Some("Deezer"), None), 0),
    ];
    for (s, want) in cases {
        let r = db.get_ranged_stats(uid, None, false, &s).await.unwrap();
        assert_eq!(r.totals.plays, want, "{s:?}");
        assert_eq!(r.totals.duration_known, want, "{s:?}");
        assert_eq!(r.top_artists.iter().map(|a| a.plays).sum::<i64>(), want, "{s:?}");
        assert_eq!(r.fidelity.iter().map(|f| f.plays).sum::<i64>(), want, "{s:?}");
        assert_eq!(r.genres.iter().map(|g| g.plays).sum::<i64>(), want, "{s:?}");
        assert_eq!(r.totals.first_listen.is_some(), want > 0, "{s:?}");
        let w = db.window_totals(uid, None, None, &s).await.unwrap();
        assert_eq!((w.plays, w.artists), (want, r.totals.artists), "{s:?}");
        assert_eq!(db.graph_rows(uid, 100, &s).await.unwrap().len() as i64, want);
        assert_eq!(db.get_listen_rows(uid, None, 100, &s).await.unwrap().len() as i64, want);
        assert_eq!(db.facet_timeline(uid, None, None, 100, &s).await.unwrap().len() as i64, want);
        let folk = db.genre_details(uid, None, 30, &s).await.unwrap();
        assert_eq!(folk.iter().map(|g| g.mentions).sum::<i64>(), want, "{s:?}");
        let by = db.genre_artists(uid, "folk", None, &s).await.unwrap();
        assert_eq!(by.iter().map(|a| a.plays).sum::<i64>(), want, "{s:?}");
        let (long, _) = db.track_lengths(uid, None, &s).await.unwrap();
        assert_eq!(long.is_some(), want > 0);
    }
}

/// v0.139.0's one-time requeue: MusicBrainz and LRCLIB misses are cleared and
/// `album-miss` albums go back in the lookup queue — never a hand-fixed lyric,
/// never an album with a release review — and a second start does nothing.
#[tokio::test]
async fn the_old_matchers_misses_are_requeued_once() {
    let db = testdb().await;
    let uid = db.setup_admin("tester", None, "x").await.unwrap();
    let mb = crate::musicbrainz::MusicBrainzClient::new(Default::default(), db.pool.clone())
        .await
        .unwrap();
    mb.initialize_schema().await.unwrap();
    let _lyrics =
        crate::lyrics::LyricsClient::new(db.pool.clone(), crate::lyrics::HOME).await.unwrap();
    for (mbid, title) in [(None, "Missed"), (Some("68dfb551-6462-4f77-a2cb-71271f4733d2"), "Found")]
    {
        sqlx::query(
            "INSERT INTO musicbrainz_cache (track_mbid, track_title, artist_name, fetched_at) VALUES (?, ?, 'Ilse Varga', 1)",
        )
        .bind(mbid)
        .bind(title)
        .execute(&db.pool)
        .await
        .unwrap();
    }
    for (k, found, edited) in [("a|missed", 0, 0), ("a|fixed", 0, 1), ("a|found", 1, 0)] {
        sqlx::query(
            "INSERT INTO lyrics_cache (track_key, found, edited, fetched_at) VALUES (?, ?, ?, 1)",
        )
        .bind(k)
        .bind(found)
        .bind(edited)
        .execute(&db.pool)
        .await
        .unwrap();
    }
    for (i, album) in ["Lowland Hours", "Reviewed Record"].into_iter().enumerate() {
        let mut p = play(["Glasswing", "Lumen"][i], "Ilse Varga", 1_760_000_000 + i as u64 * 3_600);
        p.album = Some(album.into());
        db.save_scrobble(uid, &p, None, None, None, None, None, None, None, Default::default())
            .await
            .unwrap();
    }
    sqlx::query("UPDATE scrobbles SET credit_source = 'album-miss'")
        .execute(&db.pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO match_reviews (kind, artist_key, album_key, artist, album, candidates, created_at)
         VALUES ('release', 'ilse varga', 'reviewed record', 'Ilse Varga', 'Reviewed Record', '[]', 1)",
    )
    .execute(&db.pool)
    .await
    .unwrap();

    db.requeue_match_misses_once(&db.pool).await;

    let mb_left: Vec<String> =
        sqlx::query_scalar("SELECT track_title FROM musicbrainz_cache ORDER BY id")
            .fetch_all(&db.pool)
            .await
            .unwrap();
    assert_eq!(mb_left, ["Found"]);
    let lrc_left: Vec<String> =
        sqlx::query_scalar("SELECT track_key FROM lyrics_cache ORDER BY track_key")
            .fetch_all(&db.pool)
            .await
            .unwrap();
    assert_eq!(lrc_left, ["a|fixed", "a|found"], "a hand-fixed miss stays");
    let credit = |album: &'static str| {
        let db = &db;
        async move {
            sqlx::query_scalar::<_, Option<String>>(
                "SELECT credit_source FROM scrobbles WHERE album = ?",
            )
            .bind(album)
            .fetch_one(&db.pool)
            .await
            .unwrap()
        }
    };
    assert_eq!(credit("Lowland Hours").await, None, "back in the queue");
    assert_eq!(
        credit("Reviewed Record").await.as_deref(),
        Some("album-miss"),
        "a review's answer stands"
    );
    assert_eq!(db.albums_needing_lookup(10).await.unwrap().len(), 1);

    // Once only: a miss made after it stays a miss.
    sqlx::query("UPDATE scrobbles SET credit_source = 'album-miss' WHERE album = 'Lowland Hours'")
        .execute(&db.pool)
        .await
        .unwrap();
    db.requeue_match_misses_once(&db.pool).await;
    assert_eq!(credit("Lowland Hours").await.as_deref(), Some("album-miss"));
}

/// #154: one artist under several names. Spellings that share an artist MBID
/// fold when MusicBrainz lists them as that artist's names — never a wrong
/// MBID on somebody else's credit — under the name the preference picks; a
/// spelling with no MBID is only suggested; confirm, reject and undo.
#[tokio::test]
async fn artist_aliases_fold_by_mbid_suggest_the_rest_and_undo() {
    const LEE: &str = "a916f0a8-6210-4e05-ada5-e80216a615f4";
    const YUJA: &str = "841236a2-176d-4032-a371-b2539f18ddca";
    let db = testdb().await;
    let uid = db.setup_admin("tester", None, "x").await.unwrap();
    let mut ts = 1_760_000_000u64;
    let mut listen = |artist: &str, mbid: Option<&str>, title: &str| {
        ts += 3_600;
        let mut p = play(title, artist, ts);
        p.mbid_artist = mbid.map(|m| vec![m.to_string()]);
        p
    };
    let plays = [
        listen("이문세", Some(LEE), "Gwanghwamun Yeonga"),
        listen("이문세", Some(LEE), "Sarang-i Jina-myeon"),
        listen("이문세", Some(LEE), "Sorinamu"),
        listen("Lee Moon Sae", Some(LEE), "Yet Again"),
        listen("Moon Sae Lee", None, "Old Love"),
        listen("王羽佳", Some(YUJA), "Rach 3"),
        listen("王羽佳", Some(YUJA), "Gaspard"),
        // Sent under the English name with no ID: grouped with it by name,
        // so it does not stop the rename.
        listen("Yuja Wang", None, "Encore"),
        // A wrong MBID on somebody else's credit folds nobody.
        listen("Johann Sebastian Bach", Some(LEE), "Goldberg Aria"),
    ];
    for p in &plays {
        db.save_scrobble(uid, p, None, None, None, None, None, None, None, Default::default())
            .await
            .unwrap();
    }
    let fixture = |name: &str| -> serde_json::Value {
        let path = format!("{}/src/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    };
    let wanted = db.artists_needing_names(10).await.unwrap();
    assert!(wanted.contains(&LEE.to_string()) && wanted.contains(&YUJA.to_string()), "{wanted:?}");
    db.store_artist_names(
        LEE,
        &crate::musicbrainz::parse_artist_names(&fixture("mb_artist_aliases_lee_moon_sae.json")),
    )
    .await
    .unwrap();
    db.store_artist_names(
        YUJA,
        &crate::musicbrainz::parse_artist_names(&fixture("mb_artist_aliases_yuja_wang.json")),
    )
    .await
    .unwrap();
    assert!(db.artists_needing_names(10).await.unwrap().is_empty());

    db.group_artist_names(None).await.unwrap();
    db.apply_artist_aliases(None).await.unwrap();
    // English by default: Yuja Wang is MusicBrainz's English name; 이문세 has
    // none, so the spelling played most.
    assert_eq!(
        alias_keys(&db).await,
        [
            ("johann sebastian bach".into(), "Johann Sebastian Bach".into(), 1),
            ("moon sae lee".into(), "Moon Sae Lee".into(), 1),
            ("yuja wang".into(), "Yuja Wang".into(), 3),
            ("이문세".into(), "이문세".into(), 4),
        ]
    );
    assert_eq!(db.credited_spelling(uid, "Lee Moon Sae").await.unwrap().as_deref(), Some("이문세"));
    assert_eq!(db.credited_spelling(uid, "王羽佳").await.unwrap().as_deref(), Some("Yuja Wang"));
    // A second pass changes nothing.
    assert_eq!(db.group_artist_names(None).await.unwrap(), 0);
    assert_eq!(db.apply_artist_aliases(None).await.unwrap(), 0);

    // A live listen under an alias lands where it is counted.
    let p = listen("Lee Moon Sae", Some(LEE), "Live Again");
    db.save_scrobble(uid, &p, None, None, None, None, None, None, None, Default::default())
        .await
        .unwrap();
    assert!(alias_keys(&db).await.contains(&("이문세".into(), "이문세".into(), 5)));

    // The spelling with no MBID is a suggestion, nothing more.
    let s = db.artist_alias_suggestions(uid).await.unwrap();
    assert_eq!(s.len(), 1, "{s:?}");
    assert_eq!((s[0].alias.as_str(), s[0].canonical.as_str()), ("Moon Sae Lee", "이문세"));
    assert_eq!(
        db.confirm_artist_alias(uid, "Moon Sae Lee", "Lee Moon Sae").await.unwrap(),
        Ok(1),
        "via the alias"
    );
    assert!(db.artist_alias_suggestions(uid).await.unwrap().is_empty());
    assert!(alias_keys(&db).await.contains(&("이문세".into(), "이문세".into(), 6)));
    assert_eq!(db.group_artist_names(None).await.unwrap(), 0, "a hand alias is left alone");
    assert_eq!(
        db.confirm_artist_alias(uid, "Nobody", "이문세").await.unwrap(),
        Err(crate::db::aliases::AliasRefusal::NoListens("alias"))
    );
    assert_eq!(
        db.confirm_artist_alias(uid, "이문세", "이문세").await.unwrap(),
        Err(crate::db::aliases::AliasRefusal::Same)
    );

    // #172: the artist page lists the names counted under it, by whichever
    // of them it was opened, and nobody else's.
    let names = |v: Vec<crate::db::aliases::ArtistAliasRow>| {
        let mut n: Vec<String> = v.into_iter().map(|a| a.alias).collect();
        n.sort();
        n
    };
    let by_canonical = names(db.aliases_of(uid, "이문세").await.unwrap());
    assert!(
        by_canonical.contains(&"Lee Moon Sae".to_string())
            && by_canonical.contains(&"Moon Sae Lee".to_string()),
        "{by_canonical:?}"
    );
    assert_eq!(names(db.aliases_of(uid, "lee moon sae").await.unwrap()), by_canonical);
    assert!(db
        .aliases_of(uid, "Yuja Wang")
        .await
        .unwrap()
        .iter()
        .all(|a| a.canonical == "Yuja Wang"));
    assert!(db.aliases_of(uid + 1, "이문세").await.unwrap().is_empty());

    // Undo: what the source sent comes back, and the pair stays apart.
    assert_eq!(db.remove_artist_alias(uid, "Moon Sae Lee").await.unwrap(), Some(1));
    assert!(alias_keys(&db).await.contains(&("moon sae lee".into(), "Moon Sae Lee".into(), 1)));
    assert!(db.artist_alias_suggestions(uid).await.unwrap().is_empty(), "answered");
    assert_eq!(db.remove_artist_alias(uid, "Lee Moon Sae").await.unwrap(), Some(2));
    db.group_artist_names(None).await.unwrap();
    db.apply_artist_aliases(None).await.unwrap();
    assert!(
        alias_keys(&db).await.contains(&("lee moon sae".into(), "Lee Moon Sae".into(), 2)),
        "not folded back"
    );

    // The original name instead: 王羽佳, and the spelling "Yuja Wang" with it
    // (MusicBrainz-identified listens carry it now).
    db.merge_preferences(uid, &serde_json::json!({ "artist_names": "original" })).await.unwrap();
    db.group_artist_names(Some(uid)).await.unwrap();
    db.apply_artist_aliases(Some(uid)).await.unwrap();
    let k = alias_keys(&db).await;
    assert!(
        k.contains(&("王羽佳".into(), "王羽佳".into(), 3)) && !k.iter().any(|r| r.0 == "yuja wang"),
        "{k:?}"
    );
    assert_eq!(db.credited_spelling(uid, "Yuja Wang").await.unwrap().as_deref(), Some("王羽佳"));

    // #198: a listen of somebody else's tagged with this artist's MBID, more
    // often than the artist's own, is not where a spelling is sent.
    for n in 0..9 {
        let p = listen("Sam C.S.", Some(YUJA), &format!("Score {n}"));
        db.save_scrobble(uid, &p, None, None, None, None, None, None, None, Default::default())
            .await
            .unwrap();
    }

    // Two spellings with no ID: suggestions. "Not the same" on one.
    for (artist, title) in [("Wang Yujia", "Etude"), ("Wang, Yuja", "Toccata")] {
        let p = listen(artist, None, title);
        db.save_scrobble(uid, &p, None, None, None, None, None, None, None, Default::default())
            .await
            .unwrap();
    }
    let pairs = |s: Vec<crate::db::aliases::AliasSuggestion>| {
        s.into_iter().map(|s| (s.alias, s.canonical)).collect::<Vec<_>>()
    };
    let s = pairs(db.artist_alias_suggestions(uid).await.unwrap());
    assert_eq!(s.len(), 2, "{s:?}");
    assert!(s.contains(&("Wang Yujia".into(), "王羽佳".into())));
    db.reject_artist_alias(uid, "Wang, Yuja", "王羽佳").await.unwrap();
    assert_eq!(
        pairs(db.artist_alias_suggestions(uid).await.unwrap()),
        [("Wang Yujia".to_string(), "王羽佳".to_string())]
    );

    // Answered the other way round — 王羽佳 counted as "Wang Yujia" — the
    // person's word wins, and the automatic pass does not fight it.
    assert_eq!(db.confirm_artist_alias(uid, "王羽佳", "Wang Yujia").await.unwrap(), Ok(3));
    db.group_artist_names(Some(uid)).await.unwrap();
    db.apply_artist_aliases(Some(uid)).await.unwrap();
    assert!(
        alias_keys(&db).await.contains(&("wang yujia".into(), "Wang Yujia".into(), 4)),
        "{:?}",
        alias_keys(&db).await
    );
    assert_eq!(db.group_artist_names(Some(uid)).await.unwrap(), 0, "settled");
    assert_eq!(db.apply_artist_aliases(Some(uid)).await.unwrap(), 0);
    assert_eq!(db.credited_spelling(uid, "王羽佳").await.unwrap().as_deref(), Some("Wang Yujia"));
}

async fn alias_keys(db: &Database) -> Vec<(String, String, i64)> {
    sqlx::query_as("SELECT artist_key, MAX(name), COUNT(*) FROM scrobble_artists GROUP BY artist_key ORDER BY artist_key")
        .fetch_all(&db.pool)
        .await
        .unwrap()
}

/// Item 20: a settled sitting gets statistics once; a change to it (a
/// merge here) makes them due again; deleting the sitting takes them along.
#[tokio::test]
async fn session_stats_are_computed_once_settled_and_follow_their_sitting() {
    let db = testdb().await;
    let uid = db.create_user("hana", None, "x", "user").await.unwrap();
    // Two sittings of nine listens, a day apart, long ago (settled).
    for s in 0..2i64 {
        for i in 0..9i64 {
            let mut p = play(
                &format!("t{i}"),
                &format!("Artist {}", i % 3),
                (1_000_000 + s * 86_400 + i * 240) as u64,
            );
            p.duration = Some(230);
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
    }
    db.settle_sessions_now(uid).await.unwrap();
    assert_eq!(db.users_with_stale_session_stats().await.unwrap(), vec![uid]);
    let (n, more) = db.compute_session_stats(uid, None).await.unwrap();
    assert_eq!((n, more), (2, false));
    assert!(db.users_with_stale_session_stats().await.unwrap().is_empty(), "nothing left due");
    let sessions = db.list_sessions(uid, 50, 0).await.unwrap();
    let (older, newer) = (sessions[1].id, sessions[0].id);
    let st = db.session_stats_of(uid, newer).await.unwrap().expect("stats");
    assert_eq!(st.stats.n, 9);
    assert_eq!(st.stats.mode.as_deref(), Some("mix"));
    // The second sitting replays the first: none of it is new.
    assert_eq!(st.stats.contrast.first_listen_share.get(), Some(0.0));
    assert!(db.session_stats_of(uid + 1, newer).await.unwrap().is_none(), "scoped to its owner");
    let standing = db.session_standing(uid, &st, chrono_tz::Tz::UTC).await.unwrap();
    assert_eq!(standing.sessions_in_year, Some(2));
    assert!(standing.typicality_pct.is_none(), "fewer than 30 sittings");

    // A merge changes the survivor: its statistics are due again; the
    // merged-away sitting's row goes with it.
    db.merge_sessions(uid, &[older, newer]).await.unwrap();
    db.settle_sessions_now(uid).await.unwrap();
    assert_eq!(db.users_with_stale_session_stats().await.unwrap(), vec![uid]);
    db.compute_session_stats(uid, None).await.unwrap();
    let merged = db.session_stats_of(uid, older).await.unwrap().expect("recomputed");
    assert_eq!(merged.stats.n, 18);
    let rows: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM session_stats WHERE user_id = ?")
        .bind(uid)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(rows.0, 1, "the merged-away sitting's statistics went with it");
}

/// #195: statistics wait while a file import runs, and a pass that is asked to
/// stop leaves the rest due; the next one picks them up.
#[tokio::test]
async fn session_stats_wait_out_a_file_import_and_resume_after_a_stop() {
    let db = testdb().await;
    let uid = db.create_user("hana", None, "x", "user").await.unwrap();
    // 150 sittings of one listen, more than one chunk of results.
    for d in 0..150u64 {
        let p = play(&format!("t{d}"), "Artist", 1_000_000 + d * 86_400);
        let live = ListenDisposition::LIVE;
        db.save_scrobble(uid, &p, None, None, None, None, None, None, None, live).await.unwrap();
    }
    db.settle_sessions_now(uid).await.unwrap();
    let (stop, stopping) = tokio::sync::watch::channel(false);

    let job = db.create_import_job(uid, "file").await.unwrap();
    assert_eq!(db.session_stats_round(None, &stopping).await, 0, "an import is writing");
    // One already under way gives up after the results it has.
    assert_eq!(db.session_stats_pass(uid, None, &stopping).await.unwrap(), (100, true));
    db.finish_import_job(job, "done", 0, 0, "").await.unwrap();

    assert_eq!(db.session_stats_round(None, &stopping).await, 50, "the rest");
    assert!(db.users_with_stale_session_stats().await.unwrap().is_empty());

    db.mark_session_stats_stale(uid).await.unwrap();
    stop.send(true).unwrap();
    assert_eq!(db.session_stats_pass(uid, None, &stopping).await.unwrap(), (100, true));
}

/// Item 22: three habits (morning, afternoon, late night, each with its own
/// artists) come out as three kinds of session, the overview reads them
/// back, and it is scoped to its owner.
#[tokio::test]
async fn kinds_of_session_are_found_and_the_overview_reads_them() {
    let db = testdb().await;
    let uid = db.create_user("ines", None, "x", "user").await.unwrap();
    let other = db.create_user("jo", None, "x", "user").await.unwrap();
    for d in 0..75i64 {
        let style = d % 3;
        let hour = [8, 14, 23][style as usize];
        for i in 0..9i64 {
            let artist = format!("S{style} Artist {}", (d / 3 + i) % 5);
            let mut p =
                play(&format!("t{d}-{i}"), &artist, (d * 86_400 + hour * 3600 + i * 240) as u64);
            p.duration = Some(230);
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
    }
    db.settle_sessions_now(uid).await.unwrap();
    while db.compute_session_stats(uid, None).await.unwrap().1 {}
    assert!(db.recluster_sessions(uid, false).await.unwrap(), "first run is due at 60 sittings");
    let o = db.sessions_overview(uid, "all").await.unwrap().expect("overview");
    assert_eq!(o.sessions, 75);
    assert_eq!(o.drop_ins, 0);
    assert!(o.typical.is_some());
    assert_eq!(o.kinds.len(), 3, "{:?}", o.kinds.iter().map(|k| &k.label).collect::<Vec<_>>());
    let mut labels: Vec<String> =
        o.kinds.iter().map(|k| k.label.split(" · ").next().unwrap().to_string()).collect();
    labels.sort();
    assert_eq!(labels, ["Afternoon", "Late-night", "Morning"]);
    assert_eq!(o.kinds.iter().map(|k| k.sessions).sum::<u32>(), 75);
    // Nothing new: no second run.
    assert!(!db.recluster_sessions(uid, false).await.unwrap());
    assert!(db.sessions_overview(uid, "nonsense").await.unwrap().is_none());
    let theirs = db.sessions_overview(other, "all").await.unwrap().unwrap();
    assert_eq!(theirs.sessions, 0);
    assert!(theirs.kinds.is_empty());
}

/// #173: the Statistics additions. The previous period is counted as the
/// current one is (and as the page's cards are); rising and falling need five
/// plays in one period; skips count nowhere; the shortest track leaves out
/// anything under 30 s; a genre knows its artists; and the tracks behind a
/// top artist or album add up to that row's plays.
#[tokio::test]
async fn statistics_compare_trends_genres_and_drill_downs() {
    use crate::db::stats_detail::ArtistTrend;
    let db = testdb().await;
    let uid = db.setup_admin("tester", None, "x").await.unwrap();
    let now = chrono::Utc::now().timestamp();
    let day = 86_400;
    let mut n = 0u64;
    #[allow(clippy::too_many_arguments)]
    async fn put(
        db: &Database,
        uid: i64,
        n: &mut u64,
        title: &str,
        artist: &str,
        ts: i64,
        dur: Option<u64>,
        skipped: bool,
        genres: Option<&str>,
    ) {
        *n += 1;
        let mut p = play(title, artist, ts as u64);
        p.source_id = format!("s-{n}");
        p.album = Some(format!("{artist} Album"));
        p.duration = dur;
        let how = crate::models::ListenDisposition { skipped, ..Default::default() };
        db.save_scrobble(uid, &p, None, None, None, None, None, None, None, how).await.unwrap();
        if let Some(g) = genres {
            sqlx::query("UPDATE scrobbles SET genres = ? WHERE source_id = ?")
                .bind(g)
                .bind(&p.source_id)
                .execute(&db.pool)
                .await
                .unwrap();
        }
    }
    // An hour apart: the same track minutes apart is one listen (dedup).
    let this = |i: i64| now - day - i * 3_600;
    let prev = |i: i64| now - 9 * day - i * 3_600;
    for i in 0..6 {
        let dur = [Some(200), Some(600), Some(20), None, Some(200), Some(45)][i as usize];
        put(
            &db,
            uid,
            &mut n,
            &format!("A{}", i % 3),
            "Alpha",
            this(i),
            dur,
            false,
            Some(r#"["rock"]"#),
        )
        .await;
    }
    put(&db, uid, &mut n, "A0", "Alpha", prev(0), Some(200), false, None).await;
    put(&db, uid, &mut n, "B0", "Bravo", this(10), Some(200), false, None).await;
    for i in 0..3 {
        // Skips: never counted, never the longest.
        put(&db, uid, &mut n, "B9", "Bravo", this(20 + i), Some(900), true, Some(r#"["rock"]"#))
            .await;
    }
    for i in 0..6 {
        put(&db, uid, &mut n, "B0", "Bravo", prev(10 + i), Some(200), false, None).await;
    }
    put(&db, uid, &mut n, "C0", "Charlie", this(30), Some(200), false, None).await;
    put(&db, uid, &mut n, "C0", "Charlie", this(31), Some(200), false, None).await;
    put(&db, uid, &mut n, "C0", "Charlie", prev(30), Some(200), false, None).await;
    for i in 0..5 {
        put(
            &db,
            uid,
            &mut n,
            "D0",
            "Delta",
            this(40 + i),
            Some(200),
            false,
            Some(r#"["rock","pop"]"#),
        )
        .await;
    }

    let since = now - 7 * day;
    let before = since - 7 * day;
    let current = db.window_totals(uid, Some(since), None, &Default::default()).await.unwrap();
    let ranged = db.get_ranged_stats(uid, Some(since), false, &Default::default()).await.unwrap();
    assert_eq!(
        (current.plays, current.artists, current.albums, current.tracks),
        (ranged.totals.plays, ranged.totals.artists, ranged.totals.albums, ranged.totals.tracks),
        "the same population as the page's cards"
    );
    assert_eq!(current.plays, 6 + 1 + 2 + 5);
    let previous =
        db.window_totals(uid, Some(before), Some(since), &Default::default()).await.unwrap();
    assert_eq!((previous.plays, previous.artists), (1 + 6 + 1, 3));

    let (rising, falling) =
        db.artist_trends(uid, before, since, &Default::default()).await.unwrap();
    let t = |name: &str, current, previous, change_pct| ArtistTrend {
        name: name.into(),
        current,
        previous,
        change_pct,
    };
    assert_eq!(rising, [t("Alpha", 6, 1, Some(500)), t("Delta", 5, 0, None)]);
    assert_eq!(falling, [t("Bravo", 1, 6, Some(-83))], "Charlie is under the floor");

    let (longest, shortest) =
        db.track_lengths(uid, Some(since), &Default::default()).await.unwrap();
    assert_eq!(longest.map(|l| (l.title, l.seconds)), Some(("A1".into(), 600)));
    assert_eq!(shortest.map(|l| (l.title, l.seconds)), Some(("A2".into(), 45)), "20 s is left out");

    let genres = db.genre_details(uid, Some(since), 30, &Default::default()).await.unwrap();
    let g: Vec<_> = genres.iter().map(|g| (g.name.as_str(), g.mentions, g.artists)).collect();
    assert_eq!(g, [("rock", 11, 2), ("pop", 5, 1)], "skipped listens carry no mentions");
    let artists = db.genre_artists(uid, "ROCK", Some(since), &Default::default()).await.unwrap();
    let a: Vec<_> = artists.iter().map(|a| (a.name.as_str(), a.plays)).collect();
    assert_eq!(a, [("Alpha", 6), ("Delta", 5)]);

    let top = ranged.top_artists.iter().find(|a| a.name == "Alpha").unwrap().plays;
    let tracks =
        db.artist_period_tracks(uid, "alpha", Some(since), &Default::default()).await.unwrap();
    assert_eq!(tracks.iter().map(|t| t.plays).sum::<i64>(), top);
    assert_eq!(tracks.len(), 3);
    let album = ranged.top_albums.iter().find(|a| a.name == "Bravo Album").unwrap();
    let tracks = db
        .album_period_tracks(uid, &album.name, &album.artist, Some(since), &Default::default())
        .await
        .unwrap();
    assert_eq!(tracks.iter().map(|t| t.plays).sum::<i64>(), album.plays);
    assert_eq!(album.plays, 1, "the skips are not tracks of it");
    let all = db.artist_period_tracks(uid, "Bravo", None, &Default::default()).await.unwrap();
    assert_eq!(all.iter().map(|t| t.plays).sum::<i64>(), 7, "all time: 1 + 6, no skips");
}

/// Same tracks, two chains (#166): only tracks played through both are
/// compared, skips are shown and never counted, a piece of gear follows each
/// listen's variant, and notes are gathered per side.
#[tokio::test]
async fn ab_compares_the_same_tracks_on_two_sides() {
    use crate::db::ab::AbSide;
    let db = testdb().await;
    let uid = db.create_user("ash", None, "pw", "user").await.unwrap();
    let hd = db.upsert_equipment(uid, "HD 650", "headphones", None, None, 0.0, None).await.unwrap();
    let arya = db.upsert_equipment(uid, "Arya", "headphones", None, None, 0.0, None).await.unwrap();
    let iem = db.upsert_equipment(uid, "IEM", "iem", None, None, 0.0, None).await.unwrap();
    let a = chain_with(&db, uid, "A", vec![step_of(ComponentType::Transducer, "HD 650", hd, None)])
        .await;
    let b = chain_with(&db, uid, "B", vec![step_of(ComponentType::Transducer, "Arya", arya, None)])
        .await;
    let swap = db
        .create_variant(
            uid,
            a,
            "IEM",
            &[VariantOverride { position: 0, equipment_id: Some(iem), name: None }],
        )
        .await
        .unwrap();

    let t0 = 1_700_000_000i64;
    let listen = |title: &'static str, ts: i64, chain: i64, variant: Option<i64>, skipped: bool| {
        let db = &db;
        async move {
            let mut p = play(title, "Artist", ts as u64);
            p.duration = Some(240);
            let q = AudioQuality {
                codec: Some("flac".into()),
                bit_depth: Some(24),
                sample_rate: Some(96_000),
                is_lossless: Some(true),
                ..Default::default()
            };
            db.save_scrobble(
                uid,
                &p,
                Some(&q),
                None,
                Some(chain),
                variant,
                None,
                None,
                None,
                ListenDisposition { skipped, ..Default::default() },
            )
            .await
            .unwrap()
        }
    };
    // x on both; y on A only; z skipped on A and played on B (not common).
    listen("x", t0, a, None, false).await;
    listen("x", t0 + 3_600, a, None, false).await;
    listen("y", t0 + 7_200, a, None, false).await;
    listen("z", t0 + 10_800, a, None, true).await;
    listen("x", t0 + 14_400, b, None, false).await;
    listen("x", t0 + 18_000, b, None, true).await;
    listen("z", t0 + 21_600, b, None, false).await;
    // x again on A with the IEM swapped in: the HD 650 was not in the path.
    listen("x", t0 + 25_200, a, Some(swap), false).await;
    let bx_id = db
        .get_all_scrobbles(uid)
        .await
        .unwrap()
        .iter()
        .find(|r| r.timestamp == t0 + 14_400)
        .unwrap()
        .id;
    db.upsert_note(uid, &NoteTarget::Listen(bx_id), "bass tighter on B", "private").await.unwrap();

    let r = db
        .ab_compare(uid, AbSide::Chain(a), AbSide::Chain(b), None, None, None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(r.tracks.len(), 1, "only x was played through both");
    assert_eq!(
        (r.tracks[0].a.len(), r.tracks[0].b.len()),
        (3, 2),
        "a skip on B is listed beside the plays"
    );
    assert!(r.tracks[0].b.iter().any(|l| l.skipped));
    assert_eq!((r.a.listens, r.a.listens_in_common, r.a.skips), (4, 3, 1));
    assert_eq!((r.b.listens, r.b.listens_in_common, r.b.skips), (2, 1, 1));
    assert_eq!((r.b.known, r.b.lossless), (2, 2));
    assert_eq!(r.b.formats[0].label, "FLAC 24/96");
    assert_eq!(r.b_notes.len(), 1);
    assert_eq!(r.b_notes[0].body_md, "bass tighter on B");
    assert!(r.a_notes.is_empty(), "a note is gathered on its own side only");

    // By gear: the HD 650 had A's listens except the one with the IEM in.
    let g = db
        .ab_compare(uid, AbSide::Gear(hd), AbSide::Gear(iem), None, None, None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((g.a.listens, g.b.listens), (3, 1));
    assert_eq!(g.tracks.len(), 1);
    // A span keeps only what fell in it.
    let s = db
        .ab_compare(
            uid,
            AbSide::Chain(a),
            AbSide::Chain(b),
            Some(t0 + 3_600),
            Some(t0 + 20_000),
            None,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!((s.a.listens, s.b.listens), (2, 1));
    // Someone else's chain is no side.
    let other = db.create_user("bo", None, "pw", "user").await.unwrap();
    assert!(db
        .ab_compare(other, AbSide::Chain(a), AbSide::Chain(b), None, None, None)
        .await
        .unwrap()
        .is_none());
}

/// #164: a Spool started in the past takes the host's plays since then, a
/// late joiner is offered them, and undo puts everything back.
#[tokio::test]
async fn a_spool_started_in_the_past_can_be_undone() {
    let db = testdb().await;
    let (me, them, _) = patched_pair(&db).await;
    let now = Database::now_secs();
    listen(&db, them, None, "Before", "Talk Talk", (now - 3600) as u64).await;
    listen(&db, them, None, "Since", "Talk Talk", (now - 1200) as u64).await;

    let spool = db.start_spool_from(them, None, &[me], &[], Some(now - 1800)).await.unwrap();
    let joint: Vec<(String, Option<String>)> = sqlx::query_as(
        "SELECT title, joint_session_id FROM scrobbles WHERE user_id = ? ORDER BY timestamp",
    )
    .bind(them)
    .fetch_all(&db.pool)
    .await
    .unwrap();
    assert_eq!(joint[0].1, None, "a play before the start stays solo");
    assert_eq!(joint[1].1.as_deref(), Some(spool.as_str()), "a play since is in the room");

    assert_eq!(db.set_spool_membership(&spool, me, true).await.unwrap().map(|j| j.1), Some(1));
    let offered: Vec<String> =
        db.spool_captures(me).await.unwrap().into_iter().map(|c| c.title).collect();
    assert_eq!(offered, ["Since"]);

    assert!(!db.undo_spool(&spool, me).await.unwrap(), "the host's only");
    assert!(db.undo_spool(&spool, them).await.unwrap());
    let left: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM scrobbles WHERE joint_session_id IS NOT NULL AND skipped = FALSE",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(left, 0, "every listen is solo again");
    assert!(db.spool_captures(me).await.unwrap().is_empty(), "offers withdrawn");
    // And the host can start again: the running one is gone.
    assert!(db.start_spool(them, None, &[me], &[]).await.is_ok());
}

/// Undo stops at somebody else's history: once a play was kept, refused.
#[tokio::test]
async fn a_spool_somebody_kept_plays_from_cannot_be_undone() {
    let db = testdb().await;
    let (me, them, _) = patched_pair(&db).await;
    let now = Database::now_secs();
    listen(&db, them, None, "Since", "Talk Talk", (now - 600) as u64).await;
    let spool = db.start_spool_from(them, None, &[me], &[], Some(now - 900)).await.unwrap();
    db.set_spool_membership(&spool, me, true).await.unwrap();
    let ids: Vec<i64> = db.spool_captures(me).await.unwrap().into_iter().map(|c| c.id).collect();
    db.settle_captures(me, &ids, true).await.unwrap();
    assert!(matches!(db.undo_spool(&spool, them).await, Err(sqlx::Error::Protocol(_))));
}

/// #162: a listen is filed under its medium and scored by it, and the
/// re-scorer brings an old score in line, follows the owner's analog
/// weights, and keeps the sittings' averages in step.
#[tokio::test]
async fn listens_are_scored_by_medium_and_re_scored_in_the_background() {
    use crate::models::AudioQuality;
    let db = testdb().await;
    let uid = db.create_user("colin", None, "x", "user").await.unwrap();
    let save = |title: &'static str,
                ts: u64,
                source: &'static str,
                client: Option<&'static str>,
                q: Option<AudioQuality>| {
        let db = &db;
        async move {
            let mut p = play(title, "Artist", ts);
            p.source_name = source.into();
            db.save_scrobble(
                uid,
                &p,
                q.as_ref(),
                None,
                None,
                None,
                None,
                client,
                None,
                ListenDisposition::LIVE,
            )
            .await
            .unwrap();
        }
    };
    let mut flac = AudioQuality { codec: Some("flac".into()), ..Default::default() };
    flac.fill_classification();
    save("Flac", 1_760_000_000, "test", None, Some(flac)).await;
    save("Vinyl", 1_760_000_300, "physical", Some("Vinyl"), None).await;
    save("Cd", 1_760_000_600, "physical", Some("CD"), crate::scoring::shelf_quality("cd")).await;

    let rows = || async {
        sqlx::query_as::<_, (String, String, Option<f64>, Option<String>)>(
            "SELECT title, medium, quality_score, format_type FROM scrobbles ORDER BY timestamp",
        )
        .fetch_all(&db.pool)
        .await
        .unwrap()
    };
    let r = rows().await;
    assert_eq!(r[0], ("Flac".into(), "digital".into(), Some(100.0), Some("pcm".into())));
    assert_eq!(r[1], ("Vinyl".into(), "vinyl".into(), None, None), "analog is not scored");
    assert_eq!(r[2], ("Cd".into(), "cd".into(), Some(100.0), Some("pcm".into())), "a known format");

    // A score from the old formula, and a history never scored by this one.
    sqlx::query("UPDATE scrobbles SET quality_score = 80.0 WHERE title = 'Flac'")
        .execute(&db.pool)
        .await
        .unwrap();
    assert_eq!(db.stale_scoring_users().await.unwrap(), vec![uid]);
    assert_eq!(db.rescore_user(uid).await.unwrap(), 1);
    assert_eq!(rows().await[0].2, Some(100.0));
    assert!(db.stale_scoring_users().await.unwrap().is_empty());
    assert_eq!(db.rescore_user(uid).await.unwrap(), 0, "nothing left to change");

    // Counting analog in, at a lower vinyl weight.
    db.merge_preferences(
        uid,
        &serde_json::json!({ "scoring": { "count_analog": true, "vinyl": 0.8 } }),
    )
    .await
    .unwrap();
    db.mark_scoring_stale(uid).await.unwrap();
    assert_eq!(db.stale_scoring_users().await.unwrap(), vec![uid]);
    assert_eq!(db.rescore_user(uid).await.unwrap(), 1);
    assert_eq!(rows().await[1].2, Some(80.0));

    // A new vinyl listen is scored with the owner's weights at once.
    save("Vinyl 2", 1_760_000_900, "physical", Some("Vinyl"), None).await;
    assert_eq!(rows().await[3].2, Some(80.0));
}

/// The Artist Map's pass (#160) over a real history and a real Every Noise
/// store: placement, similar artists, "New to you" that never names someone
/// in the history, and skips that never count.
#[tokio::test]
async fn the_artist_map_pass_places_artists_and_finds_their_neighbours() {
    use crate::everynoise::parse::{Artist as EnArtist, Genre};
    let db = testdb().await;
    let me = db.setup_admin("tester", None, "x").await.unwrap();
    let mut ts = 1_750_000_000u64;
    for (artist, n, genres) in [
        ("Alizée", 3, r#"["french pop","chanson"]"#),
        ("Cœur de pirate", 2, r#"["French Pop","chanson"]"#),
        ("Cannibal Corpse", 2, r#"["death metal"]"#),
    ] {
        for i in 0..n {
            ts += 600;
            db.save_scrobble(
                me,
                &play(&format!("{artist} {i}"), artist, ts),
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                Default::default(),
            )
            .await
            .unwrap();
            sqlx::query("UPDATE scrobbles SET genres = ? WHERE source_id = ?")
                .bind(genres)
                .bind(format!("src-{ts}"))
                .execute(&db.pool)
                .await
                .unwrap();
        }
    }
    // A skip of Alizée: stored, never counted.
    sqlx::query("UPDATE scrobbles SET skipped = TRUE WHERE source_id = ?")
        .bind(format!("src-{}", 1_750_000_000u64 + 600))
        .execute(&db.pool)
        .await
        .unwrap();

    let path = std::env::temp_dir().join(format!("td-en-map-{}.db", std::process::id()));
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{}", path.display(), suffix));
    }
    let store =
        crate::everynoise::store::EveryNoiseStore::open(&format!("sqlite:{}", path.display()), "")
            .await
            .unwrap();
    let g = |slug: &str, name: &str, x: f64, y: f64| Genre {
        name: name.into(),
        slug: slug.into(),
        x,
        y,
        color: "#abcdef".into(),
        font_size: 100.0,
        preview_track_id: None,
        example_title: None,
    };
    store
        .put_genres(&[
            g("frenchpop", "french pop", 400.0, 8800.0),
            g("chanson", "chanson", 420.0, 8900.0),
            g("frenchindiepop", "french indie pop", 405.0, 8760.0),
            g("deathmetal", "death metal", 1300.0, 2000.0),
        ])
        .await
        .unwrap();
    let a = |name: &str| EnArtist {
        name: name.into(),
        spotify_id: None,
        x: 0.0,
        y: 0.0,
        color: "#fff".into(),
        font_size: 100.0,
    };
    store.put_genre_page("frenchpop", &[a("Fishbach"), a("Alizée")], &[]).await.unwrap();
    store.put_genre_page("frenchindiepop", &[a("Fishbach")], &[]).await.unwrap();

    let fp = crate::artist_map::fingerprint(&db, &store, me).await.unwrap();
    let (placed, _) = crate::artist_map::recompute(&db, &store, me, &fp).await.unwrap().unwrap();
    assert_eq!(placed, 3);
    let state = db.artist_map_state(me).await.unwrap().unwrap();
    assert_eq!((state.artists, state.placed, state.fingerprint.as_str()), (3, 3, fp.as_str()));

    let top = db.artist_map_top(me, 10).await.unwrap();
    let alizee = top.iter().find(|n| n.artist_key == "alizée").unwrap();
    assert_eq!(alizee.plays, 2, "the skip doesn't count");

    let links = db.artist_similar_from(me, &["alizée".to_string()]).await.unwrap();
    let yours: Vec<_> = links.iter().filter(|l| l.in_history).collect();
    assert_eq!(yours.len(), 1);
    assert_eq!(yours[0].other_name, "Cœur de pirate");
    let new: Vec<_> = links.iter().filter(|l| !l.in_history).collect();
    assert_eq!(new.len(), 1, "Alizée is in the history, so only Fishbach is new");
    assert_eq!((new[0].other_name.as_str(), new[0].other_key.as_str()), ("Fishbach", "x:fishbach"));
    assert!(db
        .artist_similar_from(me, &["cannibal corpse".to_string()])
        .await
        .unwrap()
        .iter()
        .all(|l| !l.in_history));

    // Again, from the same history: the same map, not a second copy.
    crate::artist_map::recompute(&db, &store, me, &fp).await.unwrap();
    assert_eq!(
        db.artist_similar_from(me, &["alizée".to_string()]).await.unwrap().len(),
        links.len()
    );
}

/// A feed is off until its owner turns it on, and then holds only what they
/// marked public (#188).
#[tokio::test]
async fn a_feed_carries_only_what_its_owner_published() {
    let db = testdb().await;
    let ann = db.create_user("Ann", None, "x", "user").await.unwrap();
    let bob = db.create_user("bob", None, "x", "user").await.unwrap();
    let record = db.upsert_entity("release", "SAW 85-92", "Aphex Twin", None).await.unwrap();
    let artist = db.upsert_entity("artist", "Aphex Twin", "", None).await.unwrap();
    let track = db.upsert_entity("recording", "Xtal", "Aphex Twin", None).await.unwrap();
    for (uid, target, body, seen) in [
        (ann, NoteTarget::Entity(record), "out loud", "public"),
        (ann, NoteTarget::Entity(track), "for friends", "patched"),
        (ann, NoteTarget::Entity(artist), "about them", "public"),
        (ann, NoteTarget::Period("month:2026-11".into()), "secret", "private"),
        (bob, NoteTarget::Entity(record), "somebody else", "public"),
    ] {
        db.upsert_note(uid, &target, body, seen).await.unwrap();
    }
    assert!(db.public_feed_owner("ann").await.unwrap().is_none(), "nothing is on yet");
    db.set_feed_settings(ann, &["reviews", "shelf"], false).await.unwrap();
    let owner = db.public_feed_owner("ann").await.unwrap().unwrap();
    assert_eq!((owner.user_id, owner.streams()), (ann, vec!["reviews", "shelf"]));

    let count = |rows: Vec<crate::db::feeds::FeedNote>| rows.len();
    assert_eq!(count(db.feed_notes(ann, false, false, 30).await.unwrap()), 2);
    assert_eq!(count(db.feed_notes(ann, true, false, 30).await.unwrap()), 4);
    let reviews = db.feed_notes(ann, false, true, 30).await.unwrap();
    assert_eq!(reviews.len(), 1, "a note about an artist is not a review");
    assert_eq!((reviews[0].kind.as_deref(), reviews[0].rating), (Some("release"), None));
    assert_eq!(db.feed_counts(ann).await.unwrap(), [2, 1, 0, 0]);

    // The private address: one at a time, and gone when it is taken away.
    db.set_feed_token(ann, Some("first")).await.unwrap();
    db.set_feed_token(ann, Some("second")).await.unwrap();
    assert!(db.private_feed_owner("first").await.unwrap().is_none());
    assert_eq!(db.private_feed_owner("second").await.unwrap().unwrap().user_id, ann);
    sqlx::query("UPDATE users SET disabled = 1 WHERE id = ?")
        .bind(ann)
        .execute(&db.pool)
        .await
        .unwrap();
    assert!(db.private_feed_owner("second").await.unwrap().is_none());
    assert!(db.public_feed_owner("ann").await.unwrap().is_none());
    db.set_feed_token(ann, None).await.unwrap();
    assert!(db.feed_settings(ann).await.unwrap().token_created_at.is_none());
}

/// #178: a concert is saved whole, a song keeps its listen through an edit,
/// and deleting either side leaves the other standing.
#[tokio::test]
async fn a_concert_keeps_its_listens_through_edits_and_deletes() {
    use super::concerts::{ActDraft, ConcertDraft, SongDraft, Ticket};
    let db = testdb().await;
    let uid = db.setup_admin("tester", None, "x").await.unwrap();
    let other = db.create_user("other", None, "x", "user").await.unwrap();
    let now = Database::now_secs();
    let song = |id, title: &str| SongDraft { id, title: title.into(), ..Default::default() };
    let act = |name: &str, songs| ActDraft {
        name: name.into(),
        role: "headliner".into(),
        starts: None,
        songs,
    };
    let mut draft = ConcertDraft {
        kind: "show".into(),
        date: "2026-03-14".into(),
        tz: "Europe/Berlin".into(),
        starts_at: now - 90_000,
        venue: Some("Capitol".into()),
        plan: "going".into(),
        ticket: Some(Ticket { price_cents: Some(4200), ..Default::default() }),
        acts: vec![act(
            "Ilse Varga",
            vec![song(None, "One"), song(None, "Two"), song(None, "Three")],
        )],
        ..Default::default()
    };
    let (id, lost) = db.save_concert(uid, None, &draft).await.unwrap().unwrap();
    assert!(lost.is_empty());
    let songs = db.concert_songs(uid, Some(id)).await.unwrap();
    assert_eq!(songs.iter().map(|s| s.title.as_str()).collect::<Vec<_>>(), ["One", "Two", "Three"]);

    // Two of them become listens, and one was also played at home.
    let mut home = play("One", "Ilse Varga", (now - 200_000) as u64);
    home.album = Some("Record".into());
    db.save_scrobble(uid, &home, None, None, None, None, None, None, None, Default::default())
        .await
        .unwrap();
    for (n, s) in songs.iter().take(2).enumerate() {
        let mut p = play(&s.title, "Ilse Varga", (now - 80_000 + 300 * n as i64) as u64);
        p.source_name = super::concerts::SOURCE.into();
        p.source_id = format!("concert-{id}-{}", s.id);
        assert!(db
            .save_scrobble(uid, &p, None, None, None, None, None, None, None, Default::default())
            .await
            .unwrap());
        let listen = db.existing_id(uid, &p.source_id, &p.source_name).await.unwrap().unwrap();
        db.link_concert_song(id, s.id, listen).await.unwrap();
    }
    let live = HistoryFilter { medium: Some("live".into()), ..Default::default() };
    let rest = HistoryFilter { without_medium: Some("live".into()), ..Default::default() };
    let page = db.history_page(uid, &live, 50, 0).await.unwrap();
    assert_eq!((page.len(), page[0].medium.as_str()), (2, "live"));
    assert!(page.iter().all(|s| s.quality_score.is_none() && s.chain_id.is_none()));
    assert_eq!(db.history_page(uid, &rest, 50, 0).await.unwrap().len(), 1);
    let ids: Vec<i64> = page.iter().map(|s| s.id).collect();
    assert_eq!(db.concerts_of(uid, &ids).await.unwrap().len(), 2);
    assert!(db.concerts_of(other, &ids).await.unwrap().is_empty());
    // What was only heard there is not in the library.
    let own = db.own_songs(uid, "ilse varga").await.unwrap();
    assert_eq!(own.iter().map(|s| s.title.as_str()).collect::<Vec<_>>(), ["One"]);
    assert_eq!(db.plays_around(uid, "Ilse Varga", 0, now).await.unwrap().len(), 1);

    // Reordered, one renamed, "Two" taken out, one added; a made-up id is new.
    draft.acts[0].songs = vec![
        song(Some(songs[2].id), "Three"),
        song(Some(songs[0].id), "One (acoustic)"),
        song(Some(999_999), "Four"),
    ];
    assert!(db.save_concert(other, Some(id), &draft).await.unwrap().is_none(), "not theirs");
    let (_, lost) = db.save_concert(uid, Some(id), &draft).await.unwrap().unwrap();
    // Newest first, so "Two" is the page's first.
    assert_eq!(lost, [ids[0]]);
    let after = db.concert_songs(uid, Some(id)).await.unwrap();
    let titles: Vec<_> = after.iter().map(|s| s.title.as_str()).collect();
    assert_eq!(titles, ["Three", "One (acoustic)", "Four"]);
    assert_eq!(after[1].id, songs[0].id);
    let kept = after[1].scrobble_id.expect("still tied to its listen");

    // Deleting the listen empties the link; deleting the concert, nothing.
    db.delete_scrobble(uid, kept).await.unwrap();
    assert_eq!(db.concert_songs(uid, Some(id)).await.unwrap()[1].scrobble_id, None);
    assert!(db.delete_concert(other, id).await.unwrap().is_none());
    let (listens, file) = db.delete_concert(uid, id).await.unwrap().unwrap();
    assert_eq!((listens.len(), file), (0, None));
    assert_eq!(db.history_page(uid, &live, 50, 0).await.unwrap().len(), 1);
    assert!(db.concerts(uid).await.unwrap().is_empty());

    // And an account with concerts can be deleted.
    let (mine, _) = db.save_concert(other, None, &draft).await.unwrap().unwrap();
    assert!(db.concert(other, mine).await.unwrap().is_some());
    assert!(db.delete_user(other).await.unwrap());
}

/// Custom scoring from preview to removal (#181); the same check runs on
/// Postgres in `pg_live`.
#[tokio::test]
async fn a_members_script_scores_their_history() {
    super::scripts::check(testdb().await).await;
}

/// Names with a capital outside ASCII are found, whichever case they are asked
/// for in the way they are stored (#195). SQLite's `LOWER` leaves "Á" alone and
/// Rust's `to_lowercase` does not, so a query folding one side with each found
/// nothing, wrote to nothing, and said nothing.
/// #206: a person's name for a machine outlives what the player calls itself,
/// and only its owner can set it.
#[tokio::test]
async fn a_machine_keeps_the_name_its_owner_gave_it() {
    let db = testdb().await;
    let uid = db.setup_admin("tester", None, "x").await.unwrap();
    let id = db.upsert_device(uid, "m-1", Some("Chrome"), Some("Web"), None).await.unwrap();
    assert!(db.set_device_custom_name(uid, id, Some("Kitchen laptop")).await.unwrap());
    assert!(!db.set_device_custom_name(uid + 1, id, Some("Theirs")).await.unwrap());
    db.upsert_device(uid, "m-1", Some("Firefox"), Some("Web"), None).await.unwrap();
    let d = &db.get_devices(uid).await.unwrap()[0];
    assert_eq!(d.custom_name.as_deref(), Some("Kitchen laptop"));
    assert_eq!(d.name.as_deref(), Some("Firefox"));
    assert!(db.set_device_custom_name(uid, id, None).await.unwrap());
    assert_eq!(db.get_devices(uid).await.unwrap()[0].custom_name, None);
}

#[tokio::test]
async fn a_name_with_an_accented_capital_is_found_like_any_other() {
    let db = testdb().await;
    let me = db.setup_admin("tester", None, "x").await.unwrap();
    let (artist, album, title) = ("Édith Ólafs", "Ágætis Lög", "Öll Birtan");
    for ts in [1_000u64, 2_000] {
        let mut p = play(title, artist, ts);
        p.album = Some(album.into());
        db.save_scrobble(
            me,
            &p,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            ListenDisposition { imported: true, skipped: false, skip_unknown: false, short: false },
        )
        .await
        .unwrap();
    }

    assert_eq!(db.album_summary(me, artist, album).await.unwrap().map(|a| a.plays), Some(2));
    assert_eq!(db.album_tracks(me, artist, album).await.unwrap().len(), 1);
    assert_eq!(db.track_by_name(me, title, artist).await.unwrap().unwrap().0, title);
    assert_eq!(db.already_heard(me, "album", artist, Some(album)).await.unwrap(), 2);
    assert_eq!(db.set_track_language(artist, title, "is", "script").await.unwrap(), 2);

    // The Crate's own unique index folds as SQL does, so a second tip that
    // missed the first was an error rather than an update.
    let tip = NewRecommendation {
        kind: "album".into(),
        artist: artist.into(),
        name: Some(album.into()),
        mbid: None,
        reason: None,
        because: Some("you play the rest of theirs".into()),
    };
    let (first, new) = db.add_recommendation(me, &tip, "manual", None).await.unwrap();
    assert!(new);
    assert_eq!(db.add_recommendation(me, &tip, "manual", None).await.unwrap(), (first, false));

    // And the write that never landed: one lookup settles both listens, and
    // the track leaves the queue.
    assert_eq!(db.tracks_needing_recording_mbid(10, 0).await.unwrap().len(), 1);
    assert!(db.tracks_needing_recording_mbid(10, 1).await.unwrap().is_empty());
    let mut found = play(title, artist, 0);
    found.mbid_recording = Some("rec".into());
    assert_eq!(db.set_recording_mbid_for_track(title, artist, &found).await.unwrap(), 2);
    assert!(db.tracks_needing_recording_mbid(10, 0).await.unwrap().is_empty());
}

/// #205: repeats look back past the window, skips count nowhere, and an
/// album's or artist's plays fold case.
#[tokio::test]
async fn repeats_look_back_past_the_window() {
    let db = testdb().await;
    let uid = db.setup_admin("tester", None, "x").await.unwrap();
    super::stats_detail::repeats_and_plays_case(&db, uid).await;
}

/// #207: rules change what is recorded and forwarded, keep what was sent, and
/// neither lose nor double a listen.
#[tokio::test]
async fn preprocessing_rules_on_every_way_in() {
    let db = testdb().await;
    let uid = db.setup_admin("tester", None, "x").await.unwrap();
    super::preprocess::rules_case(&db, uid).await;
}

#[tokio::test]
async fn a_release_is_asked_about_once_and_the_most_played_first() {
    let db = testdb().await;
    let uid = db.setup_admin("tester", None, "x").await.unwrap();
    let on = |ts: u64, title: &str, release: Option<&str>| Play {
        mbid_release: release.map(Into::into),
        album: Some("Kid A".into()),
        ..play(title, "Radiohead", ts)
    };
    for (i, release) in [Some("a"), Some("b"), Some("b"), None].into_iter().enumerate() {
        save_live(&db, uid, &on(1_700_000_000 + i as u64 * 1000, &format!("t{i}"), release)).await;
    }
    assert_eq!(db.releases_to_ask(10).await.unwrap(), ["b", "a"]);
    let issue = crate::musicbrainz::ReleaseIssue {
        title: "Kid A".into(),
        group_mbid: Some("g".into()),
        released: Some("2000-10-02".into()),
        tracks: Some(10),
        labels: vec![("l1".into(), "Parlophone".into()), ("l2".into(), "Capitol".into())],
    };
    db.store_release_issue("b", &issue).await.unwrap();
    // No answer is an answer.
    db.store_release_issue("a", &Default::default()).await.unwrap();
    assert!(db.releases_to_ask(10).await.unwrap().is_empty());
    let known = db.release_issues().await.unwrap();
    assert_eq!(known["b"], issue);
    assert_eq!(known["a"], Default::default());
}
