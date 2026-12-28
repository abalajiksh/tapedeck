//! An empty, current database for one test, on whichever backend is built.
//!
//! The database tests run on both: `cargo test` on SQLite files, and on
//! Postgres with a server to use:
//!
//! ```text
//! TAPEDECK_TEST_POSTGRES_URL=postgres://user@host/db \
//!   cargo test --features postgres --lib -- --ignored db::
//! ```
//!
//! Without a server they are ignored there rather than skipped in silence, as
//! `pg_live` is. Each test gets a schema of its own; what an earlier run left
//! behind is dropped by the next.

use super::Database;
use crate::crypto::SecretBox;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

static N: AtomicU32 = AtomicU32::new(0);

/// A URL no other test has, for a database that is still empty.
#[cfg(not(feature = "postgres"))]
pub(crate) async fn empty_url() -> String {
    let n = N.fetch_add(1, Ordering::SeqCst);
    let path = std::env::temp_dir().join(format!("td-test-{}-{}.db", std::process::id(), n));
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{}", path.display(), suffix));
    }
    format!("sqlite:{}", path.display())
}

#[cfg(feature = "postgres")]
pub(crate) async fn empty_url() -> String {
    use sqlx::postgres::PgPoolOptions;
    static SWEPT: tokio::sync::OnceCell<()> = tokio::sync::OnceCell::const_new();
    const PREFIX: &str = "td_test_";

    let base = std::env::var("TAPEDECK_TEST_POSTGRES_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .expect("set TAPEDECK_TEST_POSTGRES_URL, e.g. postgres://user:pass@host/db");
    let pool = PgPoolOptions::new().max_connections(1).connect(&base).await.expect("connect");
    let me = std::process::id();
    SWEPT
        .get_or_init(|| async {
            let old: Vec<String> = sqlx::query_scalar(&crate::sql!(
                "SELECT nspname::text FROM pg_namespace WHERE starts_with(nspname::text, ?)",
            ))
            .bind(PREFIX)
            .fetch_all(&pool)
            .await
            .expect("list the schemas of earlier runs");
            for schema in old {
                // Another run may be going on beside this one.
                let pid = schema[PREFIX.len()..].split('_').next().unwrap_or_default();
                if pid != me.to_string() && running(pid) {
                    continue;
                }
                let _ =
                    sqlx::query(&crate::sql!(&format!("DROP SCHEMA IF EXISTS {schema} CASCADE")))
                        .execute(&pool)
                        .await;
            }
        })
        .await;
    let schema = format!("{PREFIX}{me}_{}", N.fetch_add(1, Ordering::SeqCst));
    sqlx::query(&crate::sql!(&format!("CREATE SCHEMA {schema}")))
        .execute(&pool)
        .await
        .expect("a schema");
    pool.close().await;
    let sep = if base.contains('?') { '&' } else { '?' };
    format!("{base}{sep}options=-c%20search_path%3D{schema}%20-c%20synchronous_commit%3Doff")
}

#[cfg(feature = "postgres")]
fn running(pid: &str) -> bool {
    std::process::Command::new("kill")
        .args(["-0", pid])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

pub(crate) async fn database_at(url: &str) -> Database {
    Database::new(url, Arc::new(SecretBox::test_key())).await.expect("a fresh database")
}

/// A pool on the database at `url`, beside the `Database` a test has there.
pub(crate) async fn pool_at(url: &str) -> sqlx::Pool<super::Db> {
    super::open_aux_pool(url, url, 2).await.expect("a pool")
}

/// A pool on an empty database, for a cache of its own.
pub(crate) async fn empty_pool() -> sqlx::Pool<super::Db> {
    pool_at(&empty_url().await).await
}

pub(crate) async fn testdb() -> Database {
    database_at(&empty_url().await).await
}

/// `body` run by a trigger for each row; `when` is what fires it, such as
/// `AFTER UPDATE OF name ON radio_presets`.
pub(crate) async fn trigger(pool: &sqlx::Pool<super::Db>, name: &str, when: &str, body: &str) {
    let stmts = if cfg!(feature = "postgres") {
        vec![
            format!(
                "CREATE FUNCTION {name}_fn() RETURNS trigger LANGUAGE plpgsql
                 AS $$ BEGIN {body}; RETURN NULL; END $$"
            ),
            format!("CREATE TRIGGER {name} {when} FOR EACH ROW EXECUTE FUNCTION {name}_fn()"),
        ]
    } else {
        vec![format!("CREATE TRIGGER {name} {when} BEGIN {body}; END")]
    };
    for stmt in stmts {
        sqlx::query(&crate::sql!(&stmt)).execute(pool).await.expect("a trigger");
    }
}

pub(crate) async fn drop_trigger(pool: &sqlx::Pool<super::Db>, name: &str, table: &str) {
    let on = if cfg!(feature = "postgres") { format!(" ON {table}") } else { String::new() };
    let stmt = format!("DROP TRIGGER {name}{on}");
    sqlx::query(&crate::sql!(&stmt)).execute(pool).await.expect("drop the trigger");
}
