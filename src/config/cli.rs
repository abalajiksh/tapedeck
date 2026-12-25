//! `tapedeck init-config` and `tapedeck config …` (#142), run before anything
//! else starts. They write to the terminal, which is what they're for.

use std::io::Write;
use std::path::PathBuf;

use super::file::{self, KeyLine};
use super::layers::{Layers, Sources};
use super::Config;
use crate::archive;
use crate::crypto::SecretBox;
use crate::db::transfer::{self, Moved, Place};

const USAGE: &str = "\
tapedeck init-config [--path FILE]   write a commented tapedeck.kdl with a fresh credential key
tapedeck config dump [--redacted]    print the settings in force, secrets redacted
tapedeck config migrate              carry tapedeck.toml and .env into tapedeck.kdl
";

const MIGRATE_DB: &str = "\
tapedeck migrate-db --from URL [--to URL]   copy a whole instance into another database

  --from URL        sqlite:///data/scrobbles.db or postgres://user:pass@host/name; only read
  --to URL          where to; this build's own kind of database (default: DATABASE_URL)
  --batch-size N    rows per statement (default 2000)
  --verify          read everything back and compare it (the default; --no-verify skips it)
  --dry-run         check both ends and count, and write nothing
  --force-empty     delete everything in the target first, if it already holds data

Stop Tapedeck first: a listen that arrives during the copy stays behind.
";

const ARCHIVE: &str = "\
tapedeck archive export --output FILE.tar.zst [--include-secrets] [--include-tickets]
tapedeck archive verify --input FILE.tar.zst
tapedeck archive restore --input FILE.tar.zst [--target-db URL] [--dry-run] [--force-empty]

  An archive holds every table, every uploaded picture and the settings file, and
  restores into SQLite or Postgres.

  --include-secrets  also the credentials of connected services and the key that opens
                     them; without it they have to be entered again after a restore
  --include-tickets  also the pictures and PDFs of your concert tickets, which can hold
                     names and order numbers
  --target-db URL    default: DATABASE_URL
  --dry-run          check the archive and the target, and write nothing
  --force-empty      delete everything in the target first, and set its uploads aside
";

fn sources() -> Sources {
    Sources::discover(std::env::vars().collect())
}

/// `tapedeck init-config`.
pub fn init_config(args: &[String]) -> Result<(), String> {
    let mut sources = sources();
    match args {
        [] => {}
        [flag, path] if flag == "--path" => sources.kdl_path = PathBuf::from(path),
        _ => return Err(format!("unexpected arguments\n\n{USAGE}")),
    }
    let path = &sources.kdl_path;
    if path.exists() {
        return Err(format!("{} already exists; edit it, or move it away first", path.display()));
    }
    let layers = Layers::read(&sources)?;
    let config = Config::from_layers(sources.clone(), &layers);
    let keyfile = PathBuf::from(&config.secret_key_path);
    let key = if config.secret_key.is_some() {
        KeyLine::Environment
    } else if keyfile.exists() {
        KeyLine::File(&keyfile)
    } else {
        KeyLine::Fresh
    };
    let text = file::template(key)?;
    file::write_atomic(path, &text)
        .map_err(|e| format!("could not write {}: {e}", path.display()))?;
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "Wrote {} (readable by this user only).", path.display());
    if !config.deprecations.is_empty() {
        let _ = writeln!(
            out,
            "tapedeck.toml or .env is still in use: run `tapedeck config migrate` to carry them over."
        );
    }
    Ok(())
}

/// `tapedeck config …`.
pub fn config(args: &[String]) -> Result<(), String> {
    let mut out = std::io::stdout().lock();
    match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        // Only ever redacted, flag or not: there is no plain dump to paste by
        // mistake.
        ["dump"] | ["dump", "--redacted"] => {
            let layers = Layers::read(&sources())?;
            let _ = write!(out, "{}", file::redacted_dump(&layers));
            Ok(())
        }
        ["migrate"] => {
            let m = file::migrate(&sources())?;
            if m.written.is_empty() && m.renamed.is_empty() && m.kept.is_empty() {
                let _ = writeln!(
                    out,
                    "Nothing to convert: no tapedeck.toml or .env supplies a setting."
                );
            }
            for k in &m.written {
                let _ = writeln!(out, "  wrote    {k}");
            }
            for s in &m.skipped {
                let _ = writeln!(out, "  skipped  {}: {}", s.what, s.why);
            }
            for f in &m.renamed {
                let _ = writeln!(out, "  renamed  {f} → {f}.migrated");
            }
            for k in &m.kept {
                let _ = writeln!(out, "  kept     {}: {}", k.what, k.why);
            }
            Ok(())
        }
        _ => Err(USAGE.to_string()),
    }
}

// ── Whole-instance commands (#193) ───────────────────────────────────────

/// `--name value` and `--name` out of `args`. A flag given twice, one that
/// isn't known, or a stray word is an error: these commands write databases.
struct Flags<'a> {
    values: std::collections::BTreeMap<&'a str, &'a str>,
    switches: std::collections::BTreeSet<&'a str>,
}

impl<'a> Flags<'a> {
    fn read(
        args: &'a [String],
        values: &[&str],
        switches: &[&str],
        usage: &str,
    ) -> Result<Self, String> {
        let mut out = Flags { values: Default::default(), switches: Default::default() };
        let mut args = args.iter().map(String::as_str);
        while let Some(arg) = args.next() {
            let (name, inline) = match arg.split_once('=') {
                Some((n, v)) => (n, Some(v)),
                None => (arg, None),
            };
            let fresh = if values.contains(&name) {
                let v = inline
                    .or_else(|| args.next())
                    .ok_or_else(|| format!("{name} needs a value\n\n{usage}"))?;
                out.values.insert(name, v).is_none()
            } else if switches.contains(&arg) {
                out.switches.insert(arg)
            } else {
                return Err(format!("unexpected argument {arg:?}\n\n{usage}"));
            };
            if !fresh {
                return Err(format!("{name} is given twice\n\n{usage}"));
            }
        }
        Ok(out)
    }

    fn on(&self, name: &str) -> bool {
        self.switches.contains(name)
    }

    fn need(&self, name: &str, usage: &str) -> Result<&'a str, String> {
        self.values.get(name).copied().ok_or_else(|| format!("{name} is missing\n\n{usage}"))
    }
}

fn key_of(config: &Config) -> Result<std::sync::Arc<SecretBox>, String> {
    let path = std::path::Path::new(&config.secret_key_path);
    SecretBox::load(path, config.secret_key.as_deref())
        .map(std::sync::Arc::new)
        .map_err(|e| format!("the credential key: {e}"))
}

fn report(out: &mut impl Write, moved: &[Moved]) {
    for m in moved.iter().filter(|m| m.rows > 0) {
        let _ = writeln!(out, "  {:<28} {:>10}", m.table, m.rows);
    }
    let rows: u64 = moved.iter().map(|m| m.rows).sum();
    let _ = writeln!(out, "  {:<28} {rows:>10}", format!("{} tables", moved.len()));
}

/// `tapedeck migrate-db`.
pub async fn migrate_db(args: &[String]) -> Result<(), String> {
    let flags = Flags::read(
        args,
        &["--from", "--to", "--batch-size"],
        &["--verify", "--no-verify", "--dry-run", "--force-empty"],
        MIGRATE_DB,
    )?;
    let config = Config::load()?;
    let from = Place::at(flags.need("--from", MIGRATE_DB)?, &config);
    let to = match flags.values.get("--to") {
        Some(url) => Place::at(url, &config),
        None => Place::configured(&config),
    };
    let mut o = transfer::Options {
        verify: !flags.on("--no-verify"),
        dry_run: flags.on("--dry-run"),
        force_empty: flags.on("--force-empty"),
        ..Default::default()
    };
    if let Some(n) = flags.values.get("--batch-size") {
        o.batch = n
            .parse()
            .ok()
            .filter(|n| *n > 0)
            .ok_or_else(|| format!("--batch-size {n:?} is not a whole number above 0"))?;
    }
    let mut out = std::io::stdout();
    let _ = writeln!(out, "{} → {}", from.shown(), to.shown());
    let (moved, stripped) = transfer::migrate(&from, &to, key_of(&config)?, &o).await?;
    report(&mut out, &moved);
    if stripped > 0 {
        let _ = writeln!(
            out,
            "Took NUL characters, which Postgres can't store, out of {stripped} texts."
        );
    }
    let _ = match (o.dry_run, o.verify) {
        (true, _) => writeln!(out, "Dry run: nothing was written."),
        (false, true) => writeln!(out, "Copied, read back and compared: every row matches."),
        (false, false) => writeln!(out, "Copied, not compared (--no-verify)."),
    };
    if !o.dry_run && to.url != config.database.scrobble_db_url {
        let _ = writeln!(
            out,
            "Point DATABASE_URL at the new database and start this build of Tapedeck. Keep the \
             uploads folder and the credential key where they are."
        );
    }
    Ok(())
}

const RECOVER: &str = "\
tapedeck recover-admin USERNAME   give an account a new password and make it an admin

  For when nobody can sign in: the provider is down, or the last admin's password is
  lost. Prints the password once, and signs the account out everywhere. Tapedeck may
  keep running.
";

/// `tapedeck recover-admin`. Whoever can run this can already read the
/// database, so it asks for nothing.
pub async fn recover_admin(args: &[String]) -> Result<(), String> {
    let [name] = args else { return Err(RECOVER.to_string()) };
    if name.starts_with('-') {
        return Err(RECOVER.to_string());
    }
    let config = Config::load()?;
    // Opening makes a database that isn't there, which would answer a wrong
    // directory with "no such account" and leave an empty file behind.
    let url = &config.database.scrobble_db_url;
    if let Some(path) = url.strip_prefix("sqlite:") {
        let path = path.trim_start_matches("//").split('?').next().unwrap_or_default();
        if !std::path::Path::new(path).exists() {
            return Err(format!("there is no database at {path}; run this where Tapedeck runs"));
        }
    }
    let text = |e: sqlx::Error| format!("cannot open the database: {e}");
    let db = crate::db::Database::new(url, key_of(&config)?).await.map_err(text)?;
    let id = db
        .get_user_id_by_username(name)
        .await
        .map_err(text)?
        .ok_or_else(|| format!("there is no account named {name:?}"))?;
    let password = db.recover_admin(id).await?;
    let mut out = std::io::stdout();
    let _ = writeln!(
        out,
        "{name} is an admin and enabled. New password, shown only here:\n\n  {password}\n\n\
         Change it after signing in, under Settings, Account."
    );
    Ok(())
}

/// `tapedeck archive …`.
pub async fn archive(args: &[String]) -> Result<(), String> {
    let (command, rest) = match args.split_first() {
        Some((c, rest)) => (c.as_str(), rest),
        None => return Err(ARCHIVE.to_string()),
    };
    let mut out = std::io::stdout();
    match command {
        "export" => {
            let flags = Flags::read(
                rest,
                &["--output"],
                &["--include-secrets", "--include-tickets"],
                ARCHIVE,
            )?;
            let output = PathBuf::from(flags.need("--output", ARCHIVE)?);
            let secrets = flags.on("--include-secrets");
            let config = Config::load()?;
            let files = archive::Files {
                uploads: PathBuf::from(&config.database.uploads_dir),
                tickets: flags.on("--include-tickets"),
                config: config_files(&config, secrets)?,
            };
            let place = Place::configured(&config);
            let m = archive::export(&place, &files, &*key_of(&config)?, &output, secrets).await?;
            summary(&mut out, &m);
            let _ = writeln!(
                out,
                "Wrote {} (readable by this user only).{}",
                output.display(),
                if secrets { " It holds every credential: keep it somewhere safe." } else { "" }
            );
        }
        "verify" => {
            let flags = Flags::read(rest, &["--input"], &[], ARCHIVE)?;
            let m = archive::verify(std::path::Path::new(flags.need("--input", ARCHIVE)?))?;
            summary(&mut out, &m);
            let _ = writeln!(out, "Every checksum matches.");
        }
        "restore" => {
            let flags = Flags::read(
                rest,
                &["--input", "--target-db"],
                &["--dry-run", "--force-empty"],
                ARCHIVE,
            )?;
            let input = PathBuf::from(flags.need("--input", ARCHIVE)?);
            let config = Config::load()?;
            let to = match flags.values.get("--target-db") {
                Some(url) => Place::at(url, &config),
                None => Place::configured(&config),
            };
            let uploads = PathBuf::from(&config.database.uploads_dir);
            let force_empty = flags.on("--force-empty");
            if flags.on("--dry-run") {
                let m = archive::check(&input, &to, &uploads, force_empty).await?;
                summary(&mut out, &m);
                let _ = writeln!(out, "Dry run: it would restore, and nothing was written.");
                return Ok(());
            }
            let (m, moved) = archive::restore(&archive::Restore {
                input: &input,
                to: &to,
                uploads: &uploads,
                secrets: key_of(&config)?,
                force_empty,
            })
            .await?;
            report(&mut out, &moved);
            let _ = writeln!(out, "Restored into {}.", to.shown());
            if !m.secrets {
                let _ = writeln!(
                    out,
                    "The archive holds no credentials: media servers are switched off until theirs \
                     are entered again, and scrobble connections have to be made again."
                );
            }
            let _ = writeln!(
                out,
                "The old server's settings file is in the archive under config/; it was not applied."
            );
        }
        _ => return Err(ARCHIVE.to_string()),
    }
    Ok(())
}

fn summary(out: &mut impl Write, m: &archive::Manifest) {
    let rows: u64 = m.tables.iter().map(|t| t.rows).sum();
    let pictures = m.files.iter().filter(|f| f.path.starts_with("assets/")).count();
    let _ = writeln!(
        out,
        "Tapedeck {} on {}, {}: {rows} rows in {} tables, {pictures} uploaded files, {}.",
        m.tapedeck,
        m.database,
        m.created_at,
        m.tables.len(),
        if m.secrets { "with credentials" } else { "without credentials" },
    );
}

/// The settings an archive carries: the redacted dump, or with secrets the file
/// itself and the key.
fn config_files(config: &Config, secrets: bool) -> Result<Vec<(String, Vec<u8>)>, String> {
    let sources = sources();
    if !secrets {
        let dump = file::redacted_dump(&Layers::read(&sources)?);
        return Ok(vec![("tapedeck.kdl.redacted".into(), dump.into_bytes())]);
    }
    let read = |path: &std::path::Path| {
        std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))
    };
    let mut out = Vec::new();
    if sources.kdl_path.is_file() {
        out.push(("tapedeck.kdl".into(), read(&sources.kdl_path)?));
    }
    let key = match &config.secret_key {
        Some(k) => k.clone().into_bytes(),
        // `key_of` runs first and makes the file if there was none.
        None => {
            key_of(config)?;
            read(std::path::Path::new(&config.secret_key_path))?
        }
    };
    out.push(("tapedeck.key".into(), key));
    Ok(out)
}
