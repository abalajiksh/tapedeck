//! Both builds make the same database.
//!
//! `shape.txt` is every table of an instance, described in words that mean the
//! same on SQLite and Postgres: columns with their type, `NOT NULL` and
//! default, keys, the values a `CHECK` allows, and indexes. Each build makes
//! its tables from nothing and compares them with that file, so a column that
//! only one of them got, or got differently, fails here instead of in the
//! first query that reads it. After a change to the schema:
//!
//! ```text
//! TAPEDECK_BLESS_SHAPE=1 cargo test every_table_has_the_shape
//! ```
//!
//! That an upgraded database comes out as a new one does is the PR guard's
//! migration check, on both.

use super::testing::{empty_url, pool_at};
use super::*;
use std::collections::BTreeSet;

/// What Postgres has another way, and why that is right.
#[cfg(feature = "postgres")]
const DIFFERENT: &[(&str, &str)] = &[];

/// Every table of an instance, made by this build in empty databases.
async fn made() -> Vec<Pool<Db>> {
    let main = empty_url().await;
    let (cache, genres) = if cfg!(feature = "postgres") {
        (main.clone(), main.clone())
    } else {
        (empty_url().await, empty_url().await)
    };
    let db = super::testing::database_at(&main).await;
    let cache = pool_at(&cache).await;
    crate::musicbrainz::create_cache_tables(&cache).await.unwrap();
    crate::lyrics::LyricsClient::new(cache.clone(), crate::lyrics::HOME).await.unwrap();
    let genres =
        crate::everynoise::store::EveryNoiseStore::open(&genres, &genres).await.unwrap().pool();
    if cfg!(feature = "postgres") {
        vec![db.pool.clone()]
    } else {
        vec![db.pool.clone(), cache, genres]
    }
}

/// One spelling for an expression both databases print their own way.
fn plain(sql: &str) -> String {
    let mut s = sql.to_lowercase();
    for ty in ["::text", "::bigint", "::integer", "::double precision", "::character varying"] {
        s = s.replace(ty, "");
    }
    // `~~*` is what Postgres calls ILIKE, which is what LIKE becomes there.
    s = s.replace("<>", "!=").replace("~~*", "like").replace("trim(both from ", "trim(");
    s.retain(|c| !c.is_whitespace() && !"()\"`".contains(c));
    s
}

fn default(kind: &str, value: &str) -> String {
    match (kind, plain(value).as_str()) {
        ("bool", "0") => "false".into(),
        ("bool", "1") => "true".into(),
        (_, v) => v.trim_matches('\'').to_string(),
    }
}

/// The quoted values in a table's CHECKs: `band IN ('fm','dab')` is written
/// `band = ANY (ARRAY[…])` by Postgres, with the same values in it.
fn quoted(check: &str) -> BTreeSet<String> {
    let parts: Vec<&str> = check.split('\'').collect();
    // Postgres writes the number -1 as '-1'::integer.
    let is_text = |i: &usize| !parts.get(i + 1).is_some_and(|p| p.starts_with("::integer"));
    (1..parts.len()).step_by(2).filter(is_text).map(|i| parts[i].to_string()).collect()
}

fn column(table: &str, name: &str, kind: &str, not_null: bool, dflt: Option<&str>) -> String {
    let not_null = if not_null { " not null" } else { "" };
    let dflt = dflt.map(|d| format!(" default {}", default(kind, d))).unwrap_or_default();
    format!("{table}.{name} {kind}{not_null}{dflt}")
}

#[cfg(not(feature = "postgres"))]
async fn shape_of(pool: &Pool<Db>) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let tables: Vec<(String, String)> = sqlx::query_as(&crate::sql!(
        "SELECT name, sql FROM sqlite_master WHERE type = 'table' AND substr(name, 1, 7) <> 'sqlite_'"
    ))
    .fetch_all(pool)
    .await
    .unwrap();
    for (t, sql) in &tables {
        let cols: Vec<(String, String, bool, Option<String>, i64)> = sqlx::query_as(&crate::sql!(
            "SELECT name, type, \"notnull\", dflt_value, pk FROM pragma_table_info(?)"
        ))
        .bind(t)
        .fetch_all(pool)
        .await
        .unwrap();
        for (c, ty, not_null, dflt, pk) in &cols {
            let kind = match ty.to_uppercase().as_str() {
                "INTEGER" | "BIGINT" => "int",
                "REAL" => "real",
                "BOOLEAN" => "bool",
                "TEXT" | "JSON" => "text",
                other => panic!("{t}.{c} is {other}"),
            };
            // A key is never null on Postgres, whether or not the table says so.
            out.insert(column(t, c, kind, *not_null || *pk > 0, dflt.as_deref()));
        }
        let mut key: Vec<_> = cols.iter().filter(|c| c.4 > 0).collect();
        key.sort_by_key(|c| c.4);
        let key: Vec<&str> = key.iter().map(|c| c.0.as_str()).collect();
        out.insert(format!("{t} key {}", key.join(",")));
        let refs: Vec<(String, String, Option<String>, String)> = sqlx::query_as(&crate::sql!(
            "SELECT \"from\", \"table\", \"to\", on_delete FROM pragma_foreign_key_list(?)"
        ))
        .bind(t)
        .fetch_all(pool)
        .await
        .unwrap();
        for (from, to, to_col, on_delete) in refs {
            let to_col = to_col.unwrap_or_else(|| "id".into());
            out.insert(format!("{t}.{from} -> {to}.{to_col} on delete {}", plain(&on_delete)));
        }
        let bare: String =
            sql.lines().map(|l| l.split("--").next().unwrap_or(l)).collect::<Vec<_>>().join("\n");
        for part in bare.split("CHECK").skip(1) {
            let mut depth = 0;
            let end = part
                .find(|c| {
                    depth += match c {
                        '(' => 1,
                        ')' => -1,
                        _ => 0,
                    };
                    depth == 0 && c == ')'
                })
                .unwrap_or(part.len());
            for v in quoted(&part[..end]) {
                out.insert(format!("{t} allows '{v}'"));
            }
        }
        let unique: Vec<(String, String)> = sqlx::query_as(&crate::sql!(
            "SELECT name, origin FROM pragma_index_list(?) WHERE \"unique\" = 1 AND origin = 'u'"
        ))
        .bind(t)
        .fetch_all(pool)
        .await
        .unwrap();
        for (i, _) in unique {
            let cols: Vec<String> = sqlx::query_scalar(&crate::sql!(
                "SELECT name FROM pragma_index_info(?) ORDER BY seqno"
            ))
            .bind(&i)
            .fetch_all(pool)
            .await
            .unwrap();
            out.insert(format!("{t} unique {}", cols.join(",")));
        }
    }
    let indexes: Vec<(String, String, String)> = sqlx::query_as(&crate::sql!(
        "SELECT name, tbl_name, sql FROM sqlite_master WHERE type = 'index' AND sql IS NOT NULL"
    ))
    .fetch_all(pool)
    .await
    .unwrap();
    for (name, table, sql) in indexes {
        out.insert(index(&name, &table, &sql));
    }
    out
}

#[cfg(feature = "postgres")]
async fn shape_of(pool: &Pool<Db>) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let cols: Vec<(String, String, String, bool, Option<String>)> = sqlx::query_as(&crate::sql!(
        "SELECT c.relname::text, a.attname::text,
                format_type(a.atttypid, a.atttypmod) || COALESCE(' ' || l.collname, ''),
                a.attnotnull, pg_get_expr(d.adbin, d.adrelid)
           FROM pg_class c
           JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum > 0 AND NOT a.attisdropped
           LEFT JOIN pg_collation l ON l.oid = a.attcollation
           LEFT JOIN pg_attrdef d ON d.adrelid = c.oid AND d.adnum = a.attnum
          WHERE c.relkind = 'r' AND c.relnamespace = current_schema()::regnamespace"
    ))
    .fetch_all(pool)
    .await
    .unwrap();
    for (t, c, ty, not_null, dflt) in cols {
        let kind = match ty.as_str() {
            "bigint" => "int",
            "double precision" => "real",
            "boolean" => "bool",
            // Sorted and folded as on SQLite.
            "text C" => "text",
            // Anything else reads or sorts differently from a SQLite build.
            other => other,
        };
        let dflt = dflt.filter(|d| !d.starts_with("nextval("));
        out.insert(column(&t, &c, kind, not_null, dflt.as_deref()));
    }
    let cons: Vec<(String, String, String, String, String, String)> = sqlx::query_as(&crate::sql!(
        "SELECT c.conrelid::regclass::text, c.contype::text, pg_get_constraintdef(c.oid),
                COALESCE((SELECT string_agg(a.attname::text, ',' ORDER BY k.n)
                            FROM unnest(c.conkey) WITH ORDINALITY k(num, n)
                            JOIN pg_attribute a ON a.attrelid = c.conrelid AND a.attnum = k.num), ''),
                COALESCE(c.confrelid::regclass::text || '.' ||
                         (SELECT string_agg(a.attname::text, ',') FROM pg_attribute a
                           WHERE a.attrelid = c.confrelid AND a.attnum = ANY(c.confkey)), ''),
                CASE c.confdeltype WHEN 'c' THEN 'cascade' WHEN 'n' THEN 'setnull'
                                   WHEN 'a' THEN 'noaction' ELSE c.confdeltype::text END
           FROM pg_constraint c
          WHERE c.connamespace = current_schema()::regnamespace AND c.conrelid <> 0"
    ))
    .fetch_all(pool)
    .await
    .unwrap();
    for (t, kind, def, cols, to, on_delete) in cons {
        match kind.as_str() {
            "p" => {
                out.insert(format!("{t} key {cols}"));
            }
            "u" => {
                out.insert(format!("{t} unique {cols}"));
            }
            "f" => {
                out.insert(format!("{t}.{cols} -> {to} on delete {on_delete}"));
            }
            "c" => out.extend(quoted(&def).into_iter().map(|v| format!("{t} allows '{v}'"))),
            _ => {}
        }
    }
    let indexes: Vec<(String, String, String)> = sqlx::query_as(&crate::sql!(
        "SELECT i.indexname::text, i.tablename::text, i.indexdef FROM pg_indexes i
          WHERE i.schemaname = current_schema()
            AND NOT EXISTS (SELECT 1 FROM pg_constraint c
                             WHERE c.connamespace = current_schema()::regnamespace
                               AND c.conname = i.indexname)"
    ))
    .fetch_all(pool)
    .await
    .unwrap();
    for (name, table, def) in indexes {
        let def = def.replacen(" USING btree", "", 1);
        out.insert(index(&name, &table, &def));
    }
    out
}

/// `CREATE [UNIQUE] INDEX … ON t(what) [WHERE …]`.
fn index(name: &str, table: &str, sql: &str) -> String {
    let unique = if sql.to_uppercase().starts_with("CREATE UNIQUE") { "unique " } else { "" };
    let on = sql.find('(').map_or("", |i| &sql[i..]);
    let on = on.split("--").next().unwrap_or(on);
    let (what, only) = match on.to_uppercase().find(" WHERE ") {
        Some(i) => (&on[..i], format!(" where {}", plain(&on[i + 7..]))),
        None => (on, String::new()),
    };
    format!("{table} {unique}index {name} {}{only}", plain(what))
}

#[tokio::test]
#[cfg_attr(feature = "postgres", ignore = "needs TAPEDECK_TEST_POSTGRES_URL")]
async fn every_table_has_the_shape_both_builds_agree_on() {
    let mut shape = BTreeSet::new();
    for pool in made().await {
        shape.extend(shape_of(&pool).await);
    }
    assert!(shape.len() > 1_000, "only {} lines: the reader is broken", shape.len());
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/db/shape.txt");

    #[cfg(not(feature = "postgres"))]
    {
        let text = shape.into_iter().collect::<Vec<_>>().join("\n") + "\n";
        if std::env::var("TAPEDECK_BLESS_SHAPE").is_ok() {
            std::fs::write(&path, text).unwrap();
            return;
        }
        assert!(
            std::fs::read_to_string(&path).unwrap_or_default() == text,
            "src/db/shape.txt is not the schema any more. Run \
             `TAPEDECK_BLESS_SHAPE=1 cargo test every_table_has_the_shape`, then this test on the \
             Postgres build (scripts/test-postgres.sh): it must agree"
        );
    }
    #[cfg(feature = "postgres")]
    {
        let agreed: BTreeSet<String> =
            std::fs::read_to_string(&path).unwrap().lines().map(str::to_string).collect();
        compare(&agreed, &shape);
    }
}

#[cfg(feature = "postgres")]
fn compare(agreed: &BTreeSet<String>, here: &BTreeSet<String>) {
    let mut wrong: Vec<String> = agreed.difference(here).map(|l| format!("- {l}")).collect();
    wrong.extend(here.difference(agreed).map(|l| format!("+ {l}")));
    let listed: BTreeSet<&str> = DIFFERENT.iter().map(|(l, _)| *l).collect();
    let stale: Vec<&&str> = listed.iter().filter(|l| !wrong.iter().any(|w| w == **l)).collect();
    wrong.retain(|l| !listed.contains(l.as_str()));
    assert!(
        wrong.is_empty() && stale.is_empty(),
        "a new Postgres database differs from shape.txt (- only SQLite has it, + only Postgres):\n{}\n\
         listed in DIFFERENT and no longer so: {stale:?}",
        wrong.join("\n")
    );
}
