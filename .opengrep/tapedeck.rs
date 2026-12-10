// Cases for tapedeck.yml: `opengrep test .opengrep`. Not compiled — Cargo
// never sees this directory. Every false positive the guard reports should end
// up here as an "ok" case, and every bug a rule exists for as a "ruleid" one.
//
// Rules limited by `paths:` (source-client-outside-egress, sql-outside-a-store,
// sink-outside-sinks-for-user) live in boundaries.yml and are not checked
// here: `opengrep test` ignores `paths:`, so their cases would fire wherever
// this file lives. It ignores `nosemgrep` too, so exceptions are not cases.

use reqwest::Client;

async fn clients() {
    // ruleid: reqwest-client-without-timeout
    let a = reqwest::Client::new();
    // ruleid: reqwest-client-without-timeout
    let b = reqwest::Client::builder().user_agent("x").build()?;
    // ok: reqwest-client-without-timeout
    let c = reqwest::Client::builder().timeout(T).user_agent("x").build()?;
    // ok: reqwest-client-without-timeout
    let c2 = reqwest::Client::builder().user_agent("x").timeout(T).build()?;
    // ruleid: reqwest-client-without-timeout
    let d = reqwest::get("https://example.org").await?;
    // ruleid: reqwest-client-without-timeout
    let e = Client::new();
    // ok: reqwest-client-without-timeout
    let f = Client::builder().timeout(T).build().expect("reqwest client");
}

async fn sql_text(Query(q): Query<Params>, db: &Db) {
    let rows = sqlx::query(&crate::sql!(&format!(
        "SELECT * FROM artists WHERE name = '{}' AND {}",
        // ruleid: sql-format-interpolates-a-value
        q.artist,
        // ok: sql-format-interpolates-a-value
        FIDELITY_KNOWN
    )))
    .fetch_all(&db.pool)
    .await?;
    // ok: sql-format-interpolates-a-value
    let fine = sqlx::query(&crate::sql!(&format!("SELECT {} FROM x WHERE {}", CHAIN_COLUMNS, FIDELITY_KNOWN)));

    let t = q.sort.clone();
    let s = format!("SELECT * FROM x ORDER BY {}", t);
    // ruleid: request-value-into-sql-text
    let r = sqlx::query(&crate::sql!(&s)).fetch_all(&db.pool).await?;

    let col = match q.sort.as_str() { "plays" => "plays", _ => "artist" };
    let s2 = format!("SELECT * FROM x ORDER BY {}", col);
    // ok: request-value-into-sql-text
    let r2 = sqlx::query(&crate::sql!(&s2)).fetch_all(&db.pool).await?;
}

async fn counting(db: &Db) {
    // ruleid: count-in-rust
    let n = sqlx::query(&crate::sql!("SELECT * FROM scrobbles WHERE user_id = ?")).fetch_all(&db.pool).await?.len();

    let rows: Vec<(String, i64)> = sqlx::query_as(&crate::sql!(
        "SELECT sa.artist_key, COUNT(*) FROM scrobble_artists sa GROUP BY sa.artist_key"
    ))
    .fetch_all(&db.pool)
    .await?;
    // ruleid: count-in-rust
    let total = rows.len();

    // ok: count-in-rust
    let k: i64 = sqlx::query_scalar(&crate::sql!("SELECT COUNT(*) FROM scrobbles")).fetch_one(&db.pool).await?;

    // A capped probe, not a whole-history read.
    let capped: Vec<(i64,)> = sqlx::query_as(&crate::sql!("SELECT id FROM scrobbles WHERE user_id = ? LIMIT ?"))
        .fetch_all(&db.pool)
        .await?;
    // ok: count-in-rust
    let more = capped.len() > cap;

    // A small per-user table, not the history.
    let devices: Vec<(i64,)> = sqlx::query_as(&crate::sql!("SELECT id FROM devices WHERE user_id = ?"))
        .fetch_all(&db.pool)
        .await?;
    // ok: count-in-rust
    let nd = devices.len();

    let found: Vec<(String,)> = sqlx::query_as(&crate::sql!("SELECT album FROM scrobbles WHERE user_id = ?"))
        .fetch_all(&db.pool)
        .await?;
    // ok: count-in-rust
    let mut out = Vec::with_capacity(found.len());
}

async fn handler(state: State<Arc<AppState>>, uid: i64) {
    // ruleid: db-read-error-becomes-empty
    let trend = state.db.artist_trend(uid, &name, tz).await.unwrap_or_default();
    // ruleid: db-read-error-becomes-empty
    let total = state.db.total_plays(uid).await.unwrap_or(0);
    // ruleid: db-read-error-becomes-empty
    let prefs = state.db.get_preferences(uid).await.ok();
    // ok: db-read-error-becomes-empty
    let trend = match state.db.artist_trend(uid, &name, tz).await {
        Ok(t) => t,
        Err(e) => return refused(StatusCode::INTERNAL_SERVER_ERROR, "Could not read that"),
    };
    // ok: db-read-error-becomes-empty
    let loved = state.db.is_loved(uid, id).await.or_warn("artist page: loved").unwrap_or(false);
    // ok: db-read-error-becomes-empty
    let entity = state.db.get_entity(id).await.or_warn("note: entity").flatten();
    // ruleid: db-read-error-becomes-empty
    let page = db.get_recent_scrobbles(uid, 5000, off).await.unwrap_or_default();
    // ruleid: db-read-error-becomes-empty
    let thresholds = self.db.scrobble_thresholds().await.unwrap_or_default();
    // ruleid: db-read-error-becomes-empty
    let sinks = crate::sinks::sinks_for_user(&state.db, uid, &url).await.unwrap_or_default();
    // ruleid: db-read-error-becomes-empty
    let sinks = sinks::sinks_for_user(db, uid, lb_url).await.unwrap_or_default();
    // ok: db-read-error-becomes-empty
    let body = resp.text().await.unwrap_or_default();
    // ok: db-read-error-becomes-empty
    let n = sock.read(&mut buf).await.unwrap_or(0);
}

async fn transactions(&self, pool: &Pool<Db>) {
    // ruleid: deferred-write-transaction
    let mut tx = self.pool.begin().await?;
    // ruleid: deferred-write-transaction
    let mut tx = pool.begin().await?;
    // ok: deferred-write-transaction
    let mut tx = crate::db::begin_write(&self.pool).await?;
}

pub async fn begin_write(pool: &Pool<Db>) -> Result<sqlx::Transaction<'static, Db>, sqlx::Error> {
    // ok: deferred-write-transaction
    pool.begin().await
}

fn logging() {
    // ruleid: log-crate-not-tracing
    log::info!("hi");
    // ok: log-crate-not-tracing
    tracing::info!("hi");
    // ruleid: print-outside-tests
    println!("hi");
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn t() {
        // ok: print-outside-tests
        println!("{}", 1);
        // ok: reqwest-client-without-timeout
        let c = reqwest::Client::new();
        // ok: deferred-write-transaction
        let tx = db.pool.begin().await.unwrap();
    }
}
