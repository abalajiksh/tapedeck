//! `tapedeck init-config` and `tapedeck config …` (#142), run before anything
//! else starts. They write to the terminal, which is what they're for.

use std::io::Write;
use std::path::PathBuf;

use super::file::{self, KeyLine};
use super::layers::{Layers, Sources};
use super::Config;

const USAGE: &str = "\
tapedeck init-config [--path FILE]   write a commented tapedeck.kdl with a fresh credential key
tapedeck config dump [--redacted]    print the settings in force, secrets redacted
tapedeck config migrate              carry tapedeck.toml and .env into tapedeck.kdl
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
