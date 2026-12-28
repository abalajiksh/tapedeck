use super::*;

/// Three empty files in a folder of their own.
fn place(name: &str) -> (PathBuf, Place) {
    let dir = std::env::temp_dir().join(format!("td-transfer-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let at = |f: &str| dir.join(f);
    let place = Place {
        url: format!("sqlite:{}", at("scrobbles.db").display()),
        cache: at("tapedeck.db"),
        genres: at("everynoise.db"),
    };
    (dir, place)
}

fn key() -> Arc<SecretBox> {
    Arc::new(SecretBox::test_key())
}

/// `tables.txt` is this build's schema: every table, every column, and an
/// order that never puts a row before the one it refers to.
#[cfg(not(feature = "postgres"))]
#[tokio::test]
async fn tables_txt_is_the_schema() {
    let (dir, place) = place("schema");
    // The schema itself, without the emptying that needs the list to be right.
    let cache = super::super::open_aux_pool(
        &format!("sqlite:{}?mode=rwc", place.cache.display()),
        &place.url,
        1,
    )
    .await
    .unwrap();
    crate::musicbrainz::create_cache_tables(&cache).await.unwrap();
    crate::lyrics::LyricsClient::new(cache.clone(), crate::lyrics::HOME).await.unwrap();
    let genres = crate::everynoise::store::EveryNoiseStore::open(
        &format!("sqlite:{}?mode=rwc", place.genres.display()),
        &place.url,
    )
    .await
    .unwrap()
    .pool();
    let db = Database::new(&place.url, key()).await.unwrap();

    let mut out = String::from(
        "# Every table of an instance, each after the ones it refers to, for\n\
         # migrate-db and archive (src/db/transfer.rs). Generated:\n\
         #   TAPEDECK_BLESS_TABLES=1 cargo test tables_txt\n",
    );
    for (store, pool) in [("main", &db.pool), ("cache", &cache), ("genres", &genres)] {
        let names: Vec<(String,)> = sqlx::query_as(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite\\_%'
                ESCAPE '\\' ORDER BY name",
        )
        .fetch_all(pool)
        .await
        .unwrap();
        let mut needs: std::collections::BTreeMap<String, BTreeSet<String>> =
            std::collections::BTreeMap::new();
        for (n,) in &names {
            let refs: Vec<(String,)> =
                sqlx::query_as("SELECT DISTINCT \"table\" FROM pragma_foreign_key_list(?)")
                    .bind(n)
                    .fetch_all(pool)
                    .await
                    .unwrap();
            let mut refs: BTreeSet<String> = refs.into_iter().map(|(r,)| r).collect();
            assert!(!refs.contains(n), "{n} refers to itself; the copier has no order for that");
            if TRIGGER_FED.contains(&n.as_str()) {
                refs.insert("scrobbles".into());
            }
            needs.insert(n.clone(), refs);
        }
        let mut done: BTreeSet<String> = BTreeSet::new();
        while done.len() < names.len() {
            let next = needs
                .iter()
                .find(|(n, r)| !done.contains(*n) && r.is_subset(&done))
                .map(|(n, _)| n.clone())
                .expect("tables that refer to each other in a circle");
            out.push_str(&format!("\n{store} {next}\n"));
            let columns: Vec<(String, String)> =
                sqlx::query_as("SELECT name, type FROM pragma_table_info(?) ORDER BY name")
                    .bind(&next)
                    .fetch_all(pool)
                    .await
                    .unwrap();
            for (c, ty) in columns {
                let kind = match ty.to_uppercase().as_str() {
                    "INTEGER" | "BIGINT" => "int",
                    "REAL" => "real",
                    "BOOLEAN" => "bool",
                    "TEXT" | "JSON" => "text",
                    other => panic!("{next}.{c} is {other}: give it a Kind in transfer.rs"),
                };
                out.push_str(&format!("  {c} {kind}\n"));
            }
            done.insert(next);
        }
    }
    let _ = std::fs::remove_dir_all(dir);
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/db/tables.txt");
    if std::env::var("TAPEDECK_BLESS_TABLES").is_ok() {
        std::fs::write(&path, out).unwrap();
        return;
    }
    assert!(
        std::fs::read_to_string(&path).unwrap() == out,
        "src/db/tables.txt is not the schema any more: a table or column was added or changed. \
         Run `TAPEDECK_BLESS_TABLES=1 cargo test tables_txt`, or migrate-db and archives would \
         leave it out"
    );
}

/// Enough of a life to cross every kind of column and several batches.
#[cfg(not(feature = "postgres"))]
async fn lived_in(place: &Place) -> Database {
    Target::open(place, key(), 10).await.unwrap().commit().await.unwrap();
    let db = Database::new(&place.url, key()).await.unwrap();
    let uid = db.create_user("ada", Some("Ada"), "a-hash", "admin").await.unwrap();
    for i in 0..137 {
        sqlx::query(
            "INSERT INTO scrobbles (user_id, title, artist, timestamp, source_id, source_name,
                                    skipped, is_lossless, sample_rate)
             VALUES (?, ?, 'Björk', ?, ?, 'test', ?, ?, 44100)",
        )
        .bind(uid)
        .bind(format!("Jóga {i} \u{1F3B5}\n\"'"))
        .bind(1_700_000_000_i64 + i * 300)
        .bind(format!("s{i}"))
        .bind(i % 9 == 0)
        .bind((i % 3 != 0).then_some(i % 2 == 0))
        .execute(&db.pool)
        .await
        .unwrap();
    }
    // The newest listen gone: its id must not come back.
    sqlx::query("DELETE FROM scrobbles WHERE source_id = 's136'").execute(&db.pool).await.unwrap();
    db
}

#[cfg(not(feature = "postgres"))]
#[tokio::test]
async fn an_instance_moves_whole_and_goes_on_from_there() {
    let (a, from) = place("from");
    let (b, to) = place("to");
    let old = lived_in(&from).await;
    let o = Options { batch: 50, ..Default::default() };

    let (dry, _) =
        migrate(&from, &to, key(), &Options { dry_run: true, ..o.clone() }).await.unwrap();
    assert!(!b.join("scrobbles.db").exists(), "a dry run made a database");
    let (moved, _) = migrate(&from, &to, key(), &o).await.unwrap();
    assert_eq!(dry, moved, "the dry run counted something else");
    let rows = |t: &str| moved.iter().find(|m| m.table == t).unwrap().rows;
    assert_eq!((rows("users"), rows("scrobbles")), (1, 136));

    let new = Database::new(&to.url, key()).await.unwrap();
    let dirty = "SELECT user_id, hour, seq FROM session_dirty ORDER BY hour";
    let marks = |p: Pool<Db>| async move {
        sqlx::query_as::<_, (i64, i64, i64)>(dirty).fetch_all(&p).await.unwrap()
    };
    assert_eq!(marks(old.pool.clone()).await, marks(new.pool.clone()).await);
    let next: i64 = sqlx::query_scalar(
        "INSERT INTO scrobbles (user_id, title, artist, timestamp, source_id, source_name)
         VALUES (1, 'next', 'x', 1800000000, 'n', 'test') RETURNING id",
    )
    .fetch_one(&new.pool)
    .await
    .unwrap();
    assert_eq!(next, 138, "137 was used once already");

    let again = migrate(&from, &to, key(), &o).await.unwrap_err();
    assert!(again.contains("already holds data"), "{again}");
    let force = Options { force_empty: true, ..o.clone() };
    assert_eq!(migrate(&from, &to, key(), &force).await.unwrap().0, moved, "137 was left there");

    // Another version's database is refused by name, and so is one that would
    // leave something behind.
    let (c, spare) = place("spare");
    // One connection: another one's cached schema would miss the change.
    let mut conn = old.pool.acquire().await.unwrap();
    sqlx::query("ALTER TABLE rooms ADD COLUMN from_the_future TEXT")
        .execute(&mut *conn)
        .await
        .unwrap();
    let e = migrate(&from, &spare, key(), &o).await.unwrap_err();
    assert!(e.contains("rooms.from_the_future"), "{e}");
    // A whole table it doesn't know is only in the way when it holds something.
    for sql in [
        "ALTER TABLE rooms DROP COLUMN from_the_future",
        "CREATE TABLE user_sources_new (id INTEGER, url TEXT)",
    ] {
        sqlx::query(sql).execute(&mut *conn).await.unwrap();
    }
    let dry = Options { dry_run: true, ..o.clone() };
    assert_eq!(migrate(&from, &spare, key(), &dry).await.unwrap().0, moved);
    sqlx::query("INSERT INTO user_sources_new VALUES (1, 'x')").execute(&mut *conn).await.unwrap();
    let e = migrate(&from, &spare, key(), &o).await.unwrap_err();
    assert!(e.contains("user_sources_new.id, user_sources_new.url"), "{e}");
    for sql in ["DROP TABLE user_sources_new", "ALTER TABLE rooms DROP COLUMN created_at"] {
        sqlx::query(sql).execute(&mut *conn).await.unwrap();
    }
    let e = migrate(&from, &spare, key(), &o).await.unwrap_err();
    assert!(e.contains("another version") && e.contains("rooms.created_at"), "{e}");
    assert!(!c.join("scrobbles.db").exists());
    for d in [a, b, c] {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// Only the upgrade markers come with a new database. A table seeded with
/// anything else would make every target look used.
#[cfg(not(feature = "postgres"))]
#[tokio::test]
async fn a_fresh_target_is_not_in_use() {
    let (dir, p) = place("fresh");
    assert!(in_use(&p).await.unwrap().is_empty(), "nothing is there at all");
    Database::new(&p.url, key()).await.unwrap();
    assert!(in_use(&p).await.unwrap().is_empty());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn the_other_builds_database_is_refused_by_name() {
    let (config, other) = (
        crate::Config::in_dir(Path::new("/nowhere")),
        match super::super::dialect::ACTIVE {
            Dialect::Sqlite => "postgres://me:hunter2@db.invalid/tapedeck",
            Dialect::Postgres => "sqlite:/nowhere/scrobbles.db",
        },
    );
    let place = Place::at(other, &config);
    let rt = tokio::runtime::Runtime::new().unwrap();
    let e = rt.block_on(Target::open(&place, key(), 1)).err().unwrap();
    assert!(e.contains("the one you are moving to does the moving"), "{e}");
    assert!(!e.contains("hunter2"), "{e}");
}

/// The digest is of the rows, not of the order they came in.
#[test]
fn a_sum_ignores_order_and_nothing_else() {
    let sum = |rows: &[Cells]| {
        let mut s = Sum::default();
        rows.iter().for_each(|r| s.add(r));
        s
    };
    let (a, b) = (vec![Cell::Int(1), Cell::Null], vec![Cell::Int(2), Cell::Text(String::new())]);
    assert_eq!(sum(&[a.clone(), b.clone()]), sum(&[b.clone(), a.clone()]));
    assert_ne!(sum(std::slice::from_ref(&a)), sum(&[a.clone(), a.clone()]));
    let swapped = [vec![Cell::Int(1), Cell::Text(String::new())], vec![Cell::Int(2), Cell::Null]];
    assert_ne!(sum(&[a, b]), sum(&swapped));
}

#[test]
fn the_side_files_are_the_configured_ones_or_the_ones_beside_the_database() {
    let config = crate::Config::in_dir(Path::new("/srv/td"));
    let own = Place::configured(&config);
    assert_eq!(own.cache, Path::new("/srv/td/tapedeck.db"));
    assert_eq!(own.genres, Path::new("/srv/td/everynoise.db"));
    let other = Place::at("sqlite:///data/scrobbles.db?mode=rwc", &config);
    assert_eq!(other.file(Store::Main), Path::new("/data/scrobbles.db"));
    assert_eq!(other.cache, Path::new("/data/tapedeck.db"));
    assert_eq!(other.genres, Path::new("/data/everynoise.db"));
    assert_eq!(Place::at("scrobbles.db", &config).cache, Path::new("tapedeck.db"));
}
