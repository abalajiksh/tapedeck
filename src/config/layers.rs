//! Where each setting's value comes from (#142): the process environment, the
//! deprecated `.env` file, `tapedeck.kdl`, the deprecated `tapedeck.toml`, or
//! the default, in that order. Kept as separate layers rather than merged on
//! read, so Settings can say which one a value came from.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use kdl::{KdlDocument, KdlNode, KdlValue};

use super::fields::{Field, Kind, FIELDS};

/// A setting's value as text, before it's parsed into its type: env, KDL and
/// TOML all reduce to this, so one parser serves all three.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Val {
    One(String),
    Many(Vec<String>),
}

impl Val {
    pub fn text(&self) -> String {
        match self {
            Val::One(s) => s.clone(),
            Val::Many(v) => v.join(","),
        }
    }
    pub fn list(&self) -> Vec<String> {
        match self {
            Val::One(s) => split_list(s),
            Val::Many(v) => {
                v.iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()
            }
        }
    }
}

/// Where a value came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Origin {
    /// The process environment, naming the variable.
    Environment(&'static str),
    /// The deprecated `.env` file, naming the variable.
    DotEnv(&'static str),
    Kdl,
    /// The deprecated `tapedeck.toml`.
    Toml,
    Default,
}

impl Origin {
    pub fn as_str(&self) -> &'static str {
        match self {
            Origin::Environment(_) => "environment",
            Origin::DotEnv(_) => "dotenv",
            Origin::Kdl => "file",
            Origin::Toml => "toml",
            Origin::Default => "default",
        }
    }
    pub fn variable(&self) -> Option<&'static str> {
        match self {
            Origin::Environment(v) | Origin::DotEnv(v) => Some(v),
            _ => None,
        }
    }
}

/// The files and the environment as the process found them at start.
///
/// The environment is the one from **before** `.env` was loaded into it, so a
/// value from `.env` can still be told apart from one the service manager
/// set. Neither can change while the process runs; the files can, and are
/// read again whenever Settings asks.
#[derive(Clone, Debug, Default)]
pub struct Sources {
    pub kdl_path: PathBuf,
    pub toml_path: PathBuf,
    /// The `.env` file found at start, if there was one.
    pub dotenv_path: Option<PathBuf>,
    pub env: HashMap<String, String>,
}

impl Sources {
    /// Where the files are, from `TAPEDECK_CONFIG` (a `.toml` name points at
    /// the old file, anything else at the KDL one) and the working directory.
    pub fn discover(env: HashMap<String, String>) -> Self {
        let named = env.get("TAPEDECK_CONFIG").map(PathBuf::from);
        let (kdl_path, toml_path) = match named {
            Some(p) if p.extension().is_some_and(|e| e == "toml") => {
                (PathBuf::from("tapedeck.kdl"), p)
            }
            Some(p) => (p, PathBuf::from("tapedeck.toml")),
            None => (PathBuf::from("tapedeck.kdl"), PathBuf::from("tapedeck.toml")),
        };
        let dotenv_path = find_dotenv();
        Self { kdl_path, toml_path, dotenv_path, env }
    }
}

/// The `.env` the `dotenv` crate would load: the first one found walking up
/// from the working directory.
fn find_dotenv() -> Option<PathBuf> {
    let mut dir = std::env::current_dir().ok()?;
    loop {
        let candidate = dir.join(".env");
        if candidate.is_file() {
            return Some(candidate);
        }
        if !dir.pop() {
            return None;
        }
    }
}

#[derive(Debug, Default)]
pub struct Layers {
    pub env: HashMap<String, String>,
    pub dotenv: HashMap<String, String>,
    pub kdl: BTreeMap<String, Val>,
    pub toml: BTreeMap<String, Val>,
    /// `tapedeck.kdl` exists.
    pub kdl_exists: bool,
    /// `tapedeck.toml` exists.
    pub toml_exists: bool,
    /// Things worth a WARN: unknown settings in `tapedeck.kdl`, a `replica`
    /// node, a TOML file that doesn't parse.
    pub notices: Vec<String>,
}

impl Layers {
    /// Read every layer. A `tapedeck.kdl` that doesn't parse is an error, and
    /// Tapedeck doesn't start on it: carrying on with defaults could mean a
    /// fresh, empty database somewhere else. A broken `tapedeck.toml` keeps
    /// its old behaviour, a warning and its defaults.
    pub fn read(sources: &Sources) -> Result<Self, String> {
        let mut layers = Layers { env: sources.env.clone(), ..Default::default() };
        if let Some(path) = sources.dotenv_path.as_deref().filter(|p| p.is_file()) {
            // Deprecated in dotenv 0.15 in favour of loading into the
            // environment, which is exactly what this mustn't do: it reads the
            // file to say which values came from it.
            #[allow(deprecated)]
            let parsed = dotenv::from_path_iter(path);
            if let Ok(iter) = parsed {
                layers.dotenv = iter.filter_map(Result::ok).collect();
            }
        }
        match std::fs::read_to_string(&sources.kdl_path) {
            Ok(text) => {
                layers.kdl_exists = true;
                let doc = parse_kdl(&text)
                    .map_err(|e| format!("{} does not parse: {e}", sources.kdl_path.display()))?;
                let (values, notices) = flatten_kdl(&doc);
                layers.kdl = values;
                layers.notices.extend(
                    notices.into_iter().map(|n| format!("{}: {n}", sources.kdl_path.display())),
                );
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("could not read {}: {e}", sources.kdl_path.display())),
        }
        if let Ok(text) = std::fs::read_to_string(&sources.toml_path) {
            layers.toml_exists = true;
            match text.parse::<toml::Table>() {
                Ok(table) => flatten_toml("", &table, &mut layers.toml),
                Err(e) => layers.notices.push(format!(
                    "{} does not parse ({e}); its settings are ignored",
                    sources.toml_path.display()
                )),
            }
        }
        Ok(layers)
    }

    /// Every layer, with a `tapedeck.kdl` that doesn't parse left out and its
    /// error returned beside: for screens that must still show something.
    pub fn read_lenient(sources: &Sources) -> (Self, Option<String>) {
        match Self::read(sources) {
            Ok(l) => (l, None),
            Err(e) => {
                let without = Sources {
                    kdl_path: sources.kdl_path.with_file_name(".tapedeck.kdl.unreadable"),
                    ..sources.clone()
                };
                let mut l = Self::read(&without).unwrap_or_default();
                l.kdl_exists = sources.kdl_path.exists();
                (l, Some(e))
            }
        }
    }

    /// This field's value and where it came from, or `None` for its default.
    pub fn get(&self, f: &Field) -> Option<(Val, Origin)> {
        for &var in f.env {
            if self.from_dotenv(var) {
                return Some((env_val(f.kind, &self.dotenv[var]), Origin::DotEnv(var)));
            }
            if let Some(v) = self.env.get(var) {
                return Some((env_val(f.kind, v), Origin::Environment(var)));
            }
        }
        if !f.legacy {
            if let Some(v) = self.kdl.get(f.key) {
                return Some((v.clone(), Origin::Kdl));
            }
        }
        f.toml.and_then(|t| self.toml.get(t)).map(|v| (v.clone(), Origin::Toml))
    }

    /// Only what the files say, ignoring the process environment: what the
    /// conversion carries into `tapedeck.kdl`, and what would be in force if
    /// the variable went away.
    pub fn get_from_files(&self, f: &Field) -> Option<(Val, Origin)> {
        let without_env = Layers {
            env: HashMap::new(),
            dotenv: self.dotenv.clone(),
            kdl: self.kdl.clone(),
            toml: self.toml.clone(),
            ..Default::default()
        };
        without_env.get(f)
    }

    /// The value of this variable comes from `.env`: the file sets it, and
    /// the process environment either doesn't or has exactly the file's
    /// value. The second is the service manager loading the same file
    /// (`EnvironmentFile=` in Tapedeck's own systemd units), and renaming the
    /// file takes it away just the same.
    pub fn from_dotenv(&self, var: &str) -> bool {
        self.dotenv.get(var).is_some_and(|d| self.env.get(var).is_none_or(|e| e == d))
    }

    /// The `.env` variables in force: the ones renaming the file would lose.
    pub fn dotenv_in_force(&self) -> Vec<&str> {
        let mut keys: Vec<&str> =
            self.dotenv.keys().filter(|k| self.from_dotenv(k)).map(String::as_str).collect();
        keys.sort_unstable();
        keys
    }

    /// The `tapedeck.toml` settings this version knows, by field key.
    pub fn toml_fields(&self) -> Vec<&'static Field> {
        FIELDS.iter().filter(|f| f.toml.is_some_and(|t| self.toml.contains_key(t))).collect()
    }
}

fn env_val(kind: Kind, raw: &str) -> Val {
    if kind == Kind::List {
        Val::Many(split_list(raw))
    } else {
        Val::One(raw.to_string())
    }
}

fn split_list(raw: &str) -> Vec<String> {
    raw.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()
}

/// Parse a `tapedeck.kdl`, with any error said by line and column.
pub fn parse_kdl(text: &str) -> Result<KdlDocument, String> {
    KdlDocument::parse_v2(text).map_err(|e| {
        let parts: Vec<String> = e
            .diagnostics
            .iter()
            .map(|d| {
                let (line, col) = line_col(text, d.span.offset());
                let what = d
                    .message
                    .clone()
                    .or_else(|| d.label.clone())
                    .unwrap_or_else(|| "not valid KDL".into());
                match &d.help {
                    Some(help) => format!("line {line}, column {col}: {what} ({help})"),
                    None => format!("line {line}, column {col}: {what}"),
                }
            })
            .collect();
        if parts.is_empty() {
            e.to_string()
        } else {
            parts.join("; ")
        }
    })
}

fn line_col(text: &str, offset: usize) -> (usize, usize) {
    let before = &text[..offset.min(text.len())];
    let line = before.matches('\n').count() + 1;
    let col = before.rsplit('\n').next().map(|l| l.chars().count()).unwrap_or(0) + 1;
    (line, col)
}

/// Every leaf of the document as `block.name → value`, and what's wrong with
/// it: names this version doesn't know (a typo, usually), and `replica`.
pub fn flatten_kdl(doc: &KdlDocument) -> (BTreeMap<String, Val>, Vec<String>) {
    let mut out = BTreeMap::new();
    let mut notices = Vec::new();
    walk("", doc, &mut out, &mut notices);
    (out, notices)
}

fn walk(
    prefix: &str,
    doc: &KdlDocument,
    out: &mut BTreeMap<String, Val>,
    notices: &mut Vec<String>,
) {
    for node in doc.nodes() {
        let name = node.name().value();
        let key = if prefix.is_empty() { name.to_string() } else { format!("{prefix}.{name}") };
        if name.eq_ignore_ascii_case("replica") {
            notices.push(format!(
                "`{key}` is ignored: replica mode is set by TAPEDECK_REPLICA in the environment \
                 only, so a copied file can never switch it off"
            ));
            continue;
        }
        if let Some(children) = node.children() {
            walk(&key, children, out, notices);
            continue;
        }
        match FIELDS.iter().find(|f| f.key == key && !f.legacy) {
            None => notices.push(format!("unknown setting `{key}`, ignored")),
            Some(f) => {
                if let Some(v) = node_val(node, f.kind) {
                    out.insert(key, v);
                }
            }
        }
    }
}

/// A leaf's arguments as a value; `None` for none, or `#null`.
fn node_val(node: &KdlNode, kind: Kind) -> Option<Val> {
    let args: Vec<String> = node
        .entries()
        .iter()
        .filter(|e| e.name().is_none())
        .filter_map(|e| value_text(e.value()))
        .collect();
    match (kind, args.len()) {
        (_, 0) => None,
        (Kind::List, _) => Some(Val::Many(args)),
        (_, _) => Some(Val::One(args[0].clone())),
    }
}

fn value_text(v: &KdlValue) -> Option<String> {
    match v {
        KdlValue::String(s) => Some(s.clone()),
        KdlValue::Integer(i) => Some(i.to_string()),
        KdlValue::Float(x) => Some(x.to_string()),
        KdlValue::Bool(b) => Some(b.to_string()),
        KdlValue::Null => None,
    }
}

fn flatten_toml(prefix: &str, table: &toml::Table, out: &mut BTreeMap<String, Val>) {
    for (k, v) in table {
        let key = if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") };
        match v {
            toml::Value::Table(t) => flatten_toml(&key, t, out),
            toml::Value::Array(items) => {
                out.insert(key, Val::Many(items.iter().filter_map(toml_text).collect()));
            }
            other => {
                if let Some(s) = toml_text(other) {
                    out.insert(key, Val::One(s));
                }
            }
        }
    }
}

fn toml_text(v: &toml::Value) -> Option<String> {
    match v {
        toml::Value::String(s) => Some(s.clone()),
        toml::Value::Integer(i) => Some(i.to_string()),
        toml::Value::Float(x) => Some(x.to_string()),
        toml::Value::Boolean(b) => Some(b.to_string()),
        toml::Value::Datetime(d) => Some(d.to_string()),
        _ => None,
    }
}

/// Is this path's directory writable for a save, and if not, why not, in
/// words for the Settings screen. Checked when asked rather than once at
/// start, so a remount is noticed.
pub fn writable(path: &Path) -> Result<(), String> {
    let dir = match path.parent() {
        Some(d) if !d.as_os_str().is_empty() => d.to_path_buf(),
        _ => PathBuf::from("."),
    };
    let explain = |e: std::io::Error, what: &str| -> String {
        match e.kind() {
            std::io::ErrorKind::ReadOnlyFilesystem => format!(
                "{} is on a read-only file system (a `:ro` container mount, or a system that \
                 manages its configuration itself). Edit it where it's managed.",
                path.display()
            ),
            std::io::ErrorKind::PermissionDenied => format!(
                "Tapedeck isn't allowed to write {what}. Give the user it runs as write access, \
                 or edit the file by hand."
            ),
            _ => format!("{what} can't be written: {e}"),
        }
    };
    if path.exists() {
        std::fs::OpenOptions::new()
            .append(true)
            .open(path)
            .map_err(|e| explain(e, &path.display().to_string()))?;
    }
    let probe = dir.join(format!(
        ".{}.{}.probe",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("tapedeck.kdl"),
        std::process::id()
    ));
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
        .map_err(|e| explain(e, &format!("the folder {}", dir.display())))?;
    let _ = std::fs::remove_file(&probe);
    Ok(())
}
