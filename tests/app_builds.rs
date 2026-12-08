//! The app builds from a `Config` alone: no engine started, no port bound.
//!
//! The first test against the library (#94). It sends no request: HTTP tests
//! come later, on top of `App::router`.

// SQLite only: a Postgres build needs a database server, and
// `db::pg_live::the_startup_path_runs_on_a_fresh_postgres_database` covers
// the startup steps there.
#![cfg(not(feature = "postgres"))]

use std::path::PathBuf;

use tapedeck::{Config, LogLevelHandle};

/// A directory of its own under the system temp dir, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        let dir =
            std::env::temp_dir().join(format!("tapedeck-{name}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create the temp dir");
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn the_app_builds_on_an_empty_directory_and_creates_the_first_admin() {
    let dir = TempDir::new("app-builds");
    let config = Config::in_dir(&dir.0);
    let log = LogLevelHandle::detached("warn").expect("a detached log handle");

    let app = tapedeck::build(&config, log).await.expect("build on an empty directory");

    // The first-run step ran inside `build`, before anything could serve.
    assert!(app.has_users().await.expect("count users"), "build creates the first-run admin");
    // Every file landed in the directory it was given, none in the cwd.
    for file in ["tapedeck.db", "scrobbles.db", "everynoise.db", "tapedeck.key"] {
        assert!(dir.0.join(file).exists(), "{file} is written under the config's directory");
    }
    let _router = app.router();

    // A second start reads what the first wrote: the startup steps are
    // idempotent, as they are on every restart.
    drop(app);
    let log = LogLevelHandle::detached("warn").expect("a detached log handle");
    let again = tapedeck::build(&config, log).await.expect("build a second time");
    assert!(again.has_users().await.expect("count users"));
}
