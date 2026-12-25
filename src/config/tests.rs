//! The settings file (#142): precedence, saves that keep comments, `0600`,
//! redaction, replica safety and the conversion.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use super::fields::{field, Kind, FIELDS};
use super::file::{self, Change, KeyLine};
use super::layers::{parse_kdl, Layers, Origin, Sources, Val};
use super::Config;

/// A directory of its own under the system temp dir, removed on drop.
struct Dir(PathBuf);
impl Dir {
    fn new(name: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir()
            .join(format!("tapedeck-config-{name}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        Dir(dir)
    }
    fn sources(&self, env: &[(&str, &str)]) -> Sources {
        Sources {
            kdl_path: self.0.join("tapedeck.kdl"),
            toml_path: self.0.join("tapedeck.toml"),
            dotenv_path: Some(self.0.join(".env")),
            env: env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
        }
    }
    fn write(&self, name: &str, text: &str) {
        std::fs::write(self.0.join(name), text).expect("write");
    }
    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.0.join(name)).expect("read")
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn set(key: &str, v: &str) -> (&'static super::fields::Field, Change) {
    (field(key).expect(key), Change::Set(Val::One(v.into())))
}

#[cfg(unix)]
fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).expect("metadata").permissions().mode() & 0o777
}

/// Only an explicit off switches artwork lookups off; `on`, a typo or
/// nothing leaves them to the admin's toggle (#106).
#[test]
fn artwork_lookups_are_off_only_when_said_so() {
    let with = |v: Option<&'static str>| {
        let mut layers = Layers::default();
        if let Some(v) = v {
            layers.env.insert("TAPEDECK_ARTWORK_LOOKUPS".into(), v.into());
        }
        Config::from_layers(Sources::default(), &layers).artwork_lookups
    };
    assert!(with(None));
    for off in ["off", "OFF", " false ", "0", "no"] {
        assert!(!with(Some(off)), "{off}");
    }
    for on in ["on", "true", "1", "yes", "anything"] {
        assert!(with(Some(on)), "{on}");
    }
}

/// Nothing set gives what the TOML defaults always gave.
#[test]
fn the_defaults_are_the_old_defaults() {
    let c = Config::from_layers(Sources::default(), &Layers::default());
    assert_eq!(c.server.port, 8080);
    assert_eq!(c.server.host, "0.0.0.0");
    assert!(!c.server.trust_proxy);
    assert_eq!(c.server.trusted_proxy_hops, 1);
    assert_eq!(c.database.scrobble_db_url, "sqlite:scrobbles.db?mode=rwc");
    assert_eq!(c.database.everynoise_path, "sqlite:everynoise.db?mode=rwc");
    assert_eq!(c.secret_key_path, "./tapedeck.key");
    assert_eq!(c.logging.level, "info");
    assert!(c.logging.file_enabled && c.logging.console_enabled);
    assert_eq!(c.musicbrainz.rate_limit_per_second, 1);
    assert_eq!(c.listenbrainz_url, crate::sinks::LISTENBRAINZ_DEFAULT_URL);
    assert_eq!(c.plex.url, "http://localhost:32400");
    assert!(!c.lastfm.custom);
    assert!(c.secret_key.is_none());
    assert!(c.musicbrainz.user_agent.contains(env!("CARGO_PKG_VERSION")));
}

/// Environment over `.env` over `tapedeck.kdl` over `tapedeck.toml` over the
/// default, each reported as where the value came from.
#[test]
fn precedence_runs_env_dotenv_kdl_toml_default() {
    let d = Dir::new("precedence");
    d.write("tapedeck.toml", "[server]\nport = 1111\nhost = \"toml-host\"\n[logging]\nlevel = \"warn\"\ndir = \"toml-logs\"\n");
    d.write(
        "tapedeck.kdl",
        "server {\n    port 2222\n    host \"kdl-host\"\n}\nlogging {\n    level \"debug\"\n}\n",
    );
    d.write(".env", "PORT=3333\n");
    let sources = d.sources(&[("HOST", "env-host")]);
    let layers = Layers::read(&sources).expect("read");
    let origin = |k: &str| layers.get(field(k).unwrap()).map(|(_, o)| o);
    assert_eq!(origin("server.host"), Some(Origin::Environment("HOST")));
    assert_eq!(origin("server.port"), Some(Origin::DotEnv("PORT")));
    assert_eq!(origin("logging.level"), Some(Origin::Kdl));
    assert_eq!(origin("logging.dir"), Some(Origin::Toml));
    assert_eq!(origin("logging.console"), None);
    let c = Config::from_layers(sources.clone(), &layers);
    assert_eq!((c.server.host.as_str(), c.server.port), ("env-host", 3333));
    assert_eq!((c.logging.level.as_str(), c.logging.dir.as_str()), ("debug", "toml-logs"));
    let deps: Vec<&str> = c.deprecations.iter().map(|d| d.kind).collect();
    assert_eq!(deps, ["toml", "dotenv"]);
}

/// The server-wide Plex settings come from the old places only: a
/// `tapedeck.kdl` can't bring them back.
#[test]
fn legacy_plex_is_never_read_from_the_kdl_file() {
    let d = Dir::new("plex");
    d.write("tapedeck.kdl", "plex {\n    url \"http://kdl:32400\"\n}\n");
    d.write("tapedeck.toml", "[sources.plex]\nurl = \"http://toml:32400\"\n");
    let sources = d.sources(&[]);
    let layers = Layers::read(&sources).expect("read");
    assert_eq!(Config::from_layers(sources, &layers).plex.url, "http://toml:32400");
    assert!(layers.notices.iter().any(|n| n.contains("unknown setting `plex.url`")));
}

/// Copying a production `tapedeck.kdl` onto a replica must never make it
/// forward: replica mode isn't a setting the file can hold, and saying so is a
/// warning, not a value.
#[test]
fn a_replica_node_in_the_file_is_ignored_and_said() {
    let doc = parse_kdl("replica #false\nserver {\n    replica #false\n    port 1\n}\n").unwrap();
    let (values, notices) = super::layers::flatten_kdl(&doc);
    assert!(values.keys().all(|k| !k.contains("replica")));
    assert_eq!(notices.iter().filter(|n| n.contains("TAPEDECK_REPLICA")).count(), 2);
    assert!(FIELDS.iter().all(|f| !f.env.contains(&"TAPEDECK_REPLICA")));
    assert!(super::fields::ENV_ONLY.contains(&"TAPEDECK_REPLICA"));
}

/// Unknown names are warned about (typos, mostly), not fatal; a file that
/// doesn't parse is fatal, with a line and column.
#[test]
fn a_broken_file_is_said_by_line_and_column() {
    let err = parse_kdl("server {\n    port 8080\n    host \"x\n}\n").unwrap_err();
    assert!(err.contains("line "), "{err}");
    let d = Dir::new("broken");
    d.write("tapedeck.kdl", "server {\n");
    assert!(Layers::read(&d.sources(&[])).is_err());
}

/// A save replaces values inside their nodes and leaves every comment, blank
/// line and indent as it was; a new setting copies its neighbours' indent.
#[test]
fn a_save_keeps_comments_and_layout() {
    let before = "\
// My instance. Hands off the comments.
server {
\t// behind nginx
\tport 8080 // the usual
\thost \"0.0.0.0\"
}

/- lastfm {
    api-key \"old\"
}
";
    let out = file::apply(
        before,
        &[
            set("server.port", "9090"),
            set("server.public-url", "https://td.example.com"),
            set("logging.level", "debug"),
        ],
    )
    .expect("apply");
    assert!(out.contains("// My instance. Hands off the comments."), "{out}");
    assert!(out.contains("\t// behind nginx\n\tport 9090 // the usual\n"), "{out}");
    assert!(
        out.contains("\thost \"0.0.0.0\"\n\tpublic-url \"https://td.example.com\"\n}"),
        "{out}"
    );
    assert!(out.contains("/- lastfm {\n    api-key \"old\"\n}"), "{out}");
    assert!(
        out.contains("logging {\n    level debug\n}")
            || out.contains("logging {\n    level \"debug\"\n}"),
        "{out}"
    );
    let doc = parse_kdl(&out).expect("parses");
    let (values, _) = super::layers::flatten_kdl(&doc);
    assert_eq!(values.get("server.port"), Some(&Val::One("9090".into())));

    // Taking one out leaves the rest alone.
    let cleared = file::apply(&out, &[(field("server.port").unwrap(), Change::Clear)]).unwrap();
    assert!(!cleared.contains("port 9090"), "{cleared}");
    assert!(cleared.contains("\t// behind nginx\n"), "{cleared}");
}

/// Types survive: a number is a number, a switch is `#true`, a list is
/// several arguments.
#[test]
fn values_are_written_as_their_kind() {
    let out = file::apply(
        "",
        &[
            set("server.port", "8443"),
            set("server.trust-proxy", "true"),
            (
                field("sources.networks").unwrap(),
                Change::Set(Val::Many(vec!["192.168.178.0/24".into(), "10.0.0.0/8".into()])),
            ),
        ],
    )
    .unwrap();
    assert!(out.starts_with(file::HEADER), "{out}");
    assert!(out.contains("port 8443"), "{out}");
    assert!(out.contains("trust-proxy #true"), "{out}");
    assert!(out.contains("networks \"192.168.178.0/24\" \"10.0.0.0/8\""), "{out}");
    assert!(file::apply("", &[set("server.port", "eighty")]).is_err());
}

/// Every save and `init-config` leave the file readable by its owner only.
#[cfg(unix)]
#[test]
fn saved_and_generated_files_are_0600() {
    let d = Dir::new("perms");
    let path = d.0.join("tapedeck.kdl");
    std::fs::write(&path, "server {\n    port 1\n}\n").unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    }
    file::save(&path, &[set("server.port", "2")]).expect("save");
    assert_eq!(mode(&path), 0o600);
    assert!(d.read("tapedeck.kdl").contains("port 2"));
    assert!(!d.0.join(".tapedeck.kdl.tmp").exists());

    let fresh = d.0.join("fresh.kdl");
    file::write_atomic(&fresh, &file::template(KeyLine::Fresh).unwrap()).unwrap();
    assert_eq!(mode(&fresh), 0o600);
}

/// `init-config` writes a file that parses, with a real key or a pointer to
/// the existing key file, never both.
#[test]
fn the_template_parses_and_carries_one_key() {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let fresh = file::template(KeyLine::Fresh).unwrap();
    let doc = parse_kdl(&fresh).unwrap();
    let (values, notices) = super::layers::flatten_kdl(&doc);
    assert!(notices.is_empty(), "{notices:?}");
    let key = values.get("secret-key").expect("a key").text();
    assert_eq!(STANDARD.decode(key).unwrap().len(), 32);
    assert!(!values.contains_key("secret-key-path"));
    // Everything else is a comment, so the defaults stay defaults.
    assert_eq!(values.len(), 1, "{values:?}");

    let pointed = file::template(KeyLine::File(Path::new("/srv/td/tapedeck.key"))).unwrap();
    let (values, _) = super::layers::flatten_kdl(&parse_kdl(&pointed).unwrap());
    assert!(!values.contains_key("secret-key"));
    assert_eq!(values.get("secret-key-path"), Some(&Val::One("/srv/td/tapedeck.key".into())));

    let env = file::template(KeyLine::Environment).unwrap();
    assert!(super::layers::flatten_kdl(&parse_kdl(&env).unwrap()).0.is_empty());
}

/// A setting whose name says secret can't be added without being redacted:
/// anything called key, token, secret or password is a secret, and anything
/// called url is scrubbed or secret.
#[test]
fn no_secret_like_setting_escapes_redaction() {
    // Named like a secret, and not one, for a stated reason.
    const NOT_SECRET: &[(&str, &str)] = &[
        ("secret-key-path", "a file path, not the key"),
        ("auth.disable-password-login", "a switch"),
    ];
    for f in FIELDS {
        let name = f.key.rsplit('.').next().unwrap_or(f.key).to_ascii_lowercase();
        if NOT_SECRET.iter().any(|(k, _)| *k == f.key) {
            continue;
        }
        if ["key", "token", "secret", "password"].iter().any(|w| name.contains(w)) {
            assert!(f.kind.is_secret(), "{} looks like a secret but is {:?}", f.key, f.kind);
        }
        if name.contains("url") {
            assert!(
                matches!(f.kind, Kind::Url | Kind::SecretUrl | Kind::Secret),
                "{} is an address but is {:?}",
                f.key,
                f.kind
            );
        }
    }
}

/// The dump never carries a secret, keeps empty ones empty, and keeps the
/// rest of an address whose password it hides.
#[test]
fn the_redacted_dump_hides_secrets() {
    let mut layers = Layers::default();
    layers.env.insert("LASTFM_API_KEY".into(), "abcdef0123456789".into());
    layers.env.insert("LASTFM_API_SECRET".into(), "fedcba9876543210".into());
    layers.env.insert(
        "TAPEDECK_SECRET_KEY".into(),
        "c2VjcmV0c2VjcmV0c2VjcmV0c2VjcmV0c2VjcmV0MTI=".into(),
    );
    layers
        .env
        .insert("MUSICBRAINZ_POSTGRES_URL".into(), "postgres://mb:hunter2@db/musicbrainz".into());
    layers.env.insert("DATABASE_URL".into(), "postgres://td:pa:ss@pg:5432/td".into());
    let dump = file::redacted_dump(&layers);
    for secret in ["abcdef0123456789", "fedcba9876543210", "c2VjcmV0", "hunter2", "pa:ss"] {
        assert!(!dump.contains(secret), "{secret} leaked:\n{dump}");
    }
    assert!(
        dump.contains("api-key \"<redacted>\" // from LASTFM_API_KEY in the environment"),
        "{dump}"
    );
    assert!(dump.contains("postgres://mb:<redacted>@db/musicbrainz"), "{dump}");
    assert!(dump.contains("postgres://td:<redacted>@pg:5432/td"), "{dump}");
    assert!(dump.contains("// audiodb-key \"\" (default)"), "{dump}");
    parse_kdl(&dump).expect("the dump is itself valid KDL");
    assert_eq!(file::scrub_url("https://musicbrainz.org/ws/2"), "https://musicbrainz.org/ws/2");
    assert_eq!(file::scrub_url("postgres://only-user@h/db"), "postgres://only-user@h/db");
}

/// The conversion carries what the old files supply, not what the process
/// environment sets, renames them, and leaves `.env` alone while it holds a
/// variable the file can't: renaming it would stop a replica being one.
#[test]
fn the_conversion_carries_settings_and_keeps_a_replica_safe() {
    let d = Dir::new("migrate");
    d.write("tapedeck.toml", "[server]\nport = 9000\n[musicbrainz]\ncontact = \"ops@example.org\"\n[sources.plex]\nurl = \"http://plex:32400\"\n");
    d.write(".env", "LASTFM_API_KEY=k\nLASTFM_API_SECRET=s\nTAPEDECK_REPLICA=1\nHOST=shadowed\n");
    let sources = d.sources(&[("HOST", "from-systemd")]);
    let m = file::migrate(&sources).expect("migrate");
    let mut written = m.written.clone();
    written.sort();
    assert_eq!(
        written,
        ["lastfm.api-key", "lastfm.api-secret", "musicbrainz.contact", "server.port"]
    );
    assert!(m.skipped.iter().any(|s| s.what == "plex.url"));
    assert_eq!(m.renamed, [d.0.join("tapedeck.toml").display().to_string()]);
    assert!(d.0.join("tapedeck.toml.migrated").exists());
    assert!(d.0.join(".env").exists(), ".env must stay while it sets TAPEDECK_REPLICA");
    assert!(m.kept[0].why.contains("TAPEDECK_REPLICA"));
    let kdl = d.read("tapedeck.kdl");
    assert!(kdl.contains("port 9000") && kdl.contains("contact \"ops@example.org\""), "{kdl}");
    assert!(!kdl.contains("shadowed") && !kdl.contains("replica"), "{kdl}");

    // With the replica flag moved to the service, `.env` goes too.
    d.write(".env", "LASTFM_API_KEY=k\nLASTFM_API_SECRET=s\n");
    let again = file::migrate(&sources).expect("again");
    assert!(again.kept.is_empty());
    assert!(d.0.join(".env.migrated").exists() && !d.0.join(".env").exists());
    let layers = Layers::read(&sources).unwrap();
    assert!(super::deprecations(&sources, &layers).is_empty());
    let c = Config::from_layers(sources, &layers);
    assert!(c.lastfm.custom);
    assert_eq!((c.server.port, c.server.host.as_str()), (9000, "from-systemd"));
}

/// The key in `tapedeck.kdl` is used, and the environment's wins over it.
#[test]
fn the_credential_key_can_live_in_the_file() {
    let mut layers = Layers::default();
    layers.kdl.insert("secret-key".into(), Val::One("from-file".into()));
    assert_eq!(
        Config::from_layers(Sources::default(), &layers).secret_key.as_deref(),
        Some("from-file")
    );
    layers.env.insert("TAPEDECK_SECRET_KEY".into(), "from-env".into());
    assert_eq!(
        Config::from_layers(Sources::default(), &layers).secret_key.as_deref(),
        Some("from-env")
    );
    let _ = HashMap::<String, String>::new();
}

/// Tapedeck's own systemd units load `.env` with `EnvironmentFile=`, so its
/// values arrive as environment too. A variable whose value is exactly the
/// file's is the file's: deprecated, editable after converting, and carried
/// over. One the environment sets to something else stays the environment's.
#[test]
fn a_dotenv_loaded_by_the_service_manager_is_still_dotenv() {
    let d = Dir::new("envfile");
    d.write(".env", "MUSICBRAINZ_CONTACT=ops@example.org\nPUBLIC_URL=https://file.example\n");
    let sources = d.sources(&[
        ("MUSICBRAINZ_CONTACT", "ops@example.org"),
        ("PUBLIC_URL", "https://override.example"),
    ]);
    let layers = Layers::read(&sources).unwrap();
    let origin = |k: &str| layers.get(field(k).unwrap()).map(|(_, o)| o);
    assert_eq!(origin("musicbrainz.contact"), Some(Origin::DotEnv("MUSICBRAINZ_CONTACT")));
    assert_eq!(origin("server.public-url"), Some(Origin::Environment("PUBLIC_URL")));
    assert_eq!(layers.dotenv_in_force(), ["MUSICBRAINZ_CONTACT"]);
    let m = file::migrate(&sources).unwrap();
    assert_eq!(m.written, ["musicbrainz.contact"]);
    assert!(!d.read("tapedeck.kdl").contains("file.example"));
}

/// #195: two malloc arenas unless the file or the environment says otherwise,
/// under the name glibc itself reads.
#[test]
fn malloc_arenas_come_from_the_file_or_glibcs_own_variable() {
    let d = Dir::new("arenas");
    let arenas = |env: &[(&str, &str)]| {
        let sources = d.sources(env);
        let layers = Layers::read(&sources).unwrap();
        super::Config::from_layers(sources, &layers).server.malloc_arenas
    };
    assert_eq!(arenas(&[]), 2);
    d.write("tapedeck.kdl", "server {\n    malloc-arenas 0\n}\n");
    assert_eq!(arenas(&[]), 0, "left to glibc");
    assert_eq!(arenas(&[("MALLOC_ARENA_MAX", "4")]), 4);
}

/// The committed example is what the template says today. Regenerate it
/// with `TAPEDECK_BLESS_CONFIG_EXAMPLE=1 cargo test --lib config::`.
#[test]
fn the_example_file_matches_the_settings_table() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tapedeck.kdl.example");
    let want = file::example().unwrap();
    if std::env::var_os("TAPEDECK_BLESS_CONFIG_EXAMPLE").is_some() {
        std::fs::write(&path, &want).unwrap();
    }
    let have = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(
        have == want,
        "tapedeck.kdl.example is out of step with config::fields; regenerate it with \
         TAPEDECK_BLESS_CONFIG_EXAMPLE=1 cargo test --lib config::"
    );
    let (values, notices) = super::layers::flatten_kdl(&parse_kdl(&have).unwrap());
    assert!(values.is_empty() && notices.is_empty(), "{values:?} {notices:?}");
}

/// The settings that used to be variables only (#183) are read from the file,
/// and the variable still wins.
#[test]
fn the_former_variables_are_read_from_the_file() {
    let d = Dir::new("former-variables");
    d.write(
        "tapedeck.kdl",
        "network {\n    proxy \"socks5h://u:hunter2@127.0.0.1:1080\"\n    \
         proxy-bypass \"example.org\" \"203.0.113.0/24\"\n}\n\
         lyrics {\n    lrclib-url \"https://mirror.example\"\n    backfill-disabled #true\n}\n\
         metrics {\n    token \"m\"\n}\n",
    );
    let load = |env: &[(&str, &str)]| {
        let s = d.sources(env);
        let layers = Layers::read(&s).expect("parses");
        (Config::from_layers(s, &layers), file::redacted_dump(&layers))
    };
    let (c, dump) = load(&[]);
    assert_eq!(c.proxy.as_deref(), Some("socks5h://u:hunter2@127.0.0.1:1080"));
    assert_eq!(c.proxy_bypass, ["example.org", "203.0.113.0/24"]);
    assert_eq!(c.lrclib_url, "https://mirror.example");
    assert!(c.lyrics_backfill_disabled);
    assert_eq!(c.metrics_token.as_deref(), Some("m"));
    assert!(dump.contains("127.0.0.1:1080") && !dump.contains("hunter2"), "{dump}");

    let (c, _) = load(&[("TAPEDECK_PROXY", "http://10.0.0.1:3128")]);
    assert_eq!(c.proxy.as_deref(), Some("http://10.0.0.1:3128"));
}
