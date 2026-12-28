//! Hand-rolled forward migrations for databases that predate the current
//! shape in `schema.rs`.
//!
//! Every block is guarded — `has_column`, or the constraint text in
//! `sqlite_master` where SQLite cannot alter a CHECK in place and the table has
//! to be rebuilt. **To add a column: add it to the `CREATE TABLE` in
//! `schema.rs` *and* append a guarded block to both arms here** (SQLite and
//! Postgres), or existing databases break.
//!
//! An index naming a migrated column belongs here rather than in `schema.rs`,
//! because `init()` runs first and would fail on a database that has not yet
//! gained the column (v0.61.1).

use super::*;

impl Database {
    /// Walk a database forward to the shape [`super::schema`]'s `init` writes.
    ///
    /// **Two arms, one per backend, and they are not translations of each
    /// other.** The SQLite arm carries a database forward from shapes that
    /// only ever existed in SQLite. The Postgres arm starts at v0.126.7, the
    /// first release a Postgres database could have been created by: anything
    /// older than that never existed there, so it has nothing to answer for.
    ///
    /// **Adding a column now means three places**: the `CREATE TABLE` in
    /// `schema.rs`, a guarded block in [`Self::migrate_sqlite`], and one in
    /// [`Self::migrate_postgres`]. Do not translate the SQLite blocks to get
    /// the Postgres one — most of them are answers to questions a Postgres
    /// database never asked.
    ///
    /// The indexes are the part both backends need, and they are in
    /// [`Database::indexes`] rather than here for exactly that reason.
    pub(super) async fn migrate(&self) -> Result<(), sqlx::Error> {
        #[cfg(feature = "postgres")]
        return self.migrate_postgres().await;
        #[cfg(not(feature = "postgres"))]
        self.migrate_sqlite().await
    }

    /// Walk a Postgres database forward from the shape v0.126.7 created.
    ///
    /// Written in Postgres's own spelling rather than through
    /// `dialect::rewrite_ddl`: these statements only ever run here, and the
    /// column has to come out exactly as `init()` would have made it on a fresh
    /// database (`BIGINT`, and the same auto-named foreign key), or an upgraded
    /// database and a new one quietly disagree about their own shape.
    ///
    /// Unlike the SQLite arm, a failure here **stops startup**. Postgres DDL is
    /// transactional and loud, so a failed `ALTER` means something is genuinely
    /// wrong, and serving on a half-upgraded schema would push the error into
    /// the first query that touches the column instead.
    #[cfg(feature = "postgres")]
    async fn migrate_postgres(&self) -> Result<(), sqlx::Error> {
        /// Does `table` in **this** schema already have `column`?
        ///
        /// Scoped to `current_schema()` because one database can hold several
        /// copies of the application's tables — the `pg_live` checks each work
        /// in a schema of their own — and an answer from the wrong copy would
        /// skip a migration this one needs.
        async fn has_column(
            pool: &Pool<Db>,
            table: &str,
            column: &str,
        ) -> Result<bool, sqlx::Error> {
            sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM information_schema.columns
                                 WHERE table_schema = current_schema()
                                   AND table_name = $1 AND column_name = $2)",
            )
            .bind(table)
            .bind(column)
            .fetch_one(pool)
            .await
        }

        // v0.127.0: an output names the setup it usually carries, not only the
        // chain.
        if !has_column(&self.pool, "chain_bindings", "chain_variant_id").await? {
            info!("⚙️ Migrating: chain_bindings.chain_variant_id...");
            sqlx::query(
                "ALTER TABLE chain_bindings ADD COLUMN chain_variant_id BIGINT
                   REFERENCES chain_variants(id)",
            )
            .execute(&self.pool)
            .await?;
        }

        // v0.129.0: where a listen came from, which box a reporter is, and the
        // other names a box reports as (the Signal Chains inbox). Plain columns,
        // no constraints; see the notes in `schema.rs`.
        for (table, column, ty) in [
            ("scrobbles", "token_id", "BIGINT"),
            ("scrobbles", "output_identifier", "TEXT"),
            ("scrobbles", "chain_source", "TEXT"),
            ("devices", "equipment_id", "BIGINT"),
            // v0.142.0 (#206): what its owner calls a machine.
            ("devices", "custom_name", "TEXT"),
            // v0.142.0 (#207): what was sent, where a rule changed it.
            ("scrobbles", "sent_title", "TEXT"),
            ("scrobbles", "sent_artist", "TEXT"),
            ("scrobbles", "sent_album", "TEXT"),
            ("tokens", "equipment_id", "BIGINT"),
            ("equipment", "aliases", "TEXT"),
            ("chain_variants", "auto", "BOOLEAN NOT NULL DEFAULT FALSE"),
            ("signal_chains", "kind", "TEXT NOT NULL DEFAULT 'own'"),
        ] {
            if !has_column(&self.pool, table, column).await? {
                info!("⚙️ Migrating: {table}.{column}...");
                sqlx::query(&format!("ALTER TABLE {table} ADD COLUMN {column} {ty}"))
                    .execute(&self.pool)
                    .await?;
            }
        }

        // v0.137.4 (#105): what a client said about where a listen was played.
        for column in super::CLIENT_COLUMNS {
            if !has_column(&self.pool, "scrobbles", column).await? {
                info!("⚙️ Migrating: scrobbles.{column}...");
                sqlx::query(&format!("ALTER TABLE scrobbles ADD COLUMN {column} TEXT"))
                    .execute(&self.pool)
                    .await?;
            }
        }

        // v0.137.4 (#106): when the portrait pass may look again.
        if !has_column(&self.pool, "artists", "image_retry_after").await? {
            info!("⚙️ Migrating: artists.image_retry_after...");
            sqlx::query("ALTER TABLE artists ADD COLUMN image_retry_after BIGINT")
                .execute(&self.pool)
                .await?;
        }
        self.requeue_artwork_tombstones_once().await;

        // v0.132.0: the JSON-typed columns become TEXT, as `init()` now makes
        // them (see `dialect::DDL_PHRASES`). A `json` column refused every
        // text bind and would not decode into a `String`, so signal chains,
        // variants and gear could not be written or read on Postgres at all.
        // The default goes first: Postgres will not carry a `json` default
        // across a type change by itself.
        for (table, column, default) in [
            ("users", "settings", "'{}'"),
            ("signal_chains", "components", "'[]'"),
            ("chain_variants", "overrides", "'[]'"),
        ] {
            let ty: Option<String> = sqlx::query_scalar(
                "SELECT data_type::text FROM information_schema.columns
                  WHERE table_schema = current_schema() AND table_name = $1 AND column_name = $2",
            )
            .bind(table)
            .bind(column)
            .fetch_optional(&self.pool)
            .await?;
            if ty.as_deref() == Some("json") {
                info!("⚙️ Migrating: {table}.{column} json → text...");
                for sql in [
                    format!("ALTER TABLE {table} ALTER COLUMN {column} DROP DEFAULT"),
                    format!(
                        "ALTER TABLE {table} ALTER COLUMN {column} TYPE TEXT USING {column}::text"
                    ),
                    format!("ALTER TABLE {table} ALTER COLUMN {column} SET DEFAULT {default}"),
                ] {
                    sqlx::query(&sql).execute(&self.pool).await?;
                }
            }
        }

        // v0.132.0: what kind of listen a listen is (Classical, Scores &
        // Ambient, the seasons). Spelled as `init()` makes them on a fresh
        // database; `indexes()` runs after this and indexes two of them. The
        // first PR for it shipped only the SQLite block, and the PR guard's
        // upgrade check caught the drift.
        for (column, ty) in [
            ("facets", "BIGINT NOT NULL DEFAULT 0"),
            ("facets_version", "BIGINT NOT NULL DEFAULT 0"),
            ("fact_key", "TEXT"),
        ] {
            if !has_column(&self.pool, "scrobbles", column).await? {
                info!("⚙️ Migrating: scrobbles.{column}...");
                sqlx::query(&format!("ALTER TABLE scrobbles ADD COLUMN {column} {ty}"))
                    .execute(&self.pool)
                    .await?;
            }
        }

        // v0.133.0: Jellyfin/Emby bitrates from bits per second to kbps. A data
        // repair rather than DDL, so a failure warns instead of stopping
        // startup — the rows stay as every earlier release wrote them.
        if let Err(e) = self.rescale_mediabrowser_bitrates().await {
            warn!("Could not rescale Jellyfin/Emby bitrates: {}", e);
        }

        // Feeds (v0.141.0, #188). Nobody publishes one by upgrading.
        for (column, kind) in [
            ("feed_streams", "TEXT"),
            ("feed_token_hash", "TEXT"),
            ("feed_token_created_at", "BIGINT"),
            ("feed_include_private", "BIGINT NOT NULL DEFAULT 0"),
        ] {
            if !has_column(&self.pool, "users", column).await? {
                info!("⚙️ Migrating: users.{column}...");
                sqlx::query(&format!("ALTER TABLE users ADD COLUMN {column} {kind}"))
                    .execute(&self.pool)
                    .await?;
            }
        }

        // v0.137.0: web stations on the Radio page. Three plain columns, and
        // the band's CHECK gains `web`. The constraint is the one `init()`
        // names implicitly, `<table>_<column>_check`; it is replaced only
        // while its definition still lacks `web`, so this runs once.
        for column in ["stream_url", "homepage", "logo"] {
            if !has_column(&self.pool, "radio_presets", column).await? {
                info!("⚙️ Migrating: radio_presets.{column}...");
                sqlx::query(&format!("ALTER TABLE radio_presets ADD COLUMN {column} TEXT"))
                    .execute(&self.pool)
                    .await?;
            }
        }
        let band_check: Option<String> = sqlx::query_scalar(
            "SELECT pg_get_constraintdef(oid) FROM pg_constraint
              WHERE conrelid = 'radio_presets'::regclass AND conname = 'radio_presets_band_check'",
        )
        .fetch_optional(&self.pool)
        .await?;
        // One statement, so one transaction (#65): run as two, an upgrade
        // stopped between them left no constraint at all, and the guard then
        // read "missing" as "done". A missing constraint is now repaired too.
        if band_check.is_none_or(|def| !def.contains("'web'")) {
            info!("⚙️ Migrating: radio presets can be web stations...");
            sqlx::query(
                "ALTER TABLE radio_presets
                   DROP CONSTRAINT IF EXISTS radio_presets_band_check,
                   ADD CONSTRAINT radio_presets_band_check CHECK (band IN ('fm','dab','web'))",
            )
            .execute(&self.pool)
            .await?;
        }

        // v0.141.0: a station's own rules and receiver, and how a radio
        // session was received (#186).
        for (table, column) in [
            ("radio_presets", "rules"),
            ("radio_presets", "receiver_url"),
            ("radio_sessions", "broadcast"),
        ] {
            if !has_column(&self.pool, table, column).await? {
                info!("⚙️ Migrating: {table}.{column}...");
                sqlx::query(&format!("ALTER TABLE {table} ADD COLUMN {column} TEXT"))
                    .execute(&self.pool)
                    .await?;
            }
        }

        // v0.137.7: a listen a service declined for good keeps the reason
        // (#85), and a corrected Shared Spool capture remembers the play it
        // came from (#130). `BIGINT`, as `INTEGER` in schema.rs comes out here.
        for (table, column, ty) in [
            ("scrobbles", "refused_sinks", "TEXT"),
            ("spool_captures", "original_played_at", "BIGINT"),
            // v0.138.0: the clients a sitting's listens came from (#102).
            ("sessions", "clients", "TEXT"),
            // v0.140.0: when gear left, and when a loan ends (#165).
            ("equipment", "left_at", "BIGINT"),
            ("equipment", "due_back", "BIGINT"),
            // v0.140.0: a cassette's C-number (#103).
            ("physical_releases", "tape_minutes", "BIGINT"),
        ] {
            if !has_column(&self.pool, table, column).await? {
                info!("⚙️ Migrating: {table}.{column}...");
                sqlx::query(&format!("ALTER TABLE {table} ADD COLUMN {column} {ty}"))
                    .execute(&self.pool)
                    .await?;
            }
        }

        // v0.140.0: what kind of listen each one is (#162), the Shelf's filed
        // once as the column arrives.
        if !has_column(&self.pool, "scrobbles", "medium").await? {
            info!("⚙️ Migrating: scrobbles.medium...");
            sqlx::query("ALTER TABLE scrobbles ADD COLUMN medium TEXT NOT NULL DEFAULT 'digital'")
                .execute(&self.pool)
                .await?;
            self.backfill_listen_mediums().await?;
        }

        // v0.141.0 (#155): a format said rather than measured.
        for column in ["declared_format", "declared_by"] {
            if !has_column(&self.pool, "scrobbles", column).await? {
                info!("⚙️ Migrating: scrobbles.{column}...");
                sqlx::query(&format!("ALTER TABLE scrobbles ADD COLUMN {column} TEXT"))
                    .execute(&self.pool)
                    .await?;
            }
        }
        // v0.141.0 (#181): what the owner's own script said, and who may have one.
        for (table, column, ty) in [
            ("scrobbles", "custom_score", "DOUBLE PRECISION"),
            ("scrobbles", "custom_badge", "TEXT"),
            ("scrobbles", "custom_reason", "TEXT"),
            ("scrobbles", "custom_version", "TEXT"),
            ("users", "scripting_allowed", "BIGINT NOT NULL DEFAULT 0"),
        ] {
            if !has_column(&self.pool, table, column).await? {
                info!("⚙️ Migrating: {table}.{column}...");
                sqlx::query(&format!("ALTER TABLE {table} ADD COLUMN {column} {ty}"))
                    .execute(&self.pool)
                    .await?;
            }
        }
        self.carry_chain_rules_once().await?;

        // v0.143.0 (#96): the ID token a sign-out through OpenID Connect hands
        // back. Every sign-in writes the column, so without it none works.
        if !has_column(&self.pool, "web_sessions", "id_token").await? {
            info!("⚙️ Migrating: web_sessions.id_token...");
            sqlx::query("ALTER TABLE web_sessions ADD COLUMN id_token TEXT")
                .execute(&self.pool)
                .await?;
        }

        // How many tracks a release has, for "9 of 12 heard" (#205).
        if !has_column(&self.pool, "release_facts", "tracks").await? {
            sqlx::query("ALTER TABLE release_facts ADD COLUMN tracks BIGINT")
                .execute(&self.pool)
                .await?;
        }

        // v0.143.0 (#213): which library a remembered match was found in.
        if !has_column(&self.pool, "playlist_matches", "library_id").await? {
            info!("⚙️ Migrating: playlist_matches.library_id...");
            sqlx::query("ALTER TABLE playlist_matches ADD COLUMN library_id TEXT")
                .execute(&self.pool)
                .await?;
        }

        // Last: every column added above is text in the server's own order.
        self.text_in_byte_order().await
    }

    /// Text columns made before v0.144.0 sort and fold by the alphabet the
    /// server was set up with. Give them SQLite's order (see `dialect`).
    ///
    /// No row is rewritten, but every index over text is built again. Only our
    /// own tables: the schema may hold somebody else's. One transaction, so an
    /// upgrade that is stopped halfway starts over.
    #[cfg(feature = "postgres")]
    async fn text_in_byte_order(&self) -> Result<(), sqlx::Error> {
        let columns: Vec<(String, String)> = sqlx::query_as(
            "SELECT c.relname::text, a.attname::text
               FROM pg_class c
               JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum > 0 AND NOT a.attisdropped
               JOIN pg_collation l ON l.oid = a.attcollation
              WHERE c.relkind = 'r' AND c.relnamespace = current_schema()::regnamespace
                AND a.atttypid = 'text'::regtype AND l.collname <> 'C'
              ORDER BY c.relname, a.attnum",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut tables: std::collections::BTreeMap<String, Vec<String>> = Default::default();
        for (table, column) in columns {
            if super::transfer::table(&table).is_some() {
                tables
                    .entry(table)
                    .or_default()
                    .push(format!("ALTER COLUMN \"{column}\" TYPE TEXT COLLATE \"C\""));
            }
        }
        if tables.is_empty() {
            return Ok(());
        }
        info!(
            "⚙️ Migrating: text in {} table(s) sorts as it does on SQLite. Their indexes are \
             built again, which can take a minute on a long history...",
            tables.len()
        );
        let mut tx = crate::db::begin_write(&self.pool).await?;
        for (table, changes) in &tables {
            sqlx::query(&format!("ALTER TABLE \"{table}\" {}", changes.join(", ")))
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        // A statement prepared before the change is refused after it ("cached
        // plan must not change result type"), for as long as its connection
        // lives.
        let mut idle = Vec::new();
        while let Some(mut conn) = self.pool.try_acquire() {
            sqlx::Connection::clear_cached_statements(&mut *conn).await?;
            idle.push(conn);
        }
        drop(idle);
        // A changed column loses its statistics, and autovacuum gathers new
        // ones only once enough rows have changed.
        for table in tables.keys() {
            sqlx::query(&format!("ANALYZE \"{table}\"")).execute(&self.pool).await?;
        }
        Ok(())
    }

    #[cfg(not(feature = "postgres"))]
    async fn migrate_sqlite(&self) -> Result<(), sqlx::Error> {
        /// Does `table` already have `column`?
        ///
        /// The schema catalogue is the one thing no dialect layer can paper
        /// over — SQLite answers through `pragma_table_info` and Postgres
        /// through `information_schema`, and they are different queries rather
        /// than one query spelled twice.
        async fn has_column(pool: &Pool<Db>, table: &str, column: &str) -> bool {
            #[cfg(not(feature = "postgres"))]
            let sql = format!(
                "SELECT COUNT(*) FROM pragma_table_info('{}') WHERE name='{}'",
                table, column
            );
            #[cfg(feature = "postgres")]
            let sql = format!(
                "SELECT COUNT(*) FROM information_schema.columns \
                 WHERE table_name = '{}' AND column_name = '{}'",
                table, column
            );
            let result: Result<(i64,), _> = sqlx::query_as(&sql).fetch_one(pool).await;
            matches!(result, Ok((count,)) if count > 0)
        }

        // Migration 1: MusicBrainz fields
        if !has_column(&self.pool, "scrobbles", "mbid_recording").await {
            info!("⚙️ Migrating: adding MusicBrainz fields...");
            for col in &[
                "mbid_recording TEXT",
                "mbid_release TEXT",
                "mbid_artist TEXT",
                "caa_id INTEGER",
                "caa_release_mbid TEXT",
            ] {
                let _ = sqlx::query(&format!("ALTER TABLE scrobbles ADD COLUMN {}", col))
                    .execute(&self.pool)
                    .await;
            }
        }

        // Migration 2: user_id
        if !has_column(&self.pool, "scrobbles", "user_id").await {
            info!("⚙️ Migrating: adding user_id...");
            let _ =
                sqlx::query("ALTER TABLE scrobbles ADD COLUMN user_id INTEGER NOT NULL DEFAULT 1")
                    .execute(&self.pool)
                    .await;
            let _ = sqlx::query("CREATE UNIQUE INDEX IF NOT EXISTS idx_scrobbles_user_source ON scrobbles(user_id, source_id, source_name)")
                .execute(&self.pool).await;
        }

        // Migration 3: Phase 2 quality + context columns
        if !has_column(&self.pool, "scrobbles", "format_type").await {
            info!("⚙️ Migrating: adding Phase 2 quality and context fields...");
            for col in &[
                "format_type TEXT",
                "codec TEXT",
                "bitrate INTEGER",
                "sample_rate INTEGER",
                "bit_depth INTEGER",
                "channels INTEGER",
                "is_lossless BOOLEAN",
                "dsd_rate INTEGER",
                "dsd_multiplier INTEGER",
                "delivery_codec TEXT",
                "delivery_bitrate INTEGER",
                "is_transcoded BOOLEAN",
                "transcode_reason TEXT",
                "quality_score REAL",
                "device_id INTEGER",
                "chain_id INTEGER",
                "session_id INTEGER",
                "listening_context TEXT",
                "submission_client TEXT",
            ] {
                let _ = sqlx::query(&format!("ALTER TABLE scrobbles ADD COLUMN {}", col))
                    .execute(&self.pool)
                    .await;
            }
        }

        // Migration 4: role column on users
        if !has_column(&self.pool, "users", "role").await {
            info!("⚙️ Migrating: adding role column to users...");
            let _ = sqlx::query("ALTER TABLE users ADD COLUMN role TEXT NOT NULL DEFAULT 'user'")
                .execute(&self.pool)
                .await;
            // First user (id=1) is always admin
            let _ = sqlx::query("UPDATE users SET role = 'admin' WHERE id = 1")
                .execute(&self.pool)
                .await;
            info!("✅ Role migration complete");
        }

        // Migration 5: per-sink delivery tracking
        if !has_column(&self.pool, "scrobbles", "delivered_sinks").await {
            info!("⚙️ Migrating: adding delivered_sinks...");
            let _ = sqlx::query(
                "ALTER TABLE scrobbles ADD COLUMN delivered_sinks TEXT NOT NULL DEFAULT '[]'",
            )
            .execute(&self.pool)
            .await;
        }

        // Migration 6: disabled flag on users
        if !has_column(&self.pool, "users", "disabled").await {
            info!("⚙️ Migrating: adding users.disabled...");
            let _ = sqlx::query("ALTER TABLE users ADD COLUMN disabled INTEGER NOT NULL DEFAULT 0")
                .execute(&self.pool)
                .await;
        }

        // Migration 7: track_number on scrobbles (album-playthrough analytics)
        if !has_column(&self.pool, "scrobbles", "track_number").await {
            info!("⚙️ Migrating: adding scrobbles.track_number...");
            let _ = sqlx::query("ALTER TABLE scrobbles ADD COLUMN track_number INTEGER")
                .execute(&self.pool)
                .await;
        }

        // Migration 8: language on scrobbles (language breakdown analytics)
        if !has_column(&self.pool, "scrobbles", "language").await {
            info!("⚙️ Migrating: adding scrobbles.language...");
            let _ = sqlx::query("ALTER TABLE scrobbles ADD COLUMN language TEXT")
                .execute(&self.pool)
                .await;
        }

        // Migration: which `user_sources` row a listen came from. Needed once a
        // user can have two Plex servers — `plex-55821-np` alone doesn't say
        // which one, so the artwork proxy would have to guess.
        if !has_column(&self.pool, "scrobbles", "source_ref").await {
            info!("⚙️ Migrating: adding scrobbles.source_ref...");
            let _ = sqlx::query("ALTER TABLE scrobbles ADD COLUMN source_ref INTEGER")
                .execute(&self.pool)
                .await;
        }

        // Migration: several sources of the same kind per user. SQLite can't
        // drop a UNIQUE constraint in place, so the table is rebuilt. Guarded on
        // the `label` column, which only the new shape has.
        if !has_column(&self.pool, "user_sources", "label").await {
            info!("⚙️ Migrating: allowing multiple sources of the same kind...");
            let rebuild = [
                "CREATE TABLE IF NOT EXISTS user_sources_new (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    user_id INTEGER NOT NULL REFERENCES users(id),
                    kind TEXT NOT NULL,
                    label TEXT NOT NULL DEFAULT '',
                    enabled INTEGER NOT NULL DEFAULT 1,
                    url TEXT NOT NULL DEFAULT '',
                    credentials TEXT NOT NULL DEFAULT '',
                    remote_account TEXT,
                    poll_interval_secs INTEGER,
                    options TEXT NOT NULL DEFAULT '{}',
                    last_polled_at INTEGER,
                    last_error TEXT,
                    updated_at INTEGER NOT NULL DEFAULT 0
                )",
                "INSERT INTO user_sources_new
                    (id, user_id, kind, label, enabled, url, credentials, remote_account,
                     poll_interval_secs, options, last_polled_at, last_error, updated_at)
                 SELECT id, user_id, kind, '', enabled, url, credentials, remote_account,
                        poll_interval_secs, options, last_polled_at, last_error, updated_at
                 FROM user_sources",
                "DROP TABLE user_sources",
                "ALTER TABLE user_sources_new RENAME TO user_sources",
            ];
            for stmt in rebuild {
                if let Err(e) = sqlx::query(stmt).execute(&self.pool).await {
                    error!("user_sources rebuild failed: {} — leaving the old table in place", e);
                    break;
                }
            }
        }

        // Migration: resolved artwork URL. Supersedes deriving a Cover Art
        // Archive link from caa_id — artwork can now come from Deezer or the
        // user's own library, neither of which has a CAA id.
        if !has_column(&self.pool, "scrobbles", "artwork_url").await {
            info!("⚙️ Migrating: adding scrobbles.artwork_url...");
            let _ = sqlx::query("ALTER TABLE scrobbles ADD COLUMN artwork_url TEXT")
                .execute(&self.pool)
                .await;
        }

        // Migration: skipped listens (Rockbox logs mark rows L or S). Stored so
        // skip-rate analytics are possible, but excluded from every count.
        if !has_column(&self.pool, "scrobbles", "skipped").await {
            info!("⚙️ Migrating: adding scrobbles.skipped...");
            let _ = sqlx::query(
                "ALTER TABLE scrobbles ADD COLUMN skipped BOOLEAN NOT NULL DEFAULT FALSE",
            )
            .execute(&self.pool)
            .await;
        }

        // Migration: the Spotify track id a listen came in with. Written only by
        // the Spotify export importer, and read by nothing yet — it is kept
        // because it is the single external identifier that export carries, and
        // re-deriving it later would mean asking the user for the zip again.
        if !has_column(&self.pool, "scrobbles", "spotify_track_id").await {
            info!("⚙️ Migrating: adding scrobbles.spotify_track_id...");
            let _ = sqlx::query("ALTER TABLE scrobbles ADD COLUMN spotify_track_id TEXT")
                .execute(&self.pool)
                .await;
        }

        // Migration: per-source options (library/device filters). `user_sources`
        // is young enough that few databases will need this, but the table was
        // shipped without the column for one build.
        if !has_column(&self.pool, "user_sources", "options").await {
            info!("⚙️ Migrating: adding user_sources.options...");
            let _ = sqlx::query(
                "ALTER TABLE user_sources ADD COLUMN options TEXT NOT NULL DEFAULT '{}'",
            )
            .execute(&self.pool)
            .await;
        }

        // Migration: release year, for the by-decade breakdown.
        if !has_column(&self.pool, "scrobbles", "release_year").await {
            info!("⚙️ Migrating: adding scrobbles.release_year...");
            let _ = sqlx::query("ALTER TABLE scrobbles ADD COLUMN release_year INTEGER")
                .execute(&self.pool)
                .await;
        }

        // Migration: a token's default signal chain. One token per app ("Pano
        // on Android", "fooyin") is how people actually organise these, so the
        // token is the natural place to say what the listens through it came
        // out of — no client-side config, nothing to type per listen.
        // Migration: sessions become a thing you can look at, name, merge and
        // split — so they need a stable identity that survives all of that.
        // `uuid` is added now rather than when Phase 6 shares one outward,
        // because retrofitting an id onto rows other instances already hold is
        // the migration that section warns about.
        if !has_column(&self.pool, "sessions", "uuid").await {
            info!("⚙️ Migrating: adding sessions.uuid/title/updated_at...");
            for col in ["uuid TEXT", "title TEXT", "updated_at INTEGER"] {
                let _ = sqlx::query(&format!("ALTER TABLE sessions ADD COLUMN {}", col))
                    .execute(&self.pool)
                    .await;
            }
            // Backfill: every existing session gets an id too, or the ones that
            // predate this are the only ones that can never be shared.
            let ids: Vec<(i64,)> = sqlx::query_as("SELECT id FROM sessions WHERE uuid IS NULL")
                .fetch_all(&self.pool)
                .await
                .unwrap_or_default();
            for (id,) in ids {
                let _ = sqlx::query("UPDATE sessions SET uuid = ? WHERE id = ?")
                    .bind(new_uuid())
                    .bind(id)
                    .execute(&self.pool)
                    .await;
            }
        }

        // Migration: the full artist credit, kept when a `feat.` suffix is
        // folded out of `artist` so the featured performer is never lost —
        // it just stops fragmenting every grouping query.
        if !has_column(&self.pool, "scrobbles", "artist_credit").await {
            info!("⚙️ Migrating: adding scrobbles.artist_credit...");
            let _ = sqlx::query("ALTER TABLE scrobbles ADD COLUMN artist_credit TEXT")
                .execute(&self.pool)
                .await;
        }

        // Migration: the artist string the source sent, kept only when
        // `normalise_credit` reduced `artist` to the primary — so a listen is
        // forwarded exactly as the client named it while every grouping query
        // sees one artist.
        if !has_column(&self.pool, "scrobbles", "artist_display").await {
            info!("⚙️ Migrating: adding scrobbles.artist_display...");
            let _ = sqlx::query("ALTER TABLE scrobbles ADD COLUMN artist_display TEXT")
                .execute(&self.pool)
                .await;
        }

        // Migration: the credit a sanitiser split overwrote, kept the first
        // time it is overwritten. With `artist_display` holding the artist, it
        // makes every split reversible: the older featured-credit fold's string
        // ("Daft Punk feat. Romanthony") lived only in `artist_credit`.
        // Migration: whether MusicBrainz's recording credit has been applied —
        // the queue the credits backfill works through, one listen once.
        if !has_column(&self.pool, "scrobbles", "credit_source").await {
            info!("⚙️ Migrating: adding scrobbles.credit_source...");
            let _ = sqlx::query("ALTER TABLE scrobbles ADD COLUMN credit_source TEXT")
                .execute(&self.pool)
                .await;
        }

        // Migration: the record's artist by name — kept wherever a source or
        // MusicBrainz says it, since it is what an album is filed under on a
        // compilation, a soundtrack or a box set.
        if !has_column(&self.pool, "scrobbles", "album_artist").await {
            info!("⚙️ Migrating: adding scrobbles.album_artist...");
            let _ = sqlx::query("ALTER TABLE scrobbles ADD COLUMN album_artist TEXT")
                .execute(&self.pool)
                .await;
        }

        // Migration: who a record is filed under, frozen so that re-crediting a
        // track never moves its album. NULL reads as `artist`, so there is
        // nothing to backfill; a known album artist is copied in.
        if !has_column(&self.pool, "scrobbles", "album_filed_under").await {
            info!("⚙️ Migrating: adding scrobbles.album_filed_under...");
            let _ = sqlx::query("ALTER TABLE scrobbles ADD COLUMN album_filed_under TEXT")
                .execute(&self.pool)
                .await;
            let _ = sqlx::query(
                "UPDATE scrobbles SET album_filed_under = album_artist
                  WHERE album_artist IS NOT NULL AND TRIM(album_artist) != ''",
            )
            .execute(&self.pool)
            .await;
        }

        // Migration: performer or composer as the primary on a classical listen.
        if !has_column(&self.pool, "users", "credit_primary").await {
            info!("⚙️ Migrating: adding users.credit_primary...");
            let _ = sqlx::query(
                "ALTER TABLE users ADD COLUMN credit_primary TEXT NOT NULL DEFAULT 'performer'",
            )
            .execute(&self.pool)
            .await;
        }

        if !has_column(&self.pool, "scrobbles", "previous_artist_credit").await {
            info!("⚙️ Migrating: adding scrobbles.previous_artist_credit...");
            let _ = sqlx::query("ALTER TABLE scrobbles ADD COLUMN previous_artist_credit TEXT")
                .execute(&self.pool)
                .await;
        }

        // Migration: which token a session's listens came in on. A change of
        // token means a change of app, which in practice means a change of
        // setup — so it ends the session even inside the 30-minute gap.
        if !has_column(&self.pool, "sessions", "token_id").await {
            info!("⚙️ Migrating: adding sessions.token_id...");
            let _ = sqlx::query(
                "ALTER TABLE sessions ADD COLUMN token_id INTEGER REFERENCES tokens(id)",
            )
            .execute(&self.pool)
            .await;
        }

        if !has_column(&self.pool, "tokens", "default_chain_id").await {
            info!("⚙️ Migrating: adding tokens.default_chain_id...");
            let _ = sqlx::query(
                "ALTER TABLE tokens ADD COLUMN default_chain_id INTEGER REFERENCES signal_chains(id)",
            )
            .execute(&self.pool)
            .await;
        }

        // Migration: whether a token's `import` submissions are live listens.
        // FALSE for every existing token, deliberately — an upgrade must not
        // start forwarding anything that wasn't being forwarded yesterday.
        if !has_column(&self.pool, "tokens", "imports_are_live").await {
            info!("⚙️ Migrating: adding tokens.imports_are_live...");
            let _ =
                sqlx::query("ALTER TABLE tokens ADD COLUMN imports_are_live BOOLEAN DEFAULT FALSE")
                    .execute(&self.pool)
                    .await;
        }

        // Migration: a token made on a source puts it in plugin mode (v0.125.0).
        if !has_column(&self.pool, "tokens", "source_ref").await {
            info!("⚙️ Migrating: adding tokens.source_ref...");
            let _ = sqlx::query("ALTER TABLE tokens ADD COLUMN source_ref INTEGER")
                .execute(&self.pool)
                .await;
        }

        // Migration: a chain's icon. Which setup a listen came out of is the
        // thing this app is about, and a name in a dropdown is a poor way to
        // recognise one at a glance.
        if !has_column(&self.pool, "signal_chains", "icon").await {
            info!("⚙️ Migrating: adding signal_chains.icon...");
            let _ = sqlx::query("ALTER TABLE signal_chains ADD COLUMN icon TEXT")
                .execute(&self.pool)
                .await;
        }

        // Migration: Phase 6's sharing switch. FALSE for every chain that
        // existed before the column, which is the only safe direction — nobody
        // consents to publishing their listening by upgrading a binary. Same
        // rule `users.public_now_playing` follows.
        // Patch: a dub is a crate row that came from a *person*.
        //
        // `origin` already carries a name, but it is free text shared with
        // model connections — so the person is a real reference rather than a
        // string somebody could spell two ways. Deliberately not a second
        // table: a dub *is* a crate entry, and it lands on the page the user
        // already visits for records they are still flipping through.
        if !has_column(&self.pool, "recommendations", "from_user_id").await {
            info!("⚙️ Migrating: adding recommendations.from_user_id...");
            let _ = sqlx::query(
                "ALTER TABLE recommendations ADD COLUMN from_user_id INTEGER REFERENCES users(id)",
            )
            .execute(&self.pool)
            .await;
        }

        // Patch: which sitting a joint listen belonged to.
        //
        // The uuid of the spool, not its row id — it is the identity that
        // survives being handed to another instance, the same reason
        // `sessions.uuid` exists.
        if !has_column(&self.pool, "spools", "session_uuid").await {
            info!("⚙️ Migrating: adding spools.session_uuid...");
            let _ = sqlx::query("ALTER TABLE spools ADD COLUMN session_uuid TEXT")
                .execute(&self.pool)
                .await;
        }

        // **Here rather than in `init()`**, because it names a migrated column
        // and `init()` runs first — on a database predating that column the
        // CREATE fails and takes startup down with it. That is the v0.61.1
        // crash-loop exactly, and the rule it left behind: anything in `init()`
        // that *references* a migrated column has the same ordering problem as
        // the column itself. By this line a fresh database has it from `init()`
        // and a migrated one from the block above.
        //
        // One reconstructed spool per (host, sitting). Handing the same evening
        // to a *second* person adds them to the sitting that already exists
        // rather than minting a parallel one — a sitting is one event however
        // many people were in it.
        sqlx::query(
            "CREATE UNIQUE INDEX IF NOT EXISTS idx_spools_one_per_sitting
             ON spools(host_user_id, session_uuid) WHERE session_uuid IS NOT NULL",
        )
        .execute(&self.pool)
        .await?;

        if !has_column(&self.pool, "spool_captures", "company").await {
            info!("⚙️ Migrating: adding spool_captures.company...");
            let _ = sqlx::query("ALTER TABLE spool_captures ADD COLUMN company TEXT")
                .execute(&self.pool)
                .await;
        }

        if !has_column(&self.pool, "scrobbles", "company").await {
            info!("⚙️ Migrating: adding scrobbles.company...");
            let _ = sqlx::query("ALTER TABLE scrobbles ADD COLUMN company TEXT")
                .execute(&self.pool)
                .await;
        }

        if !has_column(&self.pool, "scrobbles", "joint_session_id").await {
            info!("⚙️ Migrating: adding scrobbles.joint_session_id...");
            let _ = sqlx::query("ALTER TABLE scrobbles ADD COLUMN joint_session_id TEXT")
                .execute(&self.pool)
                .await;
        }

        // Patch: an existing account is not published by an upgrade.
        if !has_column(&self.pool, "users", "federation_enabled").await {
            info!("⚙️ Migrating: adding users.federation_enabled...");
            let _ = sqlx::query(
                "ALTER TABLE users ADD COLUMN federation_enabled INTEGER NOT NULL DEFAULT 0",
            )
            .execute(&self.pool)
            .await;
        }

        // Nobody is published by an upgrade — the rule `public_now_playing`
        // and `federation_enabled` both follow, and the one that matters most
        // here: a patch accepted under the old rule was accepted on the
        // understanding that an unshared chain published nothing.
        if !has_column(&self.pool, "users", "share_all_with_patched").await {
            info!("⚙️ Migrating: adding users.share_all_with_patched...");
            let _ = sqlx::query(
                "ALTER TABLE users ADD COLUMN share_all_with_patched INTEGER NOT NULL DEFAULT 0",
            )
            .execute(&self.pool)
            .await;
        }

        // A side played before the shelf stamped its own sleeve got a cover per
        // *track* from a provider — eleven tracks off one record, eleven
        // different covers. Nothing was lost, so this simply rewrites them to
        // the sleeve the shelf is holding.
        //
        // Marker-guarded rather than run every start: it is a write per
        // release, and after the first pass there is nothing to do.
        if self.get_app_setting("physical_artwork_repaired").await.ok().flatten().is_none() {
            let releases: Vec<(i64, i64)> =
                sqlx::query_as("SELECT id, user_id FROM physical_releases")
                    .fetch_all(&self.pool)
                    .await
                    .unwrap_or_default();
            let mut fixed = 0u64;
            for (id, user_id) in releases {
                if let Ok(Some(cover)) = self.physical_cover(user_id, id).await {
                    fixed += self.set_physical_artwork(user_id, id, &cover).await.unwrap_or(0);
                }
            }
            if fixed > 0 {
                info!("⚙️ Migrating: put {fixed} shelf listen(s) back on their own sleeve...");
            }
            let _ = self.set_app_setting("physical_artwork_repaired", "1").await;
        }

        for (col, ty) in [("acquired_as", "TEXT"), ("acquired_from", "TEXT")] {
            if !has_column(&self.pool, "physical_releases", col).await {
                info!("⚙️ Migrating: adding physical_releases.{col}...");
                let _ =
                    sqlx::query(&format!("ALTER TABLE physical_releases ADD COLUMN {col} {ty}"))
                        .execute(&self.pool)
                        .await;
            }
        }

        if !has_column(&self.pool, "scrobbles", "language_source").await {
            info!("⚙️ Migrating: adding scrobbles.language_source...");
            let _ = sqlx::query("ALTER TABLE scrobbles ADD COLUMN language_source TEXT")
                .execute(&self.pool)
                .await;
        }

        // The placeholder used to be credited like a performer, so an existing
        // history holds `scrobble_artists` rows for it — and those are what put
        // "Various Artists" third on Top Charts. `credited_artists` no longer
        // writes them; this clears the ones already there.
        //
        // Read first, delete only if there is something to delete: this runs on
        // every start, and an unconditional DELETE would take the write lock
        // each time to do nothing. The read is a seek on
        // `idx_scrobble_artists_key`.
        let stale: Option<(i64,)> = sqlx::query_as(&format!(
            "SELECT 1 FROM scrobble_artists WHERE artist_key {IS_VARIOUS} LIMIT 1"
        ))
        .fetch_optional(&self.pool)
        .await
        .unwrap_or(None);
        if stale.is_some() {
            info!("⚙️ Migrating: dropping 'Various Artists' credits — it is a filing convention, not a performer...");
            let _ =
                sqlx::query(&format!("DELETE FROM scrobble_artists WHERE artist_key {IS_VARIOUS}"))
                    .execute(&self.pool)
                    .await;
        }

        if !has_column(&self.pool, "signal_chains", "shared").await {
            info!("⚙️ Migrating: adding signal_chains.shared...");
            let _ = sqlx::query(
                "ALTER TABLE signal_chains ADD COLUMN shared BOOLEAN NOT NULL DEFAULT FALSE",
            )
            .execute(&self.pool)
            .await;
        }

        // Migration: artist-level genres. A genre is a property of an artist far
        // more than of one recording, and MusicBrainz tags it that way — so this
        // is where the useful answers actually are.
        if !has_column(&self.pool, "artists", "genres").await {
            info!("⚙️ Migrating: adding artists.genres...");
            let _ =
                sqlx::query("ALTER TABLE artists ADD COLUMN genres TEXT").execute(&self.pool).await;
        }

        // Migration: genres, which MusicBrainz has been handing over since the
        // cache existed. `mb_cache.genres` was written by every lookup and read
        // by nothing, while the ranged-stats payload shipped a hardcoded empty
        // list — the UI had a slot for this all along.
        if !has_column(&self.pool, "scrobbles", "genres").await {
            info!("⚙️ Migrating: adding scrobbles.genres...");
            let _ = sqlx::query("ALTER TABLE scrobbles ADD COLUMN genres TEXT")
                .execute(&self.pool)
                .await;
        }

        // Migration: the five quality fields that were parsed and thrown away.
        // `AudioQuality` has carried `container`, `delivery_sample_rate` and
        // `delivery_bit_depth` since Phase 2 and the ingest path filled them in,
        // but `save_scrobble` never had columns to bind them to — so the values
        // were built on every listen and dropped on the floor. `source_quality`
        // and `dsd_to_pcm_converted` arrived in the payload and weren't even
        // mapped. "Was this DSD converted to PCM before it reached me?" is a
        // question this app exists to answer and could not.
        if !has_column(&self.pool, "scrobbles", "container").await {
            info!("⚙️ Migrating: adding the remaining scrobble quality fields...");
            for col in &[
                "container TEXT",
                "source_quality TEXT",
                "dsd_to_pcm_converted BOOLEAN",
                "delivery_sample_rate INTEGER",
                "delivery_bit_depth INTEGER",
            ] {
                let _ = sqlx::query(&format!("ALTER TABLE scrobbles ADD COLUMN {}", col))
                    .execute(&self.pool)
                    .await;
            }
        }

        // Migration: a hand-set cover for a release, the counterpart of the
        // artist portrait override that has existed since v0.21.0. An album's
        // cover is otherwise whichever artwork the newest listen of it happens
        // to carry, and there was no way to say "not that one" — which for a
        // journal is the wrong answer to have no answer to.
        if !has_column(&self.pool, "entities", "image_url").await {
            info!("⚙️ Migrating: adding entities.image_url...");
            let _ = sqlx::query("ALTER TABLE entities ADD COLUMN image_url TEXT")
                .execute(&self.pool)
                .await;
        }

        // Migration: CD and SACD on the shelf.
        //
        // `physical_releases.kind` carries a CHECK, and SQLite cannot alter a
        // constraint in place — the only way is to build the table again and
        // copy. That is why this one is a whole block rather than an
        // `ADD COLUMN`, and why it is guarded on the *constraint text* in
        // `sqlite_master` rather than on a column existing: the column has
        // always been there, it is what it will accept that changed.
        //
        // `physical_plays.release_id` points at this table, so foreign keys are
        // suspended for the swap — the pool opens with them on. They go back on
        // immediately after, and the whole thing is one transaction, so a crash
        // mid-rebuild leaves the old table rather than a half-copied one.
        let needs_disc_kinds: Option<(String,)> = sqlx::query_as(
            "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'physical_releases'",
        )
        .fetch_optional(&self.pool)
        .await
        .ok()
        .flatten();
        if needs_disc_kinds.is_some_and(|(sql,)| !sql.contains("'sacd'")) {
            info!("⚙️ Migrating: letting the shelf hold CDs and SACDs...");
            let _ = sqlx::query("PRAGMA foreign_keys = OFF").execute(&self.pool).await;
            let rebuild = async {
                let mut tx = crate::db::begin_write(&self.pool).await?;
                sqlx::query(
                    "CREATE TABLE physical_releases_new (
                        id INTEGER PRIMARY KEY AUTOINCREMENT,
                        user_id INTEGER NOT NULL REFERENCES users(id),
                        kind TEXT NOT NULL CHECK (kind IN ('vinyl', 'cassette', 'cd', 'sacd')),
                        artist TEXT NOT NULL, title TEXT NOT NULL,
                        year INTEGER,
                        mbid_release TEXT, discogs_id TEXT, barcode TEXT, catalog_number TEXT,
                        artwork_url TEXT,
                        tracks TEXT NOT NULL DEFAULT '[]',
                        notes TEXT,
                        added_at INTEGER NOT NULL
                    )",
                )
                .execute(&mut *tx)
                .await?;
                sqlx::query(
                    "INSERT INTO physical_releases_new
                     SELECT id, user_id, kind, artist, title, year, mbid_release, discogs_id,
                            barcode, catalog_number, artwork_url, tracks, notes, added_at
                       FROM physical_releases",
                )
                .execute(&mut *tx)
                .await?;
                sqlx::query("DROP TABLE physical_releases").execute(&mut *tx).await?;
                sqlx::query("ALTER TABLE physical_releases_new RENAME TO physical_releases")
                    .execute(&mut *tx)
                    .await?;
                tx.commit().await
            }
            .await;
            if let Err(e) = rebuild {
                warn!("Could not widen the shelf's formats: {}", e);
            }
            let _ = sqlx::query("PRAGMA foreign_keys = ON").execute(&self.pool).await;
        }

        // Migration: when you bought it, and what it gets played on.
        //
        // This has to come **after** the rebuild above, not before: that block
        // copies an explicit column list into a freshly created table, so any
        // column added ahead of it would be silently dropped on the one kind of
        // database that still needs it.
        if !has_column(&self.pool, "physical_releases", "purchased_at").await {
            info!("⚙️ Migrating: purchase dates and default gear on the shelf...");
            for col in &[
                "purchased_at INTEGER",
                "chain_id INTEGER REFERENCES signal_chains(id)",
                "equipment_id INTEGER REFERENCES equipment(id)",
            ] {
                let _ = sqlx::query(&format!("ALTER TABLE physical_releases ADD COLUMN {col}"))
                    .execute(&self.pool)
                    .await;
            }
        }
        // Where a pressing lives and which edition it is (v0.126.0, from
        // DVinyl). After the rebuild for the same reason as the block above.
        for col in ["location", "edition", "country", "label"] {
            if !has_column(&self.pool, "physical_releases", col).await {
                info!("⚙️ Migrating: adding physical_releases.{col}...");
                let _ =
                    sqlx::query(&format!("ALTER TABLE physical_releases ADD COLUMN {col} TEXT"))
                        .execute(&self.pool)
                        .await;
            }
        }
        if !has_column(&self.pool, "equipment", "purchased_at").await {
            info!("⚙️ Migrating: adding equipment.purchased_at...");
            let _ = sqlx::query("ALTER TABLE equipment ADD COLUMN purchased_at INTEGER")
                .execute(&self.pool)
                .await;
        }
        if !has_column(&self.pool, "equipment", "status").await {
            info!("⚙️ Migrating: adding equipment.status...");
            let _ = sqlx::query("ALTER TABLE equipment ADD COLUMN status TEXT")
                .execute(&self.pool)
                .await;
        }

        // Migration: give every listen already stored its artist credits.
        //
        // Backfilled rather than left to new listens only, because the whole
        // point is a history that already exists — "does Hilary Hahn get credit
        // for the Bach I played last year" has to be yes, or the feature reads
        // as broken for everybody except new users.
        //
        // Two sources, in this order: the primary from `scrobbles.artist`, and
        // anyone else out of `artist_credit`, which has been collecting the
        // performers since v0.17.0 and being read by almost nothing. So an
        // existing database has the data already — it was only ever the join
        // that was missing.
        //
        // Guarded on the table being *empty* rather than on a column existing:
        // the table is created by `init()` on every start, so `has_column`
        // would say yes immediately and skip the backfill forever.
        let credits_done: Option<(i64,)> =
            sqlx::query_as("SELECT COUNT(*) FROM (SELECT 1 FROM scrobble_artists LIMIT 1)")
                .fetch_optional(&self.pool)
                .await
                .ok()
                .flatten();
        let any_listens: Option<(i64,)> =
            sqlx::query_as("SELECT COUNT(*) FROM (SELECT 1 FROM scrobbles LIMIT 1)")
                .fetch_optional(&self.pool)
                .await
                .ok()
                .flatten();
        if credits_done.map(|(n,)| n) == Some(0) && any_listens.map(|(n,)| n) == Some(1) {
            info!("⚙️ Migrating: crediting every performer on the listens already stored...");
            if let Err(e) = self.backfill_scrobble_artists().await {
                // Not fatal. Charts fall back to the primary artist, which is
                // exactly what they did before this table existed, so a failed
                // backfill loses a feature rather than breaking the app.
                warn!("Could not backfill artist credits: {}", e);
            }
        }

        // Migration: re-file the DSD listens that were stored as lossy PCM.
        //
        // Both session sources tested `codec == "dsd"` where ffmpeg says
        // `dsd_lsbf_planar`, so every DSD listen ever polled was written with
        // `format_type = 'pcm'`, `is_lossless = 0` and a score of 60 — see
        // `models::codec_is_dsd`. Fixing the classifier only helps listens
        // recorded *after* it, because `quality_score` is written once at ingest
        // and never recomputed, so without this pass the reported symptom (a
        // "Lossy" bucket made entirely of SACD rips) never goes away.
        //
        // This is deliberately **not** the general rescore that
        // `AudioQuality::compute_score`'s doc comment warns against. That
        // warning is about changing the scoring *formula*, which would make
        // listens either side of the change incomparable. Here the formula is
        // untouched and the input was misparsed: these rows are being given the
        // score they should always have had.
        //
        // No marker is needed to make it run once. The `WHERE` matches only
        // rows that are still misclassified, so a second run selects nothing.
        if let Err(e) = self.reclassify_dsd_listens().await {
            // Not fatal: the rows stay as they were, which is exactly the state
            // every release before this one shipped.
            warn!("Could not re-file misclassified DSD listens: {}", e);
        }

        // Migration: Jellyfin/Emby bitrates from bits per second to kbps.
        // Runs until nothing matches; see `rescale_mediabrowser_bitrates`.
        if let Err(e) = self.rescale_mediabrowser_bitrates().await {
            warn!("Could not rescale Jellyfin/Emby bitrates: {}", e);
        }

        // Migration: a note can hang off a report period.
        //
        // The second CHECK rebuild in this file, and for the same reason as the
        // shelf's: `notes` enforces "exactly one target" with a constraint, and
        // SQLite cannot alter one in place. Guarded on the constraint text, not
        // on the column — a `period_key` added by `ADD COLUMN` would sit under
        // the *old* CHECK, which reads `(entity_id IS NULL) <> (scrobble_id IS
        // NULL)` and would reject every period note as having no target at all.
        //
        // `note_revisions.note_id` references this table, so foreign keys come
        // off for the swap and the whole thing is one transaction. Note the
        // insert names its columns on both sides: the new table has one more,
        // and a bare `INSERT INTO … SELECT *` would shift `body_md` into it.
        let notes_sql: Option<(String,)> =
            sqlx::query_as("SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'notes'")
                .fetch_optional(&self.pool)
                .await
                .ok()
                .flatten();
        if notes_sql.is_some_and(|(sql,)| !sql.contains("period_key")) {
            info!("⚙️ Migrating: letting a liner note hang off a report period...");
            let _ = sqlx::query("PRAGMA foreign_keys = OFF").execute(&self.pool).await;
            let rebuild = async {
                let mut tx = crate::db::begin_write(&self.pool).await?;
                sqlx::query(
                    "CREATE TABLE notes_new (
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
                               + (period_key IS NOT NULL) = 1)
                    )",
                )
                .execute(&mut *tx)
                .await?;
                sqlx::query(
                    "INSERT INTO notes_new
                            (id, user_id, entity_id, scrobble_id, body_md,
                             visibility, created_at, updated_at)
                     SELECT  id, user_id, entity_id, scrobble_id, body_md,
                             visibility, created_at, updated_at
                       FROM notes",
                )
                .execute(&mut *tx)
                .await?;
                sqlx::query("DROP TABLE notes").execute(&mut *tx).await?;
                sqlx::query("ALTER TABLE notes_new RENAME TO notes").execute(&mut *tx).await?;
                // Dropped with the old table, so they are rebuilt here rather
                // than left to `init()` — which has already run by now.
                for idx in &[
                    "CREATE UNIQUE INDEX IF NOT EXISTS idx_notes_user_entity ON notes(user_id, entity_id) WHERE entity_id IS NOT NULL",
                    "CREATE UNIQUE INDEX IF NOT EXISTS idx_notes_user_scrobble ON notes(user_id, scrobble_id) WHERE scrobble_id IS NOT NULL",
                    "CREATE UNIQUE INDEX IF NOT EXISTS idx_notes_user_period ON notes(user_id, period_key) WHERE period_key IS NOT NULL",
                ] {
                    sqlx::query(idx).execute(&mut *tx).await?;
                }
                tx.commit().await
            }
            .await;
            if let Err(e) = rebuild {
                warn!("Could not widen what a liner note can be about: {}", e);
            }
            let _ = sqlx::query("PRAGMA foreign_keys = ON").execute(&self.pool).await;
        }

        // Migration: a note can hang off one line of a lyric — a **pin**.
        //
        // The third CHECK rebuild in this file, and the same shape as the two
        // above it: SQLite cannot alter a constraint in place, and this one has
        // to gain a fourth term. Guarded on the **constraint text** rather than
        // on a column, because a `line_key` added by `ADD COLUMN` would sit
        // under the old three-term CHECK, which reads `… = 1` over three
        // targets and would reject every pin as having no target at all.
        //
        // `note_revisions.note_id` references this table, so foreign keys come
        // off for the swap and the whole thing is one transaction. The insert
        // names its columns on both sides: the new table has two more, and a
        // bare `INSERT INTO … SELECT *` would shift `body_md` into one of them.
        let notes_sql: Option<(String,)> =
            sqlx::query_as("SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'notes'")
                .fetch_optional(&self.pool)
                .await
                .ok()
                .flatten();
        if notes_sql.is_some_and(|(sql,)| !sql.contains("line_key")) {
            info!("⚙️ Migrating: letting a liner note be pinned to a lyric line...");
            let _ = sqlx::query("PRAGMA foreign_keys = OFF").execute(&self.pool).await;
            let rebuild = async {
                let mut tx = crate::db::begin_write(&self.pool).await?;
                sqlx::query(
                    "CREATE TABLE notes_new (
                        id INTEGER PRIMARY KEY AUTOINCREMENT,
                        user_id INTEGER NOT NULL REFERENCES users(id),
                        entity_id INTEGER REFERENCES entities(id),
                        scrobble_id INTEGER REFERENCES scrobbles(id),
                        period_key TEXT,
                        line_key TEXT,
                        line_label TEXT,
                        body_md TEXT NOT NULL,
                        visibility TEXT NOT NULL DEFAULT 'private',
                        created_at INTEGER NOT NULL,
                        updated_at INTEGER NOT NULL,
                        CHECK ((entity_id IS NOT NULL) + (scrobble_id IS NOT NULL)
                               + (period_key IS NOT NULL) + (line_key IS NOT NULL) = 1),
                        CHECK ((line_key IS NULL) = (line_label IS NULL))
                    )",
                )
                .execute(&mut *tx)
                .await?;
                sqlx::query(
                    "INSERT INTO notes_new
                            (id, user_id, entity_id, scrobble_id, period_key, body_md,
                             visibility, created_at, updated_at)
                     SELECT  id, user_id, entity_id, scrobble_id, period_key, body_md,
                             visibility, created_at, updated_at
                       FROM notes",
                )
                .execute(&mut *tx)
                .await?;
                sqlx::query("DROP TABLE notes").execute(&mut *tx).await?;
                sqlx::query("ALTER TABLE notes_new RENAME TO notes").execute(&mut *tx).await?;
                // Dropped with the old table, so they are rebuilt here rather
                // than left to `init()`, which has already run by now.
                for idx in &[
                    "CREATE UNIQUE INDEX IF NOT EXISTS idx_notes_user_entity ON notes(user_id, entity_id) WHERE entity_id IS NOT NULL",
                    "CREATE UNIQUE INDEX IF NOT EXISTS idx_notes_user_scrobble ON notes(user_id, scrobble_id) WHERE scrobble_id IS NOT NULL",
                    "CREATE UNIQUE INDEX IF NOT EXISTS idx_notes_user_period ON notes(user_id, period_key) WHERE period_key IS NOT NULL",
                ] {
                    sqlx::query(idx).execute(&mut *tx).await?;
                }
                tx.commit().await
            }
            .await;
            if let Err(e) = rebuild {
                warn!("Could not let a liner note be pinned to a lyric line: {}", e);
            }
            let _ = sqlx::query("PRAGMA foreign_keys = ON").execute(&self.pool).await;
        }

        // Deliberately here rather than in `init()` alongside the other two note
        // indexes, and this is the trap: `init()` runs *before* `migrate()`, so
        // on an existing database `period_key` does not exist yet and creating
        // an index on it fails — and `init()` propagates with `?`, so the whole
        // process exits and systemd restarts it forever. Shipped exactly that
        // way in v0.61.0; `an_existing_database_opens_and_gains_period_notes`
        // is the check that was missing.
        //
        // A fresh database gets the column from `init()`, a migrated one from
        // the block above, so by this line it always exists.
        sqlx::query("CREATE UNIQUE INDEX IF NOT EXISTS idx_notes_user_period ON notes(user_id, period_key) WHERE period_key IS NOT NULL")
            .execute(&self.pool)
            .await?;

        // One pin per line per user, the rule every other note target follows —
        // a note is a living document, edited in place. In `migrate()` and not
        // `init()` for exactly the reason above: on a database that predates
        // the rebuild `line_key` does not exist when `init()` runs, and `init()`
        // propagates with `?`.
        sqlx::query("CREATE UNIQUE INDEX IF NOT EXISTS idx_notes_user_line ON notes(user_id, line_key) WHERE line_key IS NOT NULL")
            .execute(&self.pool)
            .await?;

        // Migration: a user's own profile.
        //
        // `avatar_url` is a URL rather than a blob for the same reason the
        // shelf's scans are files on disk — but unlike a booklet an avatar is
        // one small image, so an uploaded one is stored under the uploads dir
        // and this column holds the path that serves it.
        if !has_column(&self.pool, "users", "avatar_url").await {
            info!("⚙️ Migrating: adding user profiles...");
            for col in &["avatar_url TEXT", "bio TEXT"] {
                let _ = sqlx::query(&format!("ALTER TABLE users ADD COLUMN {col}"))
                    .execute(&self.pool)
                    .await;
            }
        }

        // Migration: the publish switch for now-playing.
        //
        // Both columns default to "not published" for every account that
        // already exists, which is the only safe reading of an upgrade: nobody
        // consented to a public page by installing a new binary. `NOT NULL
        // DEFAULT 0` gives existing rows the off state without a backfill.
        // The one identifier that crosses between a library, a streaming
        // catalogue and MusicBrainz. Filled by ingest when a client sends one
        // and by `backfill_isrc` otherwise; read by the playlist push, which is
        // the only thing that can use an exact key instead of a name.
        if !has_column(&self.pool, "scrobbles", "isrc").await {
            info!("⚙️ Migrating: adding scrobbles.isrc...");
            let _ =
                sqlx::query("ALTER TABLE scrobbles ADD COLUMN isrc TEXT").execute(&self.pool).await;
        }

        if !has_column(&self.pool, "physical_plays", "recorded_at").await {
            info!("⚙️ Migrating: remembering when a side play was written...");
            let _ = sqlx::query("ALTER TABLE physical_plays ADD COLUMN recorded_at INTEGER")
                .execute(&self.pool)
                .await;
        }

        if !has_column(&self.pool, "users", "public_now_playing").await {
            info!("⚙️ Migrating: adding the public now-playing switch...");
            let _ = sqlx::query(
                "ALTER TABLE users ADD COLUMN public_now_playing INTEGER NOT NULL DEFAULT 0",
            )
            .execute(&self.pool)
            .await;
            let _ = sqlx::query("ALTER TABLE users ADD COLUMN public_np_fields TEXT")
                .execute(&self.pool)
                .await;
        }

        // Feeds (v0.141.0, #188). Nobody publishes one by upgrading.
        for (column, kind) in [
            ("feed_streams", "TEXT"),
            ("feed_token_hash", "TEXT"),
            ("feed_token_created_at", "INTEGER"),
            ("feed_include_private", "INTEGER NOT NULL DEFAULT 0"),
        ] {
            if !has_column(&self.pool, "users", column).await {
                info!("⚙️ Migrating: users.{column}...");
                let add = format!("ALTER TABLE users ADD COLUMN {column} {kind}");
                if let Err(e) = sqlx::query(&add).execute(&self.pool).await {
                    warn!("Could not add users.{column}: {e}");
                }
            }
        }

        if !has_column(&self.pool, "users", "forward_spool_listens").await {
            info!("⚙️ Migrating: adding the Shared Spool forwarding switch...");
            let _ = sqlx::query(
                "ALTER TABLE users ADD COLUMN forward_spool_listens INTEGER NOT NULL DEFAULT 0",
            )
            .execute(&self.pool)
            .await;
        }

        // Migration: where the tape is parked.
        //
        // Like every other `physical_releases` column this comes **after** the
        // disc-kinds rebuild, which copies an explicit column list into a fresh
        // table — anything added ahead of it is silently dropped on the one kind
        // of database that still needs the rebuild.
        //
        // Cassettes only, on purpose. See `park_tape`.
        if !has_column(&self.pool, "physical_releases", "parked_side").await {
            info!("⚙️ Migrating: remembering where a tape was left...");
            for col in &["parked_side TEXT", "parked_secs INTEGER"] {
                let _ = sqlx::query(&format!("ALTER TABLE physical_releases ADD COLUMN {col}"))
                    .execute(&self.pool)
                    .await;
            }
        }
        // Migration: how long a cassette is (C46, C60, C90). After the
        // disc-kinds rebuild for the same reason as `parked_side` above.
        if !has_column(&self.pool, "physical_releases", "tape_minutes").await {
            info!("⚙️ Migrating: cassette lengths...");
            let _ = sqlx::query("ALTER TABLE physical_releases ADD COLUMN tape_minutes INTEGER")
                .execute(&self.pool)
                .await;
        }
        // Migration: which variant of a chain a listen went through.
        //
        // Nullable and never backfilled: a listen recorded before variants
        // existed went through the chain as it was, which is exactly what a
        // null means here. Guessing a variant for it would invent wear on a
        // cartridge that may not have been fitted yet.
        // Migration: the forgiving entity key.
        //
        // Backfilled rather than left null, because it is what makes a love
        // recognised across two spellings and an existing database is precisely
        // the one holding the split entities. The index is **not** unique — see
        // the column comment.
        if !has_column(&self.pool, "entities", "match_key").await {
            info!("⚙️ Migrating: forgiving entity keys...");
            let _ = sqlx::query("ALTER TABLE entities ADD COLUMN match_key TEXT")
                .execute(&self.pool)
                .await;
            let rows: Vec<(i64, String, String, String)> =
                sqlx::query_as("SELECT id, kind, artist_name, name FROM entities")
                    .fetch_all(&self.pool)
                    .await
                    .unwrap_or_default();
            let mut tx = crate::db::begin_write(&self.pool).await?;
            for (id, kind, artist, name) in &rows {
                let _ = sqlx::query("UPDATE entities SET match_key = ? WHERE id = ?")
                    .bind(Self::match_key(kind, artist, name))
                    .bind(id)
                    .execute(&mut *tx)
                    .await;
            }
            tx.commit().await?;
            info!("⚙️ Migrated {} entities.", rows.len());
        }
        // Outside the guard and `IF NOT EXISTS`, for the reason v0.61.1 records:
        // anything in `init()` that references a migrated column fails on every
        // existing database, so it belongs here — after the column is certain to
        // be there on both paths.
        // **`scrobbles.session_id` had no index, and four queries look listens up
        // by it.** The worst is `list_sessions`, which runs a correlated
        // subquery per session row — so opening the History page's session view
        // was one full scan of the whole history *per session shown*. Measured
        // on the real host: a single `list_sessions` call took **630 seconds**,
        // holding one of the pool's five connections for ten and a half minutes
        // while every other request queued behind it. That is the quadratic
        // shape this codebase has now hit three times.
        //
        // A point lookup — "the listens in this session" — is exactly the
        // workload an index is for, which is the distinction v0.59.0 drew when
        // it dropped the *expression* indexes: those replaced sequential scans
        // for whole-history aggregations and lost. This one replaces a full
        // scan with a seek.
        //
        // Partial, because most rows have no session and there is no query that
        // wants the NULLs.
        let _ = sqlx::query(
            "CREATE INDEX IF NOT EXISTS idx_scrobbles_session
                 ON scrobbles(session_id) WHERE session_id IS NOT NULL",
        )
        .execute(&self.pool)
        .await;
        // ── The album page's "whole record" button, and the one expression
        //    index in this file ──────────────────────────────────────────────
        //
        // `album_release_mbid` asks which release a plurality of the listens
        // claim, folding **both** names in its `WHERE`. That is the
        // `LOWER(TRIM(` shape recorded three times above, and with nothing able
        // to serve it the plan was `SEARCH … USING INDEX idx_scrobbles_user_time
        // (user_id=?)` plus two temp B-trees — a walk of every row the user
        // has, with a rowid lookup each. On a single-user instance that is the
        // entire history. Measured on a seeded 50,000-listen database:
        // **400,247 VDBE steps** per call.
        //
        // Reported 2026-08-20: the first click returned Cloudflare's own 502
        // and the second worked. Nothing was cached at the app level — the
        // handler stores nothing on purpose — so what was warm the second time
        // was the OS page cache. A cold pass over the whole history off an SD
        // card ran past the tunnel's patience; a warm one did not.
        //
        // This is the exception to the v0.59.0 note rather than a repeat of it,
        // for the reason `idx_scrobbles_session` above is: it is a **point
        // lookup** — one artist, one album, a handful of rows — which that note
        // names as the workload an index is actually for. Those three lost
        // because they meant a rowid lookup *per row across the whole history*;
        // this one seeks straight to one record. 400,247 steps → **37**.
        //
        // `mbid_release` is the fourth column so the index *can* cover the
        // query, but do not lean on that: SQLite 3.51 reports `USING COVERING
        // INDEX` and the **3.44.0 bundled by libsqlite3-sys 0.27 does not**,
        // taking the rowid lookups instead. 41 steps against 37 — with the seek
        // there is almost nothing left to look up. The seek is the fix.
        //
        // **`WHERE mbid_release IS NOT NULL` is load-bearing, not a size
        // trim.** Without it this becomes a net loss exactly as v0.59.0
        // describes: the planner finds it selective and `top artists` and `top
        // albums` flip from a sequential `SCAN` to `SEARCH … USING INDEX
        // (user_id=?)`, a non-covering walk of everything with the random I/O
        // that costs on this hardware. Verified by building it both ways and
        // diffing `EXPLAIN QUERY PLAN` over five representative queries — the
        // partial form leaves every other plan byte-identical, the plain form
        // changes two. A partial index is only usable when the query's `WHERE`
        // implies the index's, and no aggregation here filters on
        // `mbid_release`, so the predicate is what confines this to its one
        // caller.
        //
        // In `migrate()` and not `init()` because it names `mbid_release`, and
        // `init()` runs first: on a database predating that column the whole
        // `CREATE INDEX` fails and takes startup with it. That is the v0.61.1
        // trap — *anything in `init()` referencing a migrated column has the
        // same ordering problem as the column* — and it was caught here by
        // `an_existing_database_gains_the_playback_columns`, which is what that
        // test exists for.
        //
        // ~3.2 MB on 50,000 listens. **Still to be confirmed on the Pi**
        // (`temp/measure-tapedeck.sh`): the step count is hardware-independent
        // evidence and a laptop's clock is not.
        // Albums are filed under `album_filed_under` now, so the seek moved
        // with them; an index built on the old expression is dropped first,
        // since `IF NOT EXISTS` would keep it under the same name.
        let old: Option<(String,)> = sqlx::query_as(
            "SELECT sql FROM sqlite_master WHERE type = 'index' AND name = 'idx_scrobbles_album_release'",
        )
        .fetch_optional(&self.pool)
        .await
        .ok()
        .flatten();
        if old.is_some_and(|(sql,)| !sql.contains("album_filed_under")) {
            let _ = sqlx::query("DROP INDEX IF EXISTS idx_scrobbles_album_release")
                .execute(&self.pool)
                .await;
        }
        let _ = sqlx::query(
            "CREATE INDEX IF NOT EXISTS idx_scrobbles_album_release
                 ON scrobbles(user_id, LOWER(TRIM(COALESCE(album_filed_under, artist))),
                              LOWER(TRIM(album)), mbid_release)
                WHERE mbid_release IS NOT NULL AND TRIM(mbid_release) != ''",
        )
        .execute(&self.pool)
        .await;
        let _ = sqlx::query("CREATE INDEX IF NOT EXISTS idx_entities_match ON entities(match_key)")
            .execute(&self.pool)
            .await;
        let _ = sqlx::query("CREATE INDEX IF NOT EXISTS idx_entities_mbid ON entities(kind, mbid)")
            .execute(&self.pool)
            .await;

        if !has_column(&self.pool, "scrobbles", "chain_variant_id").await {
            info!("⚙️ Migrating: chain variants...");
            let _ = sqlx::query(
                "ALTER TABLE scrobbles ADD COLUMN chain_variant_id INTEGER
                   REFERENCES chain_variants(id)",
            )
            .execute(&self.pool)
            .await;
        }
        if !has_column(&self.pool, "physical_plays", "chain_variant_id").await {
            let _ = sqlx::query(
                "ALTER TABLE physical_plays ADD COLUMN chain_variant_id INTEGER
                   REFERENCES chain_variants(id)",
            )
            .execute(&self.pool)
            .await;
        }
        if !has_column(&self.pool, "physical_releases", "chain_variant_id").await {
            let _ = sqlx::query(
                "ALTER TABLE physical_releases ADD COLUMN chain_variant_id INTEGER
                   REFERENCES chain_variants(id)",
            )
            .execute(&self.pool)
            .await;
        }
        // An output names the setup it usually carries, not only the chain.
        if !has_column(&self.pool, "chain_bindings", "chain_variant_id").await {
            let _ = sqlx::query(
                "ALTER TABLE chain_bindings ADD COLUMN chain_variant_id INTEGER
                   REFERENCES chain_variants(id)",
            )
            .execute(&self.pool)
            .await;
        }
        // v0.129.0: where a listen came from, which box a reporter is, and the
        // other names a box reports as (the Signal Chains inbox).
        for (table, column, ty) in [
            ("scrobbles", "token_id", "INTEGER"),
            ("scrobbles", "output_identifier", "TEXT"),
            ("scrobbles", "chain_source", "TEXT"),
            ("devices", "equipment_id", "INTEGER"),
            // v0.142.0 (#206): what its owner calls a machine.
            ("devices", "custom_name", "TEXT"),
            // v0.142.0 (#207): what was sent, where a rule changed it.
            ("scrobbles", "sent_title", "TEXT"),
            ("scrobbles", "sent_artist", "TEXT"),
            ("scrobbles", "sent_album", "TEXT"),
            ("tokens", "equipment_id", "INTEGER"),
            ("equipment", "aliases", "TEXT"),
            ("chain_variants", "auto", "BOOLEAN NOT NULL DEFAULT FALSE"),
            ("signal_chains", "kind", "TEXT NOT NULL DEFAULT 'own'"),
        ] {
            if !has_column(&self.pool, table, column).await {
                info!("⚙️ Migrating: adding {table}.{column}...");
                let _ = sqlx::query(&format!("ALTER TABLE {table} ADD COLUMN {column} {ty}"))
                    .execute(&self.pool)
                    .await;
            }
        }
        if !has_column(&self.pool, "sessions", "notes").await {
            let _ =
                sqlx::query("ALTER TABLE sessions ADD COLUMN notes TEXT").execute(&self.pool).await;
        }

        // Migration: remove the expression indexes v0.56.0 added.
        //
        // Measured a net loss on the target hardware — see the note in `init`.
        // Dropped rather than left in place, because the planner will keep
        // choosing them: they exist, they look selective, and the cost model
        // has no idea the storage is an SD card.
        for ix in ["idx_scrobbles_artist_key", "idx_scrobbles_track_key", "idx_scrobbles_album_key"]
        {
            let present: Option<(i64,)> = sqlx::query_as(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = ?",
            )
            .bind(ix)
            .fetch_optional(&self.pool)
            .await
            .ok()
            .flatten();
            if present.map(|(n,)| n) == Some(1) {
                info!("⚙️ Migrating: dropping {} — a net loss on slow storage", ix);
                let _ =
                    sqlx::query(&format!("DROP INDEX IF EXISTS {ix}")).execute(&self.pool).await;
                // The statistics describe indexes that no longer exist.
                let _ = sqlx::query("ANALYZE").execute(&self.pool).await;
            }
        }

        if !has_column(&self.pool, "artists", "landscape_url").await {
            info!("⚙️ Migrating: a wide image for an artist...");
            let _ = sqlx::query("ALTER TABLE artists ADD COLUMN landscape_url TEXT")
                .execute(&self.pool)
                .await;
        }

        if !has_column(&self.pool, "physical_spins", "start_secs").await {
            let _ = sqlx::query(
                "ALTER TABLE physical_spins ADD COLUMN start_secs INTEGER NOT NULL DEFAULT 0",
            )
            .execute(&self.pool)
            .await;
        }

        // Migration: what a pushing client can say about *how* a track played.
        //
        // `listened_ms` is what makes `skipped` mean anything. The flag has
        // existed since Phase 2 and could only ever say *that* a track was cut
        // short, never how far in — so "skipped three seconds in" and "skipped
        // with thirty seconds left" were stored identically, and those are
        // opposite behaviours.
        //
        // `is_shuffle` and `queue_source` are the surviving half of
        // `TapedeckSession`, which was deserialised on every submission and read
        // by nothing. They answer what did I put on deliberately versus what did
        // shuffle hand me, which no other column in this schema can.
        //
        // All three are nullable with no default, and that is the honest shape:
        // nothing before this release recorded them, and no source but a pushing
        // client can. A zero would read as "heard none of it".
        //
        // Deliberately **not indexed**. Nothing queries by them yet, and this
        // app's reads are whole-history aggregations on slow sequential storage
        // where an index that only supplies a grouping key measured as a net
        // loss (v0.59.0). Also note there is no index on them in `init()`, which
        // is the ordering trap that crash-looped v0.61.0.
        if !has_column(&self.pool, "scrobbles", "listened_ms").await {
            info!("⚙️ Migrating: recording how much of a track was actually heard...");
            for col in &["listened_ms INTEGER", "is_shuffle BOOLEAN", "queue_source TEXT"] {
                let _ = sqlx::query(&format!("ALTER TABLE scrobbles ADD COLUMN {col}"))
                    .execute(&self.pool)
                    .await;
            }
        }

        // Migration (v0.137.4, #105): what a client said about where a listen
        // was played — the service, a link to the track, the player — and the
        // whole `additional_info` bag as sent, which was read for a handful of
        // keys and otherwise dropped. Nullable, no default, not indexed, like
        // the playback columns above.
        if !has_column(&self.pool, "scrobbles", "additional_info").await {
            info!("⚙️ Migrating: keeping what a client said about where it played...");
            for col in super::CLIENT_COLUMNS {
                let _ = sqlx::query(&format!("ALTER TABLE scrobbles ADD COLUMN {col} TEXT"))
                    .execute(&self.pool)
                    .await;
            }
        }

        // v0.137.4 (#106): when the portrait pass may look for a picture
        // again. A miss used to stay NULL, so the five most-played artists
        // without one were the only five ever asked, every pass, forever.
        if !has_column(&self.pool, "artists", "image_retry_after").await {
            info!("⚙️ Migrating: remembering when a portrait was last looked for...");
            let _ = sqlx::query("ALTER TABLE artists ADD COLUMN image_retry_after INTEGER")
                .execute(&self.pool)
                .await;
        }
        self.requeue_artwork_tombstones_once().await;

        // Migration: a sitting is a thing you can come back to.
        //
        // Everything a Shared Spool needed for a page of its own was already
        // stored — a host, a span, a roster with join times, captures in three
        // states, and the listens tied by `joint_session_id`. What was missing
        // was any query that returned an *ended* one: `active_spool` was the
        // only reader of the table, so closing a sitting made the evening
        // disappear from every screen in the application. These columns are
        // what turn it from a transient into a record.
        if !has_column(&self.pool, "spools", "notes").await {
            info!("⚙️ Migrating: a Shared Spool can be written about...");
            for col in &["notes TEXT", "guests TEXT"] {
                let _ = sqlx::query(&format!("ALTER TABLE spools ADD COLUMN {col}"))
                    .execute(&self.pool)
                    .await;
            }
        }

        // **No backfill, and that is the correct reading rather than a saving.**
        // NULL means "from the start of the sitting", which is exactly what
        // every member of every existing spool got: `offer_spool_backlog` has
        // always replayed the whole evening to whoever joined. Writing
        // `joined_at` into `present_from` here would retroactively cut those
        // people out of plays they were offered and in many cases accepted.
        if !has_column(&self.pool, "spool_members", "present_from").await {
            info!("⚙️ Migrating: when somebody was actually in the room...");
            for col in &["present_from INTEGER", "present_until INTEGER"] {
                let _ = sqlx::query(&format!("ALTER TABLE spool_members ADD COLUMN {col}"))
                    .execute(&self.pool)
                    .await;
            }
        }

        // What the clock said before a hand edit. Written once, so a row that
        // already carries one is not overwritten by a second correction — the
        // original observation is the thing worth keeping, not the last guess.
        if !has_column(&self.pool, "scrobbles", "timestamp_original").await {
            info!("⚙️ Migrating: keeping what the clock said before it was corrected...");
            let _ = sqlx::query("ALTER TABLE scrobbles ADD COLUMN timestamp_original INTEGER")
                .execute(&self.pool)
                .await;
        }

        // What kind of listen each listen is (v0.132.0). Every existing listen
        // starts undecided (`facets_version` 0) and the classifier backfill
        // works through them; until it reaches one, it stays in Top Charts —
        // the safe default, since nothing leaves without evidence.
        for (col, ddl) in [
            ("facets", "ALTER TABLE scrobbles ADD COLUMN facets INTEGER NOT NULL DEFAULT 0"),
            (
                "facets_version",
                "ALTER TABLE scrobbles ADD COLUMN facets_version INTEGER NOT NULL DEFAULT 0",
            ),
            ("fact_key", "ALTER TABLE scrobbles ADD COLUMN fact_key TEXT"),
        ] {
            if !has_column(&self.pool, "scrobbles", col).await {
                info!("⚙️ Migrating: adding scrobbles.{col}...");
                let _ = sqlx::query(ddl).execute(&self.pool).await;
            }
        }

        // The chain an accepted Shared Spool play is filed under. Unset for
        // every account that predates it, which reproduces the old behaviour
        // exactly — those listens carried no chain at all.
        if !has_column(&self.pool, "users", "spool_chain_id").await {
            info!("⚙️ Migrating: a chain for the room you were in...");
            let _ = sqlx::query("ALTER TABLE users ADD COLUMN spool_chain_id INTEGER")
                .execute(&self.pool)
                .await;
        }

        // Migration: a stable id on every table a replica has to agree about.
        //
        // Nothing reads these yet, and that is the point. The argument is the
        // one Phase 6 already made and `sessions.uuid` already acted on:
        // deferring a *feature* is cheap, and retrofitting an id onto rows a
        // second instance already holds is not. A replica restored from a
        // snapshot needs none of this; a desktop replica that writes
        // offline and reconciles later needs all of it, and by then these rows
        // exist in two places.
        //
        // Deliberately absent: `scrobbles`, `loves` and `entities`. Each
        // already has a natural key that is *already* used across instances --
        // `(user_id, source_id, source_name)` for a listen, `entity_key` for
        // the other two, which is what `/loves/keys` is built on. A second
        // identity for a row that already has one is a second answer free to
        // disagree with the first.
        //
        // **This block must stay last.** Three migrations above rebuild a table
        // by copying an explicit column list into a fresh one -- the `notes`
        // CHECK widenings and the `physical_releases` disc-kinds rebuild -- and
        // a column added before them is silently dropped on exactly the
        // databases that still need the rebuild. That trap is recorded against
        // v0.44.0 and it costs nothing to avoid by appending.
        for table in [
            "notes",
            "note_revisions",
            "signal_chains",
            "chain_variants",
            "equipment",
            "physical_releases",
            "physical_plays",
            "physical_images",
        ] {
            if has_column(&self.pool, table, "uuid").await {
                continue;
            }
            info!("⚙️ Migrating: adding {}.uuid...", table);
            let _ = sqlx::query(&format!("ALTER TABLE {table} ADD COLUMN uuid TEXT"))
                .execute(&self.pool)
                .await;

            // Backfill, or the rows that predate this are the only ones that
            // can never be reconciled -- which is the whole reason to add it
            // before there is a second copy rather than after.
            let ids: Vec<(i64,)> =
                sqlx::query_as(&format!("SELECT id FROM {table} WHERE uuid IS NULL"))
                    .fetch_all(&self.pool)
                    .await
                    .unwrap_or_default();
            if ids.is_empty() {
                continue;
            }
            // One transaction, not one per row. A shelf can hold thousands of
            // plays, and a commit each is the shape that made `rebuild_sessions`
            // run past a proxy timeout on the real host (v0.61.0): no statement
            // is slow, there are simply fifty thousand of them.
            let count = ids.len();
            match crate::db::begin_write(&self.pool).await {
                Ok(mut tx) => {
                    for (id,) in ids {
                        let _ = sqlx::query(&format!("UPDATE {table} SET uuid = ? WHERE id = ?"))
                            .bind(new_uuid())
                            .bind(id)
                            .execute(&mut *tx)
                            .await;
                    }
                    if let Err(e) = tx.commit().await {
                        warn!(
                            "⚠️ {}.uuid backfill did not commit: {}",
                            table,
                            crate::logging::error_chain(&e)
                        );
                    } else {
                        info!("✅ {} {} row(s) given a stable id", count, table);
                    }
                }
                Err(e) => warn!(
                    "⚠️ {}.uuid backfill could not start: {}",
                    table,
                    crate::logging::error_chain(&e)
                ),
            }
        }

        // ── One format, one spelling, for the rows already written ──
        //
        // `AudioQuality::normalise` folds this at every write path now, and
        // every source before it stored whatever its upstream said: fooyin
        // reports `FLAC` where ffmpeg-derived paths report `flac`, so a history
        // holds both and they are two grouping keys.
        //
        // Marker-guarded rather than run every start. The `WHERE` is
        // self-limiting — after one pass there is nothing left to match — but
        // asking costs a scan of the whole `scrobbles` table, and on the real
        // host that is 77,000 rows off an SD card for an answer that cannot
        // change. Same reasoning as the shelf artwork repair above.
        //
        // `format_type` is the one that was not merely cosmetic: `FIDELITY_KNOWN`
        // and the badge both compare it to a lowercase literal, so an uppercase
        // `DSD` was filed as neither DSD nor known.
        if self.get_app_setting("codec_casing_folded").await.ok().flatten().is_none() {
            let mut folded = 0u64;
            let mut all_ok = true;
            for col in ["codec", "container", "delivery_codec", "format_type"] {
                // `LOWER()` here is SQLite's, which is ASCII-only — and that is
                // exactly right for a codec name. Nothing in this vocabulary is
                // non-Latin, and a Rust-side fold would disagree with the
                // `LOWER()` the queries use.
                let r = sqlx::query(&format!(
                    "UPDATE scrobbles SET {col} = LOWER({col})
                      WHERE {col} IS NOT NULL AND {col} <> LOWER({col})"
                ))
                .execute(&self.pool)
                .await;
                match r {
                    Ok(done) => folded += done.rows_affected(),
                    // Reported rather than swallowed, and the marker is left
                    // unset so the pass runs again — but **`migrate` carries
                    // on**. Returning early here would take the column
                    // migrations below it with it, which is a far worse outcome
                    // than a codec name keeping its capital letters.
                    Err(e) => {
                        all_ok = false;
                        warn!(
                            "⚠️ Could not fold scrobbles.{} casing: {}",
                            col,
                            crate::logging::error_chain(&e)
                        );
                    }
                }
            }
            if folded > 0 {
                info!("⚙️ Migrating: folded {folded} codec/container spelling(s) to one case...");
            }
            if all_ok {
                let _ = self.set_app_setting("codec_casing_folded", "1").await;
            }
        }

        // ── The listens that reported a codec and were never classified ──
        //
        // **Below the casing fold on purpose**: `compute_score` docks by a
        // `match` on lowercase `delivery_codec` spellings, so an unfolded
        // `"AAC"` would take the `_` arm and dock 5 instead of 8.
        //
        // Marker-guarded for the same reason that one is — the `WHERE` is
        // self-limiting, but asking costs a scan of the whole table. A failure
        // leaves the marker unset and `migrate` carries on, because the column
        // migrations below matter more than a score.
        if self.get_app_setting("ingest_quality_classified").await.ok().flatten().is_none() {
            match self.reclassify_unclassified_listens().await {
                Ok(n) => {
                    if n > 0 {
                        info!("✅ Scored {n} listen(s) that had reported a codec and no format");
                    }
                    let _ = self.set_app_setting("ingest_quality_classified", "1").await;
                }
                Err(e) => warn!(
                    "⚠️ Could not score the unclassified listens: {}",
                    crate::logging::error_chain(&e)
                ),
            }
        }

        // ── The MBIDs only a tagging client can supply ──
        //
        // Appended after the uuid block for the reason that block is appended
        // after everything else: three migrations above **rebuild** their table
        // by copying an explicit column list, and a column added before one of
        // them is silently dropped on exactly the databases that still need the
        // rebuild (v0.44.0). New columns go at the bottom.
        //
        // `mbid_release_group` is the one that had been read and thrown away —
        // by ingest, by the ListenBrainz import and by Jellyfin — so an existing
        // history gains the column and starts filling it from the next listen.
        // Nothing backfills the rows already written: the id was never stored,
        // so there is nothing to recover, and asking MusicBrainz per track is
        // what `backfill_recording_mbids` is for.
        for col in ["mbid_release_group", "mbid_release_track", "mbid_work", "mbid_album_artist"] {
            if !has_column(&self.pool, "scrobbles", col).await {
                info!("⚙️ Migrating: adding scrobbles.{}...", col);
                let _ = sqlx::query(&format!("ALTER TABLE scrobbles ADD COLUMN {col} TEXT"))
                    .execute(&self.pool)
                    .await;
            }
        }

        // ── Where a love came from ──
        //
        // `library_ratings` is a new table and `init()` creates it on every
        // start, so only this column needs walking forward.
        //
        // **Every love that predates it reads NULL, and that is the honest
        // value rather than a convenience.** NULL means "not derived from a
        // rating", which is true of all of them — they were pressed by hand or
        // pulled from Last.fm or ListenBrainz — and it is what keeps
        // `withdraw_rating_loves` from ever touching one. Defaulting the column
        // to anything else would put somebody's hand-made loves inside the
        // reach of a threshold they later moved.
        if !has_column(&self.pool, "loves", "source").await {
            info!("⚙️ Migrating: recording where a love came from...");
            let _ =
                sqlx::query("ALTER TABLE loves ADD COLUMN source TEXT").execute(&self.pool).await;
        }

        // ── Artist pictures become per person (v0.124.0) ──
        //
        // `artist_pictures` is a new table and `init()` creates it; what needs
        // walking forward is the data. The shared row held both the backfill's
        // finds and whatever anyone set by hand, so the hand-set ones move to
        // the first admin and the row goes back to automatic. See
        // `hand_set_source` for how the two are told apart.
        //
        // Marker-guarded, and the marker is left unset while there is no admin
        // yet, so a database created before its first account still runs this
        // once it has one.
        if self.get_app_setting("artist_pictures_per_user").await.ok().flatten().is_none() {
            match self.move_hand_set_artist_pictures().await {
                Ok(Some(n)) => {
                    if n > 0 {
                        info!(
                            "⚙️ Migrating: {n} hand-set artist picture(s) now belong to the admin"
                        );
                    }
                    let _ = self.set_app_setting("artist_pictures_per_user", "1").await;
                }
                Ok(None) => {}
                Err(e) => warn!(
                    "⚠️ Could not move the hand-set artist pictures: {}",
                    crate::logging::error_chain(&e)
                ),
            }
        }

        // ── Web stations on the Radio page (v0.137.0) ──
        //
        // `radio_presets.band` carries a CHECK that knew only FM and DAB, and
        // SQLite cannot alter a constraint in place — so, like the shelf's
        // formats above, the table is built again and copied, guarded on the
        // constraint text. The three new columns come with it. Nothing points
        // at this table (sessions and the air log copy what they need), so no
        // foreign keys have to be suspended; the unique index went with the
        // old table and is made again inside the same transaction.
        let presets_sql: Option<(String,)> = sqlx::query_as(
            "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'radio_presets'",
        )
        .fetch_optional(&self.pool)
        .await
        .ok()
        .flatten();
        if presets_sql.is_some_and(|(sql,)| !sql.contains("'web'")) {
            info!("⚙️ Migrating: radio presets can be web stations...");
            let rebuild = async {
                let mut tx = crate::db::begin_write(&self.pool).await?;
                sqlx::query(
                    "CREATE TABLE radio_presets_new (
                        id INTEGER PRIMARY KEY AUTOINCREMENT,
                        user_id INTEGER NOT NULL REFERENCES users(id),
                        station_id TEXT NOT NULL,
                        name TEXT NOT NULL,
                        short_name TEXT,
                        band TEXT NOT NULL CHECK (band IN ('fm','dab','web')),
                        dial TEXT,
                        city TEXT,
                        position INTEGER NOT NULL,
                        created_at INTEGER NOT NULL,
                        stream_url TEXT,
                        homepage TEXT,
                        logo TEXT
                    )",
                )
                .execute(&mut *tx)
                .await?;
                sqlx::query(
                    "INSERT INTO radio_presets_new
                        (id, user_id, station_id, name, short_name, band, dial, city,
                         position, created_at)
                     SELECT id, user_id, station_id, name, short_name, band, dial, city,
                            position, created_at
                       FROM radio_presets",
                )
                .execute(&mut *tx)
                .await?;
                sqlx::query("DROP TABLE radio_presets").execute(&mut *tx).await?;
                sqlx::query("ALTER TABLE radio_presets_new RENAME TO radio_presets")
                    .execute(&mut *tx)
                    .await?;
                sqlx::query(
                    "CREATE UNIQUE INDEX IF NOT EXISTS idx_radio_presets_station
                     ON radio_presets(user_id, station_id, band)",
                )
                .execute(&mut *tx)
                .await?;
                tx.commit().await
            }
            .await;
            if let Err(e) = rebuild {
                warn!("Could not let radio presets hold web stations: {}", e);
            }
        }
        // FM and DAB keep working without the rebuild, so startup goes on; but
        // say it loudly, and `add_web_preset` refuses with a reason rather
        // than a CHECK failure (#65). The next start tries again.
        if !self.web_presets_supported().await {
            error!(
                "❌ Radio presets can't hold web stations: the table upgrade did not complete. \
                 FM and DAB presets work; adding a web station is refused until a restart \
                 completes it."
            );
        }
        // A database whose rebuild failed keeps FM and DAB working; the
        // columns at least let every preset query read.
        for column in ["stream_url", "homepage", "logo"] {
            if !has_column(&self.pool, "radio_presets", column).await {
                let _ = sqlx::query(&format!("ALTER TABLE radio_presets ADD COLUMN {column} TEXT"))
                    .execute(&self.pool)
                    .await;
            }
        }

        // v0.141.0: a station's own rules and receiver, and how a radio
        // session was received (#186).
        for (table, column) in [
            ("radio_presets", "rules"),
            ("radio_presets", "receiver_url"),
            ("radio_sessions", "broadcast"),
        ] {
            if !has_column(&self.pool, table, column).await {
                info!("⚙️ Migrating: {table}.{column}...");
                let add = format!("ALTER TABLE {table} ADD COLUMN {column} TEXT");
                if let Err(e) = sqlx::query(&add).execute(&self.pool).await {
                    warn!("Could not add {table}.{column}: {e}");
                }
            }
        }
        // ── A listen a service declined for good keeps the reason (#85) ──
        if !has_column(&self.pool, "scrobbles", "refused_sinks").await {
            info!("⚙️ Migrating: recording listens a service declined...");
            let _ = sqlx::query("ALTER TABLE scrobbles ADD COLUMN refused_sinks TEXT")
                .execute(&self.pool)
                .await;
        }

        // ── What kind of listen each one is (#162) ──
        //
        // Every existing listen is digital except the Shelf's, which are filed
        // under their medium once, here, as the column arrives.
        if !has_column(&self.pool, "scrobbles", "medium").await {
            info!("⚙️ Migrating: filing listens by medium...");
            sqlx::query("ALTER TABLE scrobbles ADD COLUMN medium TEXT NOT NULL DEFAULT 'digital'")
                .execute(&self.pool)
                .await?;
            self.backfill_listen_mediums().await?;
        }

        // v0.141.0 (#181): what the owner's own script said, and who may have one.
        for (table, column, ty) in [
            ("scrobbles", "custom_score", "REAL"),
            ("scrobbles", "custom_badge", "TEXT"),
            ("scrobbles", "custom_reason", "TEXT"),
            ("scrobbles", "custom_version", "TEXT"),
            ("users", "scripting_allowed", "INTEGER NOT NULL DEFAULT 0"),
        ] {
            if !has_column(&self.pool, table, column).await {
                info!("⚙️ Migrating: {table}.{column}...");
                sqlx::query(&format!("ALTER TABLE {table} ADD COLUMN {column} {ty}"))
                    .execute(&self.pool)
                    .await?;
            }
        }

        // ── A format said rather than measured, and rules that name both a
        // player and a service (#155) ──
        for column in ["declared_format", "declared_by"] {
            if !has_column(&self.pool, "scrobbles", column).await {
                info!("⚙️ Migrating: scrobbles.{column}...");
                sqlx::query(&format!("ALTER TABLE scrobbles ADD COLUMN {column} TEXT"))
                    .execute(&self.pool)
                    .await?;
            }
        }
        self.carry_chain_rules_once().await?;

        // ── A corrected capture remembers the play it came from (#130) ──
        //
        // NULL on every existing row, which reads as "never corrected": the
        // dedup falls back to played_at, as it always did. A capture already
        // re-timed before this cannot be traced back, and is not guessed at.
        if !has_column(&self.pool, "spool_captures", "original_played_at").await {
            info!("⚙️ Migrating: Shared Spool captures keep their play's own time...");
            let _ = sqlx::query("ALTER TABLE spool_captures ADD COLUMN original_played_at INTEGER")
                .execute(&self.pool)
                .await;
        }

        // ── The clients a sitting's listens came from (#102) ──
        //
        // Filled as the settler recomputes each sitting, which the first start
        // of v0.138.0 does for every history.
        if !has_column(&self.pool, "sessions", "clients").await {
            info!("⚙️ Migrating: adding sessions.clients...");
            let _ = sqlx::query("ALTER TABLE sessions ADD COLUMN clients TEXT")
                .execute(&self.pool)
                .await;
        }

        // v0.139.0: which `sessions.updated_at` a sitting's statistics were
        // computed from. For a database that made `session_stats` on a build
        // of this branch before the column existed; 0 makes every row due,
        // which is right: they were computed by an older shape.
        if !has_column(&self.pool, "session_stats", "session_updated_at").await {
            info!("⚙️ Migrating: adding session_stats.session_updated_at...");
            let _ = sqlx::query(
                "ALTER TABLE session_stats ADD COLUMN session_updated_at INTEGER NOT NULL DEFAULT 0",
            )
            .execute(&self.pool)
            .await;
        }

        // v0.143.0: the ID token a sign-out through OpenID Connect hands back
        // (#96). NULL on every session made before, which signs out only here.
        if !has_column(&self.pool, "web_sessions", "id_token").await {
            info!("⚙️ Migrating: adding web_sessions.id_token...");
            sqlx::query("ALTER TABLE web_sessions ADD COLUMN id_token TEXT")
                .execute(&self.pool)
                .await?;
        }

        // How many tracks a release has, for "9 of 12 heard" (#205).
        if !has_column(&self.pool, "release_facts", "tracks").await {
            sqlx::query("ALTER TABLE release_facts ADD COLUMN tracks INTEGER")
                .execute(&self.pool)
                .await?;
        }

        // v0.143.0: which library a remembered match was found in (#213). NULL
        // on every one made before: not known.
        if !has_column(&self.pool, "playlist_matches", "library_id").await {
            info!("⚙️ Migrating: adding playlist_matches.library_id...");
            sqlx::query("ALTER TABLE playlist_matches ADD COLUMN library_id TEXT")
                .execute(&self.pool)
                .await?;
        }

        // v0.140.0: when gear left for good, and when a loan ends (#165).
        for column in ["left_at", "due_back"] {
            if !has_column(&self.pool, "equipment", column).await {
                info!("⚙️ Migrating: adding equipment.{column}...");
                let _ = sqlx::query(&format!("ALTER TABLE equipment ADD COLUMN {column} INTEGER"))
                    .execute(&self.pool)
                    .await;
            }
        }

        Ok(())
    }
}

impl Database {
    /// The triggers that mark which hours of a history need their sittings
    /// settled (#102), one spelling per backend.
    ///
    /// Run after `init`, `migrate` and `indexes` on every start. `IF NOT
    /// EXISTS` / `OR REPLACE` make that free, and running every time is what
    /// puts them back after a SQLite table rebuild of `scrobbles`, which drops
    /// a table's triggers with it.
    ///
    /// They fire on what grouping reads: a listen's time, length, skip flag,
    /// device and owner. Each touch upserts `(user_id, hour)` in
    /// `session_dirty` and bumps `seq`; an update marks the hour it left and
    /// the hour it arrived in. They live in the writer's own transaction, so
    /// nothing that changes a listen can forget to say so.
    ///
    /// Not in `schema.rs` and not through `run_ddl`: a SQLite trigger body
    /// holds `;` inside `BEGIN … END`, which `dialect::statements` would cut,
    /// and a plpgsql body is not SQLite's to parse. Each is sent whole.
    pub(super) async fn session_triggers(&self) -> Result<(), sqlx::Error> {
        #[cfg(not(feature = "postgres"))]
        {
            const MARK: &str = "INSERT INTO session_dirty (user_id, hour, seq) VALUES ({who}.user_id, {who}.timestamp / 3600, 1)
                   ON CONFLICT (user_id, hour) DO UPDATE SET seq = session_dirty.seq + 1;";
            let new = MARK.replace("{who}", "NEW");
            let old = MARK.replace("{who}", "OLD");
            for stmt in [
                format!(
                    "CREATE TRIGGER IF NOT EXISTS scrobbles_sittings_insert AFTER INSERT ON scrobbles
                     BEGIN {new} END"
                ),
                format!(
                    "CREATE TRIGGER IF NOT EXISTS scrobbles_sittings_delete AFTER DELETE ON scrobbles
                     BEGIN {old} END"
                ),
                format!(
                    "CREATE TRIGGER IF NOT EXISTS scrobbles_sittings_update
                     AFTER UPDATE OF timestamp, duration, skipped, device_id, user_id ON scrobbles
                     BEGIN {old} {new} END"
                ),
            ] {
                sqlx::query(&stmt).execute(&self.pool).await?;
            }
        }
        #[cfg(feature = "postgres")]
        {
            for stmt in [
                "CREATE OR REPLACE FUNCTION tapedeck_mark_sittings() RETURNS trigger
                 LANGUAGE plpgsql AS $$
                 BEGIN
                     IF TG_OP IN ('UPDATE', 'DELETE') THEN
                         INSERT INTO session_dirty (user_id, hour, seq)
                         VALUES (OLD.user_id, OLD.timestamp / 3600, 1)
                         ON CONFLICT (user_id, hour) DO UPDATE SET seq = session_dirty.seq + 1;
                     END IF;
                     IF TG_OP IN ('INSERT', 'UPDATE') THEN
                         INSERT INTO session_dirty (user_id, hour, seq)
                         VALUES (NEW.user_id, NEW.timestamp / 3600, 1)
                         ON CONFLICT (user_id, hour) DO UPDATE SET seq = session_dirty.seq + 1;
                     END IF;
                     RETURN NULL;
                 END
                 $$",
                "CREATE OR REPLACE TRIGGER scrobbles_sittings_insert_delete
                 AFTER INSERT OR DELETE ON scrobbles
                 FOR EACH ROW EXECUTE FUNCTION tapedeck_mark_sittings()",
                "CREATE OR REPLACE TRIGGER scrobbles_sittings_update
                 AFTER UPDATE OF timestamp, duration, skipped, device_id, user_id ON scrobbles
                 FOR EACH ROW EXECUTE FUNCTION tapedeck_mark_sittings()",
            ] {
                sqlx::query(stmt).execute(&self.pool).await?;
            }
        }
        Ok(())
    }
}

impl Database {
    /// Put every "nothing found" artwork tombstone back in the queue, once
    /// (#106).
    ///
    /// Until v0.137.4 the backfill tombstoned a listen whenever MusicBrainz
    /// returned an error, and a refusal is an error: an instance without
    /// `MUSICBRAINZ_CONTACT` marked its whole history "looked everywhere,
    /// nothing there" without asking anyone, and so did a breaker that was
    /// open or a lookup that timed out. Those tombstones cannot be told from
    /// real ones, so all of them go back. That is cheap now: the queue asks
    /// once per release, and MusicBrainz's own negative cache answers a real
    /// miss again without a request.
    ///
    /// Marker-guarded, so it runs once per database.
    pub(super) async fn requeue_artwork_tombstones_once(&self) {
        const MARKER: &str = "artwork_tombstones_requeued";
        if self.get_app_setting(MARKER).await.ok().flatten().is_some() {
            return;
        }
        match sqlx::query(&crate::sql!(
            "UPDATE scrobbles SET artwork_url = NULL WHERE artwork_url = ''"
        ))
        .execute(&self.pool)
        .await
        {
            Ok(r) => {
                if r.rows_affected() > 0 {
                    info!(
                        "⚙️ Migrating: {} listen(s) marked \"no artwork anywhere\" go back in the \
                         artwork queue — some were marked when MusicBrainz was never asked",
                        r.rows_affected()
                    );
                }
                let _ = self.set_app_setting(MARKER, "1").await;
            }
            Err(e) => warn!(
                "⚠️ Could not requeue the artwork tombstones: {}",
                crate::logging::error_chain(&e)
            ),
        }
    }

    /// v0.139.0: give the new matcher a go at everything the old one missed.
    /// Runs once, at the first start of a version that has it.
    ///
    /// Three kinds of "we looked, there was nothing", which would otherwise be
    /// believed for days or for ever:
    /// - MusicBrainz's negative cache (`musicbrainz_cache` rows with no track
    ///   MBID, normally retried after 7 days);
    /// - LRCLIB's misses (`lyrics_cache.found = 0`, normally 30 days), never a
    ///   row someone edited or picked by hand;
    /// - albums the album-first lookup marked `album-miss`, which nothing
    ///   retried except a person pressing "Look again".
    ///
    /// Untouched: dismissals, Fix IDs, reviews, anything a person decided. An
    /// `album-miss` can also be a person's "None of these" on a release
    /// review, but the review queue arrives in this same version, so at its
    /// first start none can exist yet. That is why the requeue and its marker
    /// are one transaction: a run that fails is not retried later, after
    /// someone may have answered a review. As a second guard an album with a
    /// release review is skipped (its keys are compared with SQL's `LOWER`,
    /// which on SQLite folds ASCII only, so that guard is partial).
    ///
    /// The caches are in `aux` (the client database), cleared first: clearing
    /// a negative cache costs a retry and nothing else, so doing it twice is
    /// harmless. The backfill drains the queue at its usual pace — about 25
    /// MusicBrainz and 8 LRCLIB lookups a round — so a large history takes
    /// days, and nothing waits for it.
    pub async fn requeue_match_misses_once(&self, aux: &Pool<Db>) {
        const MARKER: &str = "match_misses_requeued";
        if self.get_app_setting(MARKER).await.ok().flatten().is_some() {
            return;
        }
        let mb =
            sqlx::query(&crate::sql!("DELETE FROM musicbrainz_cache WHERE track_mbid IS NULL"))
                .execute(aux)
                .await
                .map(|r| r.rows_affected());
        // The lyrics cache can be missing (it is optional); then there is
        // nothing to clear.
        let lrc = sqlx::query(&crate::sql!(
            "DELETE FROM lyrics_cache WHERE found = 0 AND edited = 0 AND chosen = 0"
        ))
        .execute(aux)
        .await
        .map(|r| r.rows_affected());

        let albums = async {
            let mut tx = super::begin_write(&self.pool).await?;
            let n = sqlx::query(&crate::sql!(
                "UPDATE scrobbles SET credit_source = NULL
                  WHERE credit_source = 'album-miss'
                    AND NOT EXISTS (SELECT 1 FROM match_reviews r
                                     WHERE r.kind = 'release'
                                       AND r.artist_key = LOWER(TRIM(scrobbles.artist))
                                       AND r.album_key = LOWER(TRIM(COALESCE(scrobbles.album, ''))))"
            ))
            .execute(&mut *tx)
            .await?
            .rows_affected();
            sqlx::query(&crate::sql!(
                "INSERT INTO app_settings (key, value, updated_at) VALUES (?, '1', ?)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at"
            ))
            .bind(MARKER)
            .bind(Self::now_secs())
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            Ok::<u64, sqlx::Error>(n)
        }
        .await;

        match albums {
            Ok(n) => {
                let mb = mb.unwrap_or(0);
                let lrc = lrc.unwrap_or(0);
                if n + mb + lrc > 0 {
                    info!(
                        "⚙️ Migrating: the new matcher gets another look at old misses — {mb} \
                         MusicBrainz, {lrc} lyrics, {n} listen(s) of albums not found before. \
                         The backfill works through them over the coming days"
                    );
                }
            }
            Err(e) => warn!(
                "⚠️ Could not requeue the old matcher's misses (not retried): {}",
                crate::logging::error_chain(&e)
            ),
        }
        if let Err(e) = albums_marker_fallback(self, MARKER).await {
            warn!("⚠️ Could not record the misses requeue: {}", crate::logging::error_chain(&e));
        }
    }
}

/// After a failed requeue, still record that it ran, so it is never retried
/// once reviews may exist (see `requeue_match_misses_once`). A no-op when the
/// transaction already wrote it.
async fn albums_marker_fallback(db: &Database, marker: &str) -> Result<(), sqlx::Error> {
    if db.get_app_setting(marker).await?.is_none() {
        db.set_app_setting(marker, "failed").await?;
    }
    Ok(())
}
