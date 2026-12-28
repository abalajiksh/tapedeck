//! Live checks against a real Postgres server.
//!
//! Opt-in and `#[ignore]`d, the way `tidal_live_search` is: they need a server
//! nobody else has, and a suite that silently skips them is worse than one that
//! says why it did not run.
//!
//! ```text
//! TAPEDECK_TEST_POSTGRES_URL=postgres://user:pass@host/db \
//!   cargo test --features postgres --lib -- --ignored pg_live
//! ```
//!
//! Each run drops and recreates a **schema** of its own and works only inside
//! it, so a run starts from a genuinely fresh shape and `public` is never
//! touched — the account needs `CREATE` on the database and nothing more, no
//! `CREATEDB` and no superuser. That is also the isolation a CI job would want,
//! since a schema is cheap where a database needs privileges somebody has to
//! grant.
//!
//! This is the only thing that can answer whether the DDL translation works.
//! Everything else about it is a claim from reading a specification.

#[cfg(test)]
mod tests {
    use crate::crypto::SecretBox;
    use crate::db::Database;
    use sqlx::{postgres::PgPoolOptions, Row};
    use std::sync::Arc;

    /// Schemas are named per test — `cargo test` runs them in parallel, and two
    /// tests dropping and recreating one schema race each other.
    const SCHEMA_PREFIX: &str = "tapedeck_pg_check";

    fn base_url() -> String {
        std::env::var("TAPEDECK_TEST_POSTGRES_URL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .expect("set TAPEDECK_TEST_POSTGRES_URL, e.g. postgres://user:pass@host/db")
    }

    /// Kept for the probe below, which asks what the account may do.
    fn admin_url() -> String {
        base_url()
    }

    /// The same database, with `search_path` pinned to the scratch schema — so
    /// every `CREATE TABLE` lands there and nothing reaches `public`.
    fn scoped_url(base: &str, schema: &str) -> String {
        let sep = if base.contains('?') { '&' } else { '?' };
        format!("{base}{sep}options=-c%20search_path%3D{schema}")
    }

    /// Drop and recreate the scratch schema, returning a URL scoped to it.
    async fn fresh(name: &str) -> String {
        let schema = format!("{SCHEMA_PREFIX}_{name}");
        let base = base_url();
        let pool = PgPoolOptions::new()
            .max_connections(1)
            .connect(&base)
            .await
            .unwrap_or_else(|e| panic!("connect: {}", crate::logging::error_chain(&e)));
        for sql in
            [format!("DROP SCHEMA IF EXISTS {schema} CASCADE"), format!("CREATE SCHEMA {schema}")]
        {
            sqlx::query(&sql)
                .execute(&pool)
                .await
                .unwrap_or_else(|e| panic!("{sql}: {}", crate::logging::error_chain(&e)));
        }
        pool.close().await;
        scoped_url(&base, &schema)
    }

    /// #152: the backup endpoint's Postgres path. `pg_dump` must be on PATH
    /// (brew's postgresql@16 keeps it in its own bin); the archive is a real
    /// custom-format dump, which starts with the bytes `PGDMP`.
    #[tokio::test]
    #[ignore = "needs TAPEDECK_TEST_POSTGRES_URL, a reachable server and pg_dump on PATH"]
    async fn the_backup_is_a_pg_dump_archive() {
        let url = fresh("backup").await;
        let db = Database::new(&url, Arc::new(SecretBox::test_key()))
            .await
            .unwrap_or_else(|e| panic!("Database::new: {}", crate::logging::error_chain(&e)));
        let path =
            std::env::temp_dir().join(format!("tapedeck-pg-backup-{}.dump", std::process::id()));
        db.backup_to(path.to_str().unwrap()).await.unwrap_or_else(|e| panic!("backup_to: {e}"));
        let bytes = std::fs::read(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert!(
            bytes.starts_with(b"PGDMP"),
            "not a custom-format archive: {:?}",
            &bytes[..bytes.len().min(16)]
        );
    }

    /// The schema existing is not the application working. This is the first
    /// thing that actually reads and writes.
    ///
    /// **Expected to fail today, and it is kept because of what it fails on.**
    /// `dialect::rewrite` — the placeholder rewriter — has no call sites: every
    /// one of the ~848 query sites still hands `sqlx::query` raw SQL with `?`
    /// binds, which Postgres answers with `syntax error at or near ","`. Wiring
    /// it is the next piece, and this is the marker for where the work stops.
    #[tokio::test]
    #[ignore = "needs TAPEDECK_TEST_POSTGRES_URL and a reachable server"]
    async fn a_listen_survives_a_round_trip_through_postgres() {
        let url = fresh("roundtrip").await;
        let db = Database::new(&url, Arc::new(SecretBox::test_key()))
            .await
            .unwrap_or_else(|e| panic!("Database::new: {}", crate::logging::error_chain(&e)));

        let uid = db
            .setup_admin("tester", None, "not-a-real-hash")
            .await
            .unwrap_or_else(|e| panic!("setup_admin: {}", crate::logging::error_chain(&e)));

        let play = crate::models::Play::new(
            "Xtal".into(),
            "Aphex Twin".into(),
            1_700_000_000,
            "pg-1".into(),
            "test".into(),
        );
        db.save_scrobble(uid, &play, None, None, None, None, None, None, None, Default::default())
            .await
            .unwrap_or_else(|e| panic!("save_scrobble: {}", crate::logging::error_chain(&e)));

        // The same listen twice must not become two.
        let _ = db
            .save_scrobble(uid, &play, None, None, None, None, None, None, None, Default::default())
            .await;

        // Read it back through the pool rather than through a listing helper,
        // so this test stays about the round trip and not about one signature.
        let (n, title): (i64, String) =
            sqlx::query_as("SELECT COUNT(*), MAX(title) FROM scrobbles WHERE user_id = $1")
                .bind(uid)
                .fetch_one(&db.pool)
                .await
                .unwrap_or_else(|e| panic!("read back: {}", crate::logging::error_chain(&e)));
        assert_eq!(n, 1, "the same listen twice became {n} rows — dedup is not holding");
        assert_eq!(title, "Xtal");

        let stats = db
            .get_dashboard_stats(uid, chrono_tz::Tz::UTC, 1)
            .await
            .unwrap_or_else(|e| panic!("get_dashboard_stats: {}", crate::logging::error_chain(&e)));
        println!("dashboard: {}", serde_json::to_value(&stats).unwrap());
    }

    fn die<T>(what: &str) -> impl FnOnce(sqlx::Error) -> T + '_ {
        move |e| panic!("{what}: {}", crate::logging::error_chain(&e))
    }

    /// A row written straight to its table, returning its id — for fixtures
    /// whose own writer would drag in more than the check is about.
    /// (`create_chain` / `create_variant` work on Postgres since v0.132.0,
    /// when the JSON columns became TEXT; `duration_sums_decode_on_postgres`
    /// goes through them.)
    async fn insert_returning_id(db: &Database, sql: &str) -> i64 {
        sqlx::query_scalar(sql).fetch_one(&db.pool).await.unwrap_or_else(die(sql))
    }

    async fn insert_chain(db: &Database, user_id: i64, name: &str) -> i64 {
        insert_returning_id(
            db,
            &format!(
                "INSERT INTO signal_chains (user_id, name, created_at)
                 VALUES ({user_id}, '{name}', 0) RETURNING id"
            ),
        )
        .await
    }

    /// Postgres reports a taken name as `duplicate key value violates unique
    /// constraint`, which the old `contains("UNIQUE")` never matched, so even
    /// creating a chain twice was a 500 there (#115).
    #[tokio::test]
    #[ignore = "needs TAPEDECK_TEST_POSTGRES_URL and a reachable server"]
    async fn a_taken_name_is_a_unique_violation_on_postgres() {
        let url = fresh("taken_name").await;
        let db = Database::new(&url, Arc::new(SecretBox::test_key()))
            .await
            .unwrap_or_else(die("Database::new"));
        let uid = db
            .setup_admin("tester", None, "not-a-real-hash")
            .await
            .unwrap_or_else(die("setup_admin"));
        let desk = insert_chain(&db, uid, "Desk").await;
        insert_chain(&db, uid, "Sofa").await;
        let e = db.update_chain(uid, desk, "Sofa", None, &[], "focused", None).await.unwrap_err();
        assert!(crate::db::is_unique_violation(&e), "{}", crate::logging::error_chain(&e));

        let hd650 = db
            .upsert_equipment(uid, "HD 650", "headphones", None, None, 0.0, None)
            .await
            .unwrap_or_else(die("upsert_equipment"));
        db.upsert_equipment(uid, "SL-1200", "turntable", None, None, 0.0, None)
            .await
            .unwrap_or_else(die("upsert_equipment"));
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
        assert!(crate::db::is_unique_violation(&e), "{}", crate::logging::error_chain(&e));

        // The lifecycle dates (#165): `CASE WHEN ?` takes a bound bool, and
        // a stated date with a gone status is kept while a loan date is not.
        let dates = crate::db::gear::GearDates {
            left_at: Some(Some(1_762_000_000)),
            due_back: Some(Some(1_800_000_000)),
        };
        db.update_equipment(
            uid,
            hd650,
            "HD 650",
            "headphones",
            None,
            None,
            None,
            None,
            Some("sold"),
            dates,
        )
        .await
        .unwrap_or_else(die("update_equipment with dates"));
        let row = db
            .get_equipment(uid)
            .await
            .unwrap_or_else(die("get_equipment"))
            .into_iter()
            .find(|g| g.id == hd650)
            .unwrap();
        assert_eq!((row.left_at, row.due_back), (Some(1_762_000_000), None));
    }

    /// What `main` does before it serves anything, against a database nobody
    /// has opened before.
    ///
    /// v0.126.7 and v0.128.0 both died here: `migrate_global_plex` seeds the
    /// legacy Plex row with a Rust `bool` bound into `plex_settings.enabled`,
    /// which is `INTEGER` in the schema and therefore `BIGINT` on Postgres, and
    /// Postgres refuses the bind outright. Reading it back as a `bool` failed
    /// the same way. No suite noticed because none of them start the binary.
    #[tokio::test]
    #[ignore = "needs TAPEDECK_TEST_POSTGRES_URL and a reachable server"]
    async fn the_startup_path_runs_on_a_fresh_postgres_database() {
        let url = fresh("startup").await;
        let db = Database::new(&url, Arc::new(SecretBox::test_key()))
            .await
            .unwrap_or_else(die("Database::new"));

        // A config with Plex switched off: the shape every install without the
        // legacy `[sources.plex]` block has.
        let plex = crate::config::PlexConfig {
            enabled: false,
            url: String::new(),
            token: String::new(),
            users_allow: vec![],
            users_block: vec![],
            devices_allow: vec![],
            devices_block: vec![],
            libraries_allow: vec![],
            libraries_block: vec![],
        };
        crate::db::migrations::migrate_global_plex(&db, &plex)
            .await
            .unwrap_or_else(|e| panic!("migrate_global_plex: {e}"));
        // And a second start, which reads the row the first one wrote.
        crate::db::migrations::migrate_global_plex(&db, &plex)
            .await
            .unwrap_or_else(|e| panic!("migrate_global_plex, second start: {e}"));

        let seeded = db.get_plex_settings().await.unwrap_or_else(die("get_plex_settings"));
        let seeded = seeded.expect("the first start seeds the legacy row");
        assert!(!seeded.enabled);

        // Both values of the flag, not only the one a fresh install writes.
        let on = crate::db::PlexSettings {
            enabled: true,
            url: "http://plex.test:32400".into(),
            ..seeded
        };
        db.save_plex_settings(&on).await.unwrap_or_else(die("save_plex_settings"));
        let back = db.get_plex_settings().await.unwrap_or_else(die("get_plex_settings")).unwrap();
        assert!(back.enabled, "saved on, read back off");
        assert_eq!(back.url, "http://plex.test:32400");
    }

    /// Every on/off flag the schema keeps as `INTEGER`, written and read back
    /// through the functions that own it.
    ///
    /// Each one is the bug the startup test found, in a place startup does not
    /// reach: SQLite takes a `bool` into an `INTEGER` column and hands one back
    /// without a murmur, Postgres does neither. Plus `signal_chains.shared`,
    /// the reverse case — a real `BOOLEAN` compared with `= 1`, which Postgres
    /// has no operator for.
    #[tokio::test]
    #[ignore = "needs TAPEDECK_TEST_POSTGRES_URL and a reachable server"]
    async fn every_on_off_flag_round_trips_through_postgres() {
        use crate::db::IncomingRating;

        let url = fresh("flags").await;
        let db = Database::new(&url, Arc::new(SecretBox::test_key()))
            .await
            .unwrap_or_else(die("Database::new"));
        let me = db
            .setup_admin("tester", None, "not-a-real-hash")
            .await
            .unwrap_or_else(die("setup_admin"));
        let bob = db
            .create_user("bob", None, "not-a-real-hash", "user")
            .await
            .unwrap_or_else(die("create_user"));

        // users.disabled
        db.set_user_disabled(bob, true).await.unwrap_or_else(die("set_user_disabled"));
        let (role, disabled) = db
            .get_user_role_disabled(bob)
            .await
            .unwrap_or_else(die("get_user_role_disabled"))
            .unwrap();
        assert_eq!((role.as_str(), disabled), ("user", true));
        let listed = db.list_users().await.unwrap_or_else(die("list_users"));
        assert!(listed.iter().any(|u| u.id == bob && u.disabled));
        assert!(listed.iter().any(|u| u.id == me && !u.disabled));
        let profile = db.get_profile(bob).await.unwrap_or_else(die("get_profile")).unwrap();
        assert!(profile.disabled);
        db.set_user_disabled(bob, false).await.unwrap_or_else(die("set_user_disabled"));
        assert!(!db.get_user_role_disabled(bob).await.unwrap().unwrap().1);

        // users.disabled through an MCP token, and mcp_audit.ok
        let cred = db
            .create_mcp_connection(me, "pg check", "read", None, None)
            .await
            .unwrap_or_else(die("create_mcp_connection"));
        assert!(
            db.validate_mcp_token(&cred.token)
                .await
                .unwrap_or_else(die("validate_mcp_token"))
                .is_some(),
            "a live token on an enabled account validates"
        );
        db.log_mcp_call(
            Some(cred.id),
            me,
            "tools/call",
            Some("now_playing"),
            None,
            true,
            Some(1),
            3,
        )
        .await;
        db.log_mcp_call(Some(cred.id), me, "tools/call", Some("lyrics"), None, false, None, 4)
            .await;
        let audit = db.list_mcp_audit(me, 10).await.unwrap_or_else(die("list_mcp_audit"));
        assert_eq!(audit.len(), 2, "both audit writes landed");
        assert_eq!(
            audit.iter().map(|a| (a.tool.as_deref(), a.ok)).collect::<Vec<_>>(),
            vec![(Some("lyrics"), false), (Some("now_playing"), true)]
        );

        // oauth_clients.registered_by_url
        db.register_oauth_client("https://client.test/meta.json", "Client", "[]", true)
            .await
            .unwrap_or_else(die("register_oauth_client"));
        let client = db
            .get_oauth_client("https://client.test/meta.json")
            .await
            .unwrap_or_else(die("get_oauth_client"))
            .unwrap();
        assert!(client.registered_by_url);

        // user_sources.enabled, every read and both writes
        let sid = db
            .create_source(me, "navidrome", "Nav", true, "http://nav.test", "", None, None, "{}")
            .await
            .unwrap_or_else(die("create_source"));
        let mine = db.list_sources_for_user(me).await.unwrap_or_else(die("list_sources_for_user"));
        assert!(mine.iter().any(|s| s.id == sid && s.enabled));
        let polled = db.list_enabled_sources().await.unwrap_or_else(die("list_enabled_sources"));
        assert!(polled.iter().any(|s| s.id == sid));
        let health = db.source_health().await.unwrap_or_else(die("source_health"));
        assert!(health.iter().any(|h| h.id == sid && h.enabled && !h.plugin));
        db.update_source(me, sid, "Nav", false, "http://nav.test", "", None, None, "{}")
            .await
            .unwrap_or_else(die("update_source"));
        assert!(!db.get_source(me, sid).await.unwrap_or_else(die("get_source")).unwrap().enabled);

        // library_ratings.starred
        let heart = IncomingRating {
            kind: "recording".into(),
            remote_id: "nd-1".into(),
            artist: "Massive Attack".into(),
            name: "Teardrop".into(),
            album: None,
            mbid: None,
            rating: None,
            starred: true,
            rated_at: None,
        };
        db.upsert_library_ratings(me, sid, "navidrome", &[heart])
            .await
            .unwrap_or_else(die("upsert_library_ratings"));
        let held =
            db.list_library_ratings(me, 10).await.unwrap_or_else(die("list_library_ratings"));
        assert!(held.len() == 1 && held[0].starred);
        let sources = db.rating_sources(me).await.unwrap_or_else(die("rating_sources"));
        assert_eq!(sources.iter().map(|s| s.starred).sum::<i64>(), 1);
        // `apply_rating_loves` reads `history_keys`, which puts bare columns
        // beside an aggregate — a gap `dialect.rs` already lists, not this
        // one. Reported, not asserted.
        let applied =
            db.apply_rating_loves(me, crate::ratings::LoveRule::new(1.0, true), true).await;
        println!(
            "apply_rating_loves: {:?}",
            applied.map(|r| r.qualifying).map_err(|e| e.to_string())
        );

        // users.share_all_with_patched, and signal_chains.shared = TRUE
        db.set_share_all_with_patched(me, true)
            .await
            .unwrap_or_else(die("set_share_all_with_patched"));
        assert!(db.share_all_with_patched(me).await.unwrap_or_else(die("share_all_with_patched")));
        let chain = insert_chain(&db, me, "Desk").await;
        db.set_chain_shared(me, chain, true).await.unwrap_or_else(die("set_chain_shared"));
        db.live_visibility(me, Some(chain)).await.unwrap_or_else(die("live_visibility"));
        // `instance_pulse` also counts `shared = TRUE` (its `GROUP_CONCAT` is
        // spelled per backend since v0.132.3).
        db.instance_pulse(0).await.unwrap_or_else(die("instance_pulse"));
        db.request_patch(bob, me).await.unwrap_or_else(die("request_patch"));
        // A new account starts open (`create_user` writes 1), so close it
        // first to see both values come back.
        db.set_share_all_with_patched(bob, false).await.unwrap();
        let inbox = db.patches_in(me).await.unwrap_or_else(die("patches_in"));
        assert_eq!(inbox.len(), 1);
        // `PATCH_PEER_COLUMNS`: the far end's flag decoded, and its shared
        // chains counted through `c.shared = TRUE`.
        assert!(!inbox[0].shares_everything);
        assert_eq!(inbox[0].shared_chains, 0);
        db.set_share_all_with_patched(bob, true).await.unwrap();
        let bobs = insert_chain(&db, bob, "Bob desk").await;
        db.set_chain_shared(bob, bobs, true).await.unwrap();
        let inbox = db.patches_in(me).await.unwrap_or_else(die("patches_in"));
        assert!(inbox[0].shares_everything);
        assert_eq!(inbox[0].shared_chains, 1);
        let peers = db.patches_out(bob).await;
        // `patches_out` still orders by `COLLATE NOCASE`, which Postgres does
        // not have. Recorded rather than fixed here; see the PR.
        println!("patches_out: {:?}", peers.as_ref().map(|p| p.len()).map_err(|e| e.to_string()));
    }

    /// A database v0.126.7 created gains what v0.127.0 added to it.
    ///
    /// The table is rebuilt by hand in the exact shape v0.126.7's `init()`
    /// gave it on Postgres (its DDL through `rewrite_ddl`), with a row in it,
    /// then opened through the normal path. The result is compared against a
    /// fresh database's table rather than against a list written here, so a
    /// migration that adds the column with the wrong type or no foreign key
    /// fails too.
    #[tokio::test]
    #[ignore = "needs TAPEDECK_TEST_POSTGRES_URL and a reachable server"]
    async fn a_v0_126_postgres_database_gains_chain_bindings_chain_variant_id() {
        let url = fresh("upgrade").await;
        let db = Database::new(&url, Arc::new(SecretBox::test_key()))
            .await
            .unwrap_or_else(die("Database::new"));
        let me = db.setup_admin("tester", None, "not-a-real-hash").await.unwrap();
        let chain = insert_chain(&db, me, "Desk").await;
        drop(db);

        let pool = PgPoolOptions::new().max_connections(1).connect(&url).await.unwrap();
        for sql in [
            "DROP TABLE chain_bindings".to_string(),
            // v0.126.7's schema.rs, as `rewrite_ddl` spelled it for Postgres.
            "CREATE TABLE chain_bindings (
                id BIGSERIAL PRIMARY KEY,
                user_id BIGINT NOT NULL REFERENCES users(id),
                identifier TEXT NOT NULL,
                interface TEXT,
                chain_id BIGINT REFERENCES signal_chains(id),
                last_seen BIGINT NOT NULL,
                hits BIGINT NOT NULL DEFAULT 0,
                UNIQUE(user_id, identifier)
            )"
            .to_string(),
            format!(
                "INSERT INTO chain_bindings (user_id, identifier, interface, chain_id, last_seen, hits)
                 VALUES ({me}, 'Topping E30', 'usb', {chain}, 1700000000, 7)"
            ),
        ] {
            sqlx::query(&sql).execute(&pool).await.unwrap_or_else(die("build v0.126.7 shape"));
        }
        pool.close().await;

        let db = Database::new(&url, Arc::new(SecretBox::test_key()))
            .await
            .unwrap_or_else(die("Database::new over a v0.126.7 database"));

        // The row survived and reads through the code that wants the column.
        let bindings = db.list_bindings(me).await.unwrap_or_else(die("list_bindings"));
        assert_eq!(bindings.len(), 1);
        assert_eq!((bindings[0].chain_id, bindings[0].chain_variant_id), (Some(chain), None));
        assert_eq!(bindings[0].hits, 7);
        let variant = insert_returning_id(
            &db,
            &format!(
                "INSERT INTO chain_variants (user_id, chain_id, name, created_at)
                 VALUES ({me}, {chain}, 'Other stylus', 0) RETURNING id"
            ),
        )
        .await;
        db.set_binding(me, "Topping E30", Some(chain), Some(variant))
            .await
            .unwrap_or_else(die("set_binding"));
        assert_eq!(
            db.resolve_binding(me, "Topping E30").await.unwrap_or_else(die("resolve_binding")),
            Some((chain, Some(variant)))
        );

        // Opening it again is a no-op, not a second ALTER.
        drop(db);
        Database::new(&url, Arc::new(SecretBox::test_key()))
            .await
            .unwrap_or_else(die("Database::new, third start"));

        // Same shape as a database that never needed migrating.
        let fresh_url = fresh("upgrade_ref").await;
        drop(Database::new(&fresh_url, Arc::new(SecretBox::test_key())).await.unwrap());
        let upgraded = binding_shape(&url, "upgrade").await;
        let reference = binding_shape(&fresh_url, "upgrade_ref").await;
        assert!(
            upgraded.0.iter().any(|(c, _, _)| c == "chain_variant_id"),
            "no chain_variant_id after the upgrade: {:?}",
            upgraded.0
        );
        assert_eq!(upgraded, reference, "an upgraded chain_bindings differs from a fresh one");
    }

    /// A database whose text sorts by the server's alphabet, which is every one
    /// made before v0.144.0, comes out sorting as a new one does: rows, unique
    /// indexes and triggers intact, and somebody else's table left alone.
    #[tokio::test]
    #[ignore = "needs TAPEDECK_TEST_POSTGRES_URL and a reachable server"]
    async fn an_older_postgres_database_comes_to_sort_by_bytes() {
        /// Our text columns that don't sort by bytes.
        async fn other(pool: &sqlx::PgPool) -> Vec<(String, String)> {
            sqlx::query_as(
                "SELECT c.relname::text, a.attname::text
                   FROM pg_class c
                   JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum > 0
                   JOIN pg_collation l ON l.oid = a.attcollation
                  WHERE c.relkind = 'r' AND c.relnamespace = current_schema()::regnamespace
                    AND a.atttypid = 'text'::regtype AND l.collname <> 'C'
                  ORDER BY 1, 2",
            )
            .fetch_all(pool)
            .await
            .unwrap()
        }
        async fn indexes(pool: &sqlx::PgPool) -> Vec<String> {
            sqlx::query_scalar(
                "SELECT indexdef FROM pg_indexes WHERE schemaname = current_schema() ORDER BY 1",
            )
            .fetch_all(pool)
            .await
            .unwrap()
        }
        let url = fresh("byte_order").await;
        let db = Database::new(&url, Arc::new(SecretBox::test_key()))
            .await
            .unwrap_or_else(die("Database::new"));
        let me = db.setup_admin("tester", None, "not-a-real-hash").await.unwrap();
        insert_chain(&db, me, "Ünal").await;
        drop(db);

        let pool = PgPoolOptions::new().max_connections(1).connect(&url).await.unwrap();
        assert_eq!(other(&pool).await, [], "a new database");
        let made = indexes(&pool).await;
        let columns: Vec<(String, String)> = sqlx::query_as(
            "SELECT table_name::text, column_name::text FROM information_schema.columns
              WHERE table_schema = current_schema() AND data_type = 'text'",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert!(columns.len() > 300, "only {}", columns.len());
        for (t, c) in &columns {
            sqlx::query(&format!(
                "ALTER TABLE \"{t}\" ALTER COLUMN \"{c}\" TYPE TEXT COLLATE \"default\""
            ))
            .execute(&pool)
            .await
            .unwrap_or_else(die("back to the server's alphabet"));
        }
        sqlx::query("CREATE TABLE somebody_elses (name TEXT)").execute(&pool).await.unwrap();
        assert_eq!(other(&pool).await.len(), columns.len() + 1);

        let db = Database::new(&url, Arc::new(SecretBox::test_key()))
            .await
            .unwrap_or_else(die("Database::new over an older database"));
        assert_eq!(other(&pool).await, [("somebody_elses".to_string(), "name".to_string())]);
        assert_eq!(indexes(&pool).await, made, "an index is missing or another one");
        let chain: String =
            sqlx::query_scalar("SELECT name FROM signal_chains").fetch_one(&pool).await.unwrap();
        assert_eq!(chain, "Ünal");
        let triggers: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM pg_trigger
              WHERE NOT tgisinternal AND tgrelid = 'scrobbles'::regclass",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(triggers, 2);
        // Startup asks this before the change too, on the same connection.
        for _ in 0..5 {
            db.get_app_setting("anything").await.unwrap_or_else(die("a statement from before"));
        }
        drop(db);
    }

    /// A v0.131 Postgres database — no facet columns on `scrobbles` — opened
    /// by v0.132.0 gains them, shaped exactly as a fresh install's, with its
    /// listens intact and the classifier's work list reading them. Fresh
    /// schemas never see this, which is how the first PR for the facets
    /// shipped without a Postgres arm.
    #[tokio::test]
    #[ignore = "needs TAPEDECK_TEST_POSTGRES_URL and a reachable server"]
    async fn a_v0_131_postgres_database_gains_the_facet_columns() {
        let url = fresh("facets_upgrade").await;
        let db = Database::new(&url, Arc::new(SecretBox::test_key()))
            .await
            .unwrap_or_else(die("Database::new"));
        let me = db.setup_admin("tester", None, "not-a-real-hash").await.unwrap();
        let play = crate::models::Play::new(
            "Xtal".into(),
            "Aphex Twin".into(),
            1_700_000_000,
            "pg-upgrade-1".into(),
            "test".into(),
        );
        db.save_scrobble(me, &play, None, None, None, None, None, None, None, Default::default())
            .await
            .unwrap_or_else(die("save_scrobble"));
        drop(db);

        let columns = |schema: &'static str| async move {
            let pool = PgPoolOptions::new().max_connections(1).connect(&base_url()).await.unwrap();
            let rows: Vec<(String, String, String, Option<String>)> = sqlx::query_as(
                "SELECT column_name::text, data_type::text, is_nullable::text, column_default::text
                   FROM information_schema.columns
                  WHERE table_schema = $1 AND table_name = 'scrobbles'
                    AND column_name IN ('facets', 'facets_version', 'fact_key')
                  ORDER BY column_name",
            )
            .bind(schema)
            .fetch_all(&pool)
            .await
            .unwrap_or_else(die("read columns"));
            pool.close().await;
            rows
        };
        let reference = columns("tapedeck_pg_check_facets_upgrade").await;
        assert_eq!(reference.len(), 3, "a fresh install has all three: {reference:?}");

        // Back to v0.131.3's scrobbles: the indexes on the columns go with them.
        let pool = PgPoolOptions::new().max_connections(1).connect(&url).await.unwrap();
        for sql in [
            "DROP INDEX IF EXISTS idx_scrobbles_fact_key",
            "DROP INDEX IF EXISTS idx_scrobbles_facets_version",
            "ALTER TABLE scrobbles DROP COLUMN facets, DROP COLUMN facets_version, DROP COLUMN fact_key",
        ] {
            sqlx::query(sql).execute(&pool).await.unwrap_or_else(die("build v0.131.3 shape"));
        }
        pool.close().await;
        assert!(columns("tapedeck_pg_check_facets_upgrade").await.is_empty());

        let db = Database::new(&url, Arc::new(SecretBox::test_key()))
            .await
            .unwrap_or_else(die("Database::new over a v0.131.3 database"));
        assert_eq!(
            columns("tapedeck_pg_check_facets_upgrade").await,
            reference,
            "upgraded differs from fresh"
        );
        let todo = db
            .listens_needing_facets(crate::classify::VERSION, Some(me), 10)
            .await
            .unwrap_or_else(die("listens_needing_facets"));
        assert_eq!(todo.len(), 1, "the old listen is on the work list");

        // A second start is a no-op.
        drop(db);
        Database::new(&url, Arc::new(SecretBox::test_key()))
            .await
            .unwrap_or_else(die("Database::new, second start"));
    }

    /// The band CHECK on a v0.136 database, and on one whose v0.137.0 upgrade
    /// stopped between dropping the constraint and adding it back (the two
    /// were separate statements): both end with a CHECK that allows `web`,
    /// and a web preset saves (#65).
    #[tokio::test]
    #[ignore = "needs TAPEDECK_TEST_POSTGRES_URL and a reachable server"]
    async fn the_preset_band_check_learns_web_even_after_an_interrupted_upgrade() {
        let url = fresh("preset_band").await;
        for old in [
            "ALTER TABLE radio_presets DROP CONSTRAINT radio_presets_band_check,
               ADD CONSTRAINT radio_presets_band_check CHECK (band IN ('fm','dab'))",
            "ALTER TABLE radio_presets DROP CONSTRAINT radio_presets_band_check",
        ] {
            let db = Database::new(&url, Arc::new(SecretBox::test_key()))
                .await
                .unwrap_or_else(die("Database::new"));
            assert!(db.web_presets_supported().await);
            drop(db);
            let pool = PgPoolOptions::new().max_connections(1).connect(&url).await.unwrap();
            sqlx::query(old).execute(&pool).await.unwrap_or_else(die("build the old shape"));
            pool.close().await;

            let db = Database::new(&url, Arc::new(SecretBox::test_key()))
                .await
                .unwrap_or_else(die("Database::new over the old shape"));
            assert!(db.web_presets_supported().await, "after: {old}");
            let me = match db.setup_admin("tester", None, "not-a-real-hash").await {
                Ok(id) => id,
                Err(_) => 1,
            };
            let saved = db
                .add_web_preset(
                    me,
                    &crate::db::NewWebStation {
                        station_id: &format!("web-{}", old.len()),
                        name: "Groove Salad",
                        stream_url: &format!("https://a.example/{}", old.len()),
                        homepage: None,
                        logo: None,
                    },
                )
                .await
                .unwrap_or_else(die("add_web_preset"));
            assert!(saved.is_some());
        }
    }

    /// A v0.142 database has neither column v0.143.0 added. Every sign-in
    /// writes `web_sessions.id_token`, so an upgrade that leaves it out locks
    /// everybody out (#96, caught by the PR guard).
    #[tokio::test]
    #[ignore = "needs TAPEDECK_TEST_POSTGRES_URL and a reachable server"]
    async fn signing_in_works_on_a_database_from_before_id_tokens() {
        let url = fresh("id_token_upgrade").await;
        let db = Database::new(&url, Arc::new(SecretBox::test_key()))
            .await
            .unwrap_or_else(die("Database::new"));
        let me = db.setup_admin("tester", None, "not-a-real-hash").await.unwrap();
        let before = db.create_web_session(me).await.unwrap();
        drop(db);

        let pool = PgPoolOptions::new().max_connections(1).connect(&url).await.unwrap();
        for sql in [
            "ALTER TABLE web_sessions DROP COLUMN id_token",
            "ALTER TABLE playlist_matches DROP COLUMN library_id",
        ] {
            sqlx::query(sql).execute(&pool).await.unwrap_or_else(die("build the v0.142 shape"));
        }
        pool.close().await;

        // Twice: the second start finds nothing to do.
        for start in ["the upgrade", "the start after it"] {
            let db = Database::new(&url, Arc::new(SecretBox::test_key()))
                .await
                .unwrap_or_else(die(start));
            assert!(db.validate_session(&before).await.unwrap().is_some(), "{start}: still in");
            let session = db
                .create_web_session_with(me, Some("an ID token"))
                .await
                .unwrap_or_else(die("sign in after the upgrade"));
            assert!(db.validate_session(&session).await.unwrap().is_some(), "{start}");
        }
    }

    /// A Postgres database made before v0.132.0 has `json` columns for
    /// `users.settings`, `signal_chains.components` and
    /// `chain_variants.overrides`, which refused every text bind and would not
    /// decode into a `String`. Opened by v0.132.0 they become TEXT — shaped as
    /// a fresh install's, defaults included — and keep what they held.
    #[tokio::test]
    #[ignore = "needs TAPEDECK_TEST_POSTGRES_URL and a reachable server"]
    async fn json_columns_become_text_on_an_older_postgres_database() {
        let url = fresh("json_upgrade").await;
        let db = Database::new(&url, Arc::new(SecretBox::test_key()))
            .await
            .unwrap_or_else(die("Database::new"));
        let me = db.setup_admin("tester", None, "not-a-real-hash").await.unwrap();
        drop(db);

        let shape = |schema: &'static str| async move {
            let pool = PgPoolOptions::new().max_connections(1).connect(&base_url()).await.unwrap();
            let rows: Vec<(String, String, String, String, Option<String>)> = sqlx::query_as(
                "SELECT table_name::text, column_name::text, data_type::text, is_nullable::text,
                        column_default::text
                   FROM information_schema.columns
                  WHERE table_schema = $1
                    AND (table_name, column_name) IN (('users', 'settings'),
                         ('signal_chains', 'components'), ('chain_variants', 'overrides'))
                  ORDER BY 1, 2",
            )
            .bind(schema)
            .fetch_all(&pool)
            .await
            .unwrap_or_else(die("read columns"));
            pool.close().await;
            rows
        };
        let reference = shape("tapedeck_pg_check_json_upgrade").await;
        assert_eq!(reference.len(), 3);
        assert!(reference.iter().all(|r| r.2 == "text"), "a fresh install is TEXT: {reference:?}");

        // Back to the shape `JSON` used to translate to, with a chain in it.
        let pool = PgPoolOptions::new().max_connections(1).connect(&url).await.unwrap();
        for sql in [
            "ALTER TABLE users ALTER COLUMN settings DROP DEFAULT".to_string(),
            "ALTER TABLE users ALTER COLUMN settings TYPE JSON USING settings::json".to_string(),
            "ALTER TABLE users ALTER COLUMN settings SET DEFAULT '{}'".to_string(),
            "ALTER TABLE signal_chains ALTER COLUMN components DROP DEFAULT".to_string(),
            "ALTER TABLE signal_chains ALTER COLUMN components TYPE JSON USING components::json"
                .to_string(),
            "ALTER TABLE signal_chains ALTER COLUMN components SET DEFAULT '[]'".to_string(),
            "ALTER TABLE chain_variants ALTER COLUMN overrides DROP DEFAULT".to_string(),
            "ALTER TABLE chain_variants ALTER COLUMN overrides TYPE JSON USING overrides::json"
                .to_string(),
            "ALTER TABLE chain_variants ALTER COLUMN overrides SET DEFAULT '[]'".to_string(),
            format!(
                "INSERT INTO signal_chains (user_id, name, components, created_at)
                 VALUES ({me}, 'Desk', '[{{\"type\":\"dac\",\"name\":\"E30\",\"detail\":null}}]', 0)"
            ),
        ] {
            sqlx::query(&sql).execute(&pool).await.unwrap_or_else(die("build the json shape"));
        }
        pool.close().await;
        assert!(shape("tapedeck_pg_check_json_upgrade").await.iter().all(|r| r.2 == "json"));

        let db = Database::new(&url, Arc::new(SecretBox::test_key()))
            .await
            .unwrap_or_else(die("Database::new over the json shape"));
        assert_eq!(
            shape("tapedeck_pg_check_json_upgrade").await,
            reference,
            "upgraded differs from fresh"
        );
        let chains = db.get_chains(me).await.unwrap_or_else(die("get_chains"));
        assert_eq!(chains.len(), 1);
        assert_eq!(chains[0].components.len(), 1, "the chain kept its components");
        assert_eq!(chains[0].components[0].name, "E30");
        db.create_variant(me, chains[0].id.expect("an id"), "Other", &[])
            .await
            .unwrap_or_else(die("create_variant"));

        // A second start is a no-op.
        drop(db);
        Database::new(&url, Arc::new(SecretBox::test_key()))
            .await
            .unwrap_or_else(die("Database::new, second start"));
    }

    /// `COLLATE NOCASE` — Patch's username lookups and the Shelf's sort —
    /// which Postgres has no collation for. The dialect rewrites it to
    /// `LOWER(x COLLATE "C")`, and this holds it to SQLite's answers: ASCII
    /// case folds, nothing else does (`ünal` is not `Ünal`), and the Shelf
    /// sorts by the folded bytes.
    #[tokio::test]
    #[ignore = "needs TAPEDECK_TEST_POSTGRES_URL and a reachable server"]
    async fn nocase_lookups_and_sorts_answer_as_sqlite_does() {
        let url = fresh("nocase").await;
        let db = Database::new(&url, Arc::new(SecretBox::test_key()))
            .await
            .unwrap_or_else(die("Database::new"));
        let me = db
            .setup_admin("tester", None, "not-a-real-hash")
            .await
            .unwrap_or_else(die("setup_admin"));
        let bob =
            db.create_user("Bob", None, "x", "member").await.unwrap_or_else(die("create_user Bob"));
        let unal = db
            .create_user("Ünal", None, "x", "member")
            .await
            .unwrap_or_else(die("create_user Ünal"));

        assert_eq!(db.patchable_user_id("TESTER").await.unwrap_or_else(die("patchable")), Some(me));
        assert_eq!(db.patchable_user_id("bob").await.unwrap_or_else(die("patchable")), Some(bob));
        assert_eq!(db.patchable_user_id("Ünal").await.unwrap_or_else(die("patchable")), Some(unal));
        assert_eq!(
            db.patchable_user_id("ünal").await.unwrap_or_else(die("patchable")),
            None,
            "SQLite's NOCASE folds ASCII only, and so must this"
        );
        db.discoverable_user_id("BOB").await.unwrap_or_else(die("discoverable_user_id"));
        db.patches_out(me).await.unwrap_or_else(die("patches_out"));
        db.patchable_decks(me).await.unwrap_or_else(die("patchable_decks"));
        db.deck_view(me, "BOB").await.unwrap_or_else(die("deck_view"));
        db.deck_i_am_patched_into(me, "bob").await.unwrap_or_else(die("deck_i_am_patched_into"));

        for (artist, title) in
            [("beta", "b"), ("Ångström", "c"), ("Alpha", "Zed"), ("alpha", "apple")]
        {
            db.create_physical(
                me, "vinyl", artist, title, None, None, None, None, None, None, "[]", None, None,
                None, None,
            )
            .await
            .unwrap_or_else(die("create_physical"));
        }
        let shelf = db.list_physical(me, None).await.unwrap_or_else(die("list_physical"));
        let order: Vec<(&str, &str)> =
            shelf.iter().map(|r| (r.artist.as_str(), r.title.as_str())).collect();
        // Folded bytes: "alpha" twice (then by title, folded), "beta", then
        // "Å", whose UTF-8 sorts after every ASCII letter.
        assert_eq!(order, [("alpha", "apple"), ("Alpha", "Zed"), ("beta", "b"), ("Ångström", "c")]);
    }

    /// The genre trajectory's periods on Postgres, which has no `strftime`:
    /// the same answers `db::tests::trajectory_periods_follow_the_listeners_offset`
    /// pins for SQLite.
    #[tokio::test]
    #[ignore = "needs TAPEDECK_TEST_POSTGRES_URL and a reachable server"]
    async fn trajectory_periods_answer_as_sqlite_does() {
        let url = fresh("periods").await;
        let db = Database::new(&url, Arc::new(SecretBox::test_key()))
            .await
            .unwrap_or_else(die("Database::new"));
        let me = db.setup_admin("tester", None, "x").await.unwrap_or_else(die("setup_admin"));
        for (i, ts) in [1_735_687_800u64, 1_749_988_800, 1_677_664_800].into_iter().enumerate() {
            let play = crate::models::Play::new(
                format!("t{i}"),
                "Artist".into(),
                ts,
                format!("src-{ts}"),
                "test".into(),
            );
            db.save_scrobble(
                me,
                &play,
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
            .unwrap_or_else(die("save_scrobble"));
        }
        sqlx::query("UPDATE scrobbles SET genres = '[\"Ambient\",\"idm\"]' WHERE user_id = $1")
            .bind(me)
            .execute(&db.pool)
            .await
            .unwrap_or_else(die("genres"));

        let years =
            db.listens_by_period(me, 1.0, false).await.unwrap_or_else(die("listens_by_period"));
        assert_eq!(years, [("2023".to_string(), 1, 1), ("2025".to_string(), 2, 2)]);
        let utc = db.listens_by_period(me, 0.0, false).await.unwrap_or_else(die("utc"));
        assert_eq!(utc.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(), ["2023", "2024", "2025"]);
        let months = db.listens_by_period(me, 1.0, true).await.unwrap_or_else(die("months"));
        assert_eq!(
            months.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(),
            ["2023-03", "2025-01", "2025-06"]
        );
        let behind = db.listens_by_period(me, -5.5, true).await.unwrap_or_else(die("behind"));
        assert_eq!(
            behind.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(),
            ["2023-03", "2024-12", "2025-06"]
        );

        let genres = db
            .genre_plays_by_period(me, 1.0, false)
            .await
            .unwrap_or_else(die("genre_plays_by_period"));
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

    /// "Never on this gear" on Postgres, which has no `json_each` over a
    /// chain's components: the same case and answers as
    /// `db::tests::never_on_gear_reads_the_chains_components`.
    #[tokio::test]
    #[ignore = "needs TAPEDECK_TEST_POSTGRES_URL and a reachable server"]
    async fn never_on_gear_answers_as_sqlite_does() {
        let url = fresh("never_on_gear").await;
        let db = Database::new(&url, Arc::new(SecretBox::test_key()))
            .await
            .unwrap_or_else(die("Database::new"));
        let me = db.setup_admin("tester", None, "x").await.unwrap_or_else(die("setup_admin"));

        let gear: i64 = sqlx::query_scalar(
            "INSERT INTO equipment (user_id, name, type) VALUES ($1, 'Stylus', 'cartridge') RETURNING id",
        )
        .bind(me)
        .fetch_one(&db.pool)
        .await
        .unwrap_or_else(die("equipment"));
        let chain = |components: String| {
            let db = &db;
            async move {
                let id: i64 = sqlx::query_scalar(
                    "INSERT INTO signal_chains (user_id, name, components, created_at)
                     VALUES ($1, $2, $3, 0) RETURNING id",
                )
                .bind(me)
                .bind(format!("chain-{}", components.len()))
                .bind(components)
                .fetch_one(&db.pool)
                .await
                .unwrap_or_else(die("chain"));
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
                .unwrap_or_else(die("save_scrobble"));
            sqlx::query("UPDATE scrobbles SET chain_id = $1 WHERE source_id = $2")
                .bind(on)
                .bind(format!("gear-{i}"))
                .execute(&db.pool)
                .await
                .unwrap_or_else(die("chain_id"));
        }
        let names = |rows: Vec<crate::db::RediscoveryRow>| {
            let mut n: Vec<String> = rows.into_iter().map(|r| r.name).collect();
            n.sort();
            n
        };
        let got = names(db.never_on_gear(me, gear, 50).await.unwrap_or_else(die("never_on_gear")));
        assert_eq!(got, ["W", "X"], "Y was heard on the gear once; Z only once at all");
        // Gear on no chain: every track heard more than once.
        let nowhere = names(
            db.never_on_gear(me, gear + 1_000, 50).await.unwrap_or_else(die("never_on_gear")),
        );
        assert_eq!(nowhere, ["W", "X", "Y"]);
    }

    /// `chain_bindings`' columns (name, type, nullability) and foreign keys
    /// (name, definition), both sorted — column order differs after an
    /// `ADD COLUMN` and means nothing.
    async fn binding_shape(
        url: &str,
        name: &str,
    ) -> (Vec<(String, String, String)>, Vec<(String, String)>) {
        let schema = format!("{SCHEMA_PREFIX}_{name}");
        let pool = PgPoolOptions::new().max_connections(1).connect(url).await.unwrap();
        let cols: Vec<(String, String, String)> = sqlx::query_as(
            "SELECT column_name::text, data_type::text, is_nullable::text
               FROM information_schema.columns
              WHERE table_schema = $1 AND table_name = 'chain_bindings'
              ORDER BY column_name",
        )
        .bind(&schema)
        .fetch_all(&pool)
        .await
        .unwrap();
        let fks: Vec<(String, String)> = sqlx::query_as(
            "SELECT c.conname::text, pg_get_constraintdef(c.oid)
               FROM pg_constraint c
               JOIN pg_class t ON t.oid = c.conrelid
               JOIN pg_namespace n ON n.oid = t.relnamespace
              WHERE n.nspname = $1 AND t.relname = 'chain_bindings' AND c.contype = 'f'
              ORDER BY c.conname",
        )
        .bind(&schema)
        .fetch_all(&pool)
        .await
        .unwrap();
        pool.close().await;
        (cols, fks)
    }

    /// What can this account actually do? Diagnostic, not a guard.
    #[tokio::test]
    #[ignore = "needs TAPEDECK_TEST_POSTGRES_URL"]
    async fn what_the_test_account_can_do() {
        let pool =
            PgPoolOptions::new().max_connections(1).connect(&admin_url()).await.expect("connect");
        for (label, sql) in [
            ("version", "SELECT version()"),
            ("current_user", "SELECT current_user"),
            ("current_database", "SELECT current_database()"),
            ("databases", "SELECT string_agg(datname, ', ' ORDER BY datname) FROM pg_database WHERE NOT datistemplate"),
            ("createdb", "SELECT rolcreatedb::text FROM pg_roles WHERE rolname = current_user"),
            ("superuser", "SELECT rolsuper::text FROM pg_roles WHERE rolname = current_user"),
            ("can create schema here", "SELECT has_database_privilege(current_database(), 'CREATE')::text"),
            ("schemas", "SELECT string_agg(nspname, ', ' ORDER BY nspname) FROM pg_namespace WHERE nspname !~ '^pg_'"),
            ("extensions", "SELECT string_agg(extname, ', ' ORDER BY extname) FROM pg_extension"),
        ] {
            let got: Result<Option<String>, _> =
                sqlx::query_scalar(sql).fetch_one(&pool).await;
            match got {
                Ok(v) => println!("  {label:24} {}", v.unwrap_or_else(|| "(null)".into())),
                Err(e) => println!("  {label:24} ERROR {}", crate::logging::error_chain(&e)),
            }
        }
    }

    /// Open a fresh Postgres database and report exactly where it stops.
    #[tokio::test]
    #[ignore = "needs TAPEDECK_TEST_POSTGRES_URL and a reachable server"]
    async fn a_fresh_postgres_database_reaches_the_current_shape() {
        let url = fresh("shape").await;
        let db = match Database::new(&url, Arc::new(SecretBox::test_key())).await {
            Ok(db) => db,
            Err(e) => panic!("Database::new: {}", crate::logging::error_chain(&e)),
        };

        let pool = PgPoolOptions::new().max_connections(1).connect(&url).await.unwrap();
        let tables: Vec<String> =
            sqlx::query("SELECT tablename FROM pg_tables WHERE schemaname = $1 ORDER BY tablename")
                .bind(format!("{SCHEMA_PREFIX}_shape"))
                .fetch_all(&pool)
                .await
                .expect("list tables")
                .into_iter()
                .map(|r| r.get::<String, _>(0))
                .collect();
        let indexes: Vec<String> = sqlx::query(
            "SELECT indexname FROM pg_indexes WHERE schemaname = $1 ORDER BY indexname",
        )
        .bind(format!("{SCHEMA_PREFIX}_shape"))
        .fetch_all(&pool)
        .await
        .expect("list indexes")
        .into_iter()
        .map(|r| r.get::<String, _>(0))
        .collect();

        println!("{} tables, {} indexes", tables.len(), indexes.len());
        for want in ["scrobbles", "users", "notes", "signal_chains", "spools"] {
            assert!(tables.contains(&want.to_string()), "no `{want}` table; got {tables:?}");
        }
        for want in ["idx_notes_user_entity", "idx_scrobbles_session", "idx_entities_match"] {
            assert!(indexes.contains(&want.to_string()), "no `{want}`; got {indexes:?}");
        }
        drop(db);
    }

    /// Every query behind Classical, Scores & Ambient, the seasonal lenses,
    /// B-Sides, the split Top Charts and anniversaries, run on Postgres with
    /// rows behind it — written for v0.132.0, whose SQL was otherwise only
    /// ever executed on SQLite. A shape Postgres refuses (a GROUP BY it
    /// considers ungrouped, an untyped NULL, a SQLite-only function) fails
    /// here; the asserted numbers keep it about the answers too.
    #[tokio::test]
    #[ignore = "needs TAPEDECK_TEST_POSTGRES_URL and a reachable server"]
    async fn the_insight_facets_run_on_postgres() {
        use crate::classify::{self, ArtistDates, Outcome, PerformerRow};
        use crate::db::InsightFilter;

        let url = fresh("facets").await;
        let db = Database::new(&url, Arc::new(SecretBox::test_key()))
            .await
            .unwrap_or_else(|e| panic!("Database::new: {}", crate::logging::error_chain(&e)));
        let uid = db
            .setup_admin("tester", None, "not-a-real-hash")
            .await
            .unwrap_or_else(die("setup_admin"));

        const MENDELSSOHN: &str = "c70d12a2-24fe-4f83-a6e6-57d84f8efb51";
        const CONCERTO: &str = "w:0b0b0b0b-0000-4000-8000-000000000001";
        let base = 1_766_000_000u64; // December 2025
                                     // (title, artist, album, recording mbid, artist mbid, offset)
        let listens = [
            (
                "Violin Concerto in E minor: I. Allegro molto appassionato",
                "Hilary Hahn",
                "Mendelssohn / Shostakovich",
                "rec-1",
                MENDELSSOHN,
                0u64,
            ),
            (
                "Violin Concerto in E minor: II. Andante",
                "Hilary Hahn",
                "Mendelssohn / Shostakovich",
                "rec-2",
                MENDELSSOHN,
                700,
            ),
            (
                "Violin Concerto in E minor: III. Allegretto non troppo",
                "Hilary Hahn",
                "Mendelssohn / Shostakovich",
                "rec-3",
                MENDELSSOHN,
                1200,
            ),
            (
                "Derezzed",
                "Daft Punk",
                "TRON: Legacy",
                "rec-4",
                "056e4f3e-d505-4dad-8ec1-d04f521cbb56",
                9_000,
            ),
            (
                "Arrival of the Birds",
                "The Cinematic Orchestra",
                "The Crimson Wing",
                "rec-5",
                "a1b2c3d4-0000-4000-8000-000000000005",
                12_000,
            ),
            (
                "1/1",
                "Brian Eno",
                "Ambient 1: Music for Airports",
                "rec-6",
                "ff95eb47-41c4-4f7f-a104-cdc30f02e872",
                15_000,
            ),
            (
                "Last Christmas",
                "Wham!",
                "Last Christmas",
                "rec-7",
                "5f7d0f1c-0000-4000-8000-000000000007",
                18_000,
            ),
            (
                "Last Christmas",
                "Taylor Swift",
                "Sounds of the Season",
                "rec-8",
                "20244d07-534f-4eff-b4d4-930878889970",
                18_400,
            ),
            (
                "Everything In Its Right Place",
                "Radiohead",
                "Kid A",
                "rec-9",
                "a74b1b7f-71a5-4011-9441-d0b5e4122711",
                21_000,
            ),
        ];
        for (i, (title, artist, album, rec, artist_mbid, off)) in listens.iter().enumerate() {
            let mut play = crate::models::Play::new(
                title.to_string(),
                artist.to_string(),
                base + off,
                format!("pg-facets-{i}"),
                "test".into(),
            );
            play.album = Some(album.to_string());
            play.duration = Some(300);
            play.mbid_recording = Some(format!("00000000-0000-4000-8000-00000000000{i}"));
            play.mbid_release = Some(format!("rel-{rec}"));
            play.mbid_artist = Some(vec![artist_mbid.to_string()]);
            db.save_scrobble(
                uid,
                &play,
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
            .unwrap_or_else(die("save_scrobble"));
        }
        db.rebuild_sessions(uid, 1800).await.unwrap_or_else(die("rebuild_sessions"));

        let todo = db
            .listens_needing_facets(classify::VERSION, Some(uid), 100)
            .await
            .unwrap_or_else(die("listens_needing_facets"));
        assert_eq!(todo.len(), listens.len());
        assert_eq!(
            db.facets_pending(uid, classify::VERSION).await.unwrap_or_else(die("facets_pending")),
            listens.len() as i64
        );

        let hahn = PerformerRow {
            name: "Hilary Hahn".into(),
            mbid: None,
            role: "soloist".into(),
            instrument: Some("violin".into()),
            country: Some("US".into()),
        };
        let conductor = PerformerRow {
            name: "Hugh Wolff".into(),
            mbid: None,
            role: "conductor".into(),
            instrument: None,
            country: Some("US".into()),
        };
        let orchestra = PerformerRow {
            name: "Oslo Philharmonic Orchestra".into(),
            mbid: None,
            role: "orchestra".into(),
            instrument: None,
            country: Some("NO".into()),
        };
        for l in &todo {
            let key = l.fact_key();
            let movement = l.title.split(": ").nth(1).map(str::to_string);
            let o = match l.artist.as_str() {
                "Hilary Hahn" => Outcome {
                    facets: classify::CLASSICAL,
                    piece_key: CONCERTO.into(),
                    piece_title: "Violin Concerto in E minor, Op. 64".into(),
                    movement: movement.clone(),
                    composer_name: Some("Felix Mendelssohn".into()),
                    composer_mbid: Some(MENDELSSOHN.into()),
                    leaf_key: Some(format!("w:leaf-{}", movement.unwrap_or_default())),
                    part_count: Some(3),
                    composed_year: Some(1844),
                    form: Some("Concerto".into()),
                    performers: vec![conductor.clone(), orchestra.clone()],
                    evidence: vec!["canon composer".into()],
                },
                "Daft Punk" => Outcome {
                    facets: classify::SCORE,
                    piece_key: "t:derezzed".into(),
                    piece_title: l.title.clone(),
                    ..Default::default()
                },
                "The Cinematic Orchestra" => Outcome {
                    facets: classify::SCORE_SUGGESTED,
                    piece_key: "t:arrival of the birds".into(),
                    piece_title: l.title.clone(),
                    ..Default::default()
                },
                "Brian Eno" => Outcome {
                    facets: classify::AMBIENT,
                    piece_key: "t:1/1".into(),
                    piece_title: l.title.clone(),
                    ..Default::default()
                },
                "Wham!" | "Taylor Swift" => Outcome {
                    facets: classify::CHRISTMAS,
                    piece_key: "w:last-christmas".into(),
                    piece_title: "Last Christmas".into(),
                    ..Default::default()
                },
                _ => Outcome {
                    facets: 0,
                    piece_key: "t:everything in its right place".into(),
                    piece_title: l.title.clone(),
                    ..Default::default()
                },
            };
            let inferred = if l.artist == "Hilary Hahn" { vec![hahn.clone()] } else { vec![] };
            db.store_fact(&key, classify::VERSION, &o, &inferred)
                .await
                .unwrap_or_else(die("store_fact"));
            // Storing twice is the upsert path a re-run takes.
            db.store_fact(&key, classify::VERSION, &o, &inferred)
                .await
                .unwrap_or_else(die("store_fact again"));
            let back = db
                .stored_fact(&key, classify::VERSION)
                .await
                .unwrap_or_else(die("stored_fact"))
                .expect("a stored fact reads back");
            assert_eq!(back.facets, o.facets);
            db.set_listen_facets(l.id, &key, o.facets, classify::VERSION)
                .await
                .unwrap_or_else(die("set_listen_facets"));
        }
        assert_eq!(
            db.facets_pending(uid, classify::VERSION).await.unwrap_or_else(die("pending")),
            0
        );
        let role = db.stated_role("hugh wolff").await.unwrap_or_else(die("stated_role"));
        println!("stated role of Hugh Wolff: {role:?}");

        // ── Classical ──
        let all = InsightFilter::default();
        for rank in [
            "pieces",
            "movements",
            "composers",
            "performances",
            "conductor",
            "orchestra",
            "ensemble",
            "soloist",
        ] {
            for by_hours in [false, true] {
                let rows =
                    db.classical_chart(uid, rank, &all, by_hours, 20).await.unwrap_or_else(|e| {
                        panic!("classical_chart {rank}: {}", crate::logging::error_chain(&e))
                    });
                println!(
                    "classical {rank} (hours={by_hours}): {:?}",
                    rows.iter().map(|r| (&r.name, r.plays)).collect::<Vec<_>>()
                );
                match rank {
                    "pieces" | "composers" | "performances" => {
                        assert_eq!(rows[0].plays, 3, "{rank}")
                    }
                    "movements" => assert_eq!(rows.len(), 3),
                    "soloist" | "conductor" | "orchestra" => assert_eq!(rows.len(), 1, "{rank}"),
                    _ => assert!(rows.is_empty(), "{rank}"),
                }
            }
        }
        let soloists = db
            .classical_chart(uid, "soloist", &all, false, 20)
            .await
            .unwrap_or_else(die("soloist"));
        assert_eq!(soloists[0].inferred, Some(1), "Hahn's role was inferred");
        let filtered = InsightFilter {
            after: Some(base as i64 - 1),
            before: Some(base as i64 + 100_000),
            composer: Some(MENDELSSOHN.into()),
            piece: Some(CONCERTO.into()),
            performer: Some("hilary hahn".into()),
            instrument: Some("violin".into()),
        };
        for rank in ["pieces", "movements", "composers", "performances", "soloist"] {
            let rows =
                db.classical_chart(uid, rank, &filtered, false, 20).await.unwrap_or_else(|e| {
                    panic!("filtered classical_chart {rank}: {}", crate::logging::error_chain(&e))
                });
            assert!(!rows.is_empty(), "filtered {rank} came back empty");
        }
        let hearings = db
            .classical_hearing_rows(uid, &all)
            .await
            .unwrap_or_else(die("classical_hearing_rows"));
        assert_eq!(hearings.len(), 3);
        assert!(
            hearings.iter().all(|h| h.0.is_some() && h.0 == hearings[0].0),
            "one sitting: {hearings:?}"
        );
        let instruments =
            db.classical_instruments(uid, &all).await.unwrap_or_else(die("classical_instruments"));
        assert_eq!(instruments, vec![("violin".to_string(), 3)]);
        let coverage = db
            .classical_role_coverage(uid, &all)
            .await
            .unwrap_or_else(die("classical_role_coverage"));
        println!("role coverage: {coverage:?}");
        assert_eq!(coverage.seconds, 900);
        let stats =
            db.classical_stat_rows(uid, &filtered).await.unwrap_or_else(die("classical_stat_rows"));
        assert_eq!(stats.len(), 3);
        let perf = db
            .classical_performer_rows(uid, &all)
            .await
            .unwrap_or_else(die("classical_performer_rows"));
        assert!(!perf.is_empty());
        let timeline =
            db.classical_timeline(uid, &all).await.unwrap_or_else(die("classical_timeline"));
        assert_eq!(timeline.len(), 1);
        assert_eq!(timeline[0].composed_year, Some(1844));

        // ── Scores, lenses, B-Sides ──
        for flag in [classify::SCORE, classify::AMBIENT, classify::CHRISTMAS, classify::HALLOWEEN] {
            for by_hours in [false, true] {
                let rows = db.lens_songs(uid, flag, &all, by_hours, 20).await.unwrap_or_else(|e| {
                    panic!("lens_songs {flag}: {}", crate::logging::error_chain(&e))
                });
                if flag == classify::CHRISTMAS {
                    assert_eq!(rows.len(), 1, "two covers, one song");
                    assert_eq!(rows[0].versions, Some(2));
                }
            }
        }
        let windowed = InsightFilter {
            after: Some(base as i64),
            before: Some(base as i64 + 19_000),
            ..Default::default()
        };
        db.lens_songs(uid, classify::CHRISTMAS, &windowed, false, 20)
            .await
            .unwrap_or_else(die("lens_songs window"));
        let versions = db
            .piece_versions(uid, "w:last-christmas", 20)
            .await
            .unwrap_or_else(die("piece_versions"));
        assert_eq!(versions.len(), 2);
        let suggestions =
            db.score_suggestions(uid, 20).await.unwrap_or_else(die("score_suggestions"));
        assert_eq!(suggestions.len(), 1, "{suggestions:?}");
        let tl = db
            .facet_timeline(uid, None, None, 100, &Default::default())
            .await
            .unwrap_or_else(die("facet_timeline"));
        println!("facet timeline: {tl:?}");
        db.facet_timeline(
            uid,
            Some(base as i64),
            Some(base as i64 + 86_400),
            100,
            &Default::default(),
        )
        .await
        .unwrap_or_else(die("facet_timeline window"));
        let ts = db
            .facet_timestamps(uid, classify::CHRISTMAS)
            .await
            .unwrap_or_else(die("facet_timestamps"));
        assert_eq!(ts.len(), 2);
        let counts = db.facet_counts(uid).await.unwrap_or_else(die("facet_counts"));
        println!("facet counts: {counts:?}");
        assert_eq!(counts[0], 3, "classical");

        // ── Top Charts with the split ──
        let split = classify::CLASSICAL | classify::SCORE | classify::AMBIENT;
        for kind in ["artists", "albums", "tracks"] {
            for by_hours in [false, true] {
                let rows =
                    db.top_chart(uid, kind, None, 50, by_hours, split).await.unwrap_or_else(|e| {
                        panic!("top_chart {kind}: {}", crate::logging::error_chain(&e))
                    });
                assert!(
                    rows.iter().all(|r| r.name != "Hilary Hahn" && r.name != "Brian Eno"),
                    "{kind}"
                );
            }
            db.chart_filtered(
                uid,
                kind,
                Some(0),
                Some(i64::MAX),
                50,
                false,
                0,
                classify::CHRISTMAS,
            )
            .await
            .unwrap_or_else(|e| {
                panic!("chart_filtered {kind}: {}", crate::logging::error_chain(&e))
            });
        }
        assert_eq!(db.split_out(uid, None, split).await.unwrap_or_else(die("split_out")), 5);
        assert_eq!(
            db.split_out(uid, Some(base as i64 + 10_000), split)
                .await
                .unwrap_or_else(die("split_out after")),
            1
        );
        let spread = db
            .artist_album_plays(uid, "Hilary Hahn")
            .await
            .unwrap_or_else(die("artist_album_plays"));
        assert_eq!(spread.len(), 1);

        // ── Overrides: artist, album, work; set, read, clear ──
        let n = db
            .set_facet_override(
                uid,
                "artist",
                "the cinematic orchestra",
                classify::SCORE,
                Some(true),
            )
            .await
            .unwrap_or_else(die("set_facet_override artist"));
        println!("artist override requeued {n}");
        db.set_facet_override(uid, "album", "kid a\u{1f}radiohead", classify::AMBIENT, Some(false))
            .await
            .unwrap_or_else(die("set_facet_override album"));
        db.set_facet_override(uid, "work", "t:derezzed", classify::SCORE, Some(false))
            .await
            .unwrap_or_else(die("set_facet_override work"));
        // The upsert path.
        db.set_facet_override(uid, "work", "t:derezzed", classify::SCORE, Some(true))
            .await
            .unwrap_or_else(die("set_facet_override again"));
        let ov = db.facet_overrides(uid).await.unwrap_or_else(die("facet_overrides"));
        assert_eq!(ov.len(), 3);
        let on = db
            .facet_overrides_on(uid, "work", "t:derezzed")
            .await
            .unwrap_or_else(die("facet_overrides_on"));
        assert_eq!(on, vec![(classify::SCORE, true)]);
        db.set_facet_override(uid, "work", "t:derezzed", classify::SCORE, None)
            .await
            .unwrap_or_else(die("clear override"));
        assert_eq!(db.facet_overrides(uid).await.unwrap_or_else(die("facet_overrides")).len(), 2);

        // ── Dates and anniversaries ──
        let needing =
            db.artists_needing_dates(50).await.unwrap_or_else(die("artists_needing_dates"));
        println!("artists needing dates: {}", needing.len());
        db.store_artist_dates(
            MENDELSSOHN,
            &ArtistDates {
                name: "Felix Mendelssohn".into(),
                kind: Some("Person".into()),
                gender: Some("Male".into()),
                country: Some("DE".into()),
                begin: Some("1809-02-03".into()),
                end: Some("1847-11-04".into()),
                ended: true,
            },
        )
        .await
        .unwrap_or_else(die("store_artist_dates"));
        db.store_artist_dates(
            "a74b1b7f-71a5-4011-9441-d0b5e4122711",
            &ArtistDates {
                name: "Radiohead".into(),
                kind: Some("Group".into()),
                begin: Some("1985".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap_or_else(die("store_artist_dates again"));
        let dated = db.dated_artists(uid, 1).await.unwrap_or_else(die("dated_artists"));
        println!(
            "dated artists: {:?}",
            dated.iter().map(|d| (&d.name, &d.begin, d.plays)).collect::<Vec<_>>()
        );
        // ── Release dates and labels ──
        let ask = db.releases_to_ask(50).await.unwrap_or_else(die("releases_to_ask"));
        println!("releases to ask about: {}", ask.len());
        for labels in [vec![("l1".to_string(), "Parlophone".to_string())], vec![]] {
            let issue = crate::musicbrainz::ReleaseIssue {
                title: "Kid A".into(),
                released: Some("2000-10-02".into()),
                labels: labels.clone(),
                ..Default::default()
            };
            db.store_release_issue("pg-release", &issue).await.unwrap_or_else(die("store"));
            db.recording_mbid_for(uid, "Radiohead", "Idioteque")
                .await
                .unwrap_or_else(die("recording_mbid_for"));
            let all = db.release_issues().await.unwrap_or_else(die("release_issues"));
            assert_eq!(all["pg-release"].labels, labels, "the second answer replaces the first");
        }
        // Enrichment fills `release_year`; written straight here.
        sqlx::query(
            "UPDATE scrobbles SET release_year = 2000 WHERE user_id = $1 AND album = 'Kid A'",
        )
        .bind(uid)
        .execute(&db.pool)
        .await
        .unwrap_or_else(die("release_year"));
        let albums = db.dated_albums(uid, 1).await.unwrap_or_else(die("dated_albums"));
        println!("dated albums: {albums:?}");
        assert_eq!(albums.len(), 1);
        assert_eq!(albums[0].2, 2000);
        let radiohead = db
            .artist_dates_for(Some("a74b1b7f-71a5-4011-9441-d0b5e4122711"), "Radiohead")
            .await
            .unwrap_or_else(die("artist_dates_for"));
        assert_eq!(radiohead.map(|r| r.begin), Some(Some("1985".to_string())));
        db.artist_dates_for(None, "Felix Mendelssohn")
            .await
            .unwrap_or_else(die("artist_dates_for by name"));
        let stats = db
            .classical_stat_rows(uid, &all)
            .await
            .unwrap_or_else(die("classical_stat_rows dated"));
        assert!(
            stats.iter().all(|r| r.born.as_deref() == Some("1809-02-03")),
            "the composer's dates join"
        );

        // ── A member who leaves takes their overrides ──
        let member =
            db.create_user("leaver", None, "x", "member").await.unwrap_or_else(die("create_user"));
        db.set_facet_override(member, "artist", "radiohead", classify::CLASSICAL, Some(true))
            .await
            .unwrap_or_else(die("member override"));
        assert!(db.delete_user(member).await.unwrap_or_else(die("delete_user")));
        drop(db);
    }

    /// The older readers that sum a duration into an integer: the Dashboard,
    /// Statistics, album and artist pages, sessions, chains, gear and the
    /// Shelf. On Postgres `SUM(bigint)` is NUMERIC and will not decode into an
    /// `i64`; `a_listen_survives_a_round_trip_through_postgres` never saw it
    /// because its one listen has no duration, so every sum was NULL and NULL
    /// is never type-checked. Every listen here has a length.
    #[tokio::test]
    #[ignore = "needs TAPEDECK_TEST_POSTGRES_URL and a reachable server"]
    async fn duration_sums_decode_on_postgres() {
        let url = fresh("sums").await;
        let db = Database::new(&url, Arc::new(SecretBox::test_key()))
            .await
            .unwrap_or_else(|e| panic!("Database::new: {}", crate::logging::error_chain(&e)));
        let uid = db
            .setup_admin("tester", None, "not-a-real-hash")
            .await
            .unwrap_or_else(die("setup_admin"));
        let chain = insert_chain(&db, uid, "Desk").await;
        let now = chrono::Utc::now().timestamp();
        // The app's own writers bind `components` and `overrides` as text,
        // which a Postgres `json` column refused before v0.132.0.
        let equipment = insert_returning_id(
            &db,
            &format!("INSERT INTO equipment (user_id, name, type) VALUES ({uid}, 'Stylus', 'cartridge') RETURNING id"),
        )
        .await;
        let components: Vec<crate::models::ChainComponent> = serde_json::from_str(&format!(
            r#"[{{"type":"source","name":"Turntable","detail":null}},
                {{"type":"transducer","name":"Stylus","detail":null,"equipment_id":{equipment}}}]"#
        ))
        .expect("components parse");
        assert!(db
            .update_chain(uid, chain, "Desk", None, &components, "unknown", None)
            .await
            .unwrap_or_else(die("update_chain")));
        db.create_variant(uid, chain, "Other stylus", &[])
            .await
            .unwrap_or_else(die("create_variant"));

        for (i, title) in ["Xtal", "Tha", "Xtal", "Pulsewidth"].iter().enumerate() {
            let mut play = crate::models::Play::new(
                title.to_string(),
                "Aphex Twin".into(),
                (now - 3_600 + i as i64 * 300) as u64,
                format!("pg-sums-{i}"),
                "test".into(),
            );
            play.album = Some("Selected Ambient Works 85-92".into());
            play.duration = Some(240);
            db.save_scrobble(
                uid,
                &play,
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
            .unwrap_or_else(die("save_scrobble"));
        }
        sqlx::query(
            "UPDATE scrobbles SET chain_id = $1, quality_score = 0.75, genres = '[\"ambient\",\"idm\"]'
              WHERE user_id = $2",
        )
            .bind(chain)
            .bind(uid)
            .execute(&db.pool)
            .await
            .unwrap_or_else(die("chain and quality"));
        db.rebuild_sessions(uid, 1800).await.unwrap_or_else(die("rebuild_sessions"));
        let session: i64 =
            sqlx::query_scalar("SELECT MAX(session_id) FROM scrobbles WHERE user_id = $1")
                .bind(uid)
                .fetch_one(&db.pool)
                .await
                .unwrap_or_else(die("session id"));
        assert!(db.recompute_session(session).await.unwrap_or_else(die("recompute_session")));

        let dash = db
            .get_dashboard_stats(uid, chrono_tz::Tz::UTC, 1)
            .await
            .unwrap_or_else(|e| panic!("get_dashboard_stats: {}", crate::logging::error_chain(&e)));
        println!("dashboard: {}", serde_json::to_value(&dash).unwrap());
        for (after, by_hours) in [(None, false), (Some(0), true)] {
            let ranged = db
                .get_ranged_stats(uid, after, by_hours, &Default::default())
                .await
                .unwrap_or_else(|e| {
                    panic!("get_ranged_stats {by_hours}: {}", crate::logging::error_chain(&e))
                });
            let v = serde_json::to_value(&ranged).unwrap();
            println!(
                "ranged (hours={by_hours}): {}",
                v.to_string().chars().take(400).collect::<String>()
            );
        }
        let album = db
            .album_summary(uid, "Aphex Twin", "Selected Ambient Works 85-92")
            .await
            .unwrap_or_else(die("album_summary"))
            .expect("the album has listens");
        assert_eq!((album.plays, album.seconds), (4, 960));
        let artist = db
            .artist_summary(uid, "Aphex Twin")
            .await
            .unwrap_or_else(die("artist_summary"))
            .expect("the artist has listens");
        assert_eq!((artist.plays, artist.seconds), (4, 960));
        let genres = db
            .genre_play_counts(uid, None, &Default::default())
            .await
            .unwrap_or_else(die("genre_play_counts"));
        assert_eq!(genres.len(), 2, "{genres:?}");
        assert_eq!(genres[0].1, 4);
        db.artists_by_genre(uid).await.unwrap_or_else(die("artists_by_genre"));
        db.listening_coverage(uid).await.unwrap_or_else(die("listening_coverage"));
        db.recording_mbid_coverage(uid).await.unwrap_or_else(die("recording_mbid_coverage"));
        // A member with no listens yet: every SUM is NULL over no rows, which
        // Postgres would not decode into an i64 (tapedeck-e2e #68, mcp-postgres).
        let empty =
            db.create_user("pg-empty", None, "pw", "user").await.unwrap_or_else(die("create_user"));
        let cov = db
            .listening_coverage(empty)
            .await
            .unwrap_or_else(die("listening_coverage, no listens"));
        assert_eq!((cov.plays, cov.with_mbid, cov.with_quality), (0, 0, 0));
        assert_eq!(
            db.genre_coverage(empty).await.unwrap_or_else(die("genre_coverage, no listens")),
            (0, 0)
        );

        // ── Chains, gear and the Shelf ──
        let chains = db.get_chains(uid).await.unwrap_or_else(die("get_chains"));
        assert_eq!(chains.len(), 1);
        assert_eq!(chains[0].components.len(), 2, "components read back through TEXT");
        assert!(
            (chains[0].total_hours - 960.0 / 3_600.0).abs() < 1e-9,
            "{}",
            chains[0].total_hours
        );
        let variants = db.list_variants(uid).await.unwrap_or_else(die("list_variants"));
        assert_eq!(variants.len(), 1);
        db.near_duplicate_chains(uid).await.unwrap_or_else(die("near_duplicate_chains"));
        db.equipment_seconds(uid).await.unwrap_or_else(die("equipment_seconds"));
        let gear = db.get_equipment(uid).await.unwrap_or_else(die("get_equipment"));
        assert_eq!(gear.len(), 1);

        let release = db
            .create_physical(
                uid,
                "vinyl",
                "Aphex Twin",
                "Selected Ambient Works 85-92",
                Some(1992),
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
            .unwrap_or_else(die("create_physical"));
        db.record_physical_play(
            uid,
            release,
            "A",
            now - 600,
            1_200,
            5,
            Some(equipment),
            Some(chain),
        )
        .await
        .unwrap_or_else(die("record_physical_play"));
        db.list_physical(uid, None).await.unwrap_or_else(die("list_physical"));
        db.get_physical(uid, release).await.unwrap_or_else(die("get_physical"));
        let sides = db.side_plays(uid, release).await.unwrap_or_else(die("side_plays"));
        assert_eq!(sides.len(), 1);
        let (hours, n) = db
            .equipment_playback_hours(uid, equipment)
            .await
            .unwrap_or_else(die("equipment_playback_hours"));
        assert_eq!(n, 1);
        assert!((hours - 1_200.0 / 3_600.0).abs() < 1e-9, "{hours}");
        drop(db);
    }

    /// Every read the e2e suite found failing on Postgres at v0.132.2, called
    /// through the function the handler calls, over listens that carry what
    /// the failures needed: audio columns, a track number, a release year, a
    /// skip, a love, a shared chain, a shelf scan.
    ///
    /// Four families, all silent on SQLite: an `INTEGER` column (`BIGINT` here)
    /// read into an `i32`; a bare `1` (`INT4` here) read into an `i64`; a bare
    /// column beside an aggregate, and `max(boolean)`, `GROUP_CONCAT` and
    /// `IS ?`, which Postgres does not have.
    #[tokio::test]
    #[ignore = "needs TAPEDECK_TEST_POSTGRES_URL and a reachable server"]
    async fn the_reads_the_e2e_suite_found_failing_answer_on_postgres() {
        let url = fresh("e2e_reads").await;
        let db = Database::new(&url, Arc::new(SecretBox::test_key()))
            .await
            .unwrap_or_else(die("Database::new"));
        let uid = db
            .setup_admin("tester", None, "not-a-real-hash")
            .await
            .unwrap_or_else(die("setup_admin"));
        let other = insert_returning_id(
            &db,
            "INSERT INTO users (username, password_hash, role, created_at)
             VALUES ('neighbour', 'x', 'user', 0) RETURNING id",
        )
        .await;
        let now = chrono::Utc::now().timestamp();

        let listens = [
            (uid, "Xtal", 1, false),
            (uid, "Tha", 2, false),
            (uid, "Xtal", 1, false),
            (uid, "Pulsewidth", 3, true),
            (other, "Xtal", 1, false),
        ];
        for (i, (user, title, n, skipped)) in listens.iter().enumerate() {
            let mut play = crate::models::Play::new(
                title.to_string(),
                "Aphex Twin".into(),
                (now - 3_600 + i as i64 * 300) as u64,
                format!("pg-e2e-{i}"),
                "test".into(),
            );
            play.album = Some("Selected Ambient Works 85-92".into());
            play.duration = Some(240);
            play.track_number = Some(*n);
            db.save_scrobble(
                *user,
                &play,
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
            .unwrap_or_else(die("save_scrobble"));
            if *skipped {
                sqlx::query("UPDATE scrobbles SET skipped = TRUE WHERE source_id = $1")
                    .bind(format!("pg-e2e-{i}"))
                    .execute(&db.pool)
                    .await
                    .unwrap_or_else(die("skip"));
            }
        }
        sqlx::query(
            "UPDATE scrobbles SET codec = 'flac', bitrate = 1411, sample_rate = 44100,
                    bit_depth = 16, channels = 2, is_lossless = TRUE, release_year = 1992,
                    artwork_url = 'https://covers.test/saw.jpg'",
        )
        .execute(&db.pool)
        .await
        .unwrap_or_else(die("audio columns"));
        // The neighbour's listens go through a shared chain, which is what
        // Patch reads.
        let shared = insert_chain(&db, other, "Lounge").await;
        sqlx::query("UPDATE signal_chains SET shared = TRUE WHERE id = $1")
            .bind(shared)
            .execute(&db.pool)
            .await
            .unwrap_or_else(die("share chain"));
        sqlx::query("UPDATE scrobbles SET chain_id = $1 WHERE user_id = $2")
            .bind(shared)
            .bind(other)
            .execute(&db.pool)
            .await
            .unwrap_or_else(die("chain the neighbour"));

        // `INTEGER` → `BIGINT`, read into `i32`.
        let history = db
            .get_recent_scrobbles(uid, 50, 0, None, None, None, None, None, None)
            .await
            .unwrap_or_else(die("get_recent_scrobbles (History, export)"));
        assert!(history.iter().any(|r| r.bitrate == Some(1411) && r.track_number == Some(1)));
        let album = db
            .album_summary(uid, "Aphex Twin", "Selected Ambient Works 85-92")
            .await
            .unwrap_or_else(die("album_summary"))
            .expect("the album has plays");
        assert_eq!(album.year, Some(1992));
        let tracks = db
            .album_tracks(uid, "Aphex Twin", "Selected Ambient Works 85-92")
            .await
            .unwrap_or_else(die("album_tracks"));
        assert_eq!(tracks.first().map(|t| (t.title.as_str(), t.plays)), Some(("Xtal", 2)));
        assert_eq!(tracks.first().and_then(|t| t.sample_rate), Some(44100));
        let albums = db
            .artist_albums(uid, "Aphex Twin", None, 10)
            .await
            .unwrap_or_else(die("artist_albums"));
        assert_eq!(albums.first().and_then(|a| a.year), Some(1992));
        let (rows, _, _) = db
            .artist_dossier_rows(uid, "Aphex Twin", 100)
            .await
            .unwrap_or_else(die("artist_dossier_rows"));
        assert!(rows.iter().any(|l| l.track_number == Some(2)));
        let rows = db
            .get_listen_rows(uid, None, 100, &Default::default())
            .await
            .unwrap_or_else(die("get_listen_rows (personality)"));
        assert_eq!(rows.len(), 3, "skips are not listens");

        // Bare columns beside aggregates, and `max(boolean)`.
        db.tracks_with_split_attribution(uid)
            .await
            .unwrap_or_else(die("tracks_with_split_attribution (sanitiser)"));
        db.loved_but_unplayed(uid, 10).await.unwrap_or_else(die("loved_but_unplayed"));
        let top = db
            .artist_top_tracks(uid, "Aphex Twin", 10)
            .await
            .unwrap_or_else(die("artist_top_tracks"));
        assert_eq!(
            top.first().map(|t| (t.title.as_str(), t.plays, t.is_lossless)),
            Some(("Xtal", 2, Some(true)))
        );
        let list = db
            .album_track_list(uid, "Aphex Twin", "Selected Ambient Works 85-92")
            .await
            .unwrap_or_else(die("album_track_list (lyric reader)"));
        assert_eq!(list.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(), ["Xtal", "Tha"]);
        let skipped = db.most_skipped(uid, 10).await.unwrap_or_else(die("most_skipped"));
        assert_eq!(skipped, [("Pulsewidth".to_string(), "Aphex Twin".to_string(), 1)]);
        db.artists_with_featured_credits(uid)
            .await
            .unwrap_or_else(die("artists_with_featured_credits (sanitiser)"));
        let (decks, _) = db
            .patch_artist_context(uid, "Aphex Twin")
            .await
            .unwrap_or_else(die("patch_artist_context"));
        assert_eq!(
            decks.iter().map(|d| d.plays).collect::<Vec<_>>(),
            [1],
            "the neighbour's one shared play"
        );

        // `GROUP_CONCAT`, and `0 AS mine` read into an `i64`.
        db.patch_artists(uid, 10, None).await.unwrap_or_else(die("patch_artists"));
        db.count_tracks_wanting_language()
            .await
            .unwrap_or_else(die("count_tracks_wanting_language"));
        // A session's own read: a subquery join with no `ON`.
        db.rebuild_sessions(uid, 1800).await.unwrap_or_else(die("rebuild_sessions"));
        let session: i64 =
            sqlx::query_scalar("SELECT MAX(session_id) FROM scrobbles WHERE user_id = $1")
                .bind(uid)
                .fetch_one(&db.pool)
                .await
                .unwrap_or_else(die("session id"));
        assert!(db.get_session(uid, session).await.unwrap_or_else(die("get_session")).is_some());
        db.instance_pulse(now - 86_400).await.unwrap_or_else(die("instance_pulse"));

        // A bare `1` read into an `i64`.
        let entity = db
            .upsert_entity("release", "Selected Ambient Works 85-92", "Aphex Twin", None)
            .await
            .unwrap_or_else(die("upsert_entity"));
        db.set_love(uid, entity, true).await.unwrap_or_else(die("set_love"));
        assert!(db.is_loved(uid, entity).await.unwrap_or_else(die("is_loved")));
        let loves = db.loves_detailed(uid).await.unwrap_or_else(die("loves_detailed (Loved page)"));
        assert_eq!(
            loves.first().map(|l| (l.plays, l.artwork_url.as_deref())),
            Some((3, Some("https://covers.test/saw.jpg")))
        );
        assert_eq!(
            db.credited_spelling(uid, "Aphex Twin").await.unwrap_or_else(die("credited_spelling")),
            None
        );
        let heard = db
            .artists_in_history(uid, &["Aphex Twin".into(), "Squarepusher".into()])
            .await
            .unwrap_or_else(die("artists_in_history"));
        assert_eq!(heard, ["Aphex Twin"]);

        // SQLite's null-safe `IS ?`.
        let shelf = db
            .create_physical(
                uid,
                "vinyl",
                "Aphex Twin",
                "Selected Ambient Works 85-92",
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
            .unwrap_or_else(die("create_physical"));
        for position in 0..2 {
            db.add_physical_image(
                uid,
                shelf,
                "front",
                "upload",
                None,
                None,
                Some("shelf/x.png"),
                Some("image/png"),
                Some(1),
                None,
                position,
                None,
            )
            .await
            .unwrap_or_else(die("add_physical_image"));
        }
        drop(db);
    }

    /// A chart ranks tied rows the same whatever its `LIMIT`. Postgres hands
    /// ties back in whatever order its sort left them, which differed between
    /// the API's `LIMIT 4` and the page's longer list (tapedeck-pr build 28).
    #[tokio::test]
    #[ignore = "needs TAPEDECK_TEST_POSTGRES_URL and a reachable server"]
    async fn chart_ties_rank_the_same_at_any_limit() {
        let url = fresh("chart_ties").await;
        let db = Database::new(&url, Arc::new(SecretBox::test_key()))
            .await
            .unwrap_or_else(die("Database::new"));
        let uid = db
            .setup_admin("tester", None, "not-a-real-hash")
            .await
            .unwrap_or_else(die("setup_admin"));
        let now = chrono::Utc::now().timestamp();
        for (i, artist) in ["Hh", "Bb", "Gg", "Aa", "Ff", "Cc", "Ee", "Dd"].iter().enumerate() {
            let play = crate::models::Play::new(
                "One".into(),
                artist.to_string(),
                (now - 3_600 + i as i64 * 60) as u64,
                format!("pg-tie-{i}"),
                "test".into(),
            );
            db.save_scrobble(
                uid,
                &play,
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
            .unwrap_or_else(die("save_scrobble"));
        }
        for kind in ["artists", "tracks"] {
            let names = |rows: Vec<crate::db::ChartRow>| -> Vec<String> {
                rows.into_iter().map(|r| r.sub.unwrap_or(r.name)).collect()
            };
            let short = names(
                db.top_chart(uid, kind, None, 4, false, 0).await.unwrap_or_else(die("top_chart 4")),
            );
            let long = names(
                db.top_chart(uid, kind, None, 50, false, 0)
                    .await
                    .unwrap_or_else(die("top_chart 50")),
            );
            assert_eq!(
                short,
                long[..4],
                "{kind}: the first four differ between LIMIT 4 and LIMIT 50"
            );
            assert_eq!(
                long,
                ["Aa", "Bb", "Cc", "Dd", "Ee", "Ff", "Gg", "Hh"],
                "{kind}: ties break on the key"
            );
        }
        drop(db);
    }

    /// Derived sessions on Postgres (#102), end to end: the plpgsql trigger marks
    /// every write, the settler groups three listens a few minutes apart into
    /// one session of three (#129 was every listen after a session's first left
    /// in none), a late listen lands where it was played, merge and split are
    /// edge marks that outlive a change of gap and keep names, and a delete that
    /// empties a session removes it.
    #[tokio::test]
    #[ignore = "needs TAPEDECK_TEST_POSTGRES_URL and a reachable server"]
    async fn sessions_are_derived_and_settle_on_postgres() {
        let url = fresh("sessions_derived").await;
        let db = Database::new(&url, Arc::new(SecretBox::test_key()))
            .await
            .unwrap_or_else(die("Database::new"));
        let uid = db
            .setup_admin("tester", None, "not-a-real-hash")
            .await
            .unwrap_or_else(die("setup_admin"));
        let save = |title: &str, ts: i64| {
            let mut p = crate::models::Play::new(
                title.into(),
                "Aphex Twin".into(),
                ts as u64,
                format!("pg-s-{ts}"),
                "test".into(),
            );
            p.duration = Some(200);
            p
        };
        let start = 1_760_000_000_i64;
        for i in 0..3 {
            let p = save(&format!("t{i}"), start + i * 240);
            db.save_scrobble(uid, &p, None, None, None, None, None, None, None, Default::default())
                .await
                .unwrap_or_else(die("save_scrobble"));
        }
        let marked: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM session_dirty WHERE user_id = $1")
                .bind(uid)
                .fetch_one(&db.pool)
                .await
                .unwrap_or_else(die("read marks"));
        assert!(marked > 0, "the trigger marked the hours written");

        db.settle_sessions_now(uid).await.unwrap_or_else(die("settle"));
        let s = db.list_sessions(uid, 50, 0).await.unwrap_or_else(die("list_sessions"));
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].track_count, 3);
        assert_eq!(s[0].ended_at, Some(start + 480 + 200), "ended_at is the last listen's end");
        assert_eq!(db.unsettled_session_hours(uid).await.unwrap_or_else(die("unsettled")), 0);
        let first = s[0].id;

        // A second sitting two hours on, then a late listen inside the first.
        for (title, ts) in [("u0", start + 7200), ("u1", start + 7400), ("late", start + 100)] {
            let p = save(title, ts);
            db.save_scrobble(uid, &p, None, None, None, None, None, None, None, Default::default())
                .await
                .unwrap_or_else(die("save_scrobble"));
        }
        db.settle_sessions_now(uid).await.unwrap_or_else(die("settle"));
        let s = db.list_sessions(uid, 50, 0).await.unwrap_or_else(die("list_sessions"));
        assert_eq!(s.iter().map(|s| s.track_count).collect::<Vec<_>>(), vec![2, 4]);
        assert_eq!(s[1].id, first, "the late listen joined the sitting it was played in");
        let second = s[0].id;

        // Name the first, merge, then regroup by a day: still one, still named.
        db.set_session_title(uid, first, Some("Morning"))
            .await
            .unwrap_or_else(die("set_session_title"));
        let merged = db
            .merge_sessions(uid, &[first, second])
            .await
            .unwrap_or_else(die("merge_sessions"))
            .expect("both are the caller's");
        assert_eq!(merged, first);
        db.rebuild_sessions(uid, 600).await.unwrap_or_else(die("rebuild_sessions"));
        let s = db.list_sessions(uid, 50, 0).await.unwrap_or_else(die("list_sessions"));
        assert_eq!(s.len(), 1, "the join outlives a smaller gap");
        assert_eq!(s[0].title.as_deref(), Some("Morning"));
        assert_eq!(s[0].track_count, 6);

        // Split at the second sitting's first listen, then delete what was split off.
        let listens =
            db.session_scrobbles(uid, first).await.unwrap_or_else(die("session_scrobbles"));
        let tail = db
            .split_session(uid, first, listens[4].id)
            .await
            .unwrap_or_else(die("split_session"))
            .expect("a split mid-session");
        assert_eq!(db.list_sessions(uid, 50, 0).await.unwrap_or_else(die("list")).len(), 2);
        for l in &listens[4..] {
            db.delete_scrobble(uid, l.id).await.unwrap_or_else(die("delete_scrobble"));
        }
        db.settle_sessions_now(uid).await.unwrap_or_else(die("settle"));
        let s = db.list_sessions(uid, 50, 0).await.unwrap_or_else(die("list_sessions"));
        assert_eq!(s.len(), 1);
        assert!(s.iter().all(|s| s.id != tail), "the emptied session is gone");
        let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sessions WHERE id = $1")
            .bind(tail)
            .fetch_one(&db.pool)
            .await
            .unwrap_or_else(die("read sessions"));
        assert_eq!(left, 0);

        // The gap preview reads the same history.
        let rows = db.session_preview_rows(uid).await.unwrap_or_else(die("session_preview_rows"));
        assert_eq!(rows.len(), 4);
        drop(db);
    }

    /// A sitting with a play on its timeline reads on Postgres (#127): the
    /// timeline's visibility flag is a CASE, INT4 there, read as an i64. A
    /// second sitting while one runs is a unique violation the handler can
    /// tell apart, not an error text that only SQLite words as "UNIQUE" (#128).
    /// And the album-art check, the same CASE shape, answers.
    #[tokio::test]
    #[ignore = "needs TAPEDECK_TEST_POSTGRES_URL and a reachable server"]
    async fn a_sitting_with_plays_reads_and_a_second_is_a_unique_violation() {
        let url = fresh("spool_reads").await;
        let db = Database::new(&url, Arc::new(SecretBox::test_key()))
            .await
            .unwrap_or_else(die("Database::new"));
        let uid = db
            .setup_admin("tester", None, "not-a-real-hash")
            .await
            .unwrap_or_else(die("setup_admin"));
        let uuid =
            db.start_spool(uid, Some("Evening"), &[], &[]).await.unwrap_or_else(die("start_spool"));
        let second = db.start_spool(uid, Some("Again"), &[], &[]).await;
        let e = second.expect_err("a second running sitting is refused");
        assert!(crate::db::is_unique_violation(&e), "{}", crate::logging::error_chain(&e));

        let play = crate::models::Play::new(
            "One".into(),
            "Somebody".into(),
            chrono::Utc::now().timestamp() as u64,
            "pg-spool-1".into(),
            "test".into(),
        );
        db.save_scrobble(uid, &play, None, None, None, None, None, None, None, Default::default())
            .await
            .unwrap_or_else(die("save_scrobble"));
        sqlx::query("UPDATE scrobbles SET joint_session_id = $1 WHERE user_id = $2")
            .bind(&uuid)
            .bind(uid)
            .execute(&db.pool)
            .await
            .unwrap_or_else(die("put the play on the timeline"));
        let detail = db
            .spool_detail(&uuid, uid)
            .await
            .unwrap_or_else(die("spool_detail"))
            .expect("the host sees their sitting");
        let json = serde_json::to_value(&detail).expect("serialise");
        assert!(
            json.to_string().contains("pg-spool-1") || json.to_string().contains("\"One\""),
            "{json}"
        );

        assert!(!db
            .album_art_held(uid, "Somebody", "Nothing")
            .await
            .unwrap_or_else(die("album_art_held")));
        drop(db);
    }

    /// #164: a late start and its undo, on Postgres: the stamp, the stats
    /// mark and the deletes.
    #[tokio::test]
    #[ignore = "needs TAPEDECK_TEST_POSTGRES_URL and a reachable server"]
    async fn a_late_spool_starts_and_undoes_on_postgres() {
        let url = fresh("spool_late").await;
        let db = Database::new(&url, Arc::new(SecretBox::test_key()))
            .await
            .unwrap_or_else(die("Database::new"));
        let uid = db
            .setup_admin("tester", None, "not-a-real-hash")
            .await
            .unwrap_or_else(die("setup_admin"));
        let now = chrono::Utc::now().timestamp();
        let play = crate::models::Play::new(
            "Earlier".into(),
            "Somebody".into(),
            (now - 600) as u64,
            "pg-late-1".into(),
            "test".into(),
        );
        db.save_scrobble(uid, &play, None, None, None, None, None, None, None, Default::default())
            .await
            .unwrap_or_else(die("save_scrobble"));
        let uuid = db
            .start_spool_from(uid, None, &[], &["Colin".into()], Some(now - 900))
            .await
            .unwrap_or_else(die("start_spool_from"));
        let joint: Option<String> =
            sqlx::query_scalar("SELECT joint_session_id FROM scrobbles WHERE user_id = $1")
                .bind(uid)
                .fetch_one(&db.pool)
                .await
                .unwrap_or_else(die("read the stamp"));
        assert_eq!(joint.as_deref(), Some(uuid.as_str()));
        assert!(db.undo_spool(&uuid, uid).await.unwrap_or_else(die("undo_spool")));
        let left: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM scrobbles WHERE joint_session_id IS NOT NULL")
                .fetch_one(&db.pool)
                .await
                .unwrap_or_else(die("count"));
        assert_eq!(left, 0);
        drop(db);
    }

    /// The backfill itself, not only its queries: newest first, past a head
    /// of answered tracks, and back to the top at the end (#150). The same
    /// walk the SQLite test takes, with the lyrics cache in this database as
    /// it is on a Postgres instance.
    #[tokio::test]
    #[ignore = "needs TAPEDECK_TEST_POSTGRES_URL and a reachable server"]
    async fn the_lyrics_backfill_walks_the_queue_on_postgres() {
        let url = fresh("lyrics_queue").await;
        let db = Database::new(&url, Arc::new(SecretBox::test_key()))
            .await
            .unwrap_or_else(die("Database::new"));
        let pool = db.pool.clone();
        crate::enrich::lyrics_queue_check::walk(&db, pool).await;
    }

    /// #147: on Postgres only a track's first listen got its words. Every step
    /// the lyrics backfill takes for two listens of two tracks, in order.
    #[tokio::test]
    #[ignore = "needs TAPEDECK_TEST_POSTGRES_URL and a reachable server"]
    async fn the_lyrics_backfill_reaches_every_track_on_postgres() {
        let url = fresh("lyrics_backfill").await;
        let db = Database::new(&url, Arc::new(SecretBox::test_key()))
            .await
            .unwrap_or_else(die("Database::new"));
        let uid = db
            .setup_admin("tester", None, "not-a-real-hash")
            .await
            .unwrap_or_else(die("setup_admin"));
        for (i, (title, artist)) in
            [("Xtal", "Aphex Twin"), ("Windowlicker", "Aphex Twin")].iter().enumerate()
        {
            let mut play = crate::models::Play::new(
                (*title).into(),
                (*artist).into(),
                1_700_000_000 + i as u64 * 600,
                format!("pg-lyrics-{i}"),
                "test".into(),
            );
            play.duration = Some(290);
            db.save_scrobble(
                uid,
                &play,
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
            .unwrap_or_else(die("save_scrobble"));
        }

        let wanting =
            db.tracks_wanting_language(160, 0).await.unwrap_or_else(die("tracks_wanting_language"));
        let mut titles: Vec<&str> = wanting.iter().map(|c| c.title.as_str()).collect();
        titles.sort();
        assert_eq!(titles, ["Windowlicker", "Xtal"], "both tracks wait for words");
        assert_eq!(db.count_tracks_wanting_language().await.unwrap_or_else(die("count")), 2);
        let keys: Vec<String> = wanting.iter().map(|c| c.key.clone()).collect();
        db.library_refs_for_tracks(&keys).await.unwrap_or_else(die("library_refs_for_tracks"));

        let lyrics = crate::lyrics::LyricsClient::new(db.pool.clone(), crate::lyrics::HOME)
            .await
            .unwrap_or_else(|e| panic!("LyricsClient::new: {e}"));
        for c in &wanting {
            lyrics
                .set_words(&c.artist, &c.title, Some("one line\nanother"), None)
                .await
                .unwrap_or_else(die("set_words"));
            db.set_track_language(&c.artist, &c.title, "en", "lyrics")
                .await
                .unwrap_or_else(die("set_track_language"));
        }
        let mut held = lyrics.keys_with_lyrics().await;
        held.sort();
        assert_eq!(held, ["aphex twin|windowlicker", "aphex twin|xtal"]);

        // Every read of the stored words answers "nothing" on an error, so a
        // type Postgres refuses would look like a track without words.
        for c in &wanting {
            let what = format!("{} - {}", c.artist, c.title);
            assert!(
                matches!(
                    lyrics.cached(&c.artist, &c.title).await,
                    Some(crate::lyrics::Found::Lyrics { .. })
                ),
                "cached: {what}"
            );
            assert!(
                lyrics.words_for(uid, &c.artist, &c.title).await.is_some(),
                "words_for: {what}"
            );
            assert!(lyrics.held(&c.artist, &c.title).await.is_some(), "held: {what}");
            assert_eq!(
                lyrics.source_of(&c.artist, &c.title).await.as_deref(),
                Some("You"),
                "source_of: {what}"
            );
        }
        let tracks: Vec<(String, String)> =
            wanting.iter().map(|c| (c.artist.clone(), c.title.clone())).collect();
        assert_eq!(lyrics.states_for(&tracks).await.len(), 2, "states_for");
        assert!(lyrics.coverage().await.is_some(), "coverage");
        assert_eq!(
            db.count_tracks_wanting_language().await.unwrap_or_else(die("count")),
            0,
            "both settled"
        );

        // A listener's own library words (#137) read back as theirs.
        let other =
            db.create_user("other", None, "x", "member").await.unwrap_or_else(die("create_user"));
        lyrics
            .remember_library(
                other,
                "Aphex Twin",
                "Xtal",
                Some("their own words".into()),
                None,
                "Jellyfin",
            )
            .await
            .unwrap_or_else(die("remember_library"));
        assert!(lyrics.library_settled(other, "Aphex Twin", "Xtal").await, "library_settled");
        let theirs =
            lyrics.words_for(other, "Aphex Twin", "Xtal").await.expect("words_for, library");
        assert!(
            matches!(theirs.whose, crate::lyrics::Whose::Own),
            "their own library's words come first"
        );
        lyrics
            .remember_library_miss(other, "Aphex Twin", "Windowlicker")
            .await
            .unwrap_or_else(die("library_miss"));
        drop(db);
    }

    /// #154 on Postgres: names, the automatic fold, the live landing,
    /// confirm and undo.
    #[tokio::test]
    #[ignore = "needs TAPEDECK_TEST_POSTGRES_URL and a reachable server"]
    async fn artist_aliases_work_on_postgres() {
        const LEE: &str = "a916f0a8-6210-4e05-ada5-e80216a615f4";
        let url = fresh("aliases").await;
        let db = Database::new(&url, Arc::new(SecretBox::test_key()))
            .await
            .unwrap_or_else(|e| panic!("Database::new: {}", crate::logging::error_chain(&e)));
        let uid = db
            .setup_admin("tester", None, "not-a-real-hash")
            .await
            .unwrap_or_else(die("setup_admin"));
        let save = |artist: &'static str, mbid: Option<&'static str>, ts: u64| {
            let mut p = crate::models::Play::new(
                format!("t{ts}"),
                artist.into(),
                ts,
                format!("pg-al-{ts}"),
                "test".into(),
            );
            p.mbid_artist = mbid.map(|m| vec![m.to_string()]);
            p
        };
        for (i, (a, m)) in [
            ("이문세", Some(LEE)),
            ("이문세", Some(LEE)),
            ("Lee Moon Sae", Some(LEE)),
            ("Moon Sae Lee", None),
        ]
        .into_iter()
        .enumerate()
        {
            let p = save(a, m, 1_760_000_000 + i as u64 * 3_600);
            db.save_scrobble(uid, &p, None, None, None, None, None, None, None, Default::default())
                .await
                .unwrap_or_else(die("save_scrobble"));
        }
        assert_eq!(db.artists_needing_names(10).await.unwrap_or_else(die("needing")), [LEE]);
        let raw = std::fs::read_to_string(format!(
            "{}/src/fixtures/mb_artist_aliases_lee_moon_sae.json",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap_or_else(|e| panic!("fixture: {e}"));
        let names = crate::musicbrainz::parse_artist_names(
            &serde_json::from_str(&raw).unwrap_or_else(|e| panic!("{e}")),
        );
        db.store_artist_names(LEE, &names).await.unwrap_or_else(die("store_artist_names"));
        db.group_artist_names(None).await.unwrap_or_else(die("group"));
        assert_eq!(db.apply_artist_aliases(None).await.unwrap_or_else(die("apply")), 1);
        assert_eq!(db.group_artist_names(None).await.unwrap_or_else(die("group again")), 0);
        let p = save("Lee Moon Sae", Some(LEE), 1_760_100_000);
        db.save_scrobble(uid, &p, None, None, None, None, None, None, None, Default::default())
            .await
            .unwrap_or_else(die("save live"));
        let count = |key: &'static str| {
            let db = &db;
            async move {
                let n: i64 = sqlx::query_scalar(&crate::sql!(
                    "SELECT COUNT(*) FROM scrobble_artists WHERE artist_key = ?"
                ))
                .bind(key)
                .fetch_one(&db.pool)
                .await
                .unwrap_or_else(die("count"));
                n
            }
        };
        assert_eq!(count("이문세").await, 4);
        let s = db.artist_alias_suggestions(uid).await.unwrap_or_else(die("suggestions"));
        assert_eq!(s.len(), 1);
        assert_eq!(
            db.confirm_artist_alias(uid, "Moon Sae Lee", "이문세")
                .await
                .unwrap_or_else(die("confirm")),
            Ok(1)
        );
        assert_eq!(db.artist_aliases(uid).await.unwrap_or_else(die("list")).len(), 2);
        assert_eq!(
            db.remove_artist_alias(uid, "Lee Moon Sae").await.unwrap_or_else(die("undo")),
            Some(2)
        );
        db.reject_artist_alias(uid, "Somebody", "이문세").await.unwrap_or_else(die("reject"));
        assert_eq!(count("이문세").await, 3);
        assert_eq!(
            db.credited_spelling(uid, "Moon Sae Lee")
                .await
                .unwrap_or_else(die("resolve"))
                .as_deref(),
            Some("이문세")
        );
    }

    /// The duplicate check's artist and time rules, on Postgres' own `LOWER`,
    /// `LIKE` and typed parameters: a renderer's copy joins the app's.
    #[tokio::test]
    #[ignore = "needs TAPEDECK_TEST_POSTGRES_URL and a reachable server"]
    async fn a_renderers_copy_of_a_play_is_the_same_listen_on_postgres() {
        let url = fresh("renderer_copy").await;
        let db =
            Database::new(&url, Arc::new(SecretBox::test_key())).await.unwrap_or_else(die("open"));
        let uid = db.create_user("two", None, "pw", "user").await.unwrap_or_else(die("user"));
        let save = |title: &str, artist: &str, at: u64, source: &str, tag: &str| {
            let id = format!("{source}-uuid:FF98-{tag}-{at}");
            let mut p =
                crate::models::Play::new(title.into(), artist.into(), at, id, source.into());
            p.duration = Some(221);
            let db = &db;
            async move {
                let d = crate::db::ListenDisposition::LIVE;
                db.save_scrobble(uid, &p, None, None, None, None, None, None, None, d)
                    .await
                    .unwrap_or_else(die("save"))
            }
        };
        let t0 = 1_700_000_000;
        assert!(save("우산", "Epik High", t0, "app", "scrobble").await);
        assert!(!save("우산", "Epik High, Younha", t0 + 4, "upnp", "scrobble").await);
        assert!(save("Two", "Ólafur, 50% Off", t0 + 1_083, "upnp", "joined").await);
        assert!(!save("Two", "Ólafur", t0 + 1_000, "app", "scrobble").await);
        assert!(save("Three", "A", t0 + 2_000, "app", "scrobble").await);
        assert!(!save("Three", "A", t0 + 2_083, "upnp", "joined").await);
        assert!(save("Three", "B", t0 + 2_005, "app", "scrobble").await);
        assert!(save("Three", "A", t0 + 2_300, "upnp", "joined").await);
    }

    /// v0.139.0's one-time requeue on Postgres: the cache deletes, the
    /// correlated UPDATE and the marker written in the same transaction.
    #[tokio::test]
    #[ignore = "needs TAPEDECK_TEST_POSTGRES_URL and a reachable server"]
    async fn the_misses_requeue_runs_once_on_postgres() {
        let url = fresh("requeue").await;
        let db = Database::new(&url, Arc::new(SecretBox::test_key()))
            .await
            .unwrap_or_else(|e| panic!("Database::new: {}", crate::logging::error_chain(&e)));
        let uid = db
            .setup_admin("tester", None, "not-a-real-hash")
            .await
            .unwrap_or_else(die("setup_admin"));
        let mb = crate::musicbrainz::MusicBrainzClient::new(Default::default(), db.pool.clone())
            .await
            .unwrap_or_else(|e| panic!("mb: {e}"));
        mb.initialize_schema().await.unwrap_or_else(|e| panic!("mb schema: {e}"));
        let _lyrics = crate::lyrics::LyricsClient::new(db.pool.clone(), crate::lyrics::HOME)
            .await
            .unwrap_or_else(|e| panic!("LyricsClient::new: {e}"));
        sqlx::query(&crate::sql!(
            "INSERT INTO musicbrainz_cache (track_mbid, track_title, artist_name, fetched_at) VALUES (NULL, 'Missed', 'Ilse Varga', 1)"
        ))
        .execute(&db.pool)
        .await
        .unwrap_or_else(die("mb row"));
        let mut play = crate::models::Play::new(
            "Glasswing".into(),
            "Ilse Varga".into(),
            1_760_000_000,
            "pg-rq-1".into(),
            "test".into(),
        );
        play.album = Some("Lowland Hours".into());
        db.save_scrobble(uid, &play, None, None, None, None, None, None, None, Default::default())
            .await
            .unwrap_or_else(die("save_scrobble"));
        sqlx::query(&crate::sql!("UPDATE scrobbles SET credit_source = 'album-miss'"))
            .execute(&db.pool)
            .await
            .unwrap_or_else(die("mark"));
        db.requeue_match_misses_once(&db.pool).await;
        let left: i64 = sqlx::query_scalar(&crate::sql!("SELECT COUNT(*) FROM musicbrainz_cache"))
            .fetch_one(&db.pool)
            .await
            .unwrap_or_else(die("count"));
        assert_eq!(left, 0);
        assert_eq!(db.albums_needing_lookup(10).await.unwrap_or_else(die("queue")).len(), 1);
        assert_eq!(
            db.get_app_setting("match_misses_requeued")
                .await
                .unwrap_or_else(die("marker"))
                .as_deref(),
            Some("1")
        );
    }

    /// #178 on Postgres: a concert is saved, changed, listed and deleted, and
    /// its listens find their way back to it.
    #[tokio::test]
    #[ignore = "needs TAPEDECK_TEST_POSTGRES_URL and a reachable server"]
    async fn the_radar_works_on_postgres() {
        use crate::radar::{Named, Prefs, Release, Settings};
        let db =
            Database::new(&fresh("radar").await, Arc::new(SecretBox::test_key())).await.unwrap();
        let uid = db.setup_admin("tester", None, "h").await.unwrap();
        let mbid = "11111111-2222-4333-8444-555555555555";
        let mut prefs = Prefs {
            settings: Settings { enabled: true, ..Settings::default() },
            followed: vec![Named { mbid: mbid.into(), name: "Low Water".into() }],
            muted: vec![],
        };
        db.set_radar_prefs(uid, &prefs).await.unwrap();
        assert_eq!(db.radar_stale_users(1).await.unwrap(), [uid]);
        assert_eq!(crate::radar::track(&db, uid).await.unwrap(), 1);
        assert!(db.radar_stale_users(1).await.unwrap().is_empty());
        let q = db.radar_queue().await.unwrap();
        assert_eq!((q.len(), q[0].followed, q[0].checked_at), (1, 1, None));

        db.radar_tried(mbid, "Low Water", 5).await.unwrap();
        let r =
            Release { mbid: "r".into(), date: "2027".into(), found_at: 5, ..Default::default() };
        db.radar_keep(mbid, std::slice::from_ref(&r), &[], 6).await.unwrap();
        assert_eq!(db.radar_known(mbid).await.unwrap().unwrap().0, [r]);
        assert_eq!(db.radar_artists(uid).await.unwrap()[0].checked_at, Some(6));
        db.radar_due(mbid).await.unwrap();
        assert_eq!(db.radar_queue().await.unwrap()[0].checked_at, None);

        db.set_radar_item(uid, "r", Some(("snoozed", Some("2027-01-01")))).await.unwrap();
        db.set_radar_item(uid, "r", Some(("dismissed", None))).await.unwrap();
        let items = db.radar_items(uid).await.unwrap();
        assert_eq!(
            (items.len(), items[0].state.as_str(), items[0].until.as_deref()),
            (1, "dismissed", None)
        );
        db.set_radar_item(uid, "r", None).await.unwrap();
        assert!(db.radar_items(uid).await.unwrap().is_empty());
        assert!(db.heard_since(uid, 0).await.unwrap().is_empty());
        assert!(db.shelf_titles(uid).await.unwrap().is_empty());
        assert!(db.artist_times(uid).await.unwrap().is_empty());

        // Nobody watches them now, so nothing is kept about them.
        prefs.followed.clear();
        db.set_radar_prefs(uid, &prefs).await.unwrap();
        crate::radar::track(&db, uid).await.unwrap();
        assert!(db.radar_known(mbid).await.unwrap().is_none());
    }

    /// Custom scoring from preview to removal (#181).
    #[tokio::test]
    #[ignore = "needs TAPEDECK_TEST_POSTGRES_URL and a reachable server"]
    async fn a_members_script_works_on_postgres() {
        let db =
            Database::new(&fresh("script").await, Arc::new(SecretBox::test_key())).await.unwrap();
        crate::db::scripts::check(db).await;
    }

    #[tokio::test]
    #[ignore = "needs TAPEDECK_TEST_POSTGRES_URL and a reachable server"]
    async fn concerts_work_on_postgres() {
        use crate::db::concerts::{ActDraft, ConcertDraft, SongDraft, SOURCE};
        let url = fresh("concerts").await;
        let db = Database::new(&url, Arc::new(SecretBox::test_key())).await.unwrap();
        let uid = db.setup_admin("tester", None, "h").await.unwrap();
        let now = Database::now_secs();
        let song = |id, title: &str| SongDraft { id, title: title.into(), ..Default::default() };
        let mut draft = ConcertDraft {
            kind: "show".into(),
            date: "2026-03-14".into(),
            tz: "Europe/Berlin".into(),
            starts_at: now - 90_000,
            plan: "going".into(),
            acts: vec![ActDraft {
                name: "Ilse Varga".into(),
                role: "headliner".into(),
                starts: None,
                songs: vec![song(None, "One"), song(None, "Two")],
            }],
            ..Default::default()
        };
        let (id, _) = db.save_concert(uid, None, &draft).await.unwrap().unwrap();
        let songs = db.concert_songs(uid, Some(id)).await.unwrap();
        let mut p = crate::models::Play::new(
            "One".into(),
            "Ilse Varga".into(),
            (now - 80_000) as u64,
            format!("concert-{id}-{}", songs[0].id),
            SOURCE.into(),
        );
        let how = crate::db::ListenDisposition::default();
        db.save_scrobble(uid, &p, None, None, None, None, None, None, None, how).await.unwrap();
        let listen = db.existing_id(uid, &p.source_id, SOURCE).await.unwrap().unwrap();
        db.link_concert_song(id, songs[0].id, listen).await.unwrap();
        (p.source_id, p.source_name, p.timestamp) =
            ("home".into(), "test".into(), (now - 200_000) as u64);
        db.save_scrobble(uid, &p, None, None, None, None, None, None, None, how).await.unwrap();

        assert_eq!(db.concerts_of(uid, &[listen]).await.unwrap()[0].id, id);
        assert_eq!(db.own_songs(uid, "Ilse Varga").await.unwrap().len(), 1);
        assert_eq!(db.plays_around(uid, "Ilse Varga", 0, now).await.unwrap().len(), 1);
        assert_eq!(db.concert_acts(uid, None).await.unwrap().len(), 1);
        db.set_ticket_file(uid, id, Some("tickets/1/a.pdf")).await.unwrap();
        draft.acts[0].songs = vec![song(None, "Three")];
        let (_, lost) = db.save_concert(uid, Some(id), &draft).await.unwrap().unwrap();
        assert_eq!(lost, [listen]);
        let (_, file) = db.delete_concert(uid, id).await.unwrap().unwrap();
        assert_eq!(file.as_deref(), Some("tickets/1/a.pdf"), "a save leaves the file alone");
        assert!(db.concerts(uid).await.unwrap().is_empty());
    }

    /// #155 and #153 on Postgres: the history filter with every field bound
    /// (each parameter sits beside an IS NULL), the facets' UNION, the
    /// filter-driven chain update, a deck re-tag and delete-last's listing.
    #[tokio::test]
    #[ignore = "needs TAPEDECK_TEST_POSTGRES_URL and a reachable server"]
    async fn history_filters_and_deck_retags_work_on_postgres() {
        let url = fresh("history_filters").await;
        let db = Database::new(&url, Arc::new(SecretBox::test_key()))
            .await
            .unwrap_or_else(|e| panic!("Database::new: {}", crate::logging::error_chain(&e)));
        let uid = db
            .setup_admin("tester", None, "not-a-real-hash")
            .await
            .unwrap_or_else(die("setup_admin"));
        let now = Database::now_secs();
        for (i, title) in ["Glasswing", "Lumen"].into_iter().enumerate() {
            let play = crate::models::Play::new(
                title.into(),
                "Ilse Varga".into(),
                (now - 100 + i as i64 * 10) as u64,
                format!("pg-hf-{i}"),
                "test".into(),
            );
            db.save_scrobble(
                uid,
                &play,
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
            .unwrap_or_else(die("save_scrobble"));
        }
        sqlx::query(&crate::sql!(
            "UPDATE scrobbles SET music_service_name = 'Spotify', media_player = 'Pano', submission_client = 'Pano Scrobbler' WHERE title = 'Glasswing'"
        ))
        .execute(&db.pool)
        .await
        .unwrap_or_else(die("tag"));
        let f = crate::db::HistoryFilter {
            artist: Some("varga".into()),
            album: None,
            track: Some("glass".into()),
            is_artist: None,
            is_track: None,
            after: Some(now - 1000),
            before: Some(now + 1000),
            social: Some(false),
            music_service: Some("Spotify".into()),
            media_player: Some("Pano".into()),
            medium: Some("digital".into()),
            without_medium: Some("live".into()),
            submission_client: Some("Pano Scrobbler".into()),
            q: Some("ilse".into()),
        };
        assert_eq!(db.history_count(uid, &f).await.unwrap_or_else(die("history_count")), 1);
        assert_eq!(
            db.history_page(uid, &f, 25, 0).await.unwrap_or_else(die("history_page")).len(),
            1
        );
        let facets = db.history_facets(uid).await.unwrap_or_else(die("history_facets"));
        assert!(facets.contains(&("media_player".into(), "Pano".into(), 1)), "{facets:?}");

        let chain = crate::models::SignalChain {
            id: None,
            user_id: uid,
            name: "Phone".into(),
            description: None,
            components: vec![],
            listening_context: crate::models::ListeningContext::Active,
            icon: None,
            is_active: true,
            shared: false,
            total_hours: 0.0,
            created_at: 0,
        };
        let cid = db.create_chain(&chain).await.unwrap_or_else(die("create_chain"));
        assert_eq!(
            db.history_set_chain(uid, &f, Some(cid), None)
                .await
                .unwrap_or_else(die("history_set_chain")),
            1
        );

        let r = crate::db::deck::DeckRetag {
            artist: "Ilse Varga",
            title: "Lumen",
            chain_id: cid,
            chain_variant_id: None,
            since: now - 200,
            expires_at: now + 600,
        };
        assert_eq!(db.set_deck_retag(uid, &r).await.unwrap_or_else(die("set_deck_retag")), 1);
        assert_eq!(db.apply_deck_retags().await.unwrap_or_else(die("apply_deck_retags")), 0);
        let last = db.latest_listens(uid, 1).await.unwrap_or_else(die("latest_listens"));
        assert_eq!(last[0].1, "Lumen");

        // Rules, presets and profiles (#155): the upsert returns the same id
        // when changed, and each statement runs here.
        let a = db
            .put_listen_rule(uid, "Pano", "", Some(cid), None)
            .await
            .unwrap_or_else(die("put_listen_rule"));
        let own = crate::formats::Format {
            codec: "opus".into(),
            bitrate: Some(510),
            sample_rate: None,
            bit_depth: None,
        };
        let preset =
            db.add_format_preset(uid, "Mine", &own).await.unwrap_or_else(die("add_format_preset"));
        let b = db
            .put_listen_rule(uid, "Pano", "", Some(cid), Some(&preset))
            .await
            .unwrap_or_else(die("put_listen_rule again"));
        assert_eq!(a, b);
        let ruled =
            db.rules_for(uid, Some("pano"), None, None).await.unwrap_or_else(die("rules_for"));
        assert_eq!((ruled.chain, ruled.preset), (Some(cid), Some((preset.clone(), a))));
        let rule = db.listen_rules(uid).await.unwrap_or_else(die("listen_rules")).remove(0);
        for dry in [true, false] {
            db.apply_rule_format(uid, &rule, &own, dry)
                .await
                .unwrap_or_else(die("apply_rule_format"));
        }
        db.clear_rule_formats(uid, a).await.unwrap_or_else(die("clear_rule_formats"));
        let used =
            db.delete_format_preset(uid, &preset).await.unwrap_or_else(die("delete_format_preset"));
        assert_eq!(used, Some(1));
        let profile = db
            .add_listening_profile(uid, "Kitchen", "flac-16-44100")
            .await
            .unwrap_or_else(die("add_listening_profile"));
        assert!(db
            .switch_listening_profile(uid, Some(profile), now - 100)
            .await
            .unwrap_or_else(die("switch_listening_profile")));
        let on =
            db.listening_profiles(uid).await.unwrap_or_else(die("listening_profiles")).remove(0);
        assert_eq!(on.active_since, Some(now - 100));
        let d = db
            .format_to_declare(uid, now, None)
            .await
            .unwrap_or_else(die("format_to_declare"))
            .expect("the profile is on");
        db.declare_format(uid, "none", "none", &d).await.unwrap_or_else(die("declare_format"));
        db.delete_listening_profile(uid, profile)
            .await
            .unwrap_or_else(die("delete_listening_profile"));
    }

    /// The same bare `title, artist` under `GROUP BY LOWER(TRIM(…))` that hid
    /// every lyric on Postgres (#147), in the recording-MBID backfill and
    /// every rediscovery shelf: each must run, and name the track it found.
    #[tokio::test]
    #[ignore = "needs TAPEDECK_TEST_POSTGRES_URL and a reachable server"]
    async fn grouped_track_reads_run_on_postgres() {
        let url = fresh("grouped_tracks").await;
        let db = Database::new(&url, Arc::new(SecretBox::test_key()))
            .await
            .unwrap_or_else(die("Database::new"));
        let uid = db
            .setup_admin("tester", None, "not-a-real-hash")
            .await
            .unwrap_or_else(die("setup_admin"));
        // Three plays a year ago, late at night, and one of another track.
        for (i, title) in ["Xtal", "Xtal", "Xtal", "Ageispolis"].iter().enumerate() {
            let play = crate::models::Play::new(
                (*title).into(),
                "Aphex Twin".into(),
                1_700_000_000 + i as u64 * 600,
                format!("pg-grouped-{i}"),
                "test".into(),
            );
            db.save_scrobble(
                uid,
                &play,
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
            .unwrap_or_else(die("save_scrobble"));
        }
        let names = |rows: Vec<crate::db::RediscoveryRow>| {
            let mut n: Vec<String> = rows.into_iter().map(|r| r.name).collect();
            n.sort();
            n
        };
        let mbid = db
            .tracks_needing_recording_mbid(10, 0)
            .await
            .unwrap_or_else(die("tracks_needing_recording_mbid"));
        assert_eq!(mbid.len(), 2, "tracks_needing_recording_mbid");
        let now = 1_800_000_000;
        assert_eq!(
            names(
                db.forgotten_favourites(uid, now, 10)
                    .await
                    .unwrap_or_else(die("forgotten_favourites"))
            ),
            ["Xtal"]
        );
        assert_eq!(
            names(db.heard_once(uid, now, 10).await.unwrap_or_else(die("heard_once"))),
            ["Ageispolis"]
        );
        db.seasonal(uid, 10).await.unwrap_or_else(die("seasonal"));
        db.late_night(uid, 0, 10).await.unwrap_or_else(die("late_night"));
        db.deep_cuts(uid, 10).await.unwrap_or_else(die("deep_cuts"));
        // Loves from a media server's ratings are matched against the
        // history grouped the same way.
        db.apply_rating_loves(uid, crate::ratings::LoveRule::new(0.8, true), true)
            .await
            .unwrap_or_else(die("apply_rating_loves"));
        drop(db);
    }
    /// Fix IDs and the review queue on Postgres (v0.139.0): `ON CONFLICT …
    /// RETURNING`, the review join, the undo's full restore, and the
    /// `ON DELETE CASCADE` that clears a deleted listen's journal.
    /// #153 on Postgres: the hate lookup decodes `SELECT 1` as INT4, the
    /// `ON DELETE SET NULL` table is created, and a pending MBID attaches.
    #[tokio::test]
    #[ignore = "needs TAPEDECK_TEST_POSTGRES_URL and a reachable server"]
    async fn recording_feedback_works_on_postgres() {
        let url = fresh("feedback").await;
        let db = Database::new(&url, Arc::new(SecretBox::test_key()))
            .await
            .unwrap_or_else(|e| panic!("Database::new: {}", crate::logging::error_chain(&e)));
        let uid = db
            .setup_admin("tester", None, "not-a-real-hash")
            .await
            .unwrap_or_else(die("setup_admin"));
        let mbid = "68dfb551-6462-4f77-a2cb-71271f4733d2";
        let a = db
            .apply_feedback(uid, None, Some(mbid), None, 1, "listenbrainz")
            .await
            .unwrap_or_else(die("apply_feedback pending"));
        assert!(a.pending);
        let mut play = crate::models::Play::new(
            "La Grenade".into(),
            "Clara Luciani".into(),
            1_700_000_000,
            "pg-fb-1".into(),
            "test".into(),
        );
        play.mbid_recording = Some(mbid.into());
        db.save_scrobble(uid, &play, None, None, None, None, None, None, None, Default::default())
            .await
            .unwrap_or_else(die("save_scrobble"));
        let placed = db.reconcile_feedback().await.unwrap_or_else(die("reconcile_feedback"));
        assert_eq!(placed.len(), 1);
        let entity = placed[0].1;
        assert_eq!(db.feedback_score(uid, entity).await.unwrap_or_else(die("score")), 1);
        db.apply_feedback(uid, Some(entity), None, None, -1, "now-playing")
            .await
            .unwrap_or_else(die("apply_feedback hate"));
        assert_eq!(db.feedback_score(uid, entity).await.unwrap_or_else(die("score")), -1);
        db.apply_feedback(uid, Some(entity), None, None, 0, "now-playing")
            .await
            .unwrap_or_else(die("apply_feedback clear"));
        assert_eq!(db.feedback_score(uid, entity).await.unwrap_or_else(die("score")), 0);

        // #171: an album marked not for me is listed (a grouped read) and the
        // reconciler's kind filter runs on this dialect.
        let album = db
            .upsert_entity("release", "Golden Hour", "Kacey Musgraves", None)
            .await
            .unwrap_or_else(die("upsert release"));
        db.apply_feedback(uid, Some(album), None, None, -1, "web")
            .await
            .unwrap_or_else(die("apply_feedback album"));
        db.reconcile_feedback().await.unwrap_or_else(die("reconcile with an album"));
        let listed = db.not_for_me(uid).await.unwrap_or_else(die("not_for_me"));
        assert_eq!(listed.len(), 1);
        assert_eq!((listed[0].id, listed[0].kind.as_str()), (album, "release"));
    }

    /// Same tracks, two chains (#166): the `IN` list, the open span binds
    /// (`? IS NULL`) and the note lookup, on Postgres.
    #[tokio::test]
    #[ignore = "needs TAPEDECK_TEST_POSTGRES_URL and a reachable server"]
    async fn ab_comparison_runs_on_postgres() {
        use crate::db::ab::AbSide;
        let url = fresh("ab166").await;
        let db = Database::new(&url, Arc::new(SecretBox::test_key()))
            .await
            .unwrap_or_else(|e| panic!("Database::new: {}", crate::logging::error_chain(&e)));
        let uid = db
            .setup_admin("tester", None, "not-a-real-hash")
            .await
            .unwrap_or_else(die("setup_admin"));
        let mut chains = Vec::new();
        for name in ["A", "B"] {
            let gear = db
                .upsert_equipment(uid, name, "headphones", None, None, 0.0, None)
                .await
                .unwrap_or_else(die("upsert_equipment"));
            let id = db
                .create_chain(&crate::models::SignalChain {
                    id: None,
                    user_id: uid,
                    name: name.into(),
                    description: None,
                    components: vec![crate::models::ChainComponent {
                        component_type: crate::models::ComponentType::Transducer,
                        name: name.into(),
                        detail: None,
                        since: None,
                        equipment_id: Some(gear),
                        options: None,
                        slot_name: None,
                    }],
                    listening_context: crate::models::ListeningContext::Active,
                    icon: None,
                    is_active: true,
                    shared: false,
                    total_hours: 0.0,
                    created_at: 0,
                })
                .await
                .unwrap_or_else(die("create_chain"));
            chains.push((id, gear));
        }
        let t0 = 1_700_000_000i64;
        for (i, (chain, _)) in chains.iter().enumerate() {
            let p = crate::models::Play::new(
                "Same".into(),
                "Artist".into(),
                (t0 + i as i64 * 3_600) as u64,
                format!("pg-ab-{i}"),
                "test".into(),
            );
            db.save_scrobble(
                uid,
                &p,
                None,
                None,
                Some(*chain),
                None,
                None,
                None,
                None,
                Default::default(),
            )
            .await
            .unwrap_or_else(die("save_scrobble"));
        }
        let open = db
            .ab_compare(
                uid,
                AbSide::Chain(chains[0].0),
                AbSide::Gear(chains[1].1),
                None,
                None,
                None,
            )
            .await
            .unwrap_or_else(die("ab_compare"))
            .expect("both sides are the caller's");
        assert_eq!((open.tracks.len(), open.a.listens, open.b.listens), (1, 1, 1));
        let narrow = db
            .ab_compare(
                uid,
                AbSide::Chain(chains[0].0),
                AbSide::Chain(chains[1].0),
                Some(t0 + 1),
                Some(t0 + 7_200),
                None,
            )
            .await
            .unwrap_or_else(die("ab_compare with a span"))
            .unwrap();
        assert_eq!((narrow.tracks.len(), narrow.a.listens, narrow.b.listens), (0, 0, 1));
    }

    /// #173: the Statistics additions on this dialect — the windowed totals,
    /// the summed CASEs of the trends, `json_each` genres with the credits
    /// joined, and both drill-downs.
    #[tokio::test]
    #[ignore = "needs TAPEDECK_TEST_POSTGRES_URL and a reachable server"]
    async fn statistics_additions_run_on_postgres() {
        let url = fresh("stats173").await;
        let db = Database::new(&url, Arc::new(SecretBox::test_key()))
            .await
            .unwrap_or_else(|e| panic!("Database::new: {}", crate::logging::error_chain(&e)));
        let uid = db
            .setup_admin("tester", None, "not-a-real-hash")
            .await
            .unwrap_or_else(die("setup_admin"));
        let now = chrono::Utc::now().timestamp();
        for i in 0..6i64 {
            let mut p = crate::models::Play::new(
                format!("Track {}", i % 2),
                "Alpha".into(),
                (now - 86_400 - i * 3_600) as u64,
                format!("pg-s173-{i}"),
                "test".into(),
            );
            p.album = Some("Alpha Album".into());
            p.duration = Some(100 + i as u64 * 10);
            db.save_scrobble(uid, &p, None, None, None, None, None, None, None, Default::default())
                .await
                .unwrap_or_else(die("save_scrobble"));
        }
        sqlx::query("UPDATE scrobbles SET genres = '[\"rock\",\"pop\"]'")
            .execute(&db.pool)
            .await
            .unwrap_or_else(die("set genres"));
        let since = now - 7 * 86_400;
        let before = since - 7 * 86_400;
        let cur = db
            .window_totals(uid, Some(since), None, &Default::default())
            .await
            .unwrap_or_else(die("totals"));
        assert_eq!((cur.plays, cur.artists, cur.albums, cur.tracks), (6, 1, 1, 2));
        let prev = db
            .window_totals(uid, Some(before), Some(since), &Default::default())
            .await
            .unwrap_or_else(die("previous totals"));
        assert_eq!(prev.plays, 0);
        let (rising, falling) = db
            .artist_trends(uid, before, since, &Default::default())
            .await
            .unwrap_or_else(die("trends"));
        assert_eq!((rising.len(), falling.len()), (1, 0));
        assert_eq!((rising[0].current, rising[0].previous, rising[0].change_pct), (6, 0, None));
        let (longest, shortest) = db
            .track_lengths(uid, Some(since), &Default::default())
            .await
            .unwrap_or_else(die("lengths"));
        assert_eq!(longest.map(|l| l.seconds), Some(150));
        assert_eq!(shortest.map(|l| l.seconds), Some(100));
        let genres = db
            .genre_details(uid, None, 30, &Default::default())
            .await
            .unwrap_or_else(die("genres"));
        assert_eq!(genres.len(), 2);
        assert!(genres.iter().all(|g| g.mentions == 6 && g.artists == 1 && g.pct == 50));
        let artists = db
            .genre_artists(uid, "Rock", None, &Default::default())
            .await
            .unwrap_or_else(die("genre artists"));
        assert_eq!(artists.len(), 1);
        assert_eq!(artists[0].plays, 6);
        let by_artist = db
            .artist_period_tracks(uid, "Alpha", Some(since), &Default::default())
            .await
            .unwrap_or_else(die("artist"));
        assert_eq!(by_artist.iter().map(|t| t.plays).sum::<i64>(), 6);
        let by_album = db
            .album_period_tracks(uid, "Alpha Album", "Alpha", Some(since), &Default::default())
            .await
            .unwrap_or_else(die("album"));
        assert_eq!(by_album.len(), 2);
    }

    #[tokio::test]
    #[ignore = "needs TAPEDECK_TEST_POSTGRES_URL and a reachable server"]
    async fn fix_ids_reviews_and_undo_work_on_postgres() {
        use crate::db::reviews::ReviewCandidate;
        let url = fresh("fixids").await;
        let db = Database::new(&url, Arc::new(SecretBox::test_key()))
            .await
            .unwrap_or_else(|e| panic!("Database::new: {}", crate::logging::error_chain(&e)));
        let uid = db
            .setup_admin("tester", None, "not-a-real-hash")
            .await
            .unwrap_or_else(die("setup_admin"));
        let album = "Victorious: Music from the Hit TV Show";
        let mut play = crate::models::Play::new(
            "Give It Up".into(),
            "Victorious Cast".into(),
            1_700_000_000,
            "pg-fix-1".into(),
            "test".into(),
        );
        play.album = Some(album.into());
        db.save_scrobble(uid, &play, None, None, None, None, None, None, None, Default::default())
            .await
            .unwrap_or_else(die("save_scrobble"));
        // The Operations heartbeats' queue count, on this dialect: one listen,
        // no recording ID, artwork never looked up.
        assert_eq!(db.enrichment_queues().await.unwrap_or_else(die("enrichment_queues")), (1, 1));

        let release: serde_json::Value =
            serde_json::from_str(include_str!("../fixtures/mb_release_victorious_bh.json"))
                .unwrap();
        let release = crate::musicbrainz::parse_release_tracks(&release);
        let candidate = ReviewCandidate {
            mbid: release.id.clone(),
            title: album.into(),
            artist: "Victorious Cast".into(),
            album: None,
            release_mbid: None,
            date: None,
            country: None,
            format: None,
            track_count: Some(13),
            length_secs: None,
            score: 0.7,
            why: vec![],
        };
        let id = db
            .upsert_match_review(
                "release",
                "Victorious Cast",
                Some(album),
                None,
                &[candidate.clone()],
            )
            .await
            .unwrap_or_else(die("upsert_match_review"));
        let again = db
            .upsert_match_review("release", "Victorious Cast", Some(album), None, &[candidate])
            .await
            .unwrap_or_else(die("upsert_match_review again"));
        assert_eq!(id, again);
        assert_eq!(
            db.mark_album_review("Victorious Cast", album).await.unwrap_or_else(die("mark")),
            1
        );
        let listed = db.match_reviews(uid, 0, 25).await.unwrap_or_else(die("match_reviews"));
        assert_eq!(listed.len(), 1);

        let (batch, set, _) = db
            .set_album_ids(uid, "Victorious Cast", album, &release, "Review", true, &[])
            .await
            .unwrap_or_else(die("set_album_ids"));
        assert_eq!(set, 1);
        assert_eq!(db.mbid_edit_batches(uid, 10).await.unwrap_or_else(die("batches")).len(), 1);
        let undone = db.undo_mbid_batch(uid, &batch).await.unwrap_or_else(die("undo")).unwrap();
        assert_eq!(undone.restored, 1);
        let (source,): (Option<String>,) =
            sqlx::query_as("SELECT credit_source FROM scrobbles WHERE user_id = $1")
                .bind(uid)
                .fetch_one(&db.pool)
                .await
                .unwrap_or_else(die("read back"));
        assert_eq!(source.as_deref(), Some("album-review"), "back on the review");

        let (sid,): (i64,) = sqlx::query_as("SELECT id FROM scrobbles WHERE user_id = $1")
            .bind(uid)
            .fetch_one(&db.pool)
            .await
            .unwrap_or_else(die("id"));
        db.delete_scrobble(uid, sid).await.unwrap_or_else(die("delete_scrobble"));
        let (left,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM mbid_edits")
            .fetch_one(&db.pool)
            .await
            .unwrap_or_else(die("count"));
        assert_eq!(left, 0, "a deleted listen's journal goes with it");
        drop(db);
    }

    /// Item 20 on Postgres: the worker's queries (the due list, the history
    /// load, the upsert, the live standing) and the cascade with a merge.
    #[tokio::test]
    #[ignore = "needs TAPEDECK_TEST_POSTGRES_URL and a reachable server"]
    async fn session_stats_work_on_postgres() {
        let url = fresh("sessionstats").await;
        let db = Database::new(&url, Arc::new(SecretBox::test_key()))
            .await
            .unwrap_or_else(|e| panic!("Database::new: {}", crate::logging::error_chain(&e)));
        let uid = db
            .setup_admin("tester", None, "not-a-real-hash")
            .await
            .unwrap_or_else(die("setup_admin"));
        for s in 0..2u64 {
            for i in 0..9u64 {
                let ts = 1_000_000 + s * 86_400 + i * 240;
                let mut p = crate::models::Play::new(
                    format!("t{i}"),
                    format!("Artist {}", i % 3),
                    ts,
                    format!("pg-ss-{ts}"),
                    "test".into(),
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
                    Default::default(),
                )
                .await
                .unwrap_or_else(die("save_scrobble"));
            }
        }
        db.settle_sessions_now(uid).await.unwrap_or_else(die("settle"));
        assert_eq!(
            db.users_with_stale_session_stats().await.unwrap_or_else(die("stale")),
            vec![uid]
        );
        let (n, _) = db.compute_session_stats(uid, None).await.unwrap_or_else(die("compute"));
        assert_eq!(n, 2);
        assert!(db.users_with_stale_session_stats().await.unwrap_or_else(die("stale")).is_empty());
        let sessions = db.list_sessions(uid, 50, 0).await.unwrap_or_else(die("list"));
        let (older, newer) = (sessions[1].id, sessions[0].id);
        let st = db.session_stats_of(uid, newer).await.unwrap_or_else(die("of")).expect("stats");
        assert_eq!(st.stats.n, 9);
        assert_eq!(st.stats.contrast.first_listen_share.get(), Some(0.0));
        let standing =
            db.session_standing(uid, &st, chrono_tz::Tz::UTC).await.unwrap_or_else(die("standing"));
        assert_eq!(standing.sessions_in_year, Some(2));
        assert!(db.session_hygiene_of(uid, newer).await.unwrap_or_else(die("hygiene")).len() <= 1);
        db.merge_sessions(uid, &[older, newer]).await.unwrap_or_else(die("merge"));
        db.compute_session_stats(uid, None).await.unwrap_or_else(die("recompute"));
        let merged =
            db.session_stats_of(uid, older).await.unwrap_or_else(die("of")).expect("merged");
        assert_eq!(merged.stats.n, 18);
        assert!(db.session_stats_of(uid, newer).await.unwrap_or_else(die("of")).is_none());
        drop(db);
    }

    /// Item 22 on Postgres: kinds of session and the overview (the cluster
    /// tables, the run upsert, the overview's queries).
    #[tokio::test]
    #[ignore = "needs TAPEDECK_TEST_POSTGRES_URL and a reachable server"]
    async fn kinds_of_session_work_on_postgres() {
        let url = fresh("sessionkinds").await;
        let db = Database::new(&url, Arc::new(SecretBox::test_key()))
            .await
            .unwrap_or_else(|e| panic!("Database::new: {}", crate::logging::error_chain(&e)));
        let uid = db
            .setup_admin("tester", None, "not-a-real-hash")
            .await
            .unwrap_or_else(die("setup_admin"));
        for d in 0..75u64 {
            let style = d % 3;
            let hour = [8, 14, 23][style as usize];
            for i in 0..9u64 {
                let ts = d * 86_400 + hour * 3600 + i * 240;
                let mut p = crate::models::Play::new(
                    format!("t{d}-{i}"),
                    format!("S{style} Artist {}", (d / 3 + i) % 5),
                    ts,
                    format!("pg-sk-{ts}"),
                    "test".into(),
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
                    Default::default(),
                )
                .await
                .unwrap_or_else(die("save"));
            }
        }
        db.settle_sessions_now(uid).await.unwrap_or_else(die("settle"));
        while db.compute_session_stats(uid, None).await.unwrap_or_else(die("compute")).1 {}
        assert!(db.recluster_sessions(uid, false).await.unwrap_or_else(die("recluster")));
        assert!(!db.recluster_sessions(uid, false).await.unwrap_or_else(die("again")));
        let o = db.sessions_overview(uid, "all").await.unwrap_or_else(die("overview")).unwrap();
        assert_eq!(o.sessions, 75);
        assert_eq!(o.kinds.len(), 3);
        let y = db.sessions_overview(uid, "1970").await.unwrap_or_else(die("year")).unwrap();
        assert_eq!(y.sessions, 75);
        drop(db);
    }

    /// #103: a cassette's C-number and where its tape is, on Postgres.
    #[tokio::test]
    #[ignore = "needs TAPEDECK_TEST_POSTGRES_URL and a reachable server"]
    async fn a_tape_length_and_position_on_postgres() {
        let url = fresh("tape_len").await;
        let db = Database::new(&url, Arc::new(SecretBox::test_key()))
            .await
            .unwrap_or_else(die("Database::new"));
        let uid = db
            .setup_admin("tester", None, "not-a-real-hash")
            .await
            .unwrap_or_else(die("setup_admin"));
        let tape = db
            .create_physical(
                uid, "cassette", "ABBA", "Gold", None, None, None, None, None, None, "[]", None,
                None, None, None,
            )
            .await
            .unwrap_or_else(die("create_physical"));
        assert!(db.set_tape_minutes(uid, tape, Some(90)).await.unwrap_or_else(die("set")));
        assert!(db.park_tape(uid, tape, "B", 1234).await.unwrap_or_else(die("park")));
        let r = db.get_physical(uid, tape).await.unwrap_or_else(die("get")).unwrap();
        assert_eq!(r.tape_minutes, Some(90));
        assert_eq!((r.parked_side.as_deref(), r.parked_secs), (Some("B"), Some(1234)));
        drop(db);
    }

    /// The Artist Map's cache (#160) on Postgres: the history read (with
    /// `json_each` over the genres), the whole-map replace and the reads the
    /// endpoints make.
    #[tokio::test]
    #[ignore = "needs TAPEDECK_TEST_POSTGRES_URL and a reachable server"]
    async fn the_artist_map_cache_on_postgres() {
        let url = fresh("artistmap").await;
        let db = Database::new(&url, Arc::new(SecretBox::test_key()))
            .await
            .unwrap_or_else(die("Database::new"));
        let uid = db
            .setup_admin("tester", None, "not-a-real-hash")
            .await
            .unwrap_or_else(die("setup_admin"));
        for (i, artist) in ["Alizée", "Alizée", "Zaz"].into_iter().enumerate() {
            let p = crate::models::Play::new(
                format!("t{i}"),
                artist.into(),
                1_760_000_000 + i as u64 * 600,
                format!("src-{i}"),
                "test".into(),
            );
            db.save_scrobble(uid, &p, None, None, None, None, None, None, None, Default::default())
                .await
                .unwrap_or_else(die("save"));
        }
        sqlx::query(
            "UPDATE scrobbles SET genres = '[\"french pop\",\"chanson\"]' WHERE user_id = $1",
        )
        .bind(uid)
        .execute(&db.pool)
        .await
        .unwrap_or_else(die("tag"));
        let history = db.artist_map_history(uid).await.unwrap_or_else(die("history"));
        let alizee = history.iter().find(|a| a.key == "alizée").expect("Alizée is there");
        assert_eq!(alizee.plays, 2);
        assert_eq!(alizee.tags.len(), 2);
        let fp = db.artist_map_fingerprint(uid).await.unwrap_or_else(die("fingerprint"));
        assert!(fp.starts_with("3:3:"), "{fp}");

        let placed = vec![crate::artist_map::Placed {
            key: "alizée".into(),
            name: "Alizée".into(),
            plays: 2,
            x: 400.0,
            y: 8800.0,
            genres: vec!["frenchpop".into()],
        }];
        let links = vec![crate::artist_map::Link {
            from: "alizée".into(),
            to: "x:fishbach".into(),
            to_name: "Fishbach".into(),
            in_history: false,
            score: 0.64,
            shared: vec!["french pop".into()],
            x: 405.0,
            y: 8760.0,
        }];
        for _ in 0..2 {
            db.put_artist_map(uid, &fp, 2, &placed, &links).await.unwrap_or_else(die("put"));
        }
        let state = db.artist_map_state(uid).await.unwrap_or_else(die("state")).unwrap();
        assert_eq!((state.artists, state.placed), (2, 1));
        assert_eq!(db.artist_map_top(uid, 10).await.unwrap_or_else(die("top")).len(), 1);
        let got =
            db.artist_similar_from(uid, &["alizée".into()]).await.unwrap_or_else(die("links"));
        assert_eq!(got.len(), 1);
        assert!(!got[0].in_history);
        assert!(db.artist_map_users().await.unwrap_or_else(die("users")).contains(&uid));
    }

    /// #162: the medium column, a shelf listen filed under it, and the
    /// re-scorer's statements (the sittings' averages, the version upsert) on
    /// Postgres.
    #[tokio::test]
    #[ignore = "needs TAPEDECK_TEST_POSTGRES_URL and a reachable server"]
    async fn listens_are_re_scored_on_postgres() {
        let url = fresh("rescore").await;
        let db = Database::new(&url, Arc::new(SecretBox::test_key()))
            .await
            .unwrap_or_else(die("Database::new"));
        let uid = db
            .setup_admin("tester", None, "not-a-real-hash")
            .await
            .unwrap_or_else(die("setup_admin"));
        let mut p = crate::models::Play::new(
            "Side".into(),
            "Somebody".into(),
            1_760_000_000,
            "physical-1-A-1".into(),
            "physical".into(),
        );
        p.duration = Some(200);
        // A digital listen beside it, with every audio column filled: the
        // re-scorer reads them as `i32`s, and Postgres stores them as
        // BIGINT (#184: "Could not re-score user 2 … INT4 … INT8").
        let mut d = crate::models::Play::new(
            "Track".into(),
            "Somebody".into(),
            1_760_000_500,
            "digital-1".into(),
            "plex".into(),
        );
        d.duration = Some(200);
        let q = crate::models::AudioQuality {
            format_type: Some("FLAC".into()),
            codec: Some("flac".into()),
            bitrate: Some(1411),
            sample_rate: Some(44_100),
            bit_depth: Some(16),
            is_lossless: Some(true),
            dsd_multiplier: Some(64),
            is_transcoded: Some(true),
            delivery_codec: Some("aac".into()),
            delivery_bitrate: Some(256),
            ..Default::default()
        };
        db.save_scrobble(
            uid,
            &d,
            Some(&q),
            None,
            None,
            None,
            None,
            None,
            None,
            crate::db::ListenDisposition::LIVE,
        )
        .await
        .unwrap_or_else(die("save digital"));
        db.save_scrobble(
            uid,
            &p,
            None,
            None,
            None,
            None,
            None,
            Some("Vinyl"),
            None,
            crate::db::ListenDisposition::LIVE,
        )
        .await
        .unwrap_or_else(die("save vinyl"));
        let (medium, score): (String, Option<f64>) =
            sqlx::query_as("SELECT medium, quality_score FROM scrobbles WHERE user_id = $1 AND source_id = 'physical-1-A-1'")
                .bind(uid)
                .fetch_one(&db.pool)
                .await
                .unwrap_or_else(die("read"));
        assert_eq!((medium.as_str(), score), ("vinyl", None));
        db.merge_preferences(uid, &serde_json::json!({ "scoring": { "count_analog": true } }))
            .await
            .unwrap_or_else(die("prefs"));
        db.mark_scoring_stale(uid).await.unwrap_or_else(die("stale"));
        assert_eq!(db.stale_scoring_users().await.unwrap_or_else(die("users")), vec![uid]);
        assert_eq!(db.rescore_user(uid).await.unwrap_or_else(die("rescore")), 1);
        assert!(db.stale_scoring_users().await.unwrap_or_else(die("users")).is_empty());
        drop(db);
    }

    /// #193: a SQLite instance moved into Postgres, and used. The source is made
    /// from the table list rather than by `Database::new`, which this build
    /// can't do for SQLite; `tables_txt_is_the_schema` holds the list to the
    /// real thing.
    #[tokio::test]
    #[ignore = "needs TAPEDECK_TEST_POSTGRES_URL and a reachable server"]
    async fn a_sqlite_instance_moves_in_and_goes_on() {
        use crate::db::transfer::{migrate, tables, Kind, Options, Place, Store};
        use sqlx::Connection;
        let dir = std::env::temp_dir().join(format!("td-pg-move-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let from = Place {
            url: format!("sqlite:{}", dir.join("scrobbles.db").display()),
            cache: dir.join("tapedeck.db"),
            genres: dir.join("everynoise.db"),
        };
        for (store, file) in [
            (Store::Main, "scrobbles.db"),
            (Store::Cache, "tapedeck.db"),
            (Store::Genres, "everynoise.db"),
        ] {
            let options = sqlx::sqlite::SqliteConnectOptions::new()
                .filename(dir.join(file))
                .create_if_missing(true);
            let mut c = sqlx::SqliteConnection::connect_with(&options).await.unwrap();
            for t in tables().iter().filter(|t| t.store == store) {
                let columns: Vec<String> = t
                    .columns
                    .iter()
                    .map(|(n, k)| match (*n, k) {
                        ("id", Kind::Int) => "\"id\" INTEGER PRIMARY KEY AUTOINCREMENT".into(),
                        // Every number on an account is a switch, off by default.
                        (_, Kind::Int) if t.name == "users" => {
                            format!("\"{n}\" INTEGER DEFAULT 0")
                        }
                        (_, Kind::Int) => format!("\"{n}\" INTEGER"),
                        (_, Kind::Real) => format!("\"{n}\" REAL"),
                        (_, Kind::Bool) => format!("\"{n}\" BOOLEAN"),
                        (_, Kind::Text) => format!("\"{n}\" TEXT"),
                    })
                    .collect();
                let sql = format!("CREATE TABLE \"{}\" ({})", t.name, columns.join(", "));
                sqlx::query(&sql).execute(&mut c).await.unwrap();
            }
            let fill: &[&str] = match store {
                Store::Main => &[
                    "INSERT INTO users (id, username, password_hash, role, created_at, settings,
                                        credit_primary)
                     VALUES (4, 'ada', 'h', 'admin', 1, '{}', 'all')",
                    "INSERT INTO scrobbles (id, user_id, title, artist, timestamp, source_id,
                                            source_name, skipped, is_lossless, medium,
                                            status, delivered_sinks, facets, facets_version)
                     VALUES (7, 4, 'Jóga' || char(0) || '!', 'Björk', 1700000000, 's', 'test', 1,
                             NULL, 'digital', 'imported', '[]', 0, 0),
                            (8, 4, 'Xtal', 'Aphex Twin', 1700000600, 't', 'test', 0, 1, 'digital',
                             'imported', '[]', 0, 0)",
                    "DELETE FROM scrobbles WHERE id = 8",
                ],
                Store::Cache => &["INSERT INTO lyrics_cache
                        (track_key, instrumental, found, fetched_at, edited, chosen)
                     VALUES ('a|b', 0, 1, 1, 1, 0)"],
                Store::Genres => &[],
            };
            for sql in fill {
                sqlx::query(sql).execute(&mut c).await.unwrap_or_else(|e| panic!("{sql}: {e}"));
            }
            c.close().await.unwrap();
        }
        let url = fresh("move_in").await;
        let to = Place { url: url.clone(), ..from.clone() };
        let key = Arc::new(SecretBox::test_key());
        let (moved, stripped) =
            migrate(&from, &to, key.clone(), &Options::default()).await.unwrap();
        let rows = |t: &str| moved.iter().find(|m| m.table == t).unwrap().rows;
        assert_eq!((rows("users"), rows("scrobbles"), rows("lyrics_cache")), (1, 1, 1));
        assert_eq!(stripped, 1, "the NUL Postgres can't hold");

        let db = Database::new(&url, key.clone()).await.unwrap();
        let (title, skipped): (String, bool) =
            sqlx::query_as("SELECT title, skipped FROM scrobbles WHERE id = 7")
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!((title.as_str(), skipped), ("Jóga!", true));
        let play = crate::models::Play::new(
            "Next".into(),
            "Aphex Twin".into(),
            1_700_001_200,
            "u".into(),
            "test".into(),
        );
        let live = crate::db::ListenDisposition::LIVE;
        assert!(db
            .save_scrobble(4, &play, None, None, None, None, None, None, None, live)
            .await
            .unwrap());
        let id: i64 = sqlx::query_scalar("SELECT id FROM scrobbles WHERE source_id = 'u'")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(id, 9, "8 was used once already");
        assert_eq!(db.create_user("bob", None, "h", "user").await.unwrap(), 5);

        let again = migrate(&from, &to, key, &Options::default()).await.unwrap_err();
        assert!(again.contains("already holds data"), "{again}");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// #205's queries: a window function and `BIGINT` sums, typed as Rust
    /// reads them.
    #[tokio::test]
    #[ignore = "needs TAPEDECK_TEST_POSTGRES_URL and a reachable server"]
    async fn repeats_look_back_past_the_window() {
        let url = fresh("repeats").await;
        let db = Database::new(&url, Arc::new(SecretBox::test_key()))
            .await
            .unwrap_or_else(die("Database::new"));
        let uid = db.setup_admin("tester", None, "x").await.unwrap_or_else(die("setup_admin"));
        crate::db::stats_detail::repeats_and_plays_case(&db, uid).await;
    }

    /// #207, held to the same case as SQLite.
    #[tokio::test]
    #[ignore = "needs TAPEDECK_TEST_POSTGRES_URL and a reachable server"]
    async fn preprocessing_rules_on_every_way_in() {
        let url = fresh("preprocess").await;
        let db = Database::new(&url, Arc::new(SecretBox::test_key()))
            .await
            .unwrap_or_else(die("Database::new"));
        let uid = db.setup_admin("tester", None, "x").await.unwrap_or_else(die("setup_admin"));
        crate::db::preprocess::rules_case(&db, uid).await;
    }
    /// The sanitiser's merges, held to the same case as SQLite.
    #[tokio::test]
    #[ignore = "needs TAPEDECK_TEST_POSTGRES_URL and a reachable server"]
    async fn the_sanitisers_steps_do_not_undo_each_other() {
        let url = fresh("sanitise").await;
        let db = Database::new(&url, Arc::new(SecretBox::test_key()))
            .await
            .unwrap_or_else(die("Database::new"));
        let uid = db.setup_admin("tester", None, "x").await.unwrap_or_else(die("setup_admin"));
        crate::db::sanitise::steps_agree_case(&db, uid).await;
    }
}
