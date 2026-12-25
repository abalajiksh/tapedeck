//! Writing `tapedeck.kdl` (#142): saves from Settings, `init-config`, the
//! conversion from `tapedeck.toml` and `.env`, and the redacted dump.
//!
//! A save changes only the settings it was given. The file is read again
//! under the lock rather than taken from memory, so a hand edit made since
//! the start survives, and comments and layout stay as they were: values are
//! replaced inside their nodes, and a new node copies its neighbours' indent.

use std::io::Write as _;
use std::path::Path;
use std::sync::Mutex;

use kdl::{KdlDocument, KdlNode, KdlValue};

use super::fields::{Applies, Field, Kind, ENV_ONLY, FIELDS};
use super::layers::{parse_kdl, writable, Layers, Origin, Sources, Val};

/// One write at a time, whoever asks: two admins saving at once, or a save
/// racing a conversion.
static WRITE_LOCK: Mutex<()> = Mutex::new(());

/// What a save does to one setting.
#[derive(Clone, Debug)]
pub enum Change {
    Set(Val),
    /// Take it out of the file: back to the default, or to `tapedeck.toml`
    /// while that's still read.
    Clear,
}

pub const HEADER: &str = "\
// tapedeck.kdl: this instance's settings. https://docs.tapedeck.cc/reference/configuration/
//
// Tapedeck rewrites values here when an admin saves them in Settings, and keeps
// your comments. An environment variable still wins over anything in this file.
// Settings that belong to one person are kept in the database, not here.
";

/// Apply changes to a document's text and return the new text.
pub fn apply(text: &str, changes: &[(&'static Field, Change)]) -> Result<String, String> {
    let mut doc = if text.trim().is_empty() { parse_kdl(HEADER)? } else { parse_kdl(text)? };
    for (field, change) in changes {
        if field.legacy {
            return Err(format!("{} is not kept in tapedeck.kdl", field.key));
        }
        let segs: Vec<&str> = field.key.split('.').collect();
        match change {
            Change::Set(v) => set_in(&mut doc, &segs, 0, &args_text(field, v)?)?,
            Change::Clear => clear_in(&mut doc, &segs),
        }
    }
    let out = doc.to_string();
    // Never write what can't be read back.
    parse_kdl(&out).map_err(|e| format!("the edited file would not parse ({e})"))?;
    Ok(out)
}

/// A value as KDL arguments: `8080`, `#true`, `"text"`, `"a" "b"`.
fn args_text(field: &Field, v: &Val) -> Result<String, String> {
    let one = |s: &str| -> Result<KdlValue, String> {
        Ok(match field.kind {
            Kind::Int => KdlValue::Integer(
                s.trim()
                    .parse::<i128>()
                    .map_err(|_| format!("{} must be a whole number, not {s:?}", field.key))?,
            ),
            Kind::Bool => KdlValue::Bool(parse_bool(field, s)),
            _ => KdlValue::String(s.to_string()),
        })
    };
    let values: Vec<KdlValue> = match (field.kind, v) {
        (Kind::List, v) => v.list().iter().map(|s| one(s)).collect::<Result<_, _>>()?,
        (_, v) => vec![one(&v.text())?],
    };
    if values.is_empty() {
        return Ok(String::new());
    }
    Ok(values.iter().map(kdl_text).collect::<Vec<_>>().join(" "))
}

/// A value as KDL, strings always quoted. KDL v2 lets a plain word go bare
/// (`level debug`), which reads well until it's `contact ops@example.org`;
/// one rule for every string is easier on whoever edits the file next.
pub fn kdl_text(v: &KdlValue) -> String {
    match v {
        KdlValue::String(s) => quote(s),
        other => other.to_string(),
    }
}

fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push_str(&format!("\\u{{{:x}}}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// A switch as text. `artwork.lookups` defaults on, so only an explicit no
/// turns it off; every other switch is on only for an explicit yes.
pub fn parse_bool(field: &Field, s: &str) -> bool {
    let v = s.trim().to_ascii_lowercase();
    if field.default == "true" {
        !matches!(v.as_str(), "off" | "false" | "0" | "no")
    } else {
        matches!(v.as_str(), "true" | "1" | "yes" | "on")
    }
}

fn indent_for(doc: &KdlDocument, depth: usize) -> String {
    doc.nodes()
        .iter()
        .find_map(|n| {
            let lead = &n.format()?.leading;
            let last = lead.rsplit('\n').next().unwrap_or(lead);
            (last.chars().all(|c| c == ' ' || c == '\t') && !last.is_empty())
                .then(|| last.to_string())
        })
        .unwrap_or_else(|| "    ".repeat(depth))
}

fn snippet_node(text: &str) -> Result<KdlNode, String> {
    let doc = parse_kdl(text)?;
    doc.nodes().first().cloned().ok_or_else(|| "empty snippet".to_string())
}

fn set_in(doc: &mut KdlDocument, segs: &[&str], depth: usize, args: &str) -> Result<(), String> {
    let name = segs[0];
    if segs.len() == 1 {
        let fresh = snippet_node(&format!("{name} {args}"))?;
        if let Some(node) = doc
            .nodes_mut()
            .iter_mut()
            .rev()
            .find(|n| n.name().value() == name && n.children().is_none())
        {
            // Keep a comment that sat after the old value on the same line.
            let trailing =
                node.entries().last().and_then(|e| e.format()).map(|f| f.trailing.clone());
            *node.entries_mut() = fresh.entries().to_vec();
            if let (Some(t), Some(last)) = (trailing, node.entries_mut().last_mut()) {
                if let Some(fmt) = last.format_mut() {
                    fmt.trailing = t;
                }
            }
            return Ok(());
        }
        let indent = if depth == 0 { String::new() } else { indent_for(doc, depth) };
        let node = snippet_node(&format!("{indent}{name} {args}\n"))?;
        push_node(doc, node, depth);
        return Ok(());
    }
    let pos = doc.nodes().iter().rposition(|n| n.name().value() == name && n.entries().is_empty());
    let idx = match pos {
        Some(i) => i,
        None => {
            let indent = if depth == 0 { String::new() } else { indent_for(doc, depth) };
            // A blank line before a new top-level block, after the header or
            // the block before it.
            let lead = if depth == 0 { "\n" } else { "" };
            let node = snippet_node(&format!("{lead}{indent}{name} {{\n{indent}}}\n"))?;
            push_node(doc, node, depth);
            doc.nodes().len() - 1
        }
    };
    let node = &mut doc.nodes_mut()[idx];
    let children = node.ensure_children();
    set_in(children, &segs[1..], depth + 1, args)
}

/// The comment lines of a node's leading text, each ending its line; the
/// indent before the node itself is dropped with the node.
fn keep_comments(leading: &str) -> String {
    let start = if leading.starts_with('\n') { "\n" } else { "" };
    let lines: Vec<&str> = leading.lines().filter(|l| l.trim_start().starts_with("//")).collect();
    if lines.is_empty() {
        return start.to_string();
    }
    format!("{start}{}\n", lines.join("\n"))
}

/// Append a node, keeping whatever whitespace closed the block after it.
fn push_node(doc: &mut KdlDocument, node: KdlNode, depth: usize) {
    if depth > 0 {
        // A block's last line, before `}`, is the document's trailing format;
        // make sure the node before ours ends its line.
        if let Some(prev) = doc.nodes_mut().last_mut() {
            if let Some(fmt) = prev.format_mut() {
                if !fmt.trailing.contains('\n') && !fmt.terminator.contains('\n') {
                    fmt.terminator = "\n".into();
                }
            }
        } else if let Some(fmt) = doc.format_mut() {
            if !fmt.leading.ends_with('\n') {
                fmt.leading.push('\n');
            }
        }
    }
    doc.nodes_mut().push(node);
}

fn clear_in(doc: &mut KdlDocument, segs: &[&str]) {
    if segs.len() == 1 {
        // The comments and blank lines above a removed setting stay: they go
        // to whatever comes next, or to the end of the block.
        while let Some(i) =
            doc.nodes().iter().position(|n| n.name().value() == segs[0] && n.children().is_none())
        {
            let removed = doc.nodes_mut().remove(i);
            let leading = removed.format().map(|f| f.leading.clone()).unwrap_or_default();
            let kept = keep_comments(&leading);
            if kept.is_empty() {
                continue;
            }
            match doc.nodes_mut().get_mut(i).and_then(|n| n.format_mut()) {
                Some(next) => {
                    next.leading = format!("{kept}{}", next.leading.trim_start_matches('\n'))
                }
                None => {
                    if let Some(fmt) = doc.format_mut() {
                        fmt.trailing = format!("{kept}{}", fmt.trailing);
                    }
                }
            }
        }
        return;
    }
    for node in doc.nodes_mut().iter_mut().filter(|n| n.name().value() == segs[0]) {
        if let Some(children) = node.children_mut().as_mut() {
            clear_in(children, &segs[1..]);
        }
    }
}

/// Write a file so that a crash leaves the old one or the new one, never half
/// of either: a sibling `.tmp`, flushed to disk, made `0600`, then renamed
/// over the original, and the directory flushed so the rename sticks.
pub fn write_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    let dir = match path.parent() {
        Some(d) if !d.as_os_str().is_empty() => d.to_path_buf(),
        _ => std::path::PathBuf::from("."),
    };
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("tapedeck.kdl");
    let tmp = dir.join(format!(".{name}.tmp"));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let result = (|| {
        let mut f = opts.open(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        // The mode above only applies to a file it creates; a `.tmp` left by
        // a crash keeps its own, so set it either way.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
        }
        std::fs::rename(&tmp, path)?;
        #[cfg(unix)]
        std::fs::File::open(&dir)?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// Why a save didn't happen.
#[derive(Debug)]
pub enum SaveError {
    /// The file or its folder can't be written, in words.
    ReadOnly(String),
    /// The file on disk doesn't parse, or the change wouldn't.
    Invalid(String),
    Io(String),
}

impl std::fmt::Display for SaveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SaveError::ReadOnly(s) | SaveError::Invalid(s) | SaveError::Io(s) => f.write_str(s),
        }
    }
}

/// Apply changes to the file on disk, under the lock.
pub fn save(path: &Path, changes: &[(&'static Field, Change)]) -> Result<(), SaveError> {
    let _guard = WRITE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    writable(path).map_err(SaveError::ReadOnly)?;
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(SaveError::Io(format!("could not read {}: {e}", path.display()))),
    };
    let out = apply(&text, changes).map_err(SaveError::Invalid)?;
    write_atomic(path, &out)
        .map_err(|e| SaveError::Io(format!("could not write {}: {e}", path.display())))
}

/// Where `init-config` says the credential key is.
pub enum KeyLine<'a> {
    /// A fresh key, written into the file.
    Fresh,
    /// A key file that already exists: point at it.
    File(&'a Path),
    /// `TAPEDECK_SECRET_KEY` is set: say so, and write no key that would take
    /// over if the variable went away.
    Environment,
}

/// A new, commented `tapedeck.kdl`: every setting as a comment with its
/// default, and the credential key. Never a fresh key beside an existing one:
/// that would make every stored credential unreadable.
pub fn template(key: KeyLine) -> Result<String, String> {
    let mut out = String::from(HEADER);
    out.push('\n');
    let key_line = match key {
        KeyLine::File(p) => format!(
            "// The credential key is in this file. Back it up with the database, never inside it.\n\
             secret-key-path {}\n",
            quote(&p.display().to_string())
        ),
        KeyLine::Environment => "// The credential key comes from TAPEDECK_SECRET_KEY in the environment.\n\
             // secret-key \"\"\n"
            .to_string(),
        KeyLine::Fresh => format!(
            "// The key every stored service credential is encrypted with. Keep a copy somewhere\n\
             // safe and never inside the database backup: without it, people reconnect their\n\
             // services. Never change it on a running instance.\n\
             secret-key {}\n",
            quote(&crate::crypto::new_key_b64().map_err(|e| e.to_string())?)
        ),
    };
    out.push_str(&key_line);
    let mut group = "";
    for f in FIELDS.iter().filter(|f| !f.legacy && f.key.contains('.')) {
        let (block, name) = f.key.split_once('.').unwrap_or(("", f.key));
        if block != group {
            if !group.is_empty() {
                out.push_str("}\n");
            }
            out.push_str(&format!("\n{block} {{\n"));
            group = block;
        }
        if !out.ends_with("{\n") {
            out.push('\n');
        }
        let about = if f.help.is_empty() {
            format!("{}.", f.label)
        } else {
            format!("{}. {}", f.label, f.help)
        };
        for line in wrap(&about, 84) {
            out.push_str(&format!("    // {line}\n"));
        }
        let mut when = format!("Environment: {}.", f.env.join(" or "));
        when.push_str(if f.applies == Applies::Restart {
            " Takes effect after a restart."
        } else {
            " Used as soon as it's saved in Settings."
        });
        out.push_str(&format!("    // {when}\n"));
        let example = if f.default.is_empty() {
            match f.kind {
                Kind::List if name == "allowed-groups" => "\"listeners\"".to_string(),
                Kind::List if name == "admin-groups" => "\"tapedeck-admins\"".to_string(),
                Kind::List => "\"192.168.178.0/24\"".to_string(),
                _ => "\"\"".to_string(),
            }
        } else {
            args_text(f, &Val::One(f.default.into()))?
        };
        out.push_str(&format!("    // {name} {example}\n"));
    }
    if !group.is_empty() {
        out.push_str("}\n");
    }
    parse_kdl(&out).map_err(|e| format!("the template does not parse ({e})"))?;
    Ok(out)
}

/// `tapedeck.kdl.example`: the template with the key left out and a note
/// saying so. A test keeps the committed file equal to this.
pub fn example() -> Result<String, String> {
    let fresh = template(KeyLine::Fresh)?;
    let mut out = String::new();
    for line in fresh.lines() {
        if line.starts_with("secret-key ") {
            out.push_str("// secret-key \"…\"   tapedeck init-config writes a fresh one here\n");
            continue;
        }
        out.push_str(line);
        out.push('\n');
        if line.starts_with("// Settings that belong to one person") {
            out.push_str(
                "//\n// An example. `tapedeck init-config` writes a file like this one with a fresh\n\
                 // credential key; copy this one instead and the key file is created at the first start.\n",
            );
        }
    }
    Ok(out)
}

fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines = vec![String::new()];
    for word in text.split_whitespace() {
        let line = lines.last_mut().expect("never empty");
        if !line.is_empty() && line.len() + 1 + word.len() > width {
            lines.push(word.to_string());
        } else {
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(word);
        }
    }
    lines
}

/// Scrub the password out of an address: `postgres://me:<redacted>@db/x`.
pub fn scrub_url(s: &str) -> String {
    let Some(scheme_end) = s.find("://") else { return s.to_string() };
    let rest = &s[scheme_end + 3..];
    let authority_end = rest.find('/').unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let Some(at) = authority.rfind('@') else { return s.to_string() };
    let userinfo = &authority[..at];
    let user = userinfo.split(':').next().unwrap_or("");
    if !userinfo.contains(':') {
        return s.to_string();
    }
    format!("{}://{user}:<redacted>{}", &s[..scheme_end], &rest[at..])
}

/// A value as it may be shown to someone who mustn't see secrets.
pub fn redact(field: &Field, v: &Val) -> Val {
    match field.kind {
        Kind::Secret => {
            if v.text().is_empty() {
                Val::One(String::new())
            } else {
                Val::One("<redacted>".into())
            }
        }
        Kind::SecretUrl | Kind::Url => Val::One(scrub_url(&v.text())),
        _ => v.clone(),
    }
}

/// The settings in force, as KDL with no secret in it, each line saying where
/// its value came from: for pasting into a bug report.
pub fn redacted_dump(layers: &Layers) -> String {
    let mut out = String::from(
        "// tapedeck.kdl as this instance runs it, secrets redacted.\n\
         // Each value says where it came from.\n",
    );
    out.push_str(&format!("// Tapedeck {}\n", env!("CARGO_PKG_VERSION")));
    let mut group = "";
    for f in FIELDS.iter().filter(|f| !f.legacy) {
        let (block, name) = match f.key.split_once('.') {
            Some((b, n)) => (b, n),
            None => ("", f.key),
        };
        if block != group {
            if !group.is_empty() {
                out.push_str("}\n");
            }
            if !block.is_empty() {
                out.push_str(&format!("\n{block} {{\n"));
            }
            group = block;
        }
        let indent = if block.is_empty() { "" } else { "    " };
        let line = match layers.get(f) {
            Some((v, origin)) => {
                let shown = redact(f, &v);
                let args = args_text(f, &shown).unwrap_or_else(|_| quote(&shown.text()));
                let from = match origin {
                    Origin::Environment(var) => format!("from {var} in the environment"),
                    Origin::DotEnv(var) => format!("from {var} in .env (deprecated)"),
                    Origin::Kdl => "from tapedeck.kdl".into(),
                    Origin::Toml => "from tapedeck.toml (deprecated)".into(),
                    Origin::Default => "default".into(),
                };
                format!("{indent}{name} {args} // {from}\n")
            }
            None => {
                let shown = if f.default.is_empty() {
                    "\"\"".to_string()
                } else {
                    args_text(f, &Val::One(f.default.into())).unwrap_or_default()
                };
                format!("{indent}// {name} {shown} (default)\n")
            }
        };
        out.push_str(&line);
    }
    if !group.is_empty() {
        out.push_str("}\n");
    }
    out
}

/// What a conversion did.
#[derive(Debug, Default, serde::Serialize, utoipa::ToSchema)]
pub struct Migration {
    /// Settings written into `tapedeck.kdl`, by key.
    pub written: Vec<String>,
    /// Files renamed to `*.migrated`.
    pub renamed: Vec<String>,
    /// Settings not carried over, and why.
    pub skipped: Vec<Skipped>,
    /// Files left where they were, and why.
    pub kept: Vec<Skipped>,
}

#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
pub struct Skipped {
    pub what: String,
    pub why: String,
}

/// Carry the settings `tapedeck.toml` and `.env` supply into `tapedeck.kdl`,
/// then rename each file to `*.migrated` so nothing is read twice.
///
/// Only what the files supply: a value set in the process environment keeps
/// winning and isn't written. `.env` stays where it is while it sets a
/// variable that can't go into the file (`TAPEDECK_REPLICA` above all:
/// renaming it would turn a replica into an instance that forwards listens).
pub fn migrate(sources: &Sources) -> Result<Migration, String> {
    let layers = Layers::read(sources)?;
    let mut m = Migration::default();
    let mut changes: Vec<(&'static Field, Change)> = Vec::new();
    for f in FIELDS {
        let Some((v, origin)) = layers.get_from_files(f) else { continue };
        if !matches!(origin, Origin::DotEnv(_) | Origin::Toml) {
            continue;
        }
        if f.legacy {
            m.skipped.push(Skipped {
                what: f.key.into(),
                why: "server-wide Plex settings were moved into the database by an earlier \
                      version; Plex is set up per person in Settings → Sources"
                    .into(),
            });
            continue;
        }
        // A variable the process environment sets to something else keeps
        // winning, so the file's value isn't the one in force: leave it.
        if let Origin::DotEnv(var) = origin {
            if !layers.from_dotenv(var) {
                continue;
            }
        }
        if args_text(f, &v).is_err() {
            m.skipped.push(Skipped {
                what: f.key.into(),
                why: format!("{:?} isn't a valid value for it", v.text()),
            });
            continue;
        }
        m.written.push(f.key.into());
        changes.push((f, Change::Set(v)));
    }

    let known_env = |k: &str| FIELDS.iter().any(|f| f.env.contains(&k));
    let blockers: Vec<String> = layers
        .dotenv_in_force()
        .into_iter()
        .filter(|k| !known_env(k))
        .map(str::to_string)
        .collect();

    if !changes.is_empty() {
        save(&sources.kdl_path, &changes).map_err(|e| e.to_string())?;
    }

    if layers.toml_exists {
        let to = with_suffix(&sources.toml_path, ".migrated");
        std::fs::rename(&sources.toml_path, &to).map_err(|e| {
            format!("wrote tapedeck.kdl, but could not rename {}: {e}", sources.toml_path.display())
        })?;
        m.renamed.push(sources.toml_path.display().to_string());
    }
    if let Some(dotenv) = sources.dotenv_path.as_deref().filter(|p| p.is_file()) {
        if blockers.is_empty() {
            let to = with_suffix(dotenv, ".migrated");
            std::fs::rename(dotenv, &to).map_err(|e| {
                format!("wrote tapedeck.kdl, but could not rename {}: {e}", dotenv.display())
            })?;
            m.renamed.push(dotenv.display().to_string());
        } else {
            let env_only: Vec<&String> =
                blockers.iter().filter(|b| ENV_ONLY.contains(&b.as_str())).collect();
            m.kept.push(Skipped {
                what: dotenv.display().to_string(),
                why: format!(
                    "it also sets {}, which can't go into tapedeck.kdl{}. Move {} into the \
                     service's environment (systemd Environment=, compose environment:), then \
                     convert again.",
                    blockers.join(", "),
                    if env_only.is_empty() { "" } else { " (environment only, by design)" },
                    if blockers.len() == 1 { "it" } else { "them" },
                ),
            });
        }
    }
    Ok(m)
}

fn with_suffix(path: &Path, suffix: &str) -> std::path::PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(suffix);
    std::path::PathBuf::from(s)
}
