//! Which SQL dialect this build speaks, and the mechanical differences between
//! them.
//!
//! The backend is chosen at **compile time** by the `postgres` cargo feature —
//! one source tree, two builds:
//!
//! ```text
//! cargo build --release                      # SQLite  (default)
//! cargo build --release --features postgres  # Postgres
//! ```
//!
//! The feature picks nothing but the [`super::Db`] type alias. Both sqlx
//! drivers are compiled either way — they already were, because the optional
//! MusicBrainz mirror is Postgres regardless — which is what lets the Postgres
//! build open an old SQLite file to migrate out of it.
//!
//! **The SQLite path is frozen behaviour.** Everything here is either a no-op
//! for SQLite or is applied only under `postgres`. That is the whole safety
//! argument for a compile-time backend: a SQLite build has no Postgres code in
//! it and cannot be regressed by this work.
//!
//! # What [`rewrite`] does automatically
//!
//! | | SQLite | Postgres | why it is safe to automate |
//! |---|---|---|---|
//! | placeholders | `?` | `$1`, `$2`, … | positional either way; the tokeniser skips literals and comments |
//! | `LIKE` | ASCII case-**insensitive** | case-**sensitive** — so `ILIKE` | reproduces SQLite's semantics. Postgres folds full Unicode, so it matches a superset, which for a search box is right |
//! | `CHAR(n)` | the character function | `CHR(n)` | `CHAR(` never appears as a column type in this schema — checked — so there is nothing to mangle |
//!
//! # What it deliberately does **not** do
//!
//! These need a decision or a rewrite per site, not a textual substitution.
//! Recorded here because each one fails *silently* if it is missed.
//!
//! * **`LOWER()` folds differently, and this is the sharp one.** SQLite's is
//!   ASCII-only; Postgres's is Unicode-aware. 308 sites. Get it wrong and
//!   `entity_key`, `artist_key`, `loveKey`, `crateKey`, the chart groupings and
//!   the `fuzzy_exists` window all shift underneath a history written with the
//!   other fold — hearts stop filling, `Cœur de pirate` splits into two chart
//!   rows, and nothing errors. [`lower`] emits `LOWER(x COLLATE "C")` under
//!   Postgres to reproduce SQLite byte for byte, because a *migrated* database
//!   must keep answering the way it did. Verified on Postgres 16.15 by
//!   `pg_live::nocase_lookups_and_sorts_answer_as_sqlite_does` (v0.132.1):
//!   ASCII folds, `Ü` does not, and the sort matches SQLite's.
//!
//!   Worth knowing while you are in here: SQL and Rust already disagree on
//!   SQLite. `Database::artist_key` uses Rust's `to_lowercase`, which is full
//!   Unicode, while `LOWER()` beside it is ASCII-only. CLAUDE.md records this
//!   for `library_refs_for_tracks`, which deliberately keys on the string
//!   SQLite computed. Postgres would make the SQL side agree with the Rust
//!   side — arguably more correct, and still a behaviour change, which is why
//!   it is not being taken by accident.
//! * **`printf('%012d', …)`** in `COVER_PICK` is SQLite's. Postgres wants
//!   `lpad(x::text, 12, '0')`, which [`to_postgres`] now writes for that exact
//!   shape (found by the v0.132.0 live checks). One site, and it decides
//!   whether a grouped cover comes from one listen.
//! * **`SUM` over an integer column is NUMERIC** on Postgres (`SUM(bigint)`
//!   widens so it cannot overflow), and sqlx will not decode NUMERIC into an
//!   `i64`. SQLite hands back an integer, so nothing on that side notices.
//!   Write `CAST(SUM(x) AS BIGINT)` — or `CAST(COALESCE(SUM(x), 0) AS
//!   BIGINT)` — wherever the sum is read into an integer. `SUM(CASE … THEN 1
//!   ELSE 0 END)` is fine as it is: the literals are `int4`, whose sum is
//!   `bigint`. `AVG` of a `REAL` is `double precision` and decodes into `f64`.
//!   The same goes for a bare literal: `0 AS n` is `int4`, so write
//!   `CAST(0 AS BIGINT)` for an `i64`; `0.0 AS x` is NUMERIC, so write
//!   `CAST(0.0 AS DOUBLE PRECISION)` for an `f64`.
//! * **DDL**: `AUTOINCREMENT` (56), partial-index and CHECK-rebuild guards read
//!   out of `sqlite_master` (7), `PRAGMA` (10). All of `schema.rs` and
//!   `migrate.rs` — the reason those were split out first.
//! * **`COLLATE NOCASE`** has no Postgres collation. [`to_postgres`] rewrites
//!   its two shapes — `a = b COLLATE NOCASE` and an `ORDER BY` item — to
//!   `LOWER(x COLLATE "C")`, SQLite's ASCII-only fold, on both sides of a
//!   comparison (v0.132.1).
//! * **`json_each`** (13) → `jsonb_array_elements`. Over a column holding a
//!   JSON array (`scrobbles.genres`) [`to_postgres`] now writes
//!   `json_array_elements_text(CAST(col AS JSON))`. The one walk over objects
//!   (`never_on_gear` over `signal_chains.components`) now reads the chains in
//!   Rust, as `equipment_seconds` does; no SQL in the tree walks objects.
//! * **`last_insert_rowid()`** (17) → `RETURNING`.
//! * **`INSERT OR IGNORE` / `OR REPLACE`** (16) → `ON CONFLICT`.
//! * **`GROUP_CONCAT`** (2) → `string_agg`: both are Patch's, spelled per
//!   backend by [`group_concat_distinct`] (v0.132.3). **`strftime`** (6),
//!   **`datetime(`** (6).
//!   `strftime` usually takes its format as a bind, so no textual rewrite can
//!   translate it; the genre trajectory's two (`physical::period_of`) are
//!   spelled once per backend instead, `to_char` on Postgres (v0.132.1).
//! * **Bare columns beside an aggregate.** SQLite answers a column that is
//!   neither grouped nor aggregated from some row of the group (the max row,
//!   beside one `min`/`max`); Postgres rejects the statement. Loud, at least,
//!   but a rewrite rather than a translation: `MAX(col)` where any spelling
//!   will do, [`super::COVER_PICK`]'s packed pick where columns must come from
//!   one listen (`loves_detailed`, v0.132.3). An output alias inside an
//!   `ORDER BY` *expression* (`ORDER BY n IS NULL`) is the same mistake —
//!   Postgres reads it as the ungrouped input column.
//! * **`x IS ?`**, SQLite's null-safe equality, is `IS NOT DISTINCT FROM` on
//!   Postgres, which takes only NULL, TRUE or FALSE after `IS`. Write
//!   `(x = ? OR (x IS NULL AND ? IS NULL))`, which both read the same.
//! * **`max(boolean)`** does not exist on Postgres; [`super::LOSSLESS_ANY`].
//! * **An `INTEGER` column read into an `i32`**: the column is `BIGINT` here,
//!   and sqlx will not narrow it — decode through [`Int32`]. The reverse is a
//!   bare literal (`SELECT 1`, `0 AS mine`), which is `INT4`: read it as an
//!   `i32` or write `CAST(0 AS BIGINT)`.
//! * **`VACUUM INTO`** (8) is the whole backup endpoint and has no Postgres
//!   equivalent short of `pg_dump`.
//! * **On/off flags stored as `INTEGER`** (`users.disabled`,
//!   `user_sources.enabled`, `plex_settings.enabled`, …) become `BIGINT`, and
//!   Postgres will neither take a Rust `bool` into one nor hand one back as a
//!   `bool`. SQLite does both, so nothing on that side notices. Bind
//!   `i64::from(flag)` and select `(col <> 0) AS col`, both of which mean the
//!   same on either backend. The reverse holds for the real `BOOLEAN` columns
//!   (`signal_chains.shared`, `scrobbles.skipped`): compare them with
//!   `TRUE`/`FALSE`, never `1`/`0`, because Postgres has no `boolean =
//!   integer`. v0.128.1 found the first one by crashing on startup.

use std::borrow::Cow;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dialect {
    Sqlite,
    Postgres,
}

/// The dialect this binary was built for.
pub const ACTIVE: Dialect =
    if cfg!(feature = "postgres") { Dialect::Postgres } else { Dialect::Sqlite };

impl Dialect {
    /// The name to show a human — in a startup line, or when refusing a
    /// `DATABASE_URL` this build cannot serve.
    pub fn name(self) -> &'static str {
        match self {
            Dialect::Sqlite => "SQLite",
            Dialect::Postgres => "Postgres",
        }
    }

    /// The URL schemes this build accepts.
    pub fn schemes(self) -> &'static [&'static str] {
        match self {
            Dialect::Sqlite => &["sqlite"],
            Dialect::Postgres => &["postgres", "postgresql"],
        }
    }

    /// Whether this build can serve `url` as its primary store.
    ///
    /// A bare path with no scheme is SQLite's historical spelling and stays
    /// accepted, so an existing `DATABASE_URL=scrobbles.db` keeps working.
    pub fn accepts(self, url: &str) -> bool {
        match url.split_once(':') {
            Some((scheme, _)) if scheme.chars().all(|c| c.is_ascii_alphabetic()) => {
                self.schemes().contains(&scheme)
            }
            _ => self == Dialect::Sqlite,
        }
    }
}

/// ## `LOWER()` folds differently, and that is a *decided* difference
///
/// SQLite's `LOWER()` is ASCII-only; Postgres's folds full Unicode. 308 sites
/// depend on it, and there is no translation that makes them identical without
/// also rewriting the two expression indexes that mirror them —
/// `idx_recommendations_target` (a **UNIQUE** index enforcing the Crate's
/// dedup) and `idx_scrobbles_album_release`. An index built on `LOWER(x)` does
/// not serve a query asking for `LOWER(x COLLATE "C")`, so a half-applied
/// COLLATE would silently stop using both indexes *and* change what the unique
/// constraint considers a duplicate.
///
/// So Postgres uses its **native** `LOWER` everywhere — queries and indexes
/// alike, consistent with each other. The consequence, stated rather than
/// discovered:
///
/// * On a **fresh** Postgres instance this is simply more correct, and it also
///   makes the SQL side agree with the Rust side. `Database::artist_key` uses
///   Rust's `to_lowercase`, which is full Unicode, sitting beside a SQL
///   `LOWER()` that is not — SQLite already has two folds in play, which
///   CLAUDE.md records for `library_refs_for_tracks`.
/// * On a **migrated** database it can merge groups SQLite kept apart, but only
///   where a name contains an *uppercase* non-ASCII letter. `Cœur de pirate`
///   is unaffected — its `œ` is already lowercase — and the case that does
///   differ, `CŒUR DE PIRATE`, is one the variant sanitiser exists to fold
///   anyway.
///
/// **Not verified against real data.** Worth a count of affected rows before
/// anyone migrates a history they care about.

/// Rewrite a query written in SQLite's spelling into the active dialect.
///
/// Under SQLite this is the identity and borrows, so it costs nothing.
pub fn rewrite(sql: &str) -> Cow<'_, str> {
    match ACTIVE {
        Dialect::Sqlite => Cow::Borrowed(sql),
        Dialect::Postgres => Cow::Owned(to_postgres(sql, Mode::Query)),
    }
}

/// As [`rewrite`], plus the column-type mapping that only DDL needs.
///
/// **The schema is translated, never written twice.** A hand-maintained second
/// copy of 48 tables would be free to drift from the first, and a schema that
/// disagrees with itself between backends is the worst possible thing for this
/// application to own — every silent-failure bug in its history came from two
/// answers to one question. One source of truth, mechanically mapped.
///
/// The mapping is small because the DDL is uniform. Measured across
/// `schema.rs`: 232 `INTEGER`, 223 `TEXT`, 8 `BOOLEAN`, 4 `REAL`, 34
/// `INTEGER PRIMARY KEY AUTOINCREMENT` all spelled identically, one
/// `WITHOUT ROWID`, and nothing else that differs. `TEXT` and `BOOLEAN` are
/// already the same word in both, the `CHECK` expressions are portable SQL
/// (`IN` lists and `IS NULL`), the `BOOLEAN` defaults are `TRUE`/`FALSE`
/// rather than `1`/`0` — which Postgres would reject — and there are no
/// expression indexes, because v0.59.0 measured them as a net loss and dropped
/// them.
///
/// If any of that stops being true, the guard test in this module fails rather
/// than the schema quietly diverging.
pub fn rewrite_ddl(sql: &str) -> Cow<'_, str> {
    match ACTIVE {
        Dialect::Sqlite => Cow::Borrowed(sql),
        Dialect::Postgres => Cow::Owned(to_postgres(sql, Mode::Ddl)),
    }
}

/// Split a DDL blob into individual statements.
///
/// SQLite happily executes several statements in one `execute`; **Postgres does
/// not**, because sqlx prepares its queries and the extended protocol carries
/// exactly one statement. Two of the cache schemas are written as one raw block
/// of `CREATE`s separated by semicolons, and a third ends with a stray `;` — all
/// fine on SQLite, all a syntax error on Postgres.
///
/// Splits only on **top-level** semicolons: one inside a string literal or a
/// comment is data, and cutting there would produce two invalid fragments out
/// of one valid statement.
pub fn statements(sql: &str) -> Vec<String> {
    let b = sql.as_bytes();
    let (mut out, mut start, mut i, n) = (Vec::new(), 0usize, 0usize, b.len());
    let mut push = |from: usize, to: usize, out: &mut Vec<String>| {
        let stmt = sql[from..to].trim();
        if !stmt.is_empty() {
            out.push(stmt.to_string());
        }
    };
    while i < n {
        match b[i] {
            b'\'' => {
                i += 1;
                while i < n {
                    if b[i] == b'\'' {
                        if i + 1 < n && b[i + 1] == b'\'' {
                            i += 2;
                            continue;
                        }
                        break;
                    }
                    i += 1;
                }
                i += 1;
            }
            b'"' => {
                i += 1;
                while i < n && b[i] != b'"' {
                    i += 1;
                }
                i += 1;
            }
            b'-' if i + 1 < n && b[i + 1] == b'-' => {
                i = sql[i..].find('\n').map_or(n, |j| i + j + 1);
            }
            b'/' if i + 1 < n && b[i + 1] == b'*' => {
                i = sql[i..].find("*/").map_or(n, |j| i + j + 2);
            }
            b';' => {
                push(start, i, &mut out);
                i += 1;
                start = i;
            }
            _ => i += 1,
        }
    }
    push(start, n, &mut out);
    out
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Query,
    Ddl,
}

/// Column-type and storage-hint mappings, longest phrase first.
///
/// Order matters: `INTEGER PRIMARY KEY AUTOINCREMENT` has to be recognised
/// before the bare `INTEGER`, or it becomes `BIGINT PRIMARY KEY AUTOINCREMENT`
/// — which Postgres rejects, loudly, but only once someone runs it.
const DDL_PHRASES: &[(&[&str], &str)] = &[
    (&["INTEGER", "PRIMARY", "KEY", "AUTOINCREMENT"], "BIGSERIAL PRIMARY KEY"),
    // A SQLite storage hint with no Postgres equivalent and no meaning to
    // translate. Dropped rather than approximated.
    (&["WITHOUT", "ROWID"], ""),
    (&["INTEGER"], "BIGINT"),
    (&["REAL"], "DOUBLE PRECISION"),
    // `settings`, `components` and `overrides` are written and read as strings
    // everywhere — Rust holds them as `String` and serialises with serde. A
    // Postgres `json` column refuses a text bind and will not decode into a
    // `String`, so it is `TEXT` here; the one place that walks one as JSON,
    // `json_each`, casts for itself. `migrate_postgres` converts databases
    // created before this (v0.132.0).
    (&["JSON"], "TEXT"),
];

/// The tokeniser. Walks `sql` once, copying through string literals, quoted
/// identifiers and comments untouched, and translating everything else.
///
/// Skipping literals is the load-bearing part: a `?` inside `'why?'` is data,
/// and turning it into `$1` corrupts the query while leaving it perfectly valid
/// SQL — which is exactly the shape of bug this codebase keeps finding.
fn to_postgres(sql: &str, mode: Mode) -> String {
    let b = sql.as_bytes();
    let (mut out, mut i, n) = (String::with_capacity(sql.len() + 16), 0usize, b.len());
    let mut next_auto = 0u32;
    while i < n {
        match b[i] {
            // '…' string literal; '' is an escaped quote and stays inside it.
            b'\'' => {
                let start = i;
                i += 1;
                while i < n {
                    if b[i] == b'\'' {
                        if i + 1 < n && b[i + 1] == b'\'' {
                            i += 2;
                            continue;
                        }
                        i += 1;
                        break;
                    }
                    i += 1;
                }
                out.push_str(&sql[start..i]);
            }
            // "…" quoted identifier.
            b'"' => {
                let start = i;
                i += 1;
                while i < n && b[i] != b'"' {
                    i += 1;
                }
                i = (i + 1).min(n);
                out.push_str(&sql[start..i]);
            }
            // -- line comment
            b'-' if i + 1 < n && b[i + 1] == b'-' => {
                let start = i;
                while i < n && b[i] != b'\n' {
                    i += 1;
                }
                out.push_str(&sql[start..i]);
            }
            // /* block comment */
            b'/' if i + 1 < n && b[i + 1] == b'*' => {
                let start = i;
                i = sql[i..].find("*/").map_or(n, |j| i + j + 2);
                out.push_str(&sql[start..i]);
            }
            // `?` and `?N` are both SQLite's, and `$N` is Postgres's answer to
            // both. **A bare `?` and a numbered one are not the same thing**, and
            // treating `?2` as a placeholder followed by the digit `2` writes
            // `$12` — valid-looking SQL that binds the wrong parameter, which is
            // the exact class of silent corruption this tokeniser exists to
            // prevent. It went unnoticed until a real Postgres reported
            // `could not determine data type of parameter $5`.
            //
            // `next_auto` follows SQLite's own rule so a query mixing the two
            // still numbers correctly: a bare `?` takes one more than the
            // largest index used so far.
            b'?' => {
                let digits = sql[i + 1..].bytes().take_while(|c| c.is_ascii_digit()).count();
                if digits > 0 {
                    let n: u32 = sql[i + 1..i + 1 + digits].parse().unwrap_or(0);
                    next_auto = next_auto.max(n);
                    out.push('$');
                    out.push_str(&n.to_string());
                    i += 1 + digits;
                } else {
                    next_auto += 1;
                    out.push('$');
                    out.push_str(&next_auto.to_string());
                    i += 1;
                }
            }
            _ => {
                if mode == Mode::Ddl {
                    if let Some((rest, to)) = ddl_phrase_at(sql, i) {
                        out.push_str(to);
                        i = rest;
                        continue;
                    }
                }
                if mode == Mode::Query {
                    if let Some(rest) = collate_nocase_at(sql, i) {
                        if nocase_rewrite(&mut out) {
                            i = rest;
                            continue;
                        }
                    }
                }
                // Keyword substitutions, only on a word boundary.
                if let Some(rest) = word_at(sql, i, "LIKE") {
                    out.push_str("ILIKE");
                    i = rest;
                    continue;
                }
                if let Some(rest) = call_at(sql, i, "CHAR") {
                    out.push_str("CHR");
                    i = rest;
                    continue;
                }
                if let Some((rest, column)) = json_array_at(sql, i) {
                    out.push_str("json_array_elements_text(CAST(");
                    out.push_str(column);
                    out.push_str(" AS JSON))");
                    i = rest;
                    continue;
                }
                if let Some((rest, column)) = zero_pad_at(sql, i) {
                    out.push_str("LPAD(CAST(");
                    out.push_str(column);
                    out.push_str(" AS TEXT), 12, '0')");
                    i = rest;
                    continue;
                }
                let c = sql[i..].chars().next().unwrap();
                out.push(c);
                i += c.len_utf8();
            }
        }
    }
    out
}

/// The first [`DDL_PHRASES`] entry matching at `i`, as `(end, replacement)`.
///
/// Words may be separated by any run of whitespace, so a reformatted schema
/// still translates.
fn ddl_phrase_at(sql: &str, i: usize) -> Option<(usize, &'static str)> {
    'phrase: for (words, to) in DDL_PHRASES {
        let mut at = i;
        for (n, w) in words.iter().enumerate() {
            if n > 0 {
                let skipped = sql[at..].len() - sql[at..].trim_start().len();
                if skipped == 0 {
                    continue 'phrase;
                }
                at += skipped;
            }
            match word_at(sql, at, w) {
                Some(end) => at = end,
                None => continue 'phrase,
            }
        }
        return Some((at, to));
    }
    None
}

fn is_word_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

/// `sql[i..]` starts with `word` (case-insensitively) as a whole word.
fn word_at(sql: &str, i: usize, word: &str) -> Option<usize> {
    let b = sql.as_bytes();
    let end = i + word.len();
    if end > b.len() || !sql[i..end].eq_ignore_ascii_case(word) {
        return None;
    }
    if i > 0 && is_word_byte(b[i - 1]) {
        return None;
    }
    if end < b.len() && is_word_byte(b[end]) {
        return None;
    }
    Some(end)
}

/// As [`word_at`], but only when the word is immediately followed by `(` — so
/// the `CHAR` *function* is matched and a `CHAR` column type would not be.
fn call_at(sql: &str, i: usize, word: &str) -> Option<usize> {
    let end = word_at(sql, i, word)?;
    (sql.as_bytes().get(end) == Some(&b'(')).then_some(end)
}

/// `COLLATE NOCASE` at `i`, as the end of the phrase.
fn collate_nocase_at(sql: &str, i: usize) -> Option<usize> {
    let after = word_at(sql, i, "COLLATE")?;
    let skipped = sql[after..].len() - sql[after..].trim_start().len();
    if skipped == 0 {
        return None;
    }
    word_at(sql, after + skipped, "NOCASE")
}

/// Rewrite the operand(s) `COLLATE NOCASE` applies to, at the end of `out`.
///
/// Postgres has no `NOCASE`. SQLite's folds **ASCII only**, so it becomes
/// `LOWER(x COLLATE "C")` — which folds exactly that under Postgres — rather
/// than a case-insensitive ICU collation, which would also make `Ä` equal `ä`
/// and `ß` equal `ss` and could match a username to a different account.
/// Two shapes, the only two in the tree:
///
/// * `a = b COLLATE NOCASE` — SQLite compares *both* sides with the collation,
///   so both are lowered.
/// * an `ORDER BY` item, `… BY x COLLATE NOCASE` or `…, x COLLATE NOCASE`.
///
/// Anything else is left as it was, for Postgres to refuse loudly. `false`
/// when nothing was rewritten.
fn nocase_rewrite(out: &mut String) -> bool {
    fn operand_start(s: &str) -> usize {
        let b = s.as_bytes();
        let mut j = s.len();
        while j > 0 && (is_word_byte(b[j - 1]) || b[j - 1] == b'.' || b[j - 1] == b'$') {
            j -= 1;
        }
        j
    }
    let fold = |x: &str| format!("LOWER({x} COLLATE \"C\")");
    let body = out.trim_end();
    let rhs_at = operand_start(body);
    if rhs_at == body.len() {
        return false;
    }
    let rhs = body[rhs_at..].to_string();
    let before = body[..rhs_at].trim_end();
    if let Some(left) = before.strip_suffix('=') {
        if left.ends_with(['<', '>', '!']) {
            return false;
        }
        let left = left.trim_end();
        let lhs_at = operand_start(left);
        if lhs_at == left.len() {
            return false;
        }
        let rewritten = format!("{}{} = {}", &left[..lhs_at], fold(&left[lhs_at..]), fold(&rhs));
        *out = rewritten;
        return true;
    }
    let ordered = before.ends_with(',')
        || (before.len() >= 2
            && before[before.len() - 2..].eq_ignore_ascii_case("BY")
            && !before[..before.len() - 2]
                .ends_with(|c: char| c.is_ascii_alphanumeric() || c == '_'));
    if !ordered {
        return false;
    }
    let rewritten = format!("{}{}", &body[..rhs_at], fold(&rhs));
    *out = rewritten;
    true
}

/// `json_each(<column>)` at `i`, as `(end, column)`: a JSON **array** held in
/// a column, fanned out one row per element. Postgres's
/// `json_array_elements_text(CAST(x AS JSON))` gives the same rows, and names
/// its column `value` too, so `g.value` reads the same on both. Only a plain
/// column argument — anything else is left for Postgres to refuse. SQLite's
/// `json_each` also walks objects and has `key`/`type` columns; this
/// translation does neither — read an object column in Rust instead, as
/// `never_on_gear` and `equipment_seconds` do.
fn json_array_at(sql: &str, i: usize) -> Option<(usize, &str)> {
    let open = call_at(sql, i, "json_each")?;
    let args = &sql[open + 1..];
    let len = args.bytes().take_while(|c| is_word_byte(*c) || *c == b'.').count();
    if len == 0 || args.as_bytes().get(len) != Some(&b')') {
        return None;
    }
    Some((open + 1 + len + 1, &args[..len]))
}

/// `printf('%012d', <column>)` at `i` — [`COVER_PICK`](super::COVER_PICK)'s
/// zero-padded timestamp, the one `printf` in the tree — as `(end, column)`.
/// Postgres has no `printf`; `LPAD(CAST(x AS TEXT), 12, '0')` is the same
/// string. Only that exact shape: any other format would need its own
/// translation, and guessing one is how a cover silently comes from the wrong
/// listen.
fn zero_pad_at(sql: &str, i: usize) -> Option<(usize, &str)> {
    let open = call_at(sql, i, "printf")?;
    let args = sql[open..].strip_prefix("('%012d', ")?;
    let len = args.bytes().take_while(|c| is_word_byte(*c) || *c == b'.').count();
    if len == 0 || args.as_bytes().get(len) != Some(&b')') {
        return None;
    }
    let start = sql.len() - args.len();
    Some((start + len + 1, &args[..len]))
}

/// `GROUP_CONCAT(DISTINCT expr)`, SQLite's comma-joined distinct values, in
/// the active dialect: Postgres spells it `string_agg(DISTINCT expr, ',')`.
/// `expr` must be text on Postgres, which `string_agg` requires and SQLite
/// does not.
///
/// Spelled per backend rather than rewritten, like the trajectory's
/// `strftime`: a textual rewrite would have to find the matching paren of an
/// argument that can hold a subquery.
pub fn group_concat_distinct(expr: &str) -> String {
    match ACTIVE {
        Dialect::Sqlite => format!("GROUP_CONCAT(DISTINCT {expr})"),
        Dialect::Postgres => format!("string_agg(DISTINCT {expr}, ',')"),
    }
}

/// An `INTEGER` column read into an `i32`, whatever width the backend stored
/// it at.
///
/// The schema is translated mechanically, so every `INTEGER` is `BIGINT` on
/// Postgres, and sqlx refuses to decode an INT8 into an `i32` (it checks the
/// type before it looks at the value). The audio columns, `track_number` and
/// `year` are `i32` in Rust and in the published API, and widening them would
/// change the API's `int32` to `int64` for every generated client, so the
/// decode is what bends. Under SQLite this is exactly `Option<i32>`'s decode,
/// so the SQLite path keeps its behaviour.
///
/// On a `FromRow` field: `#[sqlx(try_from = "Int32")]` over an `Option<i32>`.
/// In a tuple: name it as the element type and take `.0`.
// Found by the e2e suite on Postgres (v0.132.2): History, the album page,
// the artist dossier and export all failed with "Rust type Option<i32>
// (INT4) is not compatible with SQL type INT8". `db::guards` now refuses an
// `i32` field in a `FromRow` struct that does not carry this.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Int32(pub Option<i32>);

impl From<Int32> for Option<i32> {
    fn from(v: Int32) -> Self {
        v.0
    }
}

impl sqlx::Type<sqlx::Sqlite> for Int32 {
    fn type_info() -> sqlx::sqlite::SqliteTypeInfo {
        <i32 as sqlx::Type<sqlx::Sqlite>>::type_info()
    }
    fn compatible(ty: &sqlx::sqlite::SqliteTypeInfo) -> bool {
        <i32 as sqlx::Type<sqlx::Sqlite>>::compatible(ty)
    }
}

impl<'r> sqlx::Decode<'r, sqlx::Sqlite> for Int32 {
    fn decode(value: sqlx::sqlite::SqliteValueRef<'r>) -> Result<Self, sqlx::error::BoxDynError> {
        <Option<i32> as sqlx::Decode<'r, sqlx::Sqlite>>::decode(value).map(Int32)
    }
}

impl sqlx::Type<sqlx::Postgres> for Int32 {
    fn type_info() -> sqlx::postgres::PgTypeInfo {
        <i64 as sqlx::Type<sqlx::Postgres>>::type_info()
    }
    fn compatible(ty: &sqlx::postgres::PgTypeInfo) -> bool {
        <i16 as sqlx::Type<sqlx::Postgres>>::compatible(ty)
            || <i32 as sqlx::Type<sqlx::Postgres>>::compatible(ty)
            || <i64 as sqlx::Type<sqlx::Postgres>>::compatible(ty)
    }
}

impl<'r> sqlx::Decode<'r, sqlx::Postgres> for Int32 {
    // sqlx's Postgres integer decode reads as many bytes as the value has, so
    // `i32`'s own decode takes an INT2, INT4 or INT8 — and refuses one out of
    // range rather than truncating it.
    fn decode(value: sqlx::postgres::PgValueRef<'r>) -> Result<Self, sqlx::error::BoxDynError> {
        <Option<i32> as sqlx::Decode<'r, sqlx::Postgres>>::decode(value).map(Int32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The whole point: a `?` that is *data* must survive.
    #[test]
    fn a_question_mark_inside_a_literal_is_not_a_placeholder() {
        assert_eq!(
            to_postgres("SELECT * FROM t WHERE title = 'why?' AND user_id = ?", Mode::Query),
            "SELECT * FROM t WHERE title = 'why?' AND user_id = $1"
        );
        // '' is an escaped quote, not the end of the literal.
        assert_eq!(
            to_postgres("SELECT * FROM t WHERE s = 'it''s ? really' AND a = ?", Mode::Query),
            "SELECT * FROM t WHERE s = 'it''s ? really' AND a = $1"
        );
        assert_eq!(to_postgres("SELECT '' , ?", Mode::Query), "SELECT '' , $1");
    }

    #[test]
    fn placeholders_are_numbered_in_order() {
        assert_eq!(
            to_postgres("WHERE a = ? AND b = ? AND c IN (?, ?)", Mode::Query),
            "WHERE a = $1 AND b = $2 AND c IN ($3, $4)"
        );
    }

    /// `?2` is one placeholder, not a placeholder and a digit.
    ///
    /// The bug this pins wrote `$12`, which is valid SQL binding the wrong
    /// parameter — found only when a real Postgres refused a query on a
    /// parameter number that did not exist.
    #[test]
    fn a_numbered_placeholder_keeps_its_number() {
        assert_eq!(
            to_postgres("WHERE a = ?1 AND b >= ?2 AND c >= ?2", Mode::Query),
            "WHERE a = $1 AND b >= $2 AND c >= $2"
        );
        // The real dashboard shape: reused, out of order, and 4 distinct.
        assert_eq!(
            to_postgres(
                "SUM(CASE WHEN t >= ?2 THEN 1 END), SUM(CASE WHEN t >= ?3 THEN 1 END) \
                 WHERE user_id = ?1 AND t >= ?4",
                Mode::Query
            ),
            "SUM(CASE WHEN t >= $2 THEN 1 END), SUM(CASE WHEN t >= $3 THEN 1 END) \
             WHERE user_id = $1 AND t >= $4"
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        );
        // Ten and above, so the digit run is read whole rather than one char.
        assert_eq!(to_postgres("?12 ?7", Mode::Query), "$12 $7");
        // Mixed, following SQLite's rule: a bare `?` is one past the largest so far.
        assert_eq!(to_postgres("?1 ? ?5 ?", Mode::Query), "$1 $2 $5 $6");
        // And a `?2` inside a literal is still data.
        assert_eq!(
            to_postgres("WHERE s = 'a?2b' AND x = ?1", Mode::Query),
            "WHERE s = 'a?2b' AND x = $1"
        );
    }

    #[test]
    fn comments_and_quoted_identifiers_are_left_alone() {
        assert_eq!(
            to_postgres("SELECT 1 -- is it ?\nWHERE a = ?", Mode::Query),
            "SELECT 1 -- is it ?\nWHERE a = $1"
        );
        assert_eq!(to_postgres("/* ? */ WHERE a = ?", Mode::Query), "/* ? */ WHERE a = $1");
        assert_eq!(
            to_postgres("SELECT \"weird?col\" WHERE a = ?", Mode::Query),
            "SELECT \"weird?col\" WHERE a = $1"
        );
    }

    /// SQLite's LIKE is ASCII case-insensitive and Postgres's is not, so a
    /// search that silently stops matching is the failure being prevented.
    #[test]
    fn like_becomes_ilike_but_only_as_a_whole_word() {
        assert_eq!(
            to_postgres("WHERE body_md LIKE ? ESCAPE '\\'", Mode::Query),
            "WHERE body_md ILIKE $1 ESCAPE '\\'"
        );
        assert_eq!(to_postgres("WHERE a like ?", Mode::Query), "WHERE a ILIKE $1");
        // Not a substring of an identifier, and not inside a literal.
        assert_eq!(
            to_postgres("SELECT unlike, likeness FROM t", Mode::Query),
            "SELECT unlike, likeness FROM t"
        );
        assert_eq!(to_postgres("WHERE s = 'LIKE'", Mode::Query), "WHERE s = 'LIKE'");
    }

    #[test]
    fn collate_nocase_folds_ascii_on_both_sides() {
        assert_eq!(
            to_postgres("SELECT id FROM users WHERE username = ? COLLATE NOCASE AND disabled = 0", Mode::Query),
            "SELECT id FROM users WHERE LOWER(username COLLATE \"C\") = LOWER($1 COLLATE \"C\") AND disabled = 0"
        );
        assert_eq!(
            to_postgres("WHERE u.username = ? COLLATE NOCASE\n AND x = ?", Mode::Query),
            "WHERE LOWER(u.username COLLATE \"C\") = LOWER($1 COLLATE \"C\")\n AND x = $2"
        );
        assert_eq!(
            to_postgres("ORDER BY r.artist COLLATE NOCASE, r.title COLLATE NOCASE", Mode::Query),
            "ORDER BY LOWER(r.artist COLLATE \"C\"), LOWER(r.title COLLATE \"C\")"
        );
        assert_eq!(
            to_postgres("ORDER BY u.username COLLATE NOCASE", Mode::Query),
            "ORDER BY LOWER(u.username COLLATE \"C\")"
        );
        // A shape it does not know is left for Postgres to refuse.
        assert_eq!(
            to_postgres("WHERE a < b COLLATE NOCASE", Mode::Query),
            "WHERE a < b COLLATE NOCASE"
        );
        assert_eq!(
            to_postgres("WHERE a <= b COLLATE NOCASE", Mode::Query),
            "WHERE a <= b COLLATE NOCASE"
        );
        // Every site in the tree is one of the two shapes.
        for (file, src) in
            [("patch.rs", include_str!("patch.rs")), ("physical.rs", include_str!("physical.rs"))]
        {
            for (_, _, lit) in super::super::guards::literals(src) {
                if lit.to_uppercase().contains("COLLATE NOCASE") {
                    let pg = to_postgres(&lit, Mode::Query);
                    assert!(!pg.to_uppercase().contains("NOCASE"), "{file}: {lit}\n→ {pg}");
                }
            }
        }
    }

    #[test]
    fn a_json_column_is_text_on_postgres() {
        assert_eq!(
            to_postgres("components JSON NOT NULL DEFAULT '[]',", Mode::Ddl),
            "components TEXT NOT NULL DEFAULT '[]',"
        );
        // Only the type word: a function name is not touched.
        assert_eq!(to_postgres("CHECK (json_valid(x))", Mode::Ddl), "CHECK (json_valid(x))");
    }

    #[test]
    fn json_each_over_an_array_column_becomes_json_array_elements_text() {
        assert_eq!(
            to_postgres("SELECT g.value FROM t, json_each(t.genres) g WHERE x = ?", Mode::Query),
            "SELECT g.value FROM t, json_array_elements_text(CAST(t.genres AS JSON)) g WHERE x = $1"
        );
        // Not a plain column: left alone.
        assert_eq!(to_postgres("json_each('[1]')", Mode::Query), "json_each('[1]')");
    }

    #[test]
    fn the_cover_pick_zero_pad_becomes_lpad() {
        assert_eq!(
            to_postgres("SELECT printf('%012d', timestamp) || CHAR(31) || x", Mode::Query),
            "SELECT LPAD(CAST(timestamp AS TEXT), 12, '0') || CHR(31) || x"
        );
        assert_eq!(
            to_postgres("SELECT printf('%012d', s.timestamp)", Mode::Query),
            "SELECT LPAD(CAST(s.timestamp AS TEXT), 12, '0')"
        );
        // Any other format is left for Postgres to refuse, loudly.
        assert_eq!(to_postgres("SELECT printf('%5d', n)", Mode::Query), "SELECT printf('%5d', n)");
        // The translated pick must sort the way SQLite's does.
        let pick = to_postgres(crate::db::COVER_PICK, Mode::Query);
        assert!(pick.contains("LPAD(CAST(timestamp AS TEXT), 12, '0')"), "{pick}");
        assert!(!pick.contains("printf"), "{pick}");
    }

    #[test]
    fn char_the_function_becomes_chr_and_a_type_would_not() {
        assert_eq!(
            to_postgres("SELECT a || CHAR(31) || b", Mode::Query),
            "SELECT a || CHR(31) || b"
        );
        // No `(` — a column type, left alone. (This schema has none, but the
        // rule is what makes the substitution safe to automate.)
        assert_eq!(to_postgres("name CHAR NOT NULL", Mode::Query), "name CHAR NOT NULL");
    }

    #[test]
    fn sqlite_rewriting_is_the_identity_and_does_not_allocate() {
        // Guards the frozen-behaviour promise: under the default build the
        // rewriter must not touch a single byte.
        // Deliberately not `scrobbles`: db::guards scans this file too, and a
        // fixture naming the real table would trip a guard that is working
        // correctly. Renaming the fixture beats excluding the file, which
        // would make it a permanent blind spot.
        let sql = "SELECT * FROM t WHERE user_id = ? AND title LIKE ? AND s = 'a?b'";
        if ACTIVE == Dialect::Sqlite {
            assert!(matches!(rewrite(sql), Cow::Borrowed(_)));
            assert_eq!(rewrite(sql), sql);
        }
    }

    #[test]
    fn ddl_types_map_and_the_autoincrement_phrase_wins_over_the_bare_word() {
        assert_eq!(
            to_postgres("id INTEGER PRIMARY KEY AUTOINCREMENT, n INTEGER", Mode::Ddl),
            "id BIGSERIAL PRIMARY KEY, n BIGINT"
        );
        assert_eq!(to_postgres("quality_score REAL", Mode::Ddl), "quality_score DOUBLE PRECISION");
        // Whitespace between the words of a phrase may be anything.
        assert_eq!(
            to_postgres("id INTEGER\n  PRIMARY  KEY\tAUTOINCREMENT", Mode::Ddl),
            "id BIGSERIAL PRIMARY KEY"
        );
        // A SQLite storage hint with nothing to translate to.
        assert_eq!(to_postgres(") WITHOUT ROWID", Mode::Ddl), ") ");
        // Already the same word in both, so untouched.
        assert_eq!(
            to_postgres("name TEXT NOT NULL, ok BOOLEAN DEFAULT FALSE", Mode::Ddl),
            "name TEXT NOT NULL, ok BOOLEAN DEFAULT FALSE"
        );
    }

    #[test]
    fn ddl_mapping_never_touches_a_literal_or_a_comment() {
        assert_eq!(
            to_postgres("kind TEXT CHECK (kind IN ('INTEGER', 'REAL'))", Mode::Ddl),
            "kind TEXT CHECK (kind IN ('INTEGER', 'REAL'))"
        );
        assert_eq!(
            to_postgres("-- an INTEGER here is prose\n  n INTEGER", Mode::Ddl),
            "-- an INTEGER here is prose\n  n BIGINT"
        );
        // And a column merely *named* like a type keeps its name.
        assert_eq!(to_postgres("integer_count INTEGER", Mode::Ddl), "integer_count BIGINT");
    }

    /// The type mapping is only safe because the DDL stays inside a small
    /// vocabulary. This fails the moment it grows a word nobody has decided
    /// about — a `BLOB`, a `DATETIME`, a `CURRENT_TIMESTAMP` default — rather
    /// than letting the schema quietly diverge between backends.
    #[test]
    fn the_schema_uses_no_word_the_translator_has_not_been_taught() {
        const KNOWN: &[&str] = &[
            // handled by DDL_PHRASES
            "INTEGER",
            "REAL",
            "AUTOINCREMENT",
            "OR",
            // Standard SQL, identical in both. The notes CHECK sums its targets
            // with CASE because Postgres will not add booleans.
            "CASE",
            // `REFERENCES … ON DELETE CASCADE` (v0.139.0: mbid_edits, match
            // reviews, session stats): the same clause in both, and SQLite
            // honours it because the pool turns foreign_keys on.
            "DELETE",
            "CASCADE",
            // `ON DELETE SET NULL` (recording feedback, #153), the same in both.
            "SET",
            "WHEN",
            "THEN",
            "ELSE",
            "END",
            "WITHOUT",
            "ROWID",
            // identical in both dialects
            "TEXT",
            "BOOLEAN",
            "TRUE",
            "FALSE",
            "NULL",
            "NOT",
            "DEFAULT",
            "UNIQUE",
            "PRIMARY",
            "KEY",
            "REFERENCES",
            "CHECK",
            "IN",
            "IS",
            "AND",
            "ON",
            "WHERE",
            "CREATE",
            "TABLE",
            "INDEX",
            "IF",
            "EXISTS",
            "DESC",
            "COALESCE",
            "LOWER",
            "TRIM",
            "JSON",
        ];
        let src = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/db/schema.rs"),
        )
        .expect("read schema.rs");
        let mut unknown: Vec<String> = Vec::new();
        for (_, _, lit) in super::super::guards::literals(&src) {
            if !lit.trim_start().to_uppercase().starts_with("CREATE") {
                continue;
            }
            // Strip `--` comments first: they are prose, and prose is full of
            // capitals (RFC, URL, NM/VG) that say nothing about the dialect.
            let sql: String = lit
                .lines()
                .map(|l| l.split("--").next().unwrap_or(""))
                .collect::<Vec<_>>()
                .join("\n");
            let mut word = String::new();
            for c in sql.chars().chain(std::iter::once(' ')) {
                if c.is_ascii_uppercase() || c == '_' {
                    word.push(c);
                } else {
                    if word.len() > 1 && !KNOWN.contains(&word.as_str()) {
                        unknown.push(word.clone());
                    }
                    word.clear();
                }
            }
        }
        unknown.sort();
        unknown.dedup();
        assert!(
            unknown.is_empty(),
            "schema.rs uses SQL words the DDL translator has not been taught: {unknown:?}.\n\
             Either add a mapping to DDL_PHRASES, or add the word to KNOWN if it \
             means the same thing in both dialects."
        );
    }

    #[test]
    fn a_ddl_blob_splits_into_statements_but_never_inside_a_literal() {
        assert_eq!(
            statements("CREATE TABLE a (x TEXT);\n CREATE TABLE b (y TEXT);\n"),
            vec!["CREATE TABLE a (x TEXT)", "CREATE TABLE b (y TEXT)"]
        );
        // A trailing semicolon yields no empty statement.
        assert_eq!(statements("CREATE TABLE a (x TEXT);"), vec!["CREATE TABLE a (x TEXT)"]);
        // A semicolon that is data must not split anything.
        assert_eq!(
            statements("INSERT INTO t VALUES ('a;b')"),
            vec!["INSERT INTO t VALUES ('a;b')"]
        );
        assert_eq!(
            statements("CREATE TABLE a (x TEXT) -- ; not here\n"),
            vec!["CREATE TABLE a (x TEXT) -- ; not here"]
        );
        assert!(statements("  \n ; \n ").is_empty());
    }

    #[test]
    fn a_build_accepts_only_the_urls_it_can_serve() {
        assert!(Dialect::Sqlite.accepts("sqlite:scrobbles.db"));
        assert!(Dialect::Sqlite.accepts("sqlite:/data/scrobbles.db?mode=rwc"));
        // The historical bare-path spelling still works.
        assert!(Dialect::Sqlite.accepts("scrobbles.db"));
        assert!(Dialect::Sqlite.accepts("/data/scrobbles.db"));
        assert!(!Dialect::Sqlite.accepts("postgres://u:p@host/db"));

        assert!(Dialect::Postgres.accepts("postgres://u:p@host/db"));
        assert!(Dialect::Postgres.accepts("postgresql://u:p@host/db"));
        assert!(!Dialect::Postgres.accepts("sqlite:scrobbles.db"));
        assert!(!Dialect::Postgres.accepts("scrobbles.db"));
    }
}
