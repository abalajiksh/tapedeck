//! Moving a whole instance between databases (#193): the list of every table
//! there is, a reader over either backend, and a writer into this build's own.
//!
//! **A migration runs in the target's build.** One binary has one backend
//! ([`dialect::ACTIVE`]), so the build you are moving *to* creates its schema
//! exactly as it does at every start, and only the reading half has to speak
//! both. sqlx compiles both drivers either way.
//!
//! `tables.txt` is the authoritative list, one table per paragraph in the order
//! that satisfies every foreign key, with each column and its kind. It is
//! generated from a fresh database (`TAPEDECK_BLESS_TABLES=1 cargo test
//! tables_txt`), and a test fails when the schema and the file disagree, so a
//! new table cannot be left out of a migration or an archive.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::{Arc, OnceLock};

use futures_util::stream::{BoxStream, Stream, StreamExt};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::postgres::{PgConnectOptions, PgConnection, PgRow};
use sqlx::sqlite::{SqliteConnectOptions, SqliteConnection, SqliteRow};
use sqlx::{Connection, Pool, Row, TypeInfo, ValueRef};

use super::{dialect::Dialect, Database, Db};
use crate::crypto::SecretBox;

pub type Fail = String;

fn text(e: impl std::error::Error + 'static) -> Fail {
    crate::logging::error_chain(&e)
}

// ── The table list ───────────────────────────────────────────────────────

/// Which SQLite file a table lives in. On Postgres all three are one database.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Store {
    /// The history and everything about its users (`DATABASE_URL`).
    Main,
    /// MusicBrainz answers and lyrics (`SQLITE_DB_PATH`).
    Cache,
    /// The genre map (`EVERYNOISE_DB_PATH`).
    Genres,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Int,
    Real,
    Bool,
    Text,
}

#[derive(Debug)]
pub struct Table {
    pub store: Store,
    pub name: &'static str,
    pub columns: Vec<(&'static str, Kind)>,
    select_sqlite: String,
    select_postgres: String,
}

/// Every table, in an order where each comes after the ones it refers to.
pub fn tables() -> &'static [Table] {
    static TABLES: OnceLock<Vec<Table>> = OnceLock::new();
    TABLES.get_or_init(|| parse(include_str!("tables.txt")))
}

pub fn table(name: &str) -> Option<&'static Table> {
    tables().iter().find(|t| t.name == name)
}

/// Names this exact shape. An archive only restores into the shape it was made
/// from, because an older one would skip the migration steps that fill in what
/// the newer columns mean.
pub fn fingerprint() -> String {
    hex::encode(&Sha256::digest(include_str!("tables.txt").as_bytes())[..8])
}

fn parse(list: &'static str) -> Vec<Table> {
    let mut out: Vec<Table> = Vec::new();
    for line in list.lines().filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let (a, b) = line.trim_start().split_once(' ').expect("tables.txt: two words a line");
        if line.starts_with(' ') {
            let kind = match b {
                "int" => Kind::Int,
                "real" => Kind::Real,
                "bool" => Kind::Bool,
                "text" => Kind::Text,
                other => panic!("tables.txt: unknown kind {other}"),
            };
            out.last_mut().expect("tables.txt: a table first").columns.push((a, kind));
        } else {
            let store = match a {
                "main" => Store::Main,
                "cache" => Store::Cache,
                "genres" => Store::Genres,
                other => panic!("tables.txt: unknown store {other}"),
            };
            out.push(Table {
                store,
                name: b,
                columns: Vec::new(),
                select_sqlite: String::new(),
                select_postgres: String::new(),
            });
        }
    }
    for t in &mut out {
        let plain: Vec<String> = t.columns.iter().map(|(c, _)| format!("\"{c}\"")).collect();
        let cast: Vec<String> = t
            .columns
            .iter()
            .map(|(c, k)| {
                let ty = match k {
                    Kind::Int => "BIGINT",
                    Kind::Real => "DOUBLE PRECISION",
                    Kind::Bool => "BOOLEAN",
                    Kind::Text => "TEXT",
                };
                format!("CAST(\"{c}\" AS {ty})")
            })
            .collect();
        t.select_sqlite = format!("SELECT {} FROM \"{}\"", plain.join(", "), t.name);
        t.select_postgres = format!("SELECT {} FROM \"{}\"", cast.join(", "), t.name);
    }
    out
}

/// Tables a brand-new database already has rows in: markers for one-off
/// migration steps. They don't make a target "in use", and the source's own
/// rows replace them.
const SEEDED: &[&str] = &["app_settings"];

/// Filled by a trigger while another table is loaded, so emptied again before
/// its own rows arrive.
const TRIGGER_FED: &[&str] = &["session_dirty"];

// ── Rows ─────────────────────────────────────────────────────────────────

#[derive(Clone, Debug, PartialEq)]
pub enum Cell {
    Null,
    Int(i64),
    Real(f64),
    Bool(bool),
    Text(String),
}

pub type Cells = Vec<Cell>;

/// How many rows, and a digest of them that doesn't depend on their order:
/// each row's SHA-256, summed. The two backends sort text differently, and
/// several of these tables have a text key.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Sum {
    pub rows: u64,
    acc: [u64; 4],
}

impl Sum {
    pub fn add(&mut self, row: &[Cell]) {
        let mut h = Sha256::new();
        for c in row {
            match c {
                Cell::Null => h.update([0]),
                Cell::Int(i) => {
                    h.update([1]);
                    h.update(i.to_le_bytes());
                }
                Cell::Real(r) => {
                    h.update([2]);
                    h.update(r.to_bits().to_le_bytes());
                }
                Cell::Bool(b) => h.update([3, u8::from(*b)]),
                Cell::Text(s) => {
                    h.update([4]);
                    h.update((s.len() as u64).to_le_bytes());
                    h.update(s.as_bytes());
                }
            }
        }
        for (acc, chunk) in self.acc.iter_mut().zip(h.finalize().chunks_exact(8)) {
            *acc = acc.wrapping_add(u64::from_le_bytes(chunk.try_into().expect("eight bytes")));
        }
        self.rows += 1;
    }

    pub fn digest(&self) -> String {
        self.acc.iter().map(|n| hex::encode(n.to_le_bytes())).collect()
    }
}

/// SQLite stores what it was given, whatever the column says, so each value is
/// read as what it is and then made what the column calls for.
fn sqlite_row(t: &Table, row: &SqliteRow) -> Result<Cells, Fail> {
    let mut out = Vec::with_capacity(t.columns.len());
    for (i, (name, kind)) in t.columns.iter().enumerate() {
        let raw = row.try_get_raw(i).map_err(text)?;
        let bad = |what: &str| format!("{}.{name} holds {what} where {kind:?} belongs", t.name);
        if raw.is_null() {
            out.push(Cell::Null);
            continue;
        }
        let stored = raw.type_info().name().to_string();
        out.push(match (kind, stored.as_str()) {
            (Kind::Int, "INTEGER" | "BOOLEAN") => {
                Cell::Int(row.try_get_unchecked(i).map_err(text)?)
            }
            (Kind::Int, "REAL") => {
                let r: f64 = row.try_get_unchecked(i).map_err(text)?;
                if r.fract() != 0.0 || r.abs() >= 9.0e15 {
                    return Err(bad(&format!("the fraction {r}")));
                }
                Cell::Int(r as i64)
            }
            (Kind::Bool, "INTEGER" | "BOOLEAN") => {
                let n: i64 = row.try_get_unchecked(i).map_err(text)?;
                Cell::Bool(n != 0)
            }
            (Kind::Real, "REAL") => Cell::Real(row.try_get_unchecked(i).map_err(text)?),
            (Kind::Real, "INTEGER" | "BOOLEAN") => {
                let n: i64 = row.try_get_unchecked(i).map_err(text)?;
                Cell::Real(n as f64)
            }
            (Kind::Text, "INTEGER" | "BOOLEAN") => {
                let n: i64 = row.try_get_unchecked(i).map_err(text)?;
                Cell::Text(n.to_string())
            }
            (Kind::Text, "REAL") => {
                let r: f64 = row.try_get_unchecked(i).map_err(text)?;
                Cell::Text(r.to_string())
            }
            (Kind::Text, _) => {
                let b: Vec<u8> = row.try_get_unchecked(i).map_err(text)?;
                Cell::Text(String::from_utf8(b).map_err(|_| bad("bytes that are not text"))?)
            }
            (_, other) => return Err(bad(other)),
        });
    }
    Ok(out)
}

fn postgres_row(t: &Table, row: &PgRow) -> Result<Cells, Fail> {
    fn cell<'r, T: sqlx::Decode<'r, sqlx::Postgres> + sqlx::Type<sqlx::Postgres>>(
        row: &'r PgRow,
        i: usize,
        make: fn(T) -> Cell,
    ) -> Result<Cell, Fail> {
        Ok(row.try_get::<Option<T>, _>(i).map_err(text)?.map_or(Cell::Null, make))
    }
    t.columns
        .iter()
        .enumerate()
        .map(|(i, (_, kind))| match kind {
            Kind::Int => cell(row, i, Cell::Int),
            Kind::Real => cell(row, i, Cell::Real),
            Kind::Bool => cell(row, i, Cell::Bool),
            Kind::Text => cell(row, i, Cell::Text),
        })
        .collect()
}

/// A row of `app_settings` as (key, value in the clear).
pub fn setting(t: &Table, row: &Cells, key: &SecretBox) -> Option<(String, String)> {
    let get = |name: &str| {
        let i = t.columns.iter().position(|(c, _)| *c == name)?;
        match &row[i] {
            Cell::Text(s) => Some(s.as_str()),
            _ => None,
        }
    };
    Some((get("key")?.to_string(), key.decrypt(get("value")?).ok()?))
}

/// Whether a server setting only records that a one-off upgrade step has run
/// ("1", a time, or "failed"). Losing one would run the step again.
pub fn is_marker(value: &str) -> bool {
    value == "failed" || (!value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()))
}

// ── Where the databases are ──────────────────────────────────────────────

/// One instance's databases. The two paths matter only on SQLite.
#[derive(Clone, Debug)]
pub struct Place {
    pub url: String,
    pub cache: PathBuf,
    pub genres: PathBuf,
}

impl Place {
    /// The databases this configuration names.
    pub fn configured(config: &crate::Config) -> Self {
        Self {
            url: config.database.scrobble_db_url.clone(),
            // The genre map's setting is an address, `sqlite:everynoise.db?mode=rwc`.
            cache: sqlite_file(&config.database.sqlite_path),
            genres: sqlite_file(&config.database.everynoise_path),
        }
    }

    /// The databases at `url`. The configured one keeps its configured side
    /// files; any other SQLite file is expected to have its two side files
    /// beside it, under their usual names.
    pub fn at(url: &str, config: &crate::Config) -> Self {
        let own = Self::configured(config);
        if own.url == url || Self::backend_of(url) == Dialect::Postgres {
            return Self { url: url.to_string(), ..own };
        }
        let file = sqlite_file(url);
        let dir = file.parent().unwrap_or(Path::new(""));
        let beside = |p: &Path| dir.join(p.file_name().unwrap_or_default());
        Self { url: url.to_string(), cache: beside(&own.cache), genres: beside(&own.genres) }
    }

    fn backend_of(url: &str) -> Dialect {
        if Dialect::Postgres.accepts(url) {
            Dialect::Postgres
        } else {
            Dialect::Sqlite
        }
    }

    pub fn backend(&self) -> Dialect {
        Self::backend_of(&self.url)
    }

    /// The address without its password, for the terminal.
    pub fn shown(&self) -> String {
        crate::config::file::scrub_url(&self.url)
    }

    fn file(&self, store: Store) -> PathBuf {
        match store {
            Store::Main => sqlite_file(&self.url),
            Store::Cache => self.cache.clone(),
            Store::Genres => self.genres.clone(),
        }
    }
}

fn sqlite_file(url: &str) -> PathBuf {
    let path = url.strip_prefix("sqlite:").unwrap_or(url);
    let path = path.strip_prefix("//").unwrap_or(path);
    PathBuf::from(path.split('?').next().unwrap_or(path))
}

// ── Reading, from either backend ─────────────────────────────────────────

/// One consistent look at an instance: a read-only connection per database,
/// each inside a transaction opened before the first row is read, so a server
/// still running writes past it and never into it.
pub enum Source {
    Sqlite {
        main: SqliteConnection,
        cache: Option<SqliteConnection>,
        genres: Option<SqliteConnection>,
    },
    Postgres(Box<PgConnection>),
}

impl Source {
    pub async fn open(place: &Place) -> Result<Self, Fail> {
        if place.backend() == Dialect::Postgres {
            let options = PgConnectOptions::from_str(&place.url).map_err(text)?;
            let mut c = PgConnection::connect_with(&options)
                .await
                .map_err(|e| format!("cannot open {}: {}", place.shown(), text(e)))?;
            sqlx::query("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
                .execute(&mut c)
                .await
                .map_err(text)?;
            return Ok(Self::Postgres(Box::new(c)));
        }
        let main = open_sqlite(&place.file(Store::Main))
            .await?
            .ok_or_else(|| format!("there is no database at {}", place.shown()))?;
        Ok(Self::Sqlite {
            main,
            cache: open_sqlite(&place.cache).await?,
            genres: open_sqlite(&place.genres).await?,
        })
    }

    fn sqlite(&mut self, store: Store) -> Option<&mut SqliteConnection> {
        match self {
            Self::Sqlite { main, cache, genres } => match store {
                Store::Main => Some(main),
                Store::Cache => cache.as_mut(),
                Store::Genres => genres.as_mut(),
            },
            Self::Postgres(_) => None,
        }
    }

    /// Whether the store is there to read. Only a SQLite side file can be
    /// missing: an instance that never looked anything up has none.
    pub fn has(&self, store: Store) -> bool {
        match self {
            Self::Postgres(_) => true,
            Self::Sqlite { cache, genres, .. } => match store {
                Store::Main => true,
                Store::Cache => cache.is_some(),
                Store::Genres => genres.is_some(),
            },
        }
    }

    /// The tables and columns that are really there.
    async fn shape(&mut self) -> Result<BTreeSet<(String, String)>, Fail> {
        let mut out = BTreeSet::new();
        if let Self::Postgres(c) = self {
            let rows: Vec<(String, String)> = sqlx::query_as(
                "SELECT c.table_name::text, c.column_name::text
                   FROM information_schema.columns c
                   JOIN information_schema.tables t
                     ON t.table_schema = c.table_schema AND t.table_name = c.table_name
                  WHERE c.table_schema = current_schema() AND t.table_type = 'BASE TABLE'",
            )
            .fetch_all(&mut **c)
            .await
            .map_err(text)?;
            out.extend(rows);
            return Ok(out);
        }
        for store in [Store::Main, Store::Cache, Store::Genres] {
            let Some(c) = self.sqlite(store) else { continue };
            let rows: Vec<(String, String)> = sqlx::query_as(
                "SELECT m.name, p.name FROM sqlite_master m JOIN pragma_table_info(m.name) p
                  WHERE m.type = 'table' AND m.name NOT LIKE 'sqlite\\_%' ESCAPE '\\'",
            )
            .fetch_all(&mut *c)
            .await
            .map_err(text)?;
            out.extend(rows);
        }
        Ok(out)
    }

    /// Refuse a source whose shape isn't this build's. Copying it anyway would
    /// either fail halfway or quietly leave something behind.
    pub async fn check_shape(&mut self) -> Result<(), Fail> {
        let have = self.shape().await?;
        let mut want = BTreeSet::new();
        for t in tables().iter().filter(|t| self.has(t.store)) {
            want.extend(t.columns.iter().map(|(c, _)| (t.name.to_string(), c.to_string())));
        }
        let list = |s: Vec<&(String, String)>| {
            let mut names: Vec<String> =
                s.iter().take(6).map(|(t, c)| format!("{t}.{c}")).collect();
            if s.len() > 6 {
                names.push(format!("and {} more", s.len() - 6));
            }
            names.join(", ")
        };
        let missing: Vec<_> = want.difference(&have).collect();
        if !missing.is_empty() {
            return Err(format!(
                "the source is from another version of Tapedeck: it has no {}. Start the {} build \
                 of Tapedeck {} on it once, so it upgrades itself, stop it, and try again",
                list(missing),
                self.backend().name(),
                env!("CARGO_PKG_VERSION"),
            ));
        }
        let mut extra: Vec<_> = have.difference(&want).collect();
        // A table of ours that an old upgrade left behind empty has nothing in
        // it to leave behind.
        let unknown: BTreeSet<&str> =
            extra.iter().map(|(t, _)| t.as_str()).filter(|t| table(t).is_none()).collect();
        let mut empty = BTreeSet::new();
        for t in unknown {
            if self.is_empty(t).await? {
                empty.insert(t);
            }
        }
        extra.retain(|(t, _)| !empty.contains(t.as_str()));
        if !extra.is_empty() {
            return Err(format!(
                "the source holds something this version doesn't know and would leave behind: {}. \
                 If a newer Tapedeck wrote it, use that version",
                list(extra)
            ));
        }
        self.check_references().await
    }

    /// Whether a table this build doesn't know has no rows, in whichever store
    /// it is.
    async fn is_empty(&mut self, name: &str) -> Result<bool, Fail> {
        let quoted = name.replace('"', "\"\"");
        let any = format!("SELECT EXISTS (SELECT 1 FROM \"{quoted}\")");
        if let Self::Postgres(c) = self {
            return sqlx::query_scalar::<_, bool>(&any)
                .fetch_one(&mut **c)
                .await
                .map(|any| !any)
                .map_err(text);
        }
        for store in [Store::Main, Store::Cache, Store::Genres] {
            let Some(c) = self.sqlite(store) else { continue };
            let here: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?",
            )
            .bind(name)
            .fetch_one(&mut *c)
            .await
            .map_err(text)?;
            if here > 0
                && sqlx::query_scalar::<_, i64>(&any).fetch_one(&mut *c).await.map_err(text)? > 0
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Rows pointing at something that is gone. Neither backend would take
    /// them, and "FOREIGN KEY constraint failed" halfway names nothing.
    async fn check_references(&mut self) -> Result<(), Fail> {
        let Some(c) = self.sqlite(Store::Main) else { return Ok(()) };
        let broken: Vec<(String, String, i64)> = sqlx::query_as(
            "SELECT \"table\", \"parent\", COUNT(*) FROM pragma_foreign_key_check
              GROUP BY 1, 2 ORDER BY 1, 2",
        )
        .fetch_all(c)
        .await
        .map_err(text)?;
        if broken.is_empty() {
            return Ok(());
        }
        let list: Vec<String> =
            broken.iter().map(|(t, p, n)| format!("{n} in {t} pointing at {p}")).collect();
        Err(format!("the source has rows that refer to rows that are gone: {}", list.join(", ")))
    }

    pub fn backend(&self) -> Dialect {
        match self {
            Self::Sqlite { .. } => Dialect::Sqlite,
            Self::Postgres(_) => Dialect::Postgres,
        }
    }

    pub fn rows(&mut self, t: &'static Table) -> BoxStream<'_, Result<Cells, Fail>> {
        if let Self::Postgres(c) = self {
            return sqlx::query(&t.select_postgres)
                .fetch(&mut **c)
                .map(move |r| r.map_err(text).and_then(|r| postgres_row(t, &r)))
                .boxed();
        }
        match self.sqlite(t.store) {
            Some(c) => sqlx::query(&t.select_sqlite)
                .fetch(c)
                .map(move |r| r.map_err(text).and_then(|r| sqlite_row(t, &r)))
                .boxed(),
            None => futures_util::stream::empty().boxed(),
        }
    }

    pub async fn count(&mut self, t: &Table) -> Result<i64, Fail> {
        let sql = format!("SELECT COUNT(*) FROM \"{}\"", t.name);
        if let Self::Postgres(c) = self {
            return sqlx::query_scalar(&sql).fetch_one(&mut **c).await.map_err(text);
        }
        match self.sqlite(t.store) {
            Some(c) => sqlx::query_scalar(&sql).fetch_one(c).await.map_err(text),
            None => Ok(0),
        }
    }

    /// The highest id each table has ever handed out, which can be above the
    /// highest it still holds. Carried so an id is never used twice.
    pub async fn last_ids(&mut self) -> Result<Vec<(&'static str, i64)>, Fail> {
        let mut out = Vec::new();
        if let Self::Postgres(c) = self {
            for t in tables().iter().filter(|t| t.columns.iter().any(|(c, _)| *c == "id")) {
                if let Some(seq) = sequence_of(c, t.name).await? {
                    let (last, used): (i64, bool) =
                        sqlx::query_as(&format!("SELECT last_value, is_called FROM {seq}"))
                            .fetch_one(&mut **c)
                            .await
                            .map_err(text)?;
                    if used {
                        out.push((t.name, last));
                    }
                }
            }
            return Ok(out);
        }
        for store in [Store::Main, Store::Cache, Store::Genres] {
            let Some(c) = self.sqlite(store) else { continue };
            let there: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM sqlite_master WHERE name = 'sqlite_sequence'",
            )
            .fetch_one(&mut *c)
            .await
            .map_err(text)?;
            if there == 0 {
                continue;
            }
            let rows: Vec<(String, i64)> = sqlx::query_as("SELECT name, seq FROM sqlite_sequence")
                .fetch_all(&mut *c)
                .await
                .map_err(text)?;
            out.extend(rows.iter().filter_map(|(n, seq)| Some((table(n)?.name, *seq))));
        }
        Ok(out)
    }
}

async fn open_sqlite(path: &Path) -> Result<Option<SqliteConnection>, Fail> {
    if !path.exists() {
        return Ok(None);
    }
    let options = SqliteConnectOptions::new()
        .filename(path)
        .read_only(true)
        .busy_timeout(std::time::Duration::from_secs(10));
    let open = async {
        let mut c = SqliteConnection::connect_with(&options).await?;
        sqlx::query("BEGIN").execute(&mut c).await?;
        // The snapshot is taken by the first read, not by BEGIN.
        sqlx::query("SELECT COUNT(*) FROM sqlite_master").execute(&mut c).await?;
        Ok::<_, sqlx::Error>(c)
    };
    open.await.map(Some).map_err(|e| format!("cannot open {}: {}", path.display(), text(e)))
}

async fn sequence_of(c: &mut PgConnection, name: &str) -> Result<Option<String>, Fail> {
    sqlx::query_scalar("SELECT pg_get_serial_sequence($1, 'id')")
        .bind(format!("\"{name}\""))
        .fetch_one(c)
        .await
        .map_err(text)
}

// ── Writing, into this build's own backend ───────────────────────────────

/// What a target already holds, without creating or upgrading anything there.
pub async fn in_use(place: &Place) -> Result<Vec<String>, Fail> {
    if place.backend() == Dialect::Sqlite && !place.file(Store::Main).exists() {
        return Ok(Vec::new());
    }
    let mut there = Source::open(place).await?;
    let names: BTreeSet<String> = there.shape().await?.into_iter().map(|(t, _)| t).collect();
    let mut out = Vec::new();
    for t in tables() {
        if SEEDED.contains(&t.name) || !names.contains(t.name) || !there.has(t.store) {
            continue;
        }
        let n = there.count(t).await?;
        if n > 0 {
            out.push(format!("{} ({n})", t.name));
        }
    }
    Ok(out)
}

/// An open transaction over this build's databases. Dropped without
/// [`Target::commit`], it leaves the main database as it was.
pub struct Target {
    main: sqlx::Transaction<'static, Db>,
    /// SQLite's two side files, which commit after the main one.
    side: Option<(sqlx::Transaction<'static, Db>, sqlx::Transaction<'static, Db>)>,
    batch: usize,
    /// The upgrade steps this backend has already taken here. The source's own
    /// list can lack the ones only this backend has.
    markers: Vec<Cells>,
    /// NUL characters taken out of text, which Postgres can't store.
    pub stripped: u64,
}

impl Target {
    /// Open `place`, creating the schema as a normal start would, and empty it.
    /// Callers have asked [`in_use`] first.
    pub async fn open(place: &Place, secrets: Arc<SecretBox>, batch: usize) -> Result<Self, Fail> {
        super::check_database_url(&place.url).map_err(|_| {
            format!(
                "this is the {} build of Tapedeck and {} is a {} database. Run the {} build of the \
                 same version: the one you are moving to does the moving",
                super::dialect::ACTIVE.name(),
                place.shown(),
                place.backend().name(),
                place.backend().name(),
            )
        })?;
        let cannot = |e: sqlx::Error| format!("cannot open {}: {}", place.shown(), text(e));
        let cache_url = format!("sqlite:{}?mode=rwc", place.cache.display());
        let cache = super::open_aux_pool(&cache_url, &place.url, 2).await.map_err(cannot)?;
        crate::musicbrainz::create_cache_tables(&cache).await.map_err(cannot)?;
        crate::lyrics::LyricsClient::new(cache.clone(), crate::lyrics::HOME)
            .await
            .map_err(|e| e.to_string())?;
        let genres_url = format!("sqlite:{}?mode=rwc", place.genres.display());
        let genres = crate::everynoise::store::EveryNoiseStore::open(&genres_url, &place.url)
            .await
            .map_err(cannot)?;
        let db = Database::new(&place.url, secrets.clone()).await.map_err(cannot)?;

        let begin = |pool: Pool<Db>| async move { super::begin_write(&pool).await.map_err(text) };
        let mut target = Self {
            main: begin(db.pool.clone()).await?,
            side: match super::dialect::ACTIVE {
                Dialect::Sqlite => Some((begin(cache).await?, begin(genres.pool()).await?)),
                Dialect::Postgres => None,
            },
            batch: batch.max(1),
            markers: Vec::new(),
            stripped: 0,
        };
        let settings = table("app_settings").expect("in the list");
        target.markers = target.read(settings).await?;
        target.markers.retain(|row| {
            setting(settings, row, &secrets).is_some_and(|(_, value)| is_marker(&value))
        });
        for t in tables().iter().rev() {
            target.clear(t).await?;
        }
        Ok(target)
    }

    fn conn(&mut self, store: Store) -> &mut <Db as sqlx::Database>::Connection {
        match (&mut self.side, store) {
            (Some((cache, _)), Store::Cache) => cache,
            (Some((_, genres)), Store::Genres) => genres,
            _ => &mut self.main,
        }
    }

    async fn clear(&mut self, t: &Table) -> Result<(), Fail> {
        let sql = format!("DELETE FROM \"{}\"", t.name);
        sqlx::query(&crate::sql!(&sql)).execute(self.conn(t.store)).await.map_err(text)?;
        Ok(())
    }

    /// Write `rows` into `t`, and say what was written.
    pub async fn load(
        &mut self,
        t: &'static Table,
        mut rows: impl Stream<Item = Result<Cells, Fail>> + Unpin,
    ) -> Result<Sum, Fail> {
        if TRIGGER_FED.contains(&t.name) {
            self.clear(t).await?;
        }
        // Both backends cap the values one statement can carry (32,766 and
        // 65,535); past a few thousand there's nothing left to gain anyway.
        let per_batch = self.batch.min(10_000 / t.columns.len()).max(1);
        let mut sum = Sum::default();
        let mut waiting: Vec<Cells> = Vec::with_capacity(per_batch);
        while let Some(row) = rows.next().await {
            let mut row = row?;
            if super::dialect::ACTIVE == Dialect::Postgres {
                for c in &mut row {
                    if let Cell::Text(s) = c {
                        if s.contains('\0') {
                            s.retain(|c| c != '\0');
                            self.stripped += 1;
                        }
                    }
                }
            }
            sum.add(&row);
            waiting.push(row);
            if waiting.len() == per_batch {
                self.insert(t, &waiting).await?;
                waiting.clear();
            }
        }
        if !waiting.is_empty() {
            self.insert(t, &waiting).await?;
        }
        Ok(sum)
    }

    async fn insert(&mut self, t: &'static Table, rows: &[Cells]) -> Result<(), Fail> {
        let names: Vec<String> = t.columns.iter().map(|(c, _)| format!("\"{c}\"")).collect();
        let one = format!("({})", vec!["?"; names.len()].join(", "));
        let sql = format!(
            "INSERT INTO \"{}\" ({}) VALUES {}",
            t.name,
            names.join(", "),
            vec![one.as_str(); rows.len()].join(", ")
        );
        let sql = crate::sql!(&sql);
        let mut q = sqlx::query(&sql);
        for row in rows {
            for (cell, (_, kind)) in row.iter().zip(&t.columns) {
                q = match (cell, kind) {
                    (Cell::Int(v), _) => q.bind(*v),
                    (Cell::Real(v), _) => q.bind(*v),
                    (Cell::Bool(v), _) => q.bind(*v),
                    (Cell::Text(v), _) => q.bind(v.as_str()),
                    (Cell::Null, Kind::Int) => q.bind(None::<i64>),
                    (Cell::Null, Kind::Real) => q.bind(None::<f64>),
                    (Cell::Null, Kind::Bool) => q.bind(None::<bool>),
                    (Cell::Null, Kind::Text) => q.bind(None::<&str>),
                };
            }
        }
        q.execute(self.conn(t.store))
            .await
            .map_err(|e| format!("writing {}: {}", t.name, text(e)))?;
        Ok(())
    }

    async fn read(&mut self, t: &'static Table) -> Result<Vec<Cells>, Fail> {
        let mut out = Vec::new();
        self.each(t, |row| out.push(row)).await?;
        Ok(out)
    }

    /// Sum up `t` as it now stands.
    pub async fn read_back(&mut self, t: &'static Table) -> Result<Sum, Fail> {
        let mut sum = Sum::default();
        self.each(t, |row| sum.add(&row)).await?;
        Ok(sum)
    }

    async fn each(&mut self, t: &'static Table, mut f: impl FnMut(Cells)) -> Result<(), Fail> {
        #[cfg(feature = "postgres")]
        let (sql, decode) = (&t.select_postgres, postgres_row);
        #[cfg(not(feature = "postgres"))]
        let (sql, decode) = (&t.select_sqlite, sqlite_row);
        let sql = crate::sql!(sql);
        let mut rows = sqlx::query(&sql).fetch(self.conn(t.store));
        while let Some(row) = rows.next().await {
            f(decode(t, &row.map_err(text)?)?);
        }
        Ok(())
    }

    /// What is left once every row is in: this backend's own upgrade markers,
    /// and the numbering.
    pub async fn finish(&mut self, last: &[(&'static str, i64)]) -> Result<(), Fail> {
        let settings = table("app_settings").expect("in the list");
        let at = settings.columns.iter().position(|(c, _)| *c == "key").expect("a key");
        let have: Vec<Cell> =
            self.read(settings).await?.into_iter().map(|mut row| row.swap_remove(at)).collect();
        let missing: Vec<Cells> = std::mem::take(&mut self.markers)
            .into_iter()
            .filter(|row| !have.contains(&row[at]))
            .collect();
        if !missing.is_empty() {
            self.insert(settings, &missing).await?;
        }
        self.set_last_ids(last).await
    }

    /// Carry on numbering where the source left off.
    async fn set_last_ids(&mut self, last: &[(&'static str, i64)]) -> Result<(), Fail> {
        for t in tables().iter().filter(|t| t.columns.iter().any(|(c, _)| *c == "id")) {
            let carried = last.iter().find(|(n, _)| *n == t.name).map_or(0, |(_, id)| *id);
            let sql = format!("SELECT MAX(id) FROM \"{}\"", t.name);
            let max: Option<i64> = sqlx::query_scalar(&crate::sql!(&sql))
                .fetch_one(self.conn(t.store))
                .await
                .map_err(text)?;
            let to = carried.max(max.unwrap_or(0));
            #[cfg(feature = "postgres")]
            if let Some(seq) = sequence_of(self.conn(t.store), t.name).await? {
                sqlx::query("SELECT setval($1::regclass, $2, $3)")
                    .bind(seq)
                    .bind(to.max(1))
                    .bind(to > 0)
                    .execute(self.conn(t.store))
                    .await
                    .map_err(text)?;
            }
            // Only a table declared AUTOINCREMENT has a row there, and it
            // appears with the table's first insert, so an emptied table that
            // once had ids needs its row made.
            #[cfg(not(feature = "postgres"))]
            if to > 0 {
                let conn = self.conn(t.store);
                let auto: i64 = sqlx::query_scalar(&crate::sql!(
                    "SELECT COUNT(*) FROM sqlite_master
                      WHERE type = 'table' AND name = ? AND sql LIKE '%AUTOINCREMENT%'"
                ))
                .bind(t.name)
                .fetch_one(&mut *conn)
                .await
                .map_err(text)?;
                if auto > 0 {
                    for sql in [
                        "DELETE FROM sqlite_sequence WHERE name = ?1 AND ?2 = ?2",
                        "INSERT INTO sqlite_sequence (name, seq) VALUES (?1, ?2)",
                    ] {
                        sqlx::query(&crate::sql!(sql))
                            .bind(t.name)
                            .bind(to)
                            .execute(&mut *conn)
                            .await
                            .map_err(text)?;
                    }
                }
            }
        }
        Ok(())
    }

    /// Keep it all. The main database goes first: the side files hold what can
    /// be looked up again.
    pub async fn commit(self) -> Result<(), Fail> {
        self.main.commit().await.map_err(text)?;
        if let Some((cache, genres)) = self.side {
            cache.commit().await.map_err(text)?;
            genres.commit().await.map_err(text)?;
        }
        Ok(())
    }
}

// ── migrate-db ───────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct Options {
    pub batch: usize,
    pub verify: bool,
    pub dry_run: bool,
    pub force_empty: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self { batch: 2000, verify: true, dry_run: false, force_empty: false }
    }
}

/// One table's line in the report.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Moved {
    pub table: String,
    pub rows: u64,
}

/// Refuse a target that is in use, unless told to empty it.
pub async fn check_target(to: &Place, force_empty: bool) -> Result<(), Fail> {
    let used = in_use(to).await?;
    if used.is_empty() || force_empty {
        return Ok(());
    }
    let shown: Vec<&str> = used.iter().take(5).map(String::as_str).collect();
    Err(format!(
        "{} already holds data: {}{}. Nothing was changed. Name an empty database, or pass \
         --force-empty to delete everything in it first",
        to.shown(),
        shown.join(", "),
        if used.len() > 5 { ", …" } else { "" },
    ))
}

pub async fn migrate(
    from: &Place,
    to: &Place,
    secrets: Arc<SecretBox>,
    o: &Options,
) -> Result<(Vec<Moved>, u64), Fail> {
    if from.url == to.url {
        return Err("--from and --to are the same database".into());
    }
    let mut source = Source::open(from).await?;
    source.check_shape().await?;
    check_target(to, o.force_empty).await?;
    let mut moved = Vec::new();
    if o.dry_run {
        for t in tables() {
            let rows = source.count(t).await?.max(0) as u64;
            moved.push(Moved { table: t.name.into(), rows });
        }
        return Ok((moved, 0));
    }
    let mut target = Target::open(to, secrets, o.batch).await?;
    let mut sums = Vec::new();
    for t in tables() {
        let sum = target.load(t, source.rows(t)).await?;
        moved.push(Moved { table: t.name.into(), rows: sum.rows });
        sums.push(sum);
    }
    if o.verify {
        for (t, sum) in tables().iter().zip(&sums) {
            verify_table(&mut target, t, sum).await?;
        }
    }
    target.finish(&source.last_ids().await?).await?;
    let stripped = target.stripped;
    target.commit().await?;
    Ok((moved, stripped))
}

/// What was written against what is there.
pub async fn verify_table(
    target: &mut Target,
    t: &'static Table,
    written: &Sum,
) -> Result<(), Fail> {
    let there = target.read_back(t).await?;
    if there == *written {
        return Ok(());
    }
    Err(format!(
        "{} did not come through as it was: {} rows written, {} read back{}. Nothing was kept",
        t.name,
        written.rows,
        there.rows,
        if there.rows == written.rows { ", with different contents" } else { "" },
    ))
}

#[cfg(test)]
#[path = "transfer_tests.rs"]
mod tests;
