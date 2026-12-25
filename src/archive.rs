//! `tapedeck archive` (#193): a whole instance in one `.tar.zst` — every table,
//! every uploaded picture and the settings file — that restores into either
//! database.
//!
//! ```text
//! manifest.json                   what's inside, with a SHA-256 of each file
//! config/tapedeck.kdl.redacted    or tapedeck.kdl and tapedeck.key, with secrets
//! db/<table>.ndjson               one row a line, in an order that loads
//! assets/…                        the uploads folder
//! ```
//!
//! Nothing in an archive is trusted: a file has to be named by the manifest, by
//! a plain relative path, and match its checksum, and all of that is checked
//! before anything is written.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::crypto::SecretBox;
use crate::db::transfer::{
    self, table, tables, Cell, Cells, Fail, Kind, Moved, Place, Source, Sum, Table, Target,
};

const FORMAT: u32 = 1;
const MANIFEST: &str = "manifest.json";
const KEY_FILE: &str = "config/tapedeck.key";
/// Enough for a manifest naming a million files.
const MANIFEST_LIMIT: u64 = 256 << 20;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Manifest {
    pub format: u32,
    /// The Tapedeck that wrote it.
    pub tapedeck: String,
    /// The shape of its tables (`transfer::fingerprint`).
    pub schema: String,
    /// "SQLite" or "Postgres". For information: either restores into either.
    pub database: String,
    pub created_at: String,
    /// Whether credentials and the key that opens them are inside.
    pub secrets: bool,
    pub tables: Vec<TableEntry>,
    pub files: Vec<FileEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TableEntry {
    pub name: String,
    pub rows: u64,
    /// Of the rows, whatever their order (`transfer::Sum`).
    pub digest: String,
    /// The highest id ever used, so a restored instance never reuses one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_id: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileEntry {
    pub path: String,
    pub bytes: u64,
    pub sha256: String,
}

fn at<E: std::fmt::Display>(path: &Path) -> impl Fn(E) -> Fail + '_ {
    move |e| format!("{}: {e}", path.display())
}

// ── Secrets ──────────────────────────────────────────────────────────────

/// Rows that are nothing but a credential, or are only good for minutes.
/// Password and token hashes stay: they can't be turned back, and without them
/// nobody could sign in to the restored instance.
const SECRET_ROWS: &[&str] = &[
    "user_connections",
    "actors",
    "web_sessions",
    "pairing_requests",
    "oauth_codes",
    "oidc_states",
];
/// Credentials beside things worth keeping. Blanked.
const SECRET_CELLS: &[(&str, &str)] =
    &[("user_sources", "credentials"), ("plex_settings", "token")];

/// Server settings that aren't credentials. Every one is stored sealed, so any
/// other is taken for one.
const OPEN_SETTINGS: &[&str] =
    &[crate::metadata::LOOKUPS_SETTING, crate::amai::URL_KEY, crate::amai::SERVER_KEY];

/// Take the credentials out of a row; `None` leaves the row out altogether.
fn redact(t: &Table, mut row: Cells, key: &SecretBox) -> Option<Cells> {
    if SECRET_ROWS.contains(&t.name) {
        return None;
    }
    if t.name == "app_settings" {
        let (name, plain) = transfer::setting(t, &row, key)?;
        if !transfer::is_marker(&plain) && !OPEN_SETTINGS.contains(&name.as_str()) {
            return None;
        }
        // In the clear: the key that sealed it isn't coming along.
        for (cell, (column, _)) in row.iter_mut().zip(&t.columns) {
            if *column == "value" {
                *cell = Cell::Text(plain.clone());
            }
        }
        return Some(row);
    }
    for (cell, (column, _)) in row.iter_mut().zip(&t.columns) {
        let Cell::Text(s) = cell else { continue };
        // Whatever is sealed is a credential, in whichever table it turns up.
        if SecretBox::is_encrypted(s) || SECRET_CELLS.contains(&(t.name, column)) {
            s.clear();
        }
    }
    // Without its credentials a source can only fail on every poll.
    if t.name == "user_sources" {
        for (cell, (column, _)) in row.iter_mut().zip(&t.columns) {
            if *column == "enabled" {
                *cell = Cell::Int(0);
            }
        }
    }
    Some(row)
}

/// Seal the credentials again, with the key of the server they arrive on.
fn reseal(t: &Table, row: &mut Cells, old: &SecretBox, new: &SecretBox) -> Result<(), Fail> {
    for (cell, (column, _)) in row.iter_mut().zip(&t.columns) {
        if let Cell::Text(s) = cell {
            if SecretBox::is_encrypted(s) {
                *s = old
                    .decrypt(s)
                    .and_then(|plain| new.encrypt(&plain))
                    .map_err(|e| format!("{}.{column}: {e}", t.name))?;
            }
        }
    }
    Ok(())
}

// ── Rows as JSON ─────────────────────────────────────────────────────────

fn to_json(t: &Table, row: &Cells) -> Result<Value, Fail> {
    let mut out = Map::new();
    for (cell, (column, _)) in row.iter().zip(&t.columns) {
        let v = match cell {
            Cell::Null => Value::Null,
            Cell::Int(i) => Value::from(*i),
            Cell::Real(r) => serde_json::Number::from_f64(*r)
                .map(Value::Number)
                .ok_or_else(|| format!("{}.{column} holds {r}, which isn't a number", t.name))?,
            Cell::Bool(b) => Value::from(*b),
            Cell::Text(s) => Value::from(s.as_str()),
        };
        out.insert(column.to_string(), v);
    }
    Ok(Value::Object(out))
}

fn from_json(t: &Table, line: &str) -> Result<Cells, Fail> {
    let mut row: Map<String, Value> =
        serde_json::from_str(line).map_err(|e| format!("db/{}.ndjson: {e}", t.name))?;
    let cells = t
        .columns
        .iter()
        .map(|(column, kind)| {
            let wrong = || format!("db/{}.ndjson: {column} is missing or not {kind:?}", t.name);
            Ok(match (row.remove(*column).ok_or_else(wrong)?, kind) {
                (Value::Null, _) => Cell::Null,
                (Value::Number(n), Kind::Int) => Cell::Int(n.as_i64().ok_or_else(wrong)?),
                (Value::Number(n), Kind::Real) => Cell::Real(n.as_f64().ok_or_else(wrong)?),
                (Value::Bool(b), Kind::Bool) => Cell::Bool(b),
                (Value::String(s), Kind::Text) => Cell::Text(s),
                _ => return Err(wrong()),
            })
        })
        .collect::<Result<Cells, Fail>>()?;
    match row.keys().next() {
        Some(extra) => Err(format!("db/{}.ndjson: unknown column {extra}", t.name)),
        None => Ok(cells),
    }
}

// ── Export ───────────────────────────────────────────────────────────────

/// Where an instance keeps what isn't in a database.
#[derive(Clone, Debug)]
pub struct Files {
    pub uploads: PathBuf,
    /// Concert tickets too. They name people and orders, so they are packed
    /// only when asked for.
    pub tickets: bool,
    /// (name under `config/`, contents), already redacted unless secrets were
    /// asked for.
    pub config: Vec<(String, Vec<u8>)>,
}

/// Counts and hashes what passes through.
struct Hashing<W> {
    inner: W,
    hash: Sha256,
    bytes: u64,
}

impl<W> Hashing<W> {
    fn new(inner: W) -> Self {
        Self { inner, hash: Sha256::new(), bytes: 0 }
    }
    fn entry(self, path: String) -> FileEntry {
        FileEntry { path, bytes: self.bytes, sha256: hex::encode(self.hash.finalize()) }
    }
}

impl<W: Write> Write for Hashing<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.hash.update(&buf[..n]);
        self.bytes += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

impl<R: Read> Read for Hashing<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.hash.update(&buf[..n]);
        self.bytes += n as u64;
        Ok(n)
    }
}

/// Every file under the uploads folder, as (relative name, path). Links are
/// left out: Tapedeck never makes one, and following one could pack anything.
/// So are dot-names, where a restore keeps what it replaced.
fn uploads(root: &Path) -> Result<Vec<(String, PathBuf)>, Fail> {
    let mut out = Vec::new();
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && dir == root => return Ok(out),
            Err(e) => return Err(at(&dir)(e)),
        };
        for entry in entries {
            let entry = entry.map_err(at(&dir))?;
            let path = entry.path();
            let kind = entry.file_type().map_err(at(&path))?;
            if entry.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            if kind.is_dir() {
                dirs.push(path);
            } else if kind.is_file() {
                let rel = path.strip_prefix(root).expect("walked from the root");
                let name = rel.to_str().ok_or_else(|| at(&path)("its name is not text"))?;
                out.push((name.replace('\\', "/"), path));
            }
        }
    }
    out.sort();
    Ok(out)
}

/// A folder of our own that goes away again, whatever happens.
struct Scratch(PathBuf);

impl Scratch {
    fn new(path: PathBuf) -> Result<Self, Fail> {
        // `create_dir`, not `_all`: one that is already there isn't ours.
        std::fs::create_dir(&path).map_err(at(&path))?;
        Ok(Self(path))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn private(path: &Path) -> Result<File, Fail> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    o.open(path).map_err(at(path))
}

fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    path.with_file_name(format!(".{name}.{}{suffix}", std::process::id()))
}

pub async fn export(
    place: &Place,
    files: &Files,
    key: &SecretBox,
    output: &Path,
    secrets: bool,
) -> Result<Manifest, Fail> {
    if output.exists() {
        return Err(format!("{} already exists", output.display()));
    }
    let mut source = Source::open(place).await?;
    source.check_shape().await?;
    // A tar entry says its length first, so the tables are written out once
    // before they can be packed.
    let scratch = Scratch::new(sibling(output, ".tables"))?;
    let last_ids: BTreeMap<_, _> = source.last_ids().await?.into_iter().collect();
    let mut manifest = Manifest {
        format: FORMAT,
        tapedeck: env!("CARGO_PKG_VERSION").into(),
        schema: transfer::fingerprint(),
        database: source.backend().name().into(),
        created_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        secrets,
        tables: Vec::new(),
        files: Vec::new(),
    };
    for (name, bytes) in &files.config {
        manifest.files.push(FileEntry {
            path: format!("config/{name}"),
            bytes: bytes.len() as u64,
            sha256: hex::encode(Sha256::digest(bytes)),
        });
    }
    for t in tables() {
        use futures_util::StreamExt;
        let path = scratch.0.join(t.name);
        let mut w = Hashing::new(BufWriter::new(private(&path)?));
        let mut sum = Sum::default();
        let mut rows = source.rows(t);
        while let Some(row) = rows.next().await {
            let row = row?;
            let row = if secrets { Some(row) } else { redact(t, row, key) };
            let Some(row) = row else { continue };
            sum.add(&row);
            serde_json::to_writer(&mut w, &to_json(t, &row)?).map_err(at(&path))?;
            w.write_all(b"\n").map_err(at(&path))?;
        }
        w.flush().map_err(at(&path))?;
        manifest.files.push(w.entry(format!("db/{}.ndjson", t.name)));
        manifest.tables.push(TableEntry {
            name: t.name.into(),
            rows: sum.rows,
            digest: sum.digest(),
            last_id: last_ids.get(t.name).copied(),
        });
    }
    let mut assets = uploads(&files.uploads)?;
    if !files.tickets {
        assets.retain(|(name, _)| !name.starts_with("tickets/"));
    }
    for (name, path) in &assets {
        let mut r = Hashing::new(File::open(path).map_err(at(path))?);
        std::io::copy(&mut r, &mut std::io::sink()).map_err(at(path))?;
        manifest.files.push(r.entry(format!("assets/{name}")));
    }

    // Under another name until it is whole, so a failed export never leaves
    // something that looks like a backup.
    let partial = sibling(output, ".partial");
    let packed = pack(&partial, &manifest, files, &scratch.0, &assets)
        .and_then(|()| std::fs::rename(&partial, output).map_err(at(output)));
    if packed.is_err() {
        let _ = std::fs::remove_file(&partial);
    }
    packed.map(|()| manifest)
}

fn pack(
    partial: &Path,
    manifest: &Manifest,
    files: &Files,
    staged: &Path,
    assets: &[(String, PathBuf)],
) -> Result<(), Fail> {
    let zst = zstd::Encoder::new(BufWriter::new(private(partial)?), 0).map_err(at(partial))?;
    let mut tar = tar::Builder::new(zst);
    let mut add = |name: &str, bytes: u64, from: &mut dyn Read| -> Result<(), Fail> {
        let mut h = tar::Header::new_gnu();
        h.set_size(bytes);
        h.set_mode(0o600);
        h.set_entry_type(tar::EntryType::Regular);
        // Short reads would leave the archive out of step with its headers.
        let mut exact = from.take(bytes);
        tar.append_data(&mut h, name, &mut exact).map_err(at(partial))?;
        if exact.limit() != 0 {
            return Err(format!("{name} got shorter while it was being packed; try again"));
        }
        Ok(())
    };
    let json = serde_json::to_vec_pretty(manifest).map_err(at(partial))?;
    add(MANIFEST, json.len() as u64, &mut json.as_slice())?;
    let assets: BTreeMap<&str, &PathBuf> = assets.iter().map(|(n, p)| (n.as_str(), p)).collect();
    for f in &manifest.files {
        let (folder, name) = f.path.split_once('/').expect("every path has a folder");
        let mut from: Box<dyn Read> = match folder {
            "config" => {
                let (_, bytes) =
                    files.config.iter().find(|(n, _)| n == name).expect("listed from here");
                Box::new(bytes.as_slice())
            }
            "db" => {
                let path = staged.join(name.trim_end_matches(".ndjson"));
                Box::new(File::open(&path).map_err(at(&path))?)
            }
            _ => Box::new(File::open(assets[name]).map_err(at(assets[name]))?),
        };
        let mut from = Hashing::new(&mut from);
        add(&f.path, f.bytes, &mut from)?;
        if hex::encode(from.hash.finalize()) != f.sha256 {
            return Err(format!("{} changed while it was being packed; try again", f.path));
        }
    }
    let zst = tar.into_inner().map_err(at(partial))?;
    let out = zst.finish().map_err(at(partial))?;
    out.into_inner().map_err(|e| at(partial)(e.into_error()))?.sync_all().map_err(at(partial))
}

// ── Reading an archive ───────────────────────────────────────────────────

/// A name that can only land inside the folder it is joined to.
fn is_plain(path: &str) -> bool {
    !path.is_empty()
        && !path.contains(['\\', '\0', ':'])
        && !path.ends_with('/')
        && !path.contains("//")
        && Path::new(path).components().all(|c| matches!(c, Component::Normal(_)))
}

type Entry<'a> = tar::Entry<'a, zstd::Decoder<'static, BufReader<File>>>;

/// Go through the archive's files in order, each checked against the manifest:
/// its name, its kind, its length, and once `each` has read it, its SHA-256.
fn walk<E>(input: &Path, mut each: E) -> Result<Manifest, Fail>
where
    E: FnMut(&Manifest, &FileEntry, &mut Hashing<Entry<'_>>) -> Result<(), Fail>,
{
    let file = File::open(input).map_err(at(input))?;
    let zst = zstd::Decoder::new(file).map_err(at(input))?;
    let mut tar = tar::Archive::new(zst);
    let mut entries = tar.entries().map_err(at(input))?;
    let not_ours = || format!("{} is not a Tapedeck archive", input.display());

    let first = entries.next().ok_or_else(not_ours)?.map_err(|_| not_ours())?;
    if first.path_bytes().as_ref() != MANIFEST.as_bytes() || first.size() > MANIFEST_LIMIT {
        return Err(not_ours());
    }
    let manifest: Manifest = serde_json::from_reader(first).map_err(|_| not_ours())?;
    if manifest.format != FORMAT {
        return Err(format!(
            "{} is in archive format {}, and this Tapedeck reads {FORMAT}. Use Tapedeck {}",
            input.display(),
            manifest.format,
            manifest.tapedeck
        ));
    }
    let mut seen = std::collections::BTreeSet::new();
    for f in &manifest.files {
        let folder = f.path.split('/').next().unwrap_or("");
        if !is_plain(&f.path) || !matches!(folder, "config" | "db" | "assets") {
            return Err(format!("the archive names an unsafe path, {:?}", f.path));
        }
        if !seen.insert(&f.path) {
            return Err(format!("the archive names {:?} twice", f.path));
        }
    }
    for f in &manifest.files {
        let entry = entries
            .next()
            .ok_or_else(|| format!("the archive ends before {}", f.path))?
            .map_err(at(input))?;
        if entry.header().entry_type() != tar::EntryType::Regular
            || entry.path_bytes().as_ref() != f.path.as_bytes()
        {
            return Err(format!(
                "the archive has {:?} where its manifest says {:?}",
                String::from_utf8_lossy(&entry.path_bytes()),
                f.path
            ));
        }
        if entry.size() != f.bytes {
            return Err(format!("{} is not the length the manifest says", f.path));
        }
        let mut entry = Hashing::new(entry);
        each(&manifest, f, &mut entry)?;
        std::io::copy(&mut entry, &mut std::io::sink()).map_err(at(input))?;
        if entry.bytes != f.bytes || hex::encode(entry.hash.finalize()) != f.sha256 {
            return Err(format!("{} is damaged: its checksum doesn't match", f.path));
        }
    }
    if entries.next().is_some() {
        return Err("the archive holds files its manifest doesn't name".into());
    }
    Ok(manifest)
}

/// Check a whole archive without writing anything.
pub fn verify(input: &Path) -> Result<Manifest, Fail> {
    walk(input, |_, _, _| Ok(()))
}

// ── Restore ──────────────────────────────────────────────────────────────

pub struct Restore<'a> {
    pub input: &'a Path,
    pub to: &'a Place,
    pub uploads: &'a Path,
    /// The key of the server being restored onto.
    pub secrets: Arc<SecretBox>,
    pub force_empty: bool,
}

/// Everything that can be refused before anything is written.
pub async fn check(
    input: &Path,
    to: &Place,
    uploads_dir: &Path,
    force: bool,
) -> Result<Manifest, Fail> {
    let manifest = verify(input)?;
    if manifest.schema != transfer::fingerprint() {
        return Err(format!(
            "this archive was made by Tapedeck {}, whose tables differ from this version's ({}). \
             Restore it with {}, then upgrade",
            manifest.tapedeck,
            env!("CARGO_PKG_VERSION"),
            manifest.tapedeck
        ));
    }
    let named: Vec<&str> = manifest.tables.iter().map(|t| t.name.as_str()).collect();
    let known: Vec<&str> = tables().iter().map(|t| t.name).collect();
    if named != known {
        return Err("the archive's list of tables is not this version's".into());
    }
    transfer::check_target(to, force).await?;
    if !force && !uploads(uploads_dir)?.is_empty() {
        return Err(format!(
            "{} already holds uploads. Nothing was changed. Name an empty folder, or pass \
             --force-empty to set them aside",
            uploads_dir.display()
        ));
    }
    Ok(manifest)
}

pub async fn restore(r: &Restore<'_>) -> Result<(Manifest, Vec<Moved>), Fail> {
    let manifest = check(r.input, r.to, r.uploads, r.force_empty).await?;
    std::fs::create_dir_all(r.uploads).map_err(at(r.uploads))?;
    // Inside the uploads folder, which may be a mount of its own: a rename
    // can't cross one.
    let staging = Scratch::new(r.uploads.join(format!(".restoring-{}", std::process::id())))?;
    let rows_dir = staging.0.join("db");
    let assets_dir = staging.0.join("assets");
    for d in [&rows_dir, &assets_dir] {
        std::fs::create_dir(d).map_err(at(d))?;
    }
    let mut old_key = None;
    walk(r.input, |_, f, entry| {
        let (folder, name) = f.path.split_once('/').expect("checked by walk");
        let to = match folder {
            "db" => rows_dir.join(name),
            "assets" => assets_dir.join(name),
            _ => {
                if f.path == KEY_FILE {
                    let mut key = String::new();
                    entry.take(1024).read_to_string(&mut key).map_err(at(r.input))?;
                    old_key = Some(key);
                }
                return Ok(());
            }
        };
        if let Some(dir) = to.parent() {
            std::fs::create_dir_all(dir).map_err(at(dir))?;
        }
        std::io::copy(entry, &mut private(&to)?).map_err(at(&to))?;
        Ok(())
    })?;
    let old_key = old_key
        .map(|k| SecretBox::from_base64(&k).map_err(|e| format!("{KEY_FILE}: {e}")))
        .transpose()?;

    let mut target = Target::open(r.to, r.secrets.clone(), 2000).await?;
    let mut moved = Vec::new();
    for entry in &manifest.tables {
        let t = table(&entry.name).expect("compared by check");
        let path = rows_dir.join(format!("{}.ndjson", t.name));
        let lines = BufReader::new(File::open(&path).map_err(at(&path))?).lines();
        let mut read = Sum::default();
        let rows = lines.map(|line| {
            let mut row = from_json(t, &line.map_err(at(&path))?)?;
            read.add(&row);
            if let Some(old) = &old_key {
                reseal(t, &mut row, old, &r.secrets)?;
            }
            Ok(row)
        });
        let written = target.load(t, futures_util::stream::iter(rows)).await?;
        if read.rows != entry.rows || read.digest() != entry.digest {
            return Err(format!("{} is not what the manifest says it is", t.name));
        }
        transfer::verify_table(&mut target, t, &written).await?;
        moved.push(Moved { table: t.name.into(), rows: written.rows });
    }
    let last: Vec<_> =
        manifest.tables.iter().filter_map(|e| Some((table(&e.name)?.name, e.last_id?))).collect();
    target.finish(&last).await?;

    // Pictures in place before the rows that name them are kept. If either
    // fails, both go back.
    let placed = Placed::put(r.uploads, &assets_dir)?;
    target.commit().await?;
    placed.keep();
    Ok((manifest, moved))
}

/// The uploads folder's contents, swapped in and able to be swapped back.
struct Placed {
    root: PathBuf,
    put: Vec<PathBuf>,
    aside: Vec<(PathBuf, PathBuf)>,
    kept: bool,
}

impl Placed {
    fn put(root: &Path, from: &Path) -> Result<Self, Fail> {
        let mut p =
            Self { root: root.to_path_buf(), put: Vec::new(), aside: Vec::new(), kept: false };
        let list = |dir: &Path| -> Result<Vec<PathBuf>, Fail> {
            let entries = std::fs::read_dir(dir).map_err(at(dir))?;
            entries.map(|e| e.map(|e| e.path()).map_err(at(dir))).collect()
        };
        let hidden =
            |p: &PathBuf| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.'));
        let old: Vec<PathBuf> = list(root)?.into_iter().filter(|p| !hidden(p)).collect();
        if !old.is_empty() {
            let aside = root
                .join(format!(".before-restore-{}", chrono::Utc::now().format("%Y%m%d-%H%M%S")));
            std::fs::create_dir(&aside).map_err(at(&aside))?;
            for path in old {
                let to = aside.join(path.file_name().expect("listed from a folder"));
                std::fs::rename(&path, &to).map_err(at(&path))?;
                p.aside.push((path, to));
            }
        }
        for path in list(from)? {
            let to = root.join(path.file_name().expect("listed from a folder"));
            std::fs::rename(&path, &to).map_err(at(&to))?;
            p.put.push(to);
        }
        Ok(p)
    }

    fn keep(mut self) {
        self.kept = true;
    }
}

impl Drop for Placed {
    fn drop(&mut self) {
        if self.kept {
            return;
        }
        // Back into a folder of the restore's own, which goes with it.
        let undone = self.root.join(format!(".undone-{}", std::process::id()));
        let _ = std::fs::create_dir(&undone);
        for path in &self.put {
            let _ = std::fs::rename(path, undone.join(path.file_name().unwrap_or_default()));
        }
        let _ = std::fs::remove_dir_all(&undone);
        for (path, aside) in &self.aside {
            let _ = std::fs::rename(aside, path);
        }
    }
}

// SQLite files, so this build's only; `pg_live` has the Postgres side.
#[cfg(all(test, not(feature = "postgres")))]
#[path = "archive_tests.rs"]
mod tests;
