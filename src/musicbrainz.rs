// musicbrainz.rs - MusicBrainz metadata with 3-tier caching
use crate::db::Db;
use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use sqlx::{Pool, Postgres};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{RwLock, Semaphore};

/// How long (seconds) to cache a "not found" result before retrying the API.
const NEGATIVE_CACHE_TTL_SECS: i64 = 7 * 24 * 3600; // 7 days

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MusicBrainzMetadata {
    pub track_mbid: Option<String>,
    pub artist_mbid: Option<String>,
    pub album_mbid: Option<String>,
    pub track_title: String,
    pub artist_name: String,
    pub album_name: Option<String>,
    pub release_date: Option<String>,
    pub genres: Vec<String>,
    pub caa_id: Option<i64>,
    pub caa_release_mbid: Option<String>,
    pub fetched_at: i64,
}

#[derive(Debug, Clone)]
pub struct MusicBrainzConfig {
    pub api_base_url: String,
    pub user_agent: String,
    pub rate_limit_per_second: u32,
    pub postgres_url: Option<String>,
    pub enable_postgres: bool,
}

impl Default for MusicBrainzConfig {
    fn default() -> Self {
        Self {
            api_base_url: "https://musicbrainz.org/ws/2".to_string(),
            user_agent: user_agent_for(None),
            rate_limit_per_second: 1, // MusicBrainz rate limit
            postgres_url: None,
            enable_postgres: false,
        }
    }
}

/// MusicBrainz answered, and had nothing: the one `fetch_metadata` error that
/// is an answer. Every other error — a refusal for want of a contact, an open
/// breaker, a timeout, a 503 — means it was not asked or did not reply, and
/// says nothing about the track. The artwork backfill tombstoned on any error
/// until #106, so an instance without `MUSICBRAINZ_CONTACT` marked its whole
/// history "looked everywhere, nothing there" without asking anyone.
#[derive(Debug)]
pub struct NoResults(pub String);

impl std::fmt::Display for NoResults {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for NoResults {}

/// Is this `fetch_metadata` error MusicBrainz saying it has nothing?
pub fn is_no_results(e: &anyhow::Error) -> bool {
    e.is::<NoResults>()
}

/// The contact string an unconfigured instance carries, and the one
/// [`contact_is_placeholder`] refuses.
pub const UNCONFIGURED_CONTACT: &str = "no contact configured";

/// Build the `User-Agent` MusicBrainz asks every client to send.
///
/// **Derived from `CARGO_PKG_*`, never written out**, because it had been
/// written out three times — `Tapedeck/1.0` here, `Tapedeck/0.5.0` in
/// `config.rs` and `Tapedeck/0.10.0` in `tapedeck.toml.example` — on an
/// application that was at 0.101.0. A version string a human has to remember
/// to bump is one that is always wrong, and this one is sent to a service that
/// judges us by it.
pub fn user_agent_for(contact: Option<&str>) -> String {
    let contact = contact.map(str::trim).filter(|c| !c.is_empty()).unwrap_or(UNCONFIGURED_CONTACT);
    format!("{}/{} ( {} )", env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"), contact)
}

/// Which service a URL belongs to, for the breaker's key.
///
/// Cover Art Archive is tracked **separately from MusicBrainz** even though
/// both are MetaBrainz: they are different hosts, and on 2026-08-27 exactly one
/// address was denied. Folding them together would have taken artwork down for
/// a fault that never touched it.
fn service_name(url: &str) -> &'static str {
    if url.contains("coverartarchive.org") {
        "Cover Art Archive"
    } else {
        "MusicBrainz"
    }
}

/// How often a busy service is asked for one answer, and the longest wait it
/// may ask for in between. Longer than that, the lookup fails and the backfill
/// comes back to it.
const BUSY_TRIES: u32 = 4;
const BUSY_WAIT_MAX: Duration = Duration::from_secs(5);

/// How long a "too busy" answer asks to be left alone, when it says.
fn busy_for(resp: &reqwest::Response) -> Option<Duration> {
    let busy = matches!(
        resp.status(),
        reqwest::StatusCode::SERVICE_UNAVAILABLE | reqwest::StatusCode::TOO_MANY_REQUESTS
    );
    let secs = resp.headers().get(reqwest::header::RETRY_AFTER)?.to_str().ok()?.trim();
    busy.then(|| secs.parse().ok().map(Duration::from_secs)).flatten()
}

/// Does this `User-Agent` name somebody MusicBrainz could actually reach?
///
/// **This is what got the instance blocked** (2026-08-27). The shipped default
/// was `Tapedeck/1.0 ( your-email@example.com )` — a template nobody had
/// filled in — and MetaBrainz's policy is explicit that a client must identify
/// itself with real contact details and that ones which do not are blocked.
/// A placeholder is *worse* than a bare product name: it identifies an
/// unconfigured bot. Their edge then denied the address at the connection
/// level, which is why 48 hours of logs contain no HTTP status at all — the
/// server accepted each TCP connection and closed it without answering, on
/// port 80 as well as 443.
///
/// So this is the same rule the Every Noise scrape already follows — it
/// **refuses to start without an admin contact email**, on the grounds that a
/// made-up address is worse than none. That rule existed and this client did
/// not follow it.
///
/// Deliberately a check on the *contact*, not on the whole string: an operator
/// may set any product name they like, but `example.com` in it means nobody is
/// there.
pub fn contact_is_placeholder(user_agent: &str) -> bool {
    let ua = user_agent.to_ascii_lowercase();

    // No contact at all. MusicBrainz wants a URL or an email; a bare product
    // name tells them nothing about who to ask to stop.
    let has_contact = ua.contains('@') || ua.contains("http://") || ua.contains("https://");
    if !has_contact {
        return true;
    }

    // The template values this project and the wider world ship.
    const TEMPLATES: &[&str] = &[
        "example.com",
        "example.org",
        "example.net",
        "your-email",
        "your_email",
        "youremail",
        "yourname",
        "user@host",
        "changeme",
        "todo@",
        "foo@bar",
    ];
    TEMPLATES.iter().any(|t| ua.contains(t))
}

pub struct MusicBrainzClient {
    config: MusicBrainzConfig,
    sqlite_pool: Pool<Db>,
    postgres_pool: Option<Pool<Postgres>>,
    http_client: reqwest::Client,
    rate_limiter: Arc<RateLimiter>,
}

struct RateLimiter {
    semaphore: Semaphore,
    last_request: RwLock<Instant>,
    min_interval: Duration,
}

impl RateLimiter {
    fn new(requests_per_second: u32) -> Self {
        Self {
            semaphore: Semaphore::new(1),
            last_request: RwLock::new(Instant::now() - Duration::from_secs(10)),
            min_interval: Duration::from_millis(1000 / requests_per_second as u64),
        }
    }

    async fn acquire(&self) {
        let _permit = self.semaphore.acquire().await.unwrap();

        let mut last = self.last_request.write().await;
        let elapsed = last.elapsed();

        if elapsed < self.min_interval {
            let sleep_duration = self.min_interval - elapsed;
            tokio::time::sleep(sleep_duration).await;
        }

        *last = Instant::now();
    }
}

/// The MusicBrainz cache's tables. Apart from the client, because moving an
/// instance to another database (#193) needs the tables and nothing else.
pub async fn create_cache_tables(pool: &Pool<Db>) -> std::result::Result<(), sqlx::Error> {
    crate::db::run_ddl(
        pool,
        r#"
            CREATE TABLE IF NOT EXISTS musicbrainz_cache (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                track_mbid TEXT,
                artist_mbid TEXT,
                album_mbid TEXT,
                track_title TEXT NOT NULL,
                artist_name TEXT NOT NULL,
                album_name TEXT,
                release_date TEXT,
                genres TEXT,
                caa_id INTEGER,
                caa_release_mbid TEXT,
                fetched_at INTEGER NOT NULL,
                UNIQUE(track_title, artist_name, album_name)
            );

            CREATE INDEX IF NOT EXISTS idx_mb_cache_lookup
            ON musicbrainz_cache(track_title, artist_name, album_name);

            CREATE INDEX IF NOT EXISTS idx_mb_cache_mbid
            ON musicbrainz_cache(track_mbid, artist_mbid);

            -- ISRCs are keyed by recording and come from the **lookup**
            -- endpoint, not the search: `inc=` is silently ignored on
            -- `/recording?query=`, so asking there returns nothing and a
            -- backfill built on it would tombstone every track as "no ISRC"
            -- without ever really asking. Same shape as the language cache
            -- below, and for the same reason.
            CREATE TABLE IF NOT EXISTS mb_isrc_cache (
                recording_mbid TEXT PRIMARY KEY,
                isrcs TEXT,             -- JSON array; '[]' = looked up, none
                fetched_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS mb_language_cache (
                recording_mbid TEXT PRIMARY KEY,
                language TEXT,          -- NULL/'' = looked up, none found
                fetched_at INTEGER NOT NULL
            );

            -- Who a recording credits, from the lookup endpoint (the search
            -- keeps only the first artist). JSON `RecordingCredits`; an empty
            -- list is a real answer and the tombstone, like the ISRC cache.
            CREATE TABLE IF NOT EXISTS mb_credit_cache (
                recording_mbid TEXT PRIMARY KEY,
                credits TEXT NOT NULL,
                fetched_at INTEGER NOT NULL
            );

            -- A release's own credit and its release group. JSON `ReleaseInfo`.
            CREATE TABLE IF NOT EXISTS mb_release_cache (
                release_mbid TEXT PRIMARY KEY,
                info TEXT NOT NULL,
                fetched_at INTEGER NOT NULL
            );

            -- An artist's canonical name and band membership. JSON `ArtistInfo`.
            CREATE TABLE IF NOT EXISTS mb_artist_cache (
                artist_mbid TEXT PRIMARY KEY,
                info TEXT NOT NULL,
                fetched_at INTEGER NOT NULL
            );

            -- What the classifier knows about a recording, a work, a release
            -- or a release group (`classify::RecordingFacts` and friends), as
            -- JSON. `kind` is `recording`, `work`, `release` or `group`. An
            -- empty answer is a real one and is kept, like the caches above.
            CREATE TABLE IF NOT EXISTS mb_facts_cache (
                kind TEXT NOT NULL,
                mbid TEXT NOT NULL,
                body TEXT NOT NULL,
                fetched_at INTEGER NOT NULL,
                PRIMARY KEY (kind, mbid)
            );
            "#,
    )
    .await
}

impl MusicBrainzClient {
    pub async fn new(config: MusicBrainzConfig, sqlite_pool: Pool<Db>) -> Result<Self> {
        let postgres_pool = if config.enable_postgres {
            if let Some(ref pg_url) = config.postgres_url {
                Some(Pool::<Postgres>::connect(pg_url).await?)
            } else {
                None
            }
        } else {
            None
        };

        let rate_limiter = Arc::new(RateLimiter::new(config.rate_limit_per_second));

        Ok(Self {
            config,
            sqlite_pool,
            postgres_pool,
            // `timeout` is the whole request; `connect_timeout` bounds getting
            // off the ground. Without the second, a blackholed route holds a
            // lookup for the full thirty seconds — and these run inside the
            // engine tick, so that is thirty seconds of the deck being stale
            // for one unreachable host.
            http_client: crate::outbound::builder()
                .timeout(Duration::from_secs(30))
                .connect_timeout(Duration::from_secs(10))
                .build()?,
            rate_limiter,
        })
    }

    /// The one place an outbound MetaBrainz request is made.
    ///
    /// Five call sites used to each do `rate_limiter.acquire()` then build
    /// their own `get(...).header("User-Agent", ...).send()`, which meant the
    /// politeness contract had to be remembered five times and the breaker
    /// would have had to be added five times. It is a chokepoint now, for the
    /// reason `credited_artists` is one: a rule that decides whether we may
    /// talk to somebody at all belongs where the talking happens, so the sixth
    /// call site inherits it instead of having to know.
    ///
    /// Three things happen here, in this order, and the order matters:
    ///
    /// 1. **Refuse to call at all with a placeholder contact.** Costs nothing
    ///    and is the only one that prevents the block rather than surviving it.
    /// 2. **Ask the breaker.** An unreachable service is learned about once,
    ///    not once per track — on 2026-08-27 a single query was re-sent 155
    ///    times in 2h18m, and 39 distinct tracks accounted for 912 lookups.
    /// 3. **Only then pay the rate limiter's second.** That sleep is paid per
    ///    lookup whether or not it succeeds, so sleeping before a call we were
    ///    always going to skip is the pure waste that made the backfill block
    ///    take four minutes.
    ///
    /// `Ok` is recorded on the breaker for any *answer*, including a 404 or a
    /// search that matched nothing: the service is plainly alive, and counting
    /// "MusicBrainz has never heard of this track" as an outage would open the
    /// breaker on a library it simply does not cover.
    async fn api_get(&self, url: &str) -> Result<reqwest::Response> {
        // A replica shares a public address with the instance it copied, and
        // MetaBrainz blocks by IP at the connection level with no status code
        // to say so — the 2026-08-27 outage. The cache still answers; the
        // network does not get asked twice for the same history.
        if crate::replica::is_replica() {
            return Err(anyhow!(
                "replica mode: not asking {} — the authoritative instance owns \
                 the enrichment budget for this address",
                service_name(url)
            ));
        }
        if contact_is_placeholder(&self.config.user_agent) {
            return Err(anyhow!(
                "refusing to call {} with a placeholder User-Agent ({}) — \
                 set MUSICBRAINZ_CONTACT to an email or URL they can reach",
                service_name(url),
                self.config.user_agent
            ));
        }

        let service = service_name(url);
        if let Some(left) = crate::sinks::health().skip_for(service) {
            return Err(anyhow!("{} is being skipped for another {}s", service, left.as_secs()));
        }

        // MusicBrainz sheds load for everybody at once: on 2026-12-25 it turned
        // away two requests in three, each with `Retry-After: 1`. Asking again
        // after that long is what it documents, and a lookup needs several
        // answers in a row, so giving up on the first left nearly every new
        // listen to a later pass. The rate limiter is paid each time.
        for _ in 1..BUSY_TRIES {
            let resp = self.api_ask(service, url).await?;
            match busy_for(&resp) {
                Some(wait) if wait <= BUSY_WAIT_MAX => tokio::time::sleep(wait).await,
                _ => return Ok(resp),
            }
        }
        self.api_ask(service, url).await
    }

    /// One request, for [`Self::api_get`].
    async fn api_ask(&self, service: &str, url: &str) -> Result<reqwest::Response> {
        self.rate_limiter.acquire().await;

        // Cover Art Archive requests are the cover-art worker's; everything
        // else here is MusicBrainz enrichment.
        let worker = if service == "MusicBrainz" {
            crate::heartbeat::Worker::MusicBrainz
        } else {
            crate::heartbeat::Worker::Artwork
        };
        match self.http_client.get(url).header("User-Agent", &self.config.user_agent).send().await {
            Ok(resp) => {
                crate::sinks::health().record_ok(service);
                let status = resp.status();
                // MusicBrainz answers a client over its rate with 503, and
                // says nothing about how long; 429 is what anything else says.
                if status == reqwest::StatusCode::SERVICE_UNAVAILABLE
                    || status == reqwest::StatusCode::TOO_MANY_REQUESTS
                {
                    let wait = resp
                        .headers()
                        .get(reqwest::header::RETRY_AFTER)
                        .and_then(|v| v.to_str().ok())
                        .and_then(|v| v.trim().parse::<u64>().ok());
                    crate::heartbeat::rate_limited(
                        worker,
                        format!("{service} answered {}", status.as_u16()),
                        wait,
                    );
                } else if status.is_server_error() {
                    crate::heartbeat::error(worker, format!("{service} answered {status}"));
                }
                Ok(resp)
            }
            Err(e) => {
                // The cause chain, not just `{}`. Bare Display on a reqwest
                // error is `error sending request for url (...)` for a DNS
                // failure, a refused connection and a TLS handshake that was
                // cut off alike — and it was the third of those all along.
                // Two days of logs said nothing that could tell them apart.
                let detail = crate::logging::error_chain(&e);
                crate::sinks::health().record_failure(service, &detail);
                crate::heartbeat::error(worker, format!("{service}: {detail}"));
                Err(anyhow!("{}", detail))
            }
        }
    }

    /// Main entry point - fetches metadata with 3-tier strategy
    /// Track/artist pairs this client has already asked about and found
    /// nothing for, while that answer is still current.
    ///
    /// **Lives here because the cache does.** `musicbrainz_cache` is in the
    /// client's own database — `SQLITE_DB_PATH`, default `./tapedeck.db` —
    /// which is a *different file* from the listens (`DATABASE_URL`,
    /// `scrobbles.db`). A query in `db.rs` joining `scrobbles` to this table
    /// cannot work and does not fail loudly: the table simply is not there.
    ///
    /// Returned as a set for the caller to fold against its own rows, which is
    /// the only shape a two-database question has.
    pub async fn negative_track_keys(&self) -> std::collections::HashSet<(String, String)> {
        let cutoff = chrono::Utc::now().timestamp() - NEGATIVE_CACHE_TTL_SECS;
        let rows: Vec<(String, String)> = sqlx::query_as(&crate::sql!(
            "SELECT track_title, artist_name
               FROM musicbrainz_cache
              WHERE track_mbid IS NULL AND fetched_at > ?",
        ))
        .bind(cutoff)
        .fetch_all(&self.sqlite_pool)
        .await
        .unwrap_or_default();
        // Folded here, not by `LOWER`: the callers compare against names they
        // folded in Rust, and SQLite's touches ASCII only, so "Ólafur Arnalds"
        // was never recognised as asked and was asked again every round (#195).
        rows.into_iter().map(|(t, a)| (t.trim().to_lowercase(), a.trim().to_lowercase())).collect()
    }

    pub async fn fetch_metadata(
        &self,
        track_title: &str,
        artist_name: &str,
        album_name: Option<&str>,
    ) -> Result<MusicBrainzMetadata> {
        // Tier 1: Check SQLite cache (includes negative cache entries)
        if let Some(cached) = self.get_from_sqlite(track_title, artist_name, album_name).await? {
            if cached.track_mbid.is_none() {
                // Negative cache hit — return the error without hitting the API
                tracing::debug!(
                    "Skipping API call (negative cache): {} - {}",
                    artist_name,
                    track_title
                );
                return Err(NoResults(format!(
                    "No results found for {} - {} (cached)",
                    artist_name, track_title
                ))
                .into());
            }
            tracing::debug!("Cache hit (SQLite) for: {} - {}", artist_name, track_title);
            return Ok(cached);
        }

        // Tier 2: Check PostgreSQL dump (if enabled)
        if self.postgres_pool.is_some() {
            // An error here (the mirror down, a query it refuses) is a miss,
            // not the lookup's answer: with `?` it stopped tier 3 too, so a
            // mirror outage stopped all name-based enrichment.
            match self.get_from_postgres(track_title, artist_name, album_name).await {
                Ok(Some(pg_data)) => {
                    tracing::debug!(
                        "Cache hit (PostgreSQL) for: {} - {}",
                        artist_name,
                        track_title
                    );
                    // Store in SQLite for faster future access
                    self.store_in_sqlite(&pg_data, (track_title, artist_name, album_name)).await?;
                    return Ok(pg_data);
                }
                Ok(None) => {}
                Err(e) => tracing::warn!(
                    "local MusicBrainz database failed for {artist_name} – {track_title}, asking the API: {e}"
                ),
            }
        }

        // Tier 3: Fetch from MusicBrainz API with rate limiting
        tracing::debug!("Fetching from MusicBrainz API: {} - {}", artist_name, track_title);
        let api_data = self.fetch_from_api(track_title, artist_name, album_name).await?;

        // Cache the result
        self.store_in_sqlite(&api_data, (track_title, artist_name, album_name)).await?;

        Ok(api_data)
    }

    /// Batch fetch for multiple tracks with rate limiting
    pub async fn fetch_metadata_batch(
        &self,
        tracks: Vec<(&str, &str, Option<&str>)>,
    ) -> Vec<Result<MusicBrainzMetadata>> {
        let mut results = Vec::new();

        for (track_title, artist_name, album_name) in tracks {
            let result = self.fetch_metadata(track_title, artist_name, album_name).await;
            results.push(result);
        }

        results
    }

    // ========== TIER 1: SQLite Cache ==========

    async fn get_from_sqlite(
        &self,
        track_title: &str,
        artist_name: &str,
        album_name: Option<&str>,
    ) -> Result<Option<MusicBrainzMetadata>> {
        // The statement is chosen first and bound to a name, because a query
        // built inside an `if` borrows a translated `Cow` that dies with the
        // branch — see `crate::sql!`.
        let stmt = if album_name.is_some() {
            crate::sql!(
                r#"
                SELECT * FROM musicbrainz_cache
                WHERE LOWER(track_title) = LOWER($1)
                  AND LOWER(artist_name) = LOWER($2)
                  AND LOWER(album_name) = LOWER($3)
                ORDER BY fetched_at DESC
                LIMIT 1
                "#
            )
        } else {
            crate::sql!(
                r#"
                SELECT * FROM musicbrainz_cache
                WHERE LOWER(track_title) = LOWER($1)
                  AND LOWER(artist_name) = LOWER($2)
                  AND album_name IS NULL
                ORDER BY fetched_at DESC
                LIMIT 1
                "#
            )
        };
        let mut query =
            sqlx::query_as::<_, MusicBrainzMetadataRow>(&stmt).bind(track_title).bind(artist_name);
        if let Some(album) = album_name {
            query = query.bind(album);
        }

        match query.fetch_optional(&self.sqlite_pool).await? {
            Some(row) => {
                let metadata: MusicBrainzMetadata = row.into();
                // Check if this is a negative cache entry (no track MBID found)
                if metadata.track_mbid.is_none() {
                    let now = chrono::Utc::now().timestamp();
                    if now - metadata.fetched_at > NEGATIVE_CACHE_TTL_SECS {
                        // Stale negative entry — allow a retry
                        tracing::debug!(
                            "Negative cache expired for: {} - {}",
                            artist_name,
                            track_title
                        );
                        return Ok(None);
                    }
                    // Fresh negative entry — return it to skip the API call
                    tracing::debug!("Negative cache hit for: {} - {}", artist_name, track_title);
                }
                Ok(Some(metadata))
            }
            None => Ok(None),
        }
    }

    /// Cache a lookup **under the key it was asked for**.
    ///
    /// This used to key on `metadata.track_title/artist_name/album_name`, which
    /// `fetch_from_api` fills with MusicBrainz's *canonical* strings — so a
    /// successful lookup was filed under a name the caller had never used and
    /// could not produce again. Every call therefore missed its own cache and
    /// re-queried the API: submitting "Selected Ambient Works 85-92" cached it
    /// under "Selected Ambient Works 85–92" (en dash), and the next lookup for
    /// the same listen went back out to the network.
    ///
    /// Nothing reads the canonical names back out — consumers want the MBIDs,
    /// the release date and the genres — so keying on the query loses nothing
    /// and makes the cache actually cache.
    async fn store_in_sqlite(
        &self,
        metadata: &MusicBrainzMetadata,
        key: (&str, &str, Option<&str>),
    ) -> Result<()> {
        let genres_json = serde_json::to_string(&metadata.genres)?;

        sqlx::query(&crate::sql!(
            r#"
            INSERT INTO musicbrainz_cache (
                track_mbid, artist_mbid, album_mbid,
                track_title, artist_name, album_name,
                release_date, genres, caa_id, caa_release_mbid, fetched_at
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
            ON CONFLICT(track_title, artist_name, album_name)
            DO UPDATE SET
                track_mbid = EXCLUDED.track_mbid,
                artist_mbid = EXCLUDED.artist_mbid,
                album_mbid = EXCLUDED.album_mbid,
                release_date = EXCLUDED.release_date,
                genres = EXCLUDED.genres,
                caa_id = EXCLUDED.caa_id,
                caa_release_mbid = EXCLUDED.caa_release_mbid,
                fetched_at = EXCLUDED.fetched_at
            "#,
        ))
        .bind(&metadata.track_mbid)
        .bind(&metadata.artist_mbid)
        .bind(&metadata.album_mbid)
        .bind(key.0)
        .bind(key.1)
        .bind(key.2)
        .bind(&metadata.release_date)
        .bind(genres_json)
        .bind(metadata.caa_id)
        .bind(&metadata.caa_release_mbid)
        .bind(metadata.fetched_at)
        .execute(&self.sqlite_pool)
        .await?;

        Ok(())
    }

    // ========== TIER 2: PostgreSQL Dump ==========

    async fn get_from_postgres(
        &self,
        track_title: &str,
        artist_name: &str,
        // The Postgres dump query matches on recording + artist only; kept for
        // signature parity with the other tiers.
        _album_name: Option<&str>,
    ) -> Result<Option<MusicBrainzMetadata>> {
        let pool = match &self.postgres_pool {
            Some(p) => p,
            None => return Ok(None),
        };

        // MusicBrainz's gid columns are uuid, which sqlx will not decode into
        // a String: without the casts every row found was a decode error, and
        // the `?` below made that the whole lookup's answer, so with a mirror
        // configured nothing was identified by name at all.
        let result = sqlx::query_as::<_, PostgresMBRow>(&crate::sql!(
            r#"
            SELECT
                r.gid::text as recording_gid,
                r.name as recording_name,
                ar.gid::text as artist_gid,
                ar.name as artist_name,
                rel.gid::text as release_gid,
                rel.name as release_name,
                -- The release's earliest event, as the API's `date` is: a
                -- country's or the unknown-country one, YYYY[-MM[-DD]]. Without
                -- it a listen identified here never got a year, and the year
                -- backfill tombstoned it with 0 (#136).
                (SELECT lpad(e.date_year::text, 4, '0')
                        || COALESCE('-' || lpad(e.date_month::text, 2, '0'), '')
                        || COALESCE('-' || lpad(e.date_day::text, 2, '0'), '')
                   FROM (SELECT date_year, date_month, date_day
                           FROM release_country WHERE release = rel.id
                         UNION ALL
                         SELECT date_year, date_month, date_day
                           FROM release_unknown_country WHERE release = rel.id) e
                  WHERE e.date_year IS NOT NULL
                  ORDER BY e.date_year, e.date_month NULLS LAST, e.date_day NULLS LAST
                  LIMIT 1) as release_date
            FROM recording r
            JOIN artist_credit ac ON r.artist_credit = ac.id
            JOIN artist_credit_name acn ON ac.id = acn.artist_credit
            JOIN artist ar ON acn.artist = ar.id
            LEFT JOIN track t ON t.recording = r.id
            LEFT JOIN medium m ON t.medium = m.id
            LEFT JOIN release rel ON m.release = rel.id
            WHERE LOWER(r.name) = LOWER($1)
              AND LOWER(ar.name) = LOWER($2)
            LIMIT 1
            "#,
        ))
        .bind(track_title)
        .bind(artist_name)
        .fetch_optional(pool)
        .await?;

        match result {
            Some(row) => Ok(Some(MusicBrainzMetadata {
                track_mbid: Some(row.recording_gid),
                artist_mbid: Some(row.artist_gid),
                album_mbid: row.release_gid,
                track_title: row.recording_name,
                artist_name: row.artist_name,
                album_name: row.release_name,
                release_date: row.release_date,
                genres: Vec::new(),
                caa_id: None,
                caa_release_mbid: None,
                fetched_at: chrono::Utc::now().timestamp(),
            })),
            None => Ok(None),
        }
    }

    // ========== TIER 3: MusicBrainz API ==========

    /// One recording search, as `crate::matcher` plans it.
    async fn search_recordings(&self, q: &crate::matcher::Query) -> Result<Vec<MBRecording>> {
        use crate::matcher::lucene;
        let mut query = format!(r#"recording:"{}""#, lucene(&q.title));
        if let Some(a) = &q.artist {
            query.push_str(&format!(r#" AND artist:"{}""#, lucene(a)));
        }
        let url = format!(
            "{}/recording?query={}&fmt=json&limit=10&inc=releases+artist-credits",
            self.config.api_base_url,
            urlencoding::encode(&query)
        );
        let response = self.api_get(&url).await?;
        if !response.status().is_success() {
            return Err(anyhow!("MusicBrainz API error: {}", response.status()));
        }
        Ok(response.json::<MBApiResponse>().await?.recordings)
    }

    /// Who made a song only its title, album and length are known of.
    ///
    /// Answers a name only when every recording that fits (this title, on
    /// this album, this long) is credited to the same people: a title alone
    /// belongs to dozens of artists. Otherwise the candidates, for a person.
    pub async fn who_made(
        &self,
        title: &str,
        album: Option<&str>,
        duration_secs: Option<i64>,
    ) -> Result<(Option<String>, Vec<crate::db::reviews::ReviewCandidate>)> {
        use crate::matcher::{key, lucene, name_similarity, strip_decorations};
        // Apple appends the kind of release to its name.
        let album = album.map(|a| {
            let a = a.trim();
            a.strip_suffix(" - Single").or_else(|| a.strip_suffix(" - EP")).unwrap_or(a)
        });
        let mut query = format!(r#"recording:"{}""#, lucene(&strip_decorations(title).0));
        if let Some(a) = album {
            query.push_str(&format!(r#" AND release:"{}""#, lucene(&strip_decorations(a).0)));
        }
        let url = format!(
            "{}/recording?query={}&fmt=json&limit=25&inc=releases+artist-credits",
            self.config.api_base_url,
            urlencoding::encode(&query)
        );
        let response = self.api_get(&url).await?;
        if !response.status().is_success() {
            return Err(anyhow!("MusicBrainz API error: {}", response.status()));
        }
        let found = response.json::<MBApiResponse>().await?.recordings;
        Ok(judge_makers(found, title, album, duration_secs, &key, &name_similarity))
    }

    /// Tier 3: ask MusicBrainz, the way `crate::matcher` says — as sent, then
    /// without edition decoration, then by each credited artist, then by
    /// title alone — scoring every recording any search returns against what
    /// the listen says. At most three searches, stopping at the first
    /// confident answer. A confident answer is used; a close one becomes a
    /// review (`match_reviews`, kind `recording`) and the lookup answers "no
    /// result" until a person picks; nothing close is the negative cache, as
    /// before.
    async fn fetch_from_api(
        &self,
        track_title: &str,
        artist_name: &str,
        album_name: Option<&str>,
    ) -> Result<MusicBrainzMetadata> {
        self.fetch_from_api_timed(track_title, artist_name, album_name, None).await
    }

    pub(crate) async fn fetch_from_api_timed(
        &self,
        track_title: &str,
        artist_name: &str,
        album_name: Option<&str>,
        duration_secs: Option<i64>,
    ) -> Result<MusicBrainzMetadata> {
        use crate::matcher::{decide, plan, score, Candidate, Verdict, Wanted};
        let wanted = Wanted {
            title: track_title.to_string(),
            artist: artist_name.to_string(),
            album: album_name.map(str::to_string),
            duration_secs,
        };
        let mut seen: Vec<(MBRecording, f64, Vec<String>, u8)> = Vec::new();
        let mut verdict = Verdict::Miss;
        for q in plan(&wanted).into_iter().take(3) {
            let found = self.search_recordings(&q).await?;
            for r in found {
                if seen.iter().any(|(s, ..)| s.id == r.id) {
                    continue;
                }
                let release = best_release(&r, album_name);
                let c = Candidate {
                    title: r.title.clone(),
                    artists: r.artist_credit.iter().map(|a| a.name.clone()).collect(),
                    album: release.map(|x| x.title.clone()),
                    duration_secs: r.length.map(|ms| (ms + 500) / 1000),
                };
                let (s, why) = score(&wanted, &c);
                seen.push((r, s, why, q.tier));
            }
            verdict = decide(seen.iter().enumerate().map(|(i, (_, s, ..))| (i, *s)).collect());
            if matches!(verdict, Verdict::Accept(..)) {
                break;
            }
        }
        // Only the search as sent is used unasked. What a looser search
        // found — without the edition tail, under one credited artist, by
        // title alone — waits for a person (#163).
        if let Verdict::Accept(i, s) = verdict {
            if seen[i].3 > 0 {
                let mut top: Vec<(usize, f64)> = seen
                    .iter()
                    .enumerate()
                    .filter(|(_, (_, s, ..))| *s >= crate::matcher::SHOW)
                    .map(|(j, (_, s, ..))| (j, *s))
                    .collect();
                top.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
                top.truncate(8);
                debug_assert!(top.iter().any(|(j, _)| *j == i), "the accepted one scored {s}");
                verdict = Verdict::Review(top);
            }
        }

        if matches!(verdict, Verdict::Accept(..)) {
            crate::heartbeat::hit(crate::heartbeat::Worker::MusicBrainz);
        } else {
            crate::heartbeat::miss(crate::heartbeat::Worker::MusicBrainz);
        }
        match verdict {
            Verdict::Accept(i, s) => {
                let (recording, _, _, tier) = &seen[i];
                if *tier > 0 {
                    tracing::debug!(
                        "🔎 MusicBrainz: \"{artist_name} – {track_title}\" found at tier {tier} ({s:.2})"
                    );
                }
                let release = best_release(recording, album_name);
                let album_mbid = release.map(|r| r.id.clone());
                let (caa_id, caa_release_mbid) = if let Some(ref release_mbid) = album_mbid {
                    self.fetch_cover_art_info(release_mbid).await.unwrap_or((None, None))
                } else {
                    (None, None)
                };
                Ok(MusicBrainzMetadata {
                    track_mbid: Some(recording.id.clone()),
                    artist_mbid: recording
                        .artist_credit
                        .first()
                        .and_then(|ac| ac.artist.as_ref())
                        .map(|a| a.id.clone()),
                    album_mbid,
                    track_title: recording.title.clone(),
                    artist_name: recording
                        .artist_credit
                        .first()
                        .map(|ac| ac.name.clone())
                        .unwrap_or_else(|| artist_name.to_string()),
                    album_name: release.map(|r| r.title.clone()),
                    release_date: release.and_then(|r| r.date.clone()),
                    genres: recording.tags.iter().map(|t| t.name.clone()).collect(),
                    caa_id,
                    caa_release_mbid,
                    fetched_at: chrono::Utc::now().timestamp(),
                })
            }
            other => {
                if let Verdict::Review(top) = other {
                    let candidates: Vec<crate::db::reviews::ReviewCandidate> = top
                        .into_iter()
                        .map(|(i, s)| {
                            let (r, _, why, _) = &seen[i];
                            let release = best_release(r, album_name);
                            crate::db::reviews::ReviewCandidate {
                                mbid: r.id.clone(),
                                title: r.title.clone(),
                                artist: r
                                    .artist_credit
                                    .iter()
                                    .map(|a| a.name.as_str())
                                    .collect::<Vec<_>>()
                                    .join(", "),
                                album: release.map(|x| x.title.clone()),
                                release_mbid: release.map(|x| x.id.clone()),
                                date: release.and_then(|x| x.date.clone()),
                                country: release.and_then(|x| x.country.clone()),
                                format: None,
                                track_count: None,
                                length_secs: r.length.map(|ms| (ms + 500) / 1000),
                                score: s,
                                why: why.clone(),
                            }
                        })
                        .collect();
                    if let Err(e) = self.record_review(artist_name, track_title, &candidates).await
                    {
                        tracing::warn!("Failed to record a match review: {e}");
                    }
                }
                // Store a negative-cache sentinel so we don't re-query this every cycle
                let negative = MusicBrainzMetadata {
                    track_mbid: None,
                    artist_mbid: None,
                    album_mbid: None,
                    track_title: track_title.to_string(),
                    artist_name: artist_name.to_string(),
                    album_name: album_name.map(|s| s.to_string()),
                    release_date: None,
                    genres: Vec::new(),
                    caa_id: None,
                    caa_release_mbid: None,
                    fetched_at: chrono::Utc::now().timestamp(),
                };
                // Best-effort cache — don't fail the whole call if this errors
                if let Err(e) =
                    self.store_in_sqlite(&negative, (track_title, artist_name, album_name)).await
                {
                    tracing::warn!("Failed to store negative cache entry: {}", e);
                }
                Err(NoResults(format!("No results found for {} - {}", artist_name, track_title))
                    .into())
            }
        }
    }

    /// A recording review, in the same database as the listens (the cache
    /// shares its pool): see `db::reviews`.
    async fn record_review(
        &self,
        artist: &str,
        title: &str,
        candidates: &[crate::db::reviews::ReviewCandidate],
    ) -> Result<()> {
        sqlx::query(&crate::sql!(
            "INSERT INTO match_reviews
                 (kind, artist_key, album_key, title_key, artist, album, title, candidates, created_at)
             VALUES ('recording', ?, '', ?, ?, NULL, ?, ?, ?)
             ON CONFLICT (kind, artist_key, album_key, title_key)
             DO UPDATE SET candidates = excluded.candidates"
        ))
        .bind(crate::db::reviews::key(artist))
        .bind(crate::db::reviews::key(title))
        .bind(artist.trim())
        .bind(title.trim())
        .bind(serde_json::to_string(candidates)?)
        .bind(chrono::Utc::now().timestamp())
        .execute(&self.sqlite_pool)
        .await?;
        Ok(())
    }

    /// Fetch Cover Art Archive info for a release
    async fn fetch_cover_art_info(
        &self,
        release_mbid: &str,
    ) -> Result<(Option<i64>, Option<String>)> {
        Ok(match self.cover_art(release_mbid).await? {
            Some((id, mbid)) => (Some(id), Some(mbid)),
            None => (None, None),
        })
    }

    /// The Cover Art Archive's front image for a release: `Ok(None)` only
    /// when the archive *answered* that it has none (404, or no images).
    /// Anything else that isn't an answer (a 5xx, a rate limit, a refusal) is
    /// an error, so the caller can tell "no cover" from "could not ask".
    pub async fn cover_art(&self, release_mbid: &str) -> Result<Option<(i64, String)>> {
        let url = format!("https://coverartarchive.org/release/{}", release_mbid);

        let response = self.api_get(&url).await?;

        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !response.status().is_success() {
            return Err(anyhow!("Cover Art Archive answered {}", response.status()));
        }

        let caa_response: CAAResponse = response.json().await?;

        let front_image = caa_response
            .images
            .iter()
            .find(|img| img.front)
            .or_else(|| caa_response.images.first());

        Ok(front_image.map(|image| (image.id, Self::extract_mbid_from_url(&caa_response.release))))
    }

    fn extract_mbid_from_url(url_or_mbid: &str) -> String {
        if url_or_mbid.starts_with("http://") || url_or_mbid.starts_with("https://") {
            url_or_mbid.rsplit('/').next().unwrap_or(url_or_mbid).to_string()
        } else {
            url_or_mbid.to_string()
        }
    }

    pub async fn initialize_schema(&self) -> Result<()> {
        create_cache_tables(&self.sqlite_pool).await?;
        Ok(())
    }

    /// Resolve the language of a recording via its linked MusicBrainz *work*.
    /// Postgres dump first (instant, local), then the API (rate-limited), cached
    /// by recording MBID. Returns `Ok(None)` when no work-language is available;
    /// the negative result is cached too so we don't re-query.
    /// An artist's genre tags from MusicBrainz.
    ///
    /// Recording-level tags are the more precise answer and are tried first by
    /// the caller, but they are **sparse and unstable**: the recording search
    /// takes `limit=1` against a ranking that is not deterministic, so for a
    /// track with many recordings (originals, remasters, live versions) which
    /// one comes back — and therefore whether it carries tags at all — varies
    /// between identical calls. Measured: "Xtal" by Aphex Twin returned seven
    /// tags on one run and none on the next.
    ///
    /// Artist tags do not have that problem. There is one artist, the search
    /// finds it, and MusicBrainz's taggers work at this level far more than at
    /// the recording level — every artist checked came back with six to eight.
    /// A genre is more an artist's property than one recording's anyway.
    ///
    /// One call per *artist*, and the caller caches it, so this costs a handful
    /// of lookups for a whole library rather than one per listen.
    pub async fn fetch_artist_tags(&self, artist_name: &str) -> Result<Vec<String>> {
        #[derive(Deserialize)]
        struct Resp {
            #[serde(default)]
            artists: Vec<Entry>,
        }
        #[derive(Deserialize)]
        struct Entry {
            #[serde(default)]
            tags: Vec<Tag>,
        }
        #[derive(Deserialize)]
        struct Tag {
            name: String,
            #[serde(default)]
            count: i64,
        }

        let query = format!(r#"artist:"{}""#, artist_name.replace('"', ""));
        let url = format!(
            "{}/artist?query={}&fmt=json&limit=1",
            self.config.api_base_url,
            urlencoding::encode(&query)
        );
        let resp = self.api_get(&url).await?;
        if !resp.status().is_success() {
            return Err(anyhow!("MusicBrainz artist search returned {}", resp.status()));
        }
        let body: Resp = resp.json().await?;
        let Some(entry) = body.artists.first() else {
            return Ok(Vec::new());
        };

        // Tags are folksonomy, so a single downvoted tag is noise. Anything with
        // a non-positive count is dropped, and the rest are ordered by how many
        // people agreed.
        let mut tags: Vec<(i64, String)> = entry
            .tags
            .iter()
            .filter(|t| t.count > 0)
            .map(|t| (t.count, t.name.trim().to_lowercase()))
            .filter(|(_, n)| !n.is_empty())
            .collect();
        tags.sort_by(|a, b| b.0.cmp(&a.0));
        tags.dedup_by(|a, b| a.1 == b.1);
        Ok(tags.into_iter().take(6).map(|(_, n)| n).collect())
    }

    /// Every ISRC MusicBrainz holds for a recording.
    ///
    /// **The lookup endpoint, not the search.** `inc=` is silently ignored on
    /// `/recording?query=`: the response simply has no `isrcs` key and parses
    /// perfectly, so a backfill built on the search writes "this recording has
    /// no ISRC" for everything without ever having asked. That was caught by
    /// checking a track that demonstrably has one, and it is the same shape as
    /// every other silent-field bug in this codebase — nothing errors, the
    /// answer is just always empty.
    ///
    /// Keyed and cached by recording MBID, so a track played fifty times costs
    /// one request. `[]` is stored when there genuinely is none, which is a
    /// common and legitimate answer — the tombstone that stops it being asked
    /// forever against a rate-limited service.
    pub async fn fetch_recording_isrcs(&self, recording_mbid: &str) -> Result<Vec<String>> {
        let cached: Option<(Option<String>,)> = sqlx::query_as(&crate::sql!(
            "SELECT isrcs FROM mb_isrc_cache WHERE recording_mbid = ?",
        ))
        .bind(recording_mbid)
        .fetch_optional(&self.sqlite_pool)
        .await
        .unwrap_or(None);
        if let Some((raw,)) = cached {
            return Ok(raw
                .as_deref()
                .and_then(|j| serde_json::from_str::<Vec<String>>(j).ok())
                .unwrap_or_default());
        }

        let url = format!(
            "{}/recording/{}?inc=isrcs&fmt=json",
            self.config.api_base_url.trim_end_matches('/'),
            recording_mbid
        );
        #[derive(Deserialize)]
        struct Resp {
            #[serde(default)]
            isrcs: Vec<String>,
        }
        let resp = self.api_get(&url).await?;
        if !resp.status().is_success() {
            return Err(anyhow!("MusicBrainz API error: {}", resp.status()));
        }
        let found: Resp = resp.json().await?;
        // Normalised here so nothing downstream has to: an ISRC is defined
        // uppercase and clients send it either way.
        let isrcs: Vec<String> =
            found.isrcs.iter().map(|s| s.trim().to_uppercase()).filter(|s| !s.is_empty()).collect();

        let _ = sqlx::query(&crate::sql!(
            "INSERT INTO mb_isrc_cache (recording_mbid, isrcs, fetched_at)
             VALUES (?, ?, ?)
             ON CONFLICT (recording_mbid) DO UPDATE SET
                isrcs = excluded.isrcs, fetched_at = excluded.fetched_at",
        ))
        .bind(recording_mbid)
        .bind(serde_json::to_string(&isrcs).unwrap_or_else(|_| "[]".into()))
        .bind(chrono::Utc::now().timestamp())
        .execute(&self.sqlite_pool)
        .await;

        Ok(isrcs)
    }

    /// Everyone a recording credits, and the composers of the work it performs.
    ///
    /// The **lookup** endpoint, because `fetch_metadata`'s search keeps only the
    /// first artist of the credit — which is how Loud fell off "Cœur de pirate
    /// avec Loud". `artist-rels` is needed alongside `work-level-rels` or the
    /// work comes back with its work-to-work links only and no composer.
    ///
    /// Cached by recording MBID, an empty answer included, so a track played
    /// fifty times costs one request and a recording MusicBrainz no longer has
    /// is not asked about forever. A failed request is an `Err` and caches
    /// nothing.
    pub async fn fetch_recording_credits(&self, recording_mbid: &str) -> Result<RecordingCredits> {
        let cached: Option<(String,)> = sqlx::query_as(&crate::sql!(
            "SELECT credits FROM mb_credit_cache WHERE recording_mbid = ?",
        ))
        .bind(recording_mbid)
        .fetch_optional(&self.sqlite_pool)
        .await
        .unwrap_or(None);
        if let Some((raw,)) = cached {
            return Ok(serde_json::from_str(&raw).unwrap_or_default());
        }

        let url = format!(
            "{}/recording/{}?inc=artist-credits+artist-rels+work-rels+work-level-rels&fmt=json",
            self.config.api_base_url.trim_end_matches('/'),
            recording_mbid
        );
        let resp = self.api_get(&url).await?;
        let credits = if resp.status() == reqwest::StatusCode::NOT_FOUND {
            RecordingCredits::default()
        } else if !resp.status().is_success() {
            return Err(anyhow!("MusicBrainz API error: {}", resp.status()));
        } else {
            parse_recording_credits(&resp.json::<serde_json::Value>().await?)
        };

        let _ = sqlx::query(&crate::sql!(
            "INSERT INTO mb_credit_cache (recording_mbid, credits, fetched_at)
             VALUES (?, ?, ?)
             ON CONFLICT (recording_mbid) DO UPDATE SET
                credits = excluded.credits, fetched_at = excluded.fetched_at",
        ))
        .bind(recording_mbid)
        .bind(serde_json::to_string(&credits).unwrap_or_else(|_| "{}".into()))
        .bind(chrono::Utc::now().timestamp())
        .execute(&self.sqlite_pool)
        .await;
        Ok(credits)
    }

    /// An artist's canonical name and the bands it is in or has as members.
    /// Cached by artist MBID; same rules as [`Self::fetch_recording_credits`].
    pub async fn fetch_artist(&self, artist_mbid: &str) -> Result<ArtistInfo> {
        if let Some(info) = self.cached_artist(artist_mbid).await {
            return Ok(info);
        }
        let url = format!(
            "{}/artist/{}?inc=artist-rels&fmt=json",
            self.config.api_base_url.trim_end_matches('/'),
            artist_mbid
        );
        let resp = self.api_get(&url).await?;
        let info = if resp.status() == reqwest::StatusCode::NOT_FOUND {
            ArtistInfo::default()
        } else if !resp.status().is_success() {
            return Err(anyhow!("MusicBrainz API error: {}", resp.status()));
        } else {
            parse_artist_info(&resp.json::<serde_json::Value>().await?)
        };
        let _ = sqlx::query(&crate::sql!(
            "INSERT INTO mb_artist_cache (artist_mbid, info, fetched_at)
             VALUES (?, ?, ?)
             ON CONFLICT (artist_mbid) DO UPDATE SET
                info = excluded.info, fetched_at = excluded.fetched_at",
        ))
        .bind(artist_mbid)
        .bind(serde_json::to_string(&info).unwrap_or_else(|_| "{}".into()))
        .bind(chrono::Utc::now().timestamp())
        .execute(&self.sqlite_pool)
        .await;
        Ok(info)
    }

    /// Who a release is credited to, and its release group. Cached by release
    /// MBID; same rules as [`Self::fetch_recording_credits`].
    pub async fn fetch_release_info(&self, release_mbid: &str) -> Result<ReleaseInfo> {
        let cached: Option<(String,)> = sqlx::query_as(&crate::sql!(
            "SELECT info FROM mb_release_cache WHERE release_mbid = ?",
        ))
        .bind(release_mbid)
        .fetch_optional(&self.sqlite_pool)
        .await
        .unwrap_or(None);
        if let Some((raw,)) = cached {
            return Ok(serde_json::from_str(&raw).unwrap_or_default());
        }
        let url = format!(
            "{}/release/{}?inc=artist-credits+release-groups&fmt=json",
            self.config.api_base_url.trim_end_matches('/'),
            release_mbid
        );
        let resp = self.api_get(&url).await?;
        let info = if resp.status() == reqwest::StatusCode::NOT_FOUND {
            ReleaseInfo::default()
        } else if !resp.status().is_success() {
            return Err(anyhow!("MusicBrainz API error: {}", resp.status()));
        } else {
            parse_release_info(&resp.json::<serde_json::Value>().await?)
        };
        let _ = sqlx::query(&crate::sql!(
            "INSERT INTO mb_release_cache (release_mbid, info, fetched_at)
             VALUES (?, ?, ?)
             ON CONFLICT (release_mbid) DO UPDATE SET
                info = excluded.info, fetched_at = excluded.fetched_at",
        ))
        .bind(release_mbid)
        .bind(serde_json::to_string(&info).unwrap_or_else(|_| "{}".into()))
        .bind(chrono::Utc::now().timestamp())
        .execute(&self.sqlite_pool)
        .await;
        Ok(info)
    }

    /// Releases with this title credited to this artist — the album-first
    /// lookup. A recording search names the *track* credit, so a listen whose
    /// source sent the album's artist ("Victorious Cast" on a song MusicBrainz
    /// credits to Elizabeth Gillies & Ariana Grande) is never found that way;
    /// the release carries the name the source sent. Not cached: what it
    /// finds is written onto the listens, and a miss is marked on them.
    pub async fn search_releases(&self, album: &str, artist: &str) -> Result<Vec<ReleaseHit>> {
        let query = if artist.trim().is_empty() {
            // Title alone: the Look up's last stage, asked for by a person.
            format!(r#"release:"{}""#, lucene_phrase(album))
        } else {
            format!(r#"release:"{}" AND artist:"{}""#, lucene_phrase(album), lucene_phrase(artist))
        };
        let url = format!(
            "{}/release?query={}&fmt=json&limit=10",
            self.config.api_base_url.trim_end_matches('/'),
            urlencoding::encode(&query)
        );
        let resp = self.api_get(&url).await?;
        if !resp.status().is_success() {
            return Err(anyhow!("MusicBrainz API error: {}", resp.status()));
        }
        Ok(parse_release_search(&resp.json::<serde_json::Value>().await?))
    }

    /// A release with its tracklist, for matching listens to recordings.
    /// Not cached, for the same reason as [`Self::search_releases`].
    pub async fn fetch_release_tracks(&self, release_mbid: &str) -> Result<ReleaseTracks> {
        let url = format!(
            "{}/release/{}?inc=recordings+artist-credits+release-groups&fmt=json",
            self.config.api_base_url.trim_end_matches('/'),
            release_mbid
        );
        let resp = self.api_get(&url).await?;
        if !resp.status().is_success() {
            return Err(anyhow!("MusicBrainz API error: {}", resp.status()));
        }
        Ok(parse_release_tracks(&resp.json::<serde_json::Value>().await?))
    }

    /// The cached answer only — for a page, which must never wait on a
    /// rate-limited service. `None` until a backfill has asked.
    pub async fn cached_artist(&self, artist_mbid: &str) -> Option<ArtistInfo> {
        let row: Option<(String,)> =
            sqlx::query_as(&crate::sql!("SELECT info FROM mb_artist_cache WHERE artist_mbid = ?",))
                .bind(artist_mbid)
                .fetch_optional(&self.sqlite_pool)
                .await
                .ok()
                .flatten();
        row.and_then(|(raw,)| serde_json::from_str(&raw).ok())
    }

    pub async fn fetch_recording_language(&self, recording_mbid: &str) -> Result<Option<String>> {
        let cached: Option<(Option<String>,)> = sqlx::query_as(&crate::sql!(
            "SELECT language FROM mb_language_cache WHERE recording_mbid = ?",
        ))
        .bind(recording_mbid)
        .fetch_optional(&self.sqlite_pool)
        .await
        .unwrap_or(None);
        if let Some((lang,)) = cached {
            return Ok(lang.filter(|s| !s.is_empty()));
        }

        let mut resolved: Option<String> = None;

        // Tier 1: Postgres MB dump — l_recording_work → work_language → language.
        if let Some(pool) = &self.postgres_pool {
            let row: Option<(String,)> = sqlx::query_as(&crate::sql!(
                r#"
                SELECT lang.name
                FROM recording r
                JOIN l_recording_work lrw ON lrw.entity0 = r.id
                JOIN work w ON w.id = lrw.entity1
                JOIN work_language wl ON wl.work = w.id
                JOIN language lang ON lang.id = wl.language
                WHERE r.gid = $1::uuid
                LIMIT 1
                "#,
            ))
            .bind(recording_mbid)
            .fetch_optional(pool)
            .await
            .unwrap_or(None);
            if let Some((name,)) = row {
                resolved = Some(name); // Postgres `language.name` is already a display name
            }
        }

        // Tier 2: API — recording?inc=work-rels → work.languages[0] (ISO 639-3).
        if resolved.is_none() {
            let url = format!(
                "{}/recording/{}?inc=work-rels&fmt=json",
                self.config.api_base_url, recording_mbid
            );
            if let Ok(resp) = self.api_get(&url).await {
                if resp.status().is_success() {
                    if let Ok(v) = resp.json::<serde_json::Value>().await {
                        resolved = v["relations"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter(|rel| rel["target-type"] == "work")
                            .find_map(|rel| {
                                let w = &rel["work"];
                                w["languages"]
                                    .as_array()
                                    .and_then(|ls| ls.first())
                                    .and_then(|l| l.as_str())
                                    .or_else(|| w["language"].as_str())
                                    .map(crate::language::iso_to_display)
                            });
                    }
                }
            }
        }

        let _ = sqlx::query(&crate::sql!(
            "INSERT INTO mb_language_cache (recording_mbid, language, fetched_at) VALUES (?, ?, ?)
             ON CONFLICT (recording_mbid) DO UPDATE SET
                language = excluded.language, fetched_at = excluded.fetched_at",
        ))
        .bind(recording_mbid)
        .bind(resolved.clone().unwrap_or_default())
        .bind(chrono::Utc::now().timestamp())
        .execute(&self.sqlite_pool)
        .await;

        Ok(resolved)
    }
}

// ========== Supporting Types ==========

#[derive(sqlx::FromRow)]
struct MusicBrainzMetadataRow {
    track_mbid: Option<String>,
    artist_mbid: Option<String>,
    album_mbid: Option<String>,
    track_title: String,
    artist_name: String,
    album_name: Option<String>,
    release_date: Option<String>,
    genres: String,
    caa_id: Option<i64>,
    caa_release_mbid: Option<String>,
    fetched_at: i64,
}

impl From<MusicBrainzMetadataRow> for MusicBrainzMetadata {
    fn from(row: MusicBrainzMetadataRow) -> Self {
        let genres: Vec<String> = serde_json::from_str(&row.genres).unwrap_or_default();
        Self {
            track_mbid: row.track_mbid,
            artist_mbid: row.artist_mbid,
            album_mbid: row.album_mbid,
            track_title: row.track_title,
            artist_name: row.artist_name,
            album_name: row.album_name,
            release_date: row.release_date,
            genres,
            caa_id: row.caa_id,
            caa_release_mbid: row.caa_release_mbid,
            fetched_at: row.fetched_at,
        }
    }
}

#[derive(sqlx::FromRow)]
struct PostgresMBRow {
    recording_gid: String,
    recording_name: String,
    artist_gid: String,
    artist_name: String,
    release_gid: Option<String>,
    release_name: Option<String>,
    release_date: Option<String>,
}

/// One artist named in a recording's credit, under MusicBrainz's canonical
/// name — not the credited-as spelling, so one artist is one name everywhere.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CreditedArtist {
    pub name: String,
    pub mbid: String,
    /// What MusicBrainz writes after this name: `" avec "`, `", "`, `" feat. "`.
    #[serde(default)]
    pub join: String,
    /// The name as this recording credits it ("Oslo Philharmonic" where the
    /// artist is "Oslo‐Filharmonien") — what a source's string will say.
    #[serde(default)]
    pub credited_as: String,
}

/// Who a recording credits, in MusicBrainz's order, and who wrote the work.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RecordingCredits {
    pub artists: Vec<CreditedArtist>,
    /// Composers of the performed work (and of its parent work, for a
    /// movement), first seen first. Kept apart from `artists`: MusicBrainz
    /// credits a classical recording to its performers, and a composer is
    /// credited on a listen only where the source named them too.
    #[serde(default)]
    pub composers: Vec<CreditedArtist>,
}

/// An artist's canonical name and band membership, from `artist?inc=artist-rels`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ArtistInfo {
    pub name: String,
    /// Bands this artist is a member of.
    #[serde(default)]
    pub member_of: Vec<CreditedArtist>,
    /// This band's members.
    #[serde(default)]
    pub members: Vec<CreditedArtist>,
}

/// A release's own credit — who the record is by, which on a compilation or a
/// box set is not who performs a given track — and its release group.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ReleaseInfo {
    /// The release's own title, which a listen's album name has to match
    /// before its credit may file the listen: a ListenBrainz mapping often
    /// points a box-set track at the album it first came out on.
    #[serde(default)]
    pub title: String,
    pub artists: Vec<CreditedArtist>,
    #[serde(default)]
    pub release_group: Option<String>,
}

impl ReleaseInfo {
    /// The credit as MusicBrainz prints it: "Daft Punk", "Hilary Hahn, Oslo‐Filharmonien".
    pub fn display(&self) -> String {
        self.artists.iter().map(|a| format!("{}{}", a.credited_as, a.join)).collect()
    }
}

/// One track of a release: its title as printed and the recording it is.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ReleaseTrack {
    pub title: String,
    pub recording: String,
}

/// A release with its tracklist — what the album-first lookup matches a
/// listen's title against when the listen has no recording MBID.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ReleaseTracks {
    pub id: String,
    pub info: ReleaseInfo,
    pub tracks: Vec<ReleaseTrack>,
}

/// A release search hit: its MBID, title and Lucene score (100 = exact), and
/// what a person needs to tell one edition from another when choosing.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ReleaseHit {
    pub id: String,
    pub title: String,
    pub score: i64,
    /// The credit as printed ("Victorious Cast").
    pub artist: String,
    pub date: Option<String>,
    pub country: Option<String>,
    /// The media formats, joined ("CD", "2×CD", "Digital Media").
    pub format: Option<String>,
    pub track_count: Option<i64>,
}

/// The rule behind [`MusicBrainzClient::who_made`], apart from the asking.
fn judge_makers(
    found: Vec<MBRecording>,
    title: &str,
    album: Option<&str>,
    duration_secs: Option<i64>,
    key: &dyn Fn(&str) -> String,
    alike: &dyn Fn(&str, &str) -> f64,
) -> (Option<String>, Vec<crate::db::reviews::ReviewCandidate>) {
    let mut fits: Vec<String> = Vec::new();
    let mut offered: Vec<crate::db::reviews::ReviewCandidate> = Vec::new();
    for r in &found {
        // Joined the way the listen's credit splitter reads it back.
        let artist = r.artist_credit.iter().map(|a| a.name.as_str()).collect::<Vec<_>>().join("; ");
        if artist.is_empty() {
            continue;
        }
        let release = best_release(r, album);
        let on = release.map(|x| x.title.as_str());
        let (t, al) = (alike(title, &r.title), album.zip(on).map_or(0.0, |(a, b)| alike(a, b)));
        let length = r.length.map(|ms| (ms + 500) / 1000);
        let off = duration_secs.zip(length).map(|(a, b)| (a - b).abs());
        let same_length = off.is_some_and(|o| o <= crate::matcher::DURATION_SLACK_SECS);
        if t < 0.5 {
            continue;
        }
        if t >= 1.0 && al >= 0.97 && (same_length || off.is_none()) {
            fits.push(artist.clone());
        }
        // One line per artist: which recording it was is not the question.
        if offered.iter().any(|c| key(&c.artist) == key(&artist)) {
            continue;
        }
        let score = 0.5 * t + 0.35 * al + if same_length { 0.15 } else { 0.0 };
        let mut why = Vec::new();
        if same_length {
            why.push("same length".to_string());
        } else if let Some(o) = off {
            why.push(format!("length differs by {o}s"));
        }
        if album.is_some() && al < 0.5 {
            why.push(format!("on another release ({})", on.unwrap_or("unknown")));
        }
        offered.push(crate::db::reviews::ReviewCandidate {
            mbid: r.id.clone(),
            title: r.title.clone(),
            artist,
            album: on.map(str::to_string),
            release_mbid: release.map(|x| x.id.clone()),
            date: release.and_then(|x| x.date.clone()),
            country: None,
            format: None,
            track_count: None,
            length_secs: length,
            score,
            why,
        });
    }
    offered.sort_by(|a, b| b.score.total_cmp(&a.score));
    offered.truncate(6);
    let sure = fits.first().filter(|a| fits.iter().all(|b| key(a) == key(b))).cloned();
    (sure, offered)
}

/// Read a release lookup with `inc=recordings+artist-credits+release-groups`.
pub fn parse_release_tracks(v: &serde_json::Value) -> ReleaseTracks {
    let tracks = v["media"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|m| m["tracks"].as_array().into_iter().flatten())
        .filter_map(|t| {
            Some(ReleaseTrack {
                title: t["title"].as_str()?.to_string(),
                recording: t["recording"]["id"].as_str()?.to_string(),
            })
        })
        .collect();
    ReleaseTracks {
        id: v["id"].as_str().unwrap_or("").to_string(),
        info: parse_release_info(v),
        tracks,
    }
}

/// Read a `/release?query=` search.
pub fn parse_release_search(v: &serde_json::Value) -> Vec<ReleaseHit> {
    v["releases"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| {
            let artist = r["artist-credit"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|c| {
                    format!(
                        "{}{}",
                        c["name"].as_str().unwrap_or(""),
                        c["joinphrase"].as_str().unwrap_or("")
                    )
                })
                .collect::<String>();
            let mut formats: Vec<(String, usize)> = Vec::new();
            for m in r["media"].as_array().into_iter().flatten() {
                let f = m["format"].as_str().unwrap_or("Unknown").to_string();
                match formats.iter_mut().find(|(x, _)| *x == f) {
                    Some((_, n)) => *n += 1,
                    None => formats.push((f, 1)),
                }
            }
            let format = (!formats.is_empty()).then(|| {
                formats
                    .iter()
                    .map(|(f, n)| if *n > 1 { format!("{n}×{f}") } else { f.clone() })
                    .collect::<Vec<_>>()
                    .join(" + ")
            });
            Some(ReleaseHit {
                id: r["id"].as_str()?.to_string(),
                title: r["title"].as_str().unwrap_or("").to_string(),
                score: r["score"].as_i64().unwrap_or(0),
                artist,
                date: r["date"].as_str().filter(|d| !d.is_empty()).map(str::to_string),
                country: r["country"].as_str().map(str::to_string),
                format,
                track_count: r["track-count"].as_i64(),
            })
        })
        .collect()
}

/// The release a recording is credited on that best fits the listen's album:
/// the most alike by name, else MusicBrainz's first.
fn best_release<'a>(r: &'a MBRecording, album: Option<&str>) -> Option<&'a MBRelease> {
    match album {
        Some(a) if !a.trim().is_empty() => r
            .releases
            .iter()
            .map(|x| (x, crate::matcher::name_similarity(a, &x.title)))
            .fold(None, |best: Option<(&MBRelease, f64)>, (x, s)| match best {
                Some((_, b)) if b >= s => best,
                _ => Some((x, s)),
            })
            .map(|(x, _)| x),
        _ => r.releases.first(),
    }
}

/// A phrase for a Lucene query: quotes and backslashes would end it early.
fn lucene_phrase(s: &str) -> String {
    s.chars().filter(|c| *c != '"' && *c != '\\').collect()
}

/// Read a release lookup (`inc=artist-credits+release-groups`).
pub fn parse_release_info(v: &serde_json::Value) -> ReleaseInfo {
    let artists = v["artist-credit"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| {
            let a = &c["artist"];
            let name = a["name"].as_str().or_else(|| c["name"].as_str())?.to_string();
            Some(CreditedArtist {
                credited_as: c["name"].as_str().unwrap_or(&name).to_string(),
                name,
                mbid: a["id"].as_str()?.to_string(),
                join: c["joinphrase"].as_str().unwrap_or("").to_string(),
            })
        })
        .collect();
    ReleaseInfo {
        title: v["title"].as_str().unwrap_or("").to_string(),
        artists,
        release_group: v["release-group"]["id"].as_str().map(str::to_string),
    }
}

/// Each related artist once, in order of first appearance — MusicBrainz lists a
/// member twice when they left and rejoined, and a composer twice when they
/// both wrote and revised the work.
fn push_unique(out: &mut Vec<CreditedArtist>, name: &str, mbid: &str) {
    if !mbid.is_empty() && !name.is_empty() && !out.iter().any(|a| a.mbid == mbid) {
        out.push(CreditedArtist {
            name: name.to_string(),
            mbid: mbid.to_string(),
            join: String::new(),
            credited_as: name.to_string(),
        });
    }
}

/// Composers named on a work's own relations.
fn composers_of(rels: &serde_json::Value, out: &mut Vec<CreditedArtist>) {
    for r in rels.as_array().into_iter().flatten() {
        if r["target-type"] == "artist" && r["type"] == "composer" {
            push_unique(
                out,
                r["artist"]["name"].as_str().unwrap_or(""),
                r["artist"]["id"].as_str().unwrap_or(""),
            );
        }
    }
}

/// Read a recording lookup. Pure, so it is pinned against captured responses.
pub fn parse_recording_credits(v: &serde_json::Value) -> RecordingCredits {
    let artists = v["artist-credit"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| {
            let a = &c["artist"];
            let name = a["name"].as_str().or_else(|| c["name"].as_str())?.to_string();
            Some(CreditedArtist {
                credited_as: c["name"].as_str().unwrap_or(&name).to_string(),
                name,
                mbid: a["id"].as_str()?.to_string(),
                join: c["joinphrase"].as_str().unwrap_or("").to_string(),
            })
        })
        .collect();

    let mut composers = Vec::new();
    for rel in v["relations"].as_array().into_iter().flatten() {
        if rel["target-type"] != "work" {
            continue;
        }
        let work = &rel["work"];
        composers_of(&work["relations"], &mut composers);
        // A movement's composer is often recorded on the parent work only.
        for parent in work["relations"].as_array().into_iter().flatten() {
            if parent["target-type"] == "work" && parent["type"] == "parts" {
                composers_of(&parent["work"]["relations"], &mut composers);
            }
        }
    }
    RecordingCredits { artists, composers }
}

/// Read an artist lookup. "member of band" points from the member to the band,
/// so on a band's own record it arrives `backward`.
pub fn parse_artist_info(v: &serde_json::Value) -> ArtistInfo {
    let mut info =
        ArtistInfo { name: v["name"].as_str().unwrap_or("").to_string(), ..Default::default() };
    for r in v["relations"].as_array().into_iter().flatten() {
        if r["target-type"] != "artist" || r["type"] != "member of band" {
            continue;
        }
        let (name, mbid) =
            (r["artist"]["name"].as_str().unwrap_or(""), r["artist"]["id"].as_str().unwrap_or(""));
        match r["direction"].as_str() {
            Some("forward") => push_unique(&mut info.member_of, name, mbid),
            Some("backward") => push_unique(&mut info.members, name, mbid),
            _ => {}
        }
    }
    info
}

#[derive(Debug, Deserialize)]
struct MBApiResponse {
    recordings: Vec<MBRecording>,
}

#[derive(Debug, Deserialize)]
struct MBRecording {
    id: String,
    title: String,
    /// Milliseconds; scored against the listen's length.
    #[serde(default)]
    length: Option<i64>,
    #[serde(rename = "artist-credit")]
    artist_credit: Vec<MBArtistCredit>,
    #[serde(default)]
    releases: Vec<MBRelease>,
    #[serde(default)]
    tags: Vec<MBTag>,
}

#[derive(Debug, Deserialize)]
struct MBArtistCredit {
    name: String,
    artist: Option<MBArtist>,
}

#[derive(Debug, Deserialize)]
struct MBArtist {
    id: String,
    name: String,
}

#[derive(Debug, Deserialize)]
struct MBRelease {
    id: String,
    title: String,
    #[serde(default)]
    date: Option<String>,
    #[serde(default)]
    country: Option<String>,
}

#[derive(Debug, Deserialize)]
struct MBTag {
    name: String,
    #[serde(default)]
    count: Option<i32>,
}

#[derive(Debug, Deserialize)]
struct CAAResponse {
    release: String,
    images: Vec<CAAImage>,
}

#[derive(Debug, Deserialize)]
struct CAAImage {
    id: i64,
    front: bool,
}

#[cfg(test)]
mod identity_tests {
    use super::*;

    /// **The bug that got this instance blocked**, pinned so it cannot ship
    /// again. `Tapedeck/1.0 ( your-email@example.com )` was the shipped default
    /// for the entire life of the project, and MetaBrainz denied the address at
    /// the connection level on 2026-08-27 — no HTTP status, on port 80 as well
    /// as 443, while every other host on the same machine was reachable.
    #[test]
    fn the_shipped_placeholders_are_all_refused() {
        for ua in [
            "Tapedeck/1.0 ( your-email@example.com )",
            "Tapedeck/0.5.0 ( contact@example.com )",
            "Tapedeck/0.10.0 ( your-email@example.com )",
            "Tapedeck/0.101.0 ( https://example.org/tapedeck )",
            "Tapedeck/0.101.0 ( changeme@somewhere.net )",
        ] {
            assert!(contact_is_placeholder(ua), "should have been refused: {ua}");
        }
    }

    /// A client that names no way to reach anybody is refused too. This is the
    /// half a check on `example.com` alone would miss, and MusicBrainz's policy
    /// asks for contact details rather than merely for a product name.
    #[test]
    fn a_user_agent_with_no_contact_at_all_is_refused() {
        assert!(contact_is_placeholder("Tapedeck/0.101.0"));
        assert!(contact_is_placeholder("Tapedeck/0.101.0 ( )"));
        assert!(contact_is_placeholder(&user_agent_for(None)));
        assert!(contact_is_placeholder(&user_agent_for(Some("   "))));
    }

    /// And a real one passes, by either of the two forms MusicBrainz accepts.
    /// Without this the check could be "return true" and every test above would
    /// still pass — which is the shape that silently disables the API forever.
    #[test]
    fn a_real_contact_is_accepted() {
        assert!(!contact_is_placeholder(&user_agent_for(Some("someone@example-host.test"))));
        assert!(!contact_is_placeholder("Tapedeck/0.101.0 ( https://codeberg.org/x/tapedeck )"));
    }

    /// The version is read from the crate, not typed out. It had been typed out
    /// three times, in three different and equally wrong values, on an
    /// application at 0.101.0 — and it is the string a rate limiter judges.
    #[test]
    fn the_user_agent_carries_the_version_the_binary_actually_is() {
        let ua = user_agent_for(Some("someone@example-host.test"));
        assert!(ua.contains(env!("CARGO_PKG_VERSION")), "{ua}");
        assert!(ua.starts_with(env!("CARGO_PKG_NAME")), "{ua}");
    }

    /// Cover Art Archive is a different host from MusicBrainz and gets its own
    /// breaker. On 2026-08-27 exactly one address was denied; folding the two
    /// together would have taken artwork down for a fault it never had.
    #[test]
    fn cover_art_is_tracked_apart_from_musicbrainz() {
        assert_eq!(service_name("https://coverartarchive.org/release/abc"), "Cover Art Archive");
        assert_eq!(service_name("https://musicbrainz.org/ws/2/recording?query=x"), "MusicBrainz");
    }
}

#[cfg(test)]
mod refusal_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    async fn client(user_agent: &str, api_base_url: &str) -> MusicBrainzClient {
        let pool = crate::db::testing::empty_pool().await;
        let c = MusicBrainzClient::new(
            MusicBrainzConfig {
                api_base_url: api_base_url.to_string(),
                user_agent: user_agent.to_string(),
                rate_limit_per_second: 1000, // no pacing; this test makes no calls
                postgres_url: None,
                enable_postgres: false,
            },
            pool,
        )
        .await
        .unwrap();
        c.initialize_schema().await.unwrap();
        c
    }

    /// Answers each request with the next of `answers`, and counts them.
    async fn answering(answers: &'static [&'static str]) -> (String, Arc<AtomicUsize>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let asked = Arc::new(AtomicUsize::new(0));
        let count = asked.clone();
        tokio::spawn(async move {
            while let Ok((mut c, _)) = listener.accept().await {
                let n = count.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0; 4096];
                let _ = c.read(&mut buf).await;
                let head = answers[n.min(answers.len() - 1)];
                let text =
                    format!("HTTP/1.1 {head}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                let _ = c.write_all(text.as_bytes()).await;
            }
        });
        (url, asked)
    }

    const REACHABLE: &str = "tapedeck/1.0 ( https://music.somebody.net )";
    const BUSY: &str = "503 Service Unavailable\r\nRetry-After: 0";

    #[tokio::test]
    #[cfg_attr(feature = "postgres", ignore = "needs TAPEDECK_TEST_POSTGRES_URL")]
    async fn a_busy_service_is_asked_again_and_then_left_alone() {
        for (answers, status, times) in [
            (&[BUSY, BUSY, "200 OK"][..], 200, 3),
            // Busy throughout: four tries, and its own answer comes back.
            (&[BUSY][..], 503, 4),
            // Longer than a lookup waits, or no time given: once.
            (&["503 Service Unavailable\r\nRetry-After: 600"][..], 503, 1),
            (&["503 Service Unavailable"][..], 503, 1),
            (&["404 Not Found\r\nRetry-After: 0"][..], 404, 1),
        ] {
            let (url, asked) = answering(answers).await;
            let c = client(REACHABLE, &url).await;
            let resp = c.api_get(&format!("{url}/recording")).await.unwrap();
            assert_eq!(resp.status().as_u16(), status, "{answers:?}");
            assert_eq!(asked.load(Ordering::SeqCst), times, "{answers:?}");
        }
    }

    /// **The refusal happens before the request, not instead of reading the
    /// reply.** Proven by pointing the client at an address nothing can be
    /// reached at: if a call were made the error would be a transport failure,
    /// and it is only because none is made that the message is about the
    /// User-Agent. That distinction is the whole feature — an instance with no
    /// contact configured must generate *no traffic at all*, since traffic is
    /// what got the last one blocked.
    #[tokio::test]
    #[cfg_attr(feature = "postgres", ignore = "needs TAPEDECK_TEST_POSTGRES_URL")]
    async fn a_placeholder_contact_makes_no_request_at_all() {
        // Nothing listens on port 1, so a request that *is* made fails
        // immediately and loudly rather than making this test wait out a
        // timeout — the failure has to be legible, not merely present.
        let c = client("Tapedeck/1.0 ( your-email@example.com )", "http://127.0.0.1:1/ws/2").await;

        let err = c.fetch_metadata("Xtal", "Aphex Twin", None).await.unwrap_err();
        let msg = format!("{err:#}");
        assert!(msg.contains("placeholder User-Agent"), "should name the real reason: {msg}");
        assert!(
            !msg.contains("error sending request"),
            "a request was attempted, which is exactly what must not happen: {msg}"
        );
    }

    /// And a configured instance is *not* refused — it gets as far as trying,
    /// which against an unroutable address is a transport error. Without this
    /// the guard could refuse everything and the test above would still pass,
    /// which is the shape that silently disables enrichment forever.
    #[tokio::test]
    #[cfg_attr(feature = "postgres", ignore = "needs TAPEDECK_TEST_POSTGRES_URL")]
    async fn a_configured_contact_is_allowed_through_to_the_network() {
        let c =
            client(&user_agent_for(Some("someone@example-host.test")), "http://127.0.0.1:1/ws/2")
                .await;

        let err = c.fetch_metadata("Xtal", "Aphex Twin", None).await.unwrap_err();
        let msg = format!("{err:#}");
        assert!(!msg.contains("placeholder"), "should not have been refused locally: {msg}");
    }
}

#[cfg(test)]
mod credit_parse_tests {
    use super::*;

    /// A real search for "Flowers" on "Endless Summer Vacation": a demo of it,
    /// and somebody else's violin cover on an album of nearly that name.
    #[test]
    fn a_song_without_an_artist_gets_one_only_when_nobody_else_fits() {
        use crate::matcher::{key, name_similarity};
        let search = include_str!("fixtures/mb_search_flowers.json");
        let ask = |title: &str, album: Option<&str>, secs: Option<i64>| {
            let found: MBApiResponse = serde_json::from_str(search).unwrap();
            judge_makers(found.recordings, title, album, secs, &key, &name_similarity)
        };
        let (sure, _) = ask("Flowers", Some("Endless Summer Vacation"), Some(201));
        assert_eq!(sure.as_deref(), Some("Miley Cyrus"));
        let (sure, offered) = ask("Flowers", None, Some(201));
        assert_eq!(sure, None, "a title alone is anybody's");
        let names: Vec<_> = offered.iter().map(|c| c.artist.as_str()).collect();
        assert_eq!(names, ["Miley Cyrus", "Ana Done"], "each once, likeliest first");
        let (sure, _) = ask("Flowers", Some("Endless Summer Vacation"), Some(95));
        assert_eq!(sure, None, "another length is another recording");
    }

    fn fixture(raw: &str) -> serde_json::Value {
        serde_json::from_str(raw).expect("fixture parses")
    }

    /// Captured 2026-11-03 from `recording/fab491d2…?inc=artist-credits+artist-rels+work-rels+work-level-rels`.
    /// The credit the search path dropped to its first artist: Loud is here,
    /// joined with " avec ", under his own MBID.
    #[test]
    fn a_recording_lookup_names_everyone_credited() {
        let c = parse_recording_credits(&fixture(include_str!(
            "fixtures/mb_recording_dans_la_nuit.json"
        )));
        let names: Vec<(&str, &str)> =
            c.artists.iter().map(|a| (a.name.as_str(), a.join.as_str())).collect();
        assert_eq!(names, [("Cœur de pirate", " avec "), ("Loud", "")]);
        assert_eq!(c.artists[1].mbid, "a5348ead-9a1e-4916-ac9a-aa788bea070a");
        assert!(c.composers.is_empty());
    }

    /// Captured 2026-11-03: Hahn's Mendelssohn concerto. The recording credits
    /// the performers; the composer is on the work, reached through
    /// `artist-rels` — without it the work comes back with no composer at all.
    #[test]
    fn a_classical_recording_credits_performers_and_names_the_composer() {
        let c = parse_recording_credits(&fixture(include_str!(
            "fixtures/mb_recording_hahn_mendelssohn.json"
        )));
        let names: Vec<&str> = c.artists.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["Hilary Hahn", "Oslo‐Filharmonien", "Hugh Wolff"]);
        let composers: Vec<&str> = c.composers.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(composers, ["Felix Mendelssohn"], "once, though also credited as reviser");
    }

    /// Captured 2026-11-04 from `release/bbfc83ad…?inc=artist-credits+release-groups`:
    /// Random Access Memories is Daft Punk's record, whoever is featured on a
    /// track, and the release group is what holds its editions together.
    #[test]
    fn a_release_lookup_names_the_record_and_its_group() {
        let r = parse_release_info(&fixture(include_str!("fixtures/mb_release_ram.json")));
        assert_eq!(r.display(), "Daft Punk");
        assert_eq!(r.title, "Random Access Memories");
        assert_eq!(r.artists[0].mbid, "056e4f3e-d505-4dad-8ec1-d04f521cbb56");
        assert_eq!(r.release_group.as_deref(), Some("aa997ea0-2936-40bd-884d-3af8a0e064dc"));
    }

    /// Captured 2026-11-03 from `artist/48646387…?inc=artist-rels`. Members
    /// who left and rejoined are listed twice by MusicBrainz and once here.
    #[test]
    fn a_band_lists_its_members_once() {
        let info = parse_artist_info(&fixture(include_str!("fixtures/mb_artist_blackpink.json")));
        assert_eq!(info.name, "BLACKPINK");
        let members: Vec<&str> = info.members.iter().map(|a| a.name.as_str()).collect();
        for m in ["JENNIE", "JISOO", "LISA", "ROSÉ"] {
            assert_eq!(members.iter().filter(|n| **n == m).count(), 1, "{m}");
        }
        assert!(info.member_of.is_empty());
    }

    /// Captured 2026-11-04 from `release/3d56b337…?inc=recordings+artist-credits+release-groups`.
    /// The release is the cast's; its tracks are the singers'.
    #[test]
    fn a_release_lookup_carries_its_tracklist() {
        let r =
            parse_release_tracks(&fixture(include_str!("fixtures/mb_release_victorious_bh.json")));
        assert_eq!(r.id, "3d56b337-a16f-4b97-8e4c-7b286cd256fe");
        assert_eq!(r.info.display(), "Victorious Cast");
        assert_eq!(r.info.title, "Victorious: Music from the Hit TV Show");
        assert_eq!(r.info.release_group.as_deref(), Some("17278767-3c89-4c6c-8d56-b835e5eb6ffa"));
        assert_eq!(r.tracks.len(), 13);
        assert_eq!(r.tracks[6].title, "Give It Up");
        assert!(r.tracks[6].recording.starts_with("b46aa725"));
    }

    /// Captured 2026-11-04 from `release?query=release:"Victorious: Music From
    /// The Hit TV Show" AND artist:"Victorious Cast"`.
    #[test]
    fn a_release_search_lists_scored_hits() {
        let hits = parse_release_search(&fixture(include_str!(
            "fixtures/mb_release_search_victorious.json"
        )));
        assert_eq!(hits.len(), 5);
        assert!(hits.iter().all(|h| h.score == 100));
        assert!(hits.iter().any(|h| h.id.starts_with("3d56b337")));
        assert_eq!(hits[0].title, "Victorious: Music from the Hit TV Show");
        // What a person picks an edition by.
        assert_eq!(hits[0].artist, "Victorious Cast");
        assert_eq!(hits[0].date.as_deref(), Some("2012"));
        assert_eq!(hits[0].country.as_deref(), Some("XE"));
        assert_eq!(hits[0].format.as_deref(), Some("CD"));
        assert_eq!(hits[0].track_count, Some(13));
    }

    /// Captured 2026-11-04 from `recording/b46aa725…` with the credits lookup's
    /// `inc`: MusicBrainz credits the singers, not the cast.
    #[test]
    fn a_cast_song_credits_its_singers() {
        let c = parse_recording_credits(&fixture(include_str!(
            "fixtures/mb_recording_victorious_give_it_up.json"
        )));
        let names: Vec<&str> = c.artists.iter().map(|a| a.name.as_str()).collect();
        // Canonical names: she is credited as "Elizabeth Gillies" here.
        assert_eq!(names, ["Liz Gillies", "Ariana Grande"]);
        assert_eq!(c.artists[0].credited_as, "Elizabeth Gillies");
    }
}

// ── Classifier facts ──
//
// What `classify` needs about a recording, the work a piece is filed under,
// the release a listen came from and its release group. Each is cached in
// `mb_facts_cache` by MBID, answered by the mirror when one is configured, and
// only then by the API — and the caller says whether the API may be asked at
// all, because a page or an override re-applying a decision must never wait
// on a rate-limited service.

/// Where a fact came from, which is what the backfill's budget counts.
#[derive(Debug)]
pub enum Fetched<T> {
    /// The cache or the mirror: free.
    Known(T),
    /// An API request was made.
    Asked(T),
    /// Not cached, no mirror, and the caller did not allow a request.
    Unasked,
}

impl<T> Fetched<T> {
    pub fn into_value(self) -> Option<T> {
        match self {
            Fetched::Known(v) | Fetched::Asked(v) => Some(v),
            Fetched::Unasked => None,
        }
    }
    pub fn asked(&self) -> bool {
        matches!(self, Fetched::Asked(_))
    }
}

use crate::classify::{
    ArtistDates, GroupFacts, ParentWork, Performer, RecordingFacts, ReleaseFacts, WorkFacts,
    WorkRef,
};

/// Relationship attributes that are not an instrument or a voice.
const NOT_AN_INSTRUMENT: &[&str] = &[
    "solo",
    "guest",
    "additional",
    "co",
    "minor",
    "assistant",
    "executive",
    "associate",
    "live",
    "task",
];

fn tag_list(v: &serde_json::Value) -> Vec<(String, i64)> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| {
            Some((t["name"].as_str()?.to_lowercase(), t["count"].as_i64().unwrap_or(0)))
        })
        .collect()
}

fn artists_with(rels: &serde_json::Value, rel_type: &str) -> Vec<(String, String)> {
    rels.as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["target-type"] == "artist" && r["type"] == rel_type)
        .filter_map(|r| {
            Some((
                r["artist"]["name"].as_str()?.to_string(),
                r["artist"]["id"].as_str()?.to_string(),
            ))
        })
        .collect()
}

/// A recording lookup with `artist-rels+work-rels+work-level-rels+tags+genres`.
pub fn parse_recording_facts(v: &serde_json::Value) -> RecordingFacts {
    let mut facts = RecordingFacts {
        title: v["title"].as_str().unwrap_or("").to_string(),
        tags: tag_list(&v["tags"]),
        ..Default::default()
    };
    for (name, count) in tag_list(&v["genres"]) {
        if !facts.tags.iter().any(|(t, _)| *t == name) {
            facts.tags.push((name, count));
        }
    }
    for rel in v["relations"].as_array().into_iter().flatten() {
        match rel["target-type"].as_str() {
            Some("artist") => {
                let kind = rel["type"].as_str().unwrap_or("");
                if !matches!(
                    kind,
                    "conductor" | "performing orchestra" | "instrument" | "vocal" | "performer"
                ) {
                    continue;
                }
                let a = &rel["artist"];
                let attribute = rel["attributes"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|x| x.as_str())
                    .find(|x| !NOT_AN_INSTRUMENT.contains(x))
                    .map(str::to_string);
                facts.performers.push(Performer {
                    name: a["name"].as_str().unwrap_or("").to_string(),
                    mbid: a["id"].as_str().unwrap_or("").to_string(),
                    rel: kind.to_string(),
                    attribute,
                    artist_type: a["type"].as_str().map(str::to_string),
                    country: a["country"].as_str().map(str::to_string),
                });
            }
            Some("work") if rel["type"] == "performance" => {
                let w = &rel["work"];
                let mut languages: Vec<String> = w["languages"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|l| l.as_str().map(str::to_string))
                    .collect();
                if languages.is_empty() {
                    if let Some(l) = w["language"].as_str() {
                        languages.push(l.to_string());
                    }
                }
                let rels = &w["relations"];
                let parent = rels.as_array().into_iter().flatten().find_map(|r| {
                    (r["target-type"] == "work"
                        && r["type"] == "parts"
                        && r["direction"] == "backward")
                        .then(|| ParentWork {
                            mbid: r["work"]["id"].as_str().unwrap_or("").to_string(),
                            title: r["work"]["title"].as_str().unwrap_or("").to_string(),
                            work_type: r["work"]["type"].as_str().map(str::to_string),
                        })
                        .filter(|p| !p.mbid.is_empty())
                });
                facts.works.push(WorkRef {
                    mbid: w["id"].as_str().unwrap_or("").to_string(),
                    title: w["title"].as_str().unwrap_or("").to_string(),
                    work_type: w["type"].as_str().map(str::to_string),
                    languages,
                    composers: artists_with(rels, "composer"),
                    lyricist: !artists_with(rels, "lyricist").is_empty(),
                    parent,
                });
            }
            _ => {}
        }
    }
    facts
}

/// A work lookup with `tags+genres+work-rels+artist-rels`.
pub fn parse_work_facts(v: &serde_json::Value) -> WorkFacts {
    let rels = &v["relations"];
    let mut tags = tag_list(&v["tags"]);
    for (name, count) in tag_list(&v["genres"]) {
        if !tags.iter().any(|(t, _)| *t == name) {
            tags.push((name, count));
        }
    }
    WorkFacts {
        mbid: v["id"].as_str().unwrap_or("").to_string(),
        title: v["title"].as_str().unwrap_or("").to_string(),
        work_type: v["type"].as_str().map(str::to_string),
        tags,
        part_count: rels
            .as_array()
            .into_iter()
            .flatten()
            .filter(|r| {
                r["target-type"] == "work" && r["type"] == "parts" && r["direction"] == "forward"
            })
            .count() as i64,
        composers: artists_with(rels, "composer"),
        // The composer relationship's dates are the composition's: `begin`
        // when it was started, `end` when it was finished. The finish is the
        // year a piece is usually given.
        composed: rels
            .as_array()
            .into_iter()
            .flatten()
            .filter(|r| r["target-type"] == "artist" && r["type"] == "composer")
            .find_map(|r| {
                r["end"].as_str().or_else(|| r["begin"].as_str()).and_then(crate::classify::year_of)
            }),
    }
}

/// An artist lookup (no `inc`): type, gender, country and life span.
/// Every name MusicBrainz knows an artist by: its own, its sort name, and its
/// aliases — 이문세's "Lee Moon Sae", 王羽佳's "Yuja Wang" (Tapedeck #154).
///
/// Read for two things only: whether a spelling on a listen is really this
/// artist (an MBID on a credit is not proof — see `unify_artist_spellings`),
/// and which of the names to show.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ArtistNames {
    pub name: String,
    #[serde(default)]
    pub sort_name: String,
    #[serde(default)]
    pub aliases: Vec<ArtistAlias>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ArtistAlias {
    pub name: String,
    #[serde(default)]
    pub locale: Option<String>,
    #[serde(default)]
    pub primary: bool,
    /// `Artist name`, `Legal name`, `Search hint`…
    #[serde(default)]
    pub kind: Option<String>,
}

impl ArtistNames {
    /// The English name: the alias MusicBrainz marks primary for an `en`
    /// locale. None when it has none (이문세's aliases carry no locale) — the
    /// caller falls back to the spelling played most.
    pub fn english(&self) -> Option<&str> {
        self.aliases
            .iter()
            .filter(|a| a.primary)
            .find(|a| a.locale.as_deref().is_some_and(|l| l == "en" || l.starts_with("en_")))
            .map(|a| a.name.as_str())
            .filter(|n| !n.trim().is_empty())
    }

    /// Every spelling, the sort name turned round too ("Lee, Moon Sae" →
    /// "Moon Sae Lee").
    pub fn spellings(&self) -> Vec<String> {
        let mut out = vec![self.name.clone()];
        if !self.sort_name.trim().is_empty() {
            out.push(self.sort_name.clone());
            if let Some((last, first)) = self.sort_name.split_once(", ") {
                out.push(format!("{first} {last}"));
            }
        }
        out.extend(self.aliases.iter().map(|a| a.name.clone()));
        out.retain(|n| !n.trim().is_empty());
        out
    }

    /// Is `spelling` one of this artist's names? Spacing, case, punctuation
    /// and diacritics aside ("Wang Yujia" is "Wáng Yǔjiā"), never a guess
    /// beyond what MusicBrainz lists — no romaniser: "Lee Moon Sae" is not
    /// Revised Romanisation, which would say "I Mun-se". (`db::aliases`
    /// reads the stored spellings the same way.)
    #[cfg(test)]
    pub fn knows(&self, spelling: &str) -> bool {
        self.spellings().iter().any(|n| crate::db::artist_matches(n, spelling))
    }
}

/// An artist lookup with `inc=aliases`.
pub fn parse_artist_names(v: &serde_json::Value) -> ArtistNames {
    ArtistNames {
        name: v["name"].as_str().unwrap_or("").to_string(),
        sort_name: v["sort-name"].as_str().unwrap_or("").to_string(),
        aliases: v["aliases"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|a| {
                Some(ArtistAlias {
                    name: a["name"].as_str()?.to_string(),
                    locale: a["locale"].as_str().map(str::to_string),
                    primary: a["primary"].as_bool().unwrap_or(false),
                    kind: a["type"].as_str().map(str::to_string),
                })
            })
            .collect(),
    }
}

pub fn parse_artist_dates(v: &serde_json::Value) -> ArtistDates {
    let span = &v["life-span"];
    ArtistDates {
        name: v["name"].as_str().unwrap_or("").to_string(),
        kind: v["type"].as_str().map(str::to_string),
        gender: v["gender"].as_str().map(str::to_lowercase),
        country: v["country"].as_str().map(str::to_string),
        begin: span["begin"].as_str().map(str::to_string),
        end: span["end"].as_str().map(str::to_string),
        ended: span["ended"].as_bool().unwrap_or(false),
    }
}

/// A release lookup with `release-groups+recordings+artist-credits`.
pub fn parse_release_facts(v: &serde_json::Value) -> ReleaseFacts {
    let ids = |credit: &serde_json::Value| -> Vec<String> {
        credit
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|c| c["artist"]["id"].as_str().map(str::to_string))
            .collect()
    };
    let own = ids(&v["artist-credit"]);
    let (mut tracks, mut sole) = (0i64, 0i64);
    for medium in v["media"].as_array().into_iter().flatten() {
        for t in medium["tracks"].as_array().into_iter().flatten() {
            tracks += 1;
            let credit = ids(&t["recording"]["artist-credit"]);
            if !credit.is_empty() && credit.iter().all(|a| own.contains(a)) {
                sole += 1;
            }
        }
    }
    let rg = &v["release-group"];
    ReleaseFacts {
        title: v["title"].as_str().unwrap_or("").to_string(),
        group_mbid: rg["id"].as_str().map(str::to_string),
        group_title: rg["title"].as_str().unwrap_or("").to_string(),
        primary_type: rg["primary-type"].as_str().map(str::to_string),
        secondary_types: rg["secondary-types"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|s| s.as_str().map(str::to_string))
            .collect(),
        artist_mbids: own,
        track_count: tracks,
        sole_tracks: sole,
    }
}

/// The label MusicBrainz files self-released music under. Not a label.
const NO_LABEL: &str = "157afde4-4bf5-4039-8ad2-5a15acc85176";

/// When a release's album first came out, and who put it out.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ReleaseIssue {
    pub title: String,
    pub group_mbid: Option<String>,
    /// The release group's first release: `2013-05-17`, `2013-05` or `2013`,
    /// as much of it as MusicBrainz knows.
    pub released: Option<String>,
    /// MBID and name, in the order the release prints them.
    pub labels: Vec<(String, String)>,
    /// How many tracks are on it, over all its discs.
    pub tracks: Option<i64>,
}

impl ReleaseIssue {
    fn add_label(&mut self, mbid: &str, name: &str) {
        let known = self.labels.iter().any(|(m, _)| m == mbid);
        if !known && mbid != NO_LABEL && !mbid.is_empty() && !name.trim().is_empty() {
            self.labels.push((mbid.into(), name.trim().into()));
        }
    }
}

/// A release lookup with `labels+release-groups+media`.
pub fn parse_release_issue(v: &serde_json::Value) -> ReleaseIssue {
    let group = &v["release-group"];
    let mut r = ReleaseIssue {
        title: v["title"].as_str().unwrap_or("").to_string(),
        group_mbid: group["id"].as_str().map(str::to_string),
        released: [&group["first-release-date"], &v["date"]]
            .iter()
            .find_map(|d| d.as_str().filter(|d| !d.is_empty()))
            .map(str::to_string),
        labels: Vec::new(),
        tracks: v["media"]
            .as_array()
            .map(|discs| discs.iter().filter_map(|d| d["track-count"].as_i64()).sum())
            .filter(|n| *n > 0),
    };
    for l in v["label-info"].as_array().into_iter().flatten() {
        // A catalogue number can stand alone, with no label beside it.
        r.add_label(
            l["label"]["id"].as_str().unwrap_or(""),
            l["label"]["name"].as_str().unwrap_or(""),
        );
    }
    r
}

/// A release-group lookup with `tags+genres`.
pub fn parse_group_facts(v: &serde_json::Value) -> GroupFacts {
    GroupFacts { genres: tag_list(&v["genres"]), tags: tag_list(&v["tags"]) }
}

impl MusicBrainzClient {
    async fn facts_cached<T: serde::de::DeserializeOwned>(
        &self,
        kind: &str,
        mbid: &str,
    ) -> Option<T> {
        let row: Option<(String,)> = sqlx::query_as(&crate::sql!(
            "SELECT body FROM mb_facts_cache WHERE kind = ? AND mbid = ?",
        ))
        .bind(kind)
        .bind(mbid)
        .fetch_optional(&self.sqlite_pool)
        .await
        .ok()
        .flatten();
        row.and_then(|(b,)| serde_json::from_str(&b).ok())
    }

    async fn facts_store<T: Serialize>(&self, kind: &str, mbid: &str, value: &T) {
        let _ = sqlx::query(&crate::sql!(
            "INSERT INTO mb_facts_cache (kind, mbid, body, fetched_at) VALUES (?, ?, ?, ?)
             ON CONFLICT (kind, mbid) DO UPDATE SET body = excluded.body, fetched_at = excluded.fetched_at",
        ))
        .bind(kind)
        .bind(mbid)
        .bind(serde_json::to_string(value).unwrap_or_else(|_| "{}".into()))
        .bind(chrono::Utc::now().timestamp())
        .execute(&self.sqlite_pool)
        .await;
    }

    /// Why this instance never asks MusicBrainz, if it doesn't.
    pub fn refuses(&self) -> Option<&'static str> {
        if crate::replica::is_replica() {
            Some("replica")
        } else if contact_is_placeholder(&self.config.user_agent) {
            Some("no_contact")
        } else {
            None
        }
    }

    /// One page of a browse, uncached: the radar keeps what it needs of it.
    pub async fn browse<T: Default>(
        &self,
        path: &str,
        parse: fn(&serde_json::Value) -> T,
    ) -> Result<T> {
        self.facts_api(path, parse).await
    }

    /// One API lookup, parsed. A 404 is an answer — the empty value — so a
    /// recording MusicBrainz has merged away is not asked about forever.
    async fn facts_api<T: Default>(
        &self,
        path: &str,
        parse: fn(&serde_json::Value) -> T,
    ) -> Result<T> {
        let url = format!("{}/{}", self.config.api_base_url.trim_end_matches('/'), path);
        let resp = self.api_get(&url).await?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(T::default());
        }
        if !resp.status().is_success() {
            return Err(anyhow!("MusicBrainz API error: {}", resp.status()));
        }
        Ok(parse(&resp.json::<serde_json::Value>().await?))
    }

    pub async fn recording_facts(
        &self,
        mbid: &str,
        allow_api: bool,
    ) -> Result<Fetched<RecordingFacts>> {
        if let Some(v) = self.facts_cached("recording", mbid).await {
            return Ok(Fetched::Known(v));
        }
        if let Some(pool) = &self.postgres_pool {
            if let Ok(v) = mirror_recording_facts(pool, mbid).await {
                self.facts_store("recording", mbid, &v).await;
                return Ok(Fetched::Known(v));
            }
        }
        if !allow_api {
            return Ok(Fetched::Unasked);
        }
        let v = self
            .facts_api(
                &format!("recording/{mbid}?inc=artist-credits+artist-rels+work-rels+work-level-rels+tags+genres&fmt=json"),
                parse_recording_facts,
            )
            .await?;
        self.facts_store("recording", mbid, &v).await;
        Ok(Fetched::Asked(v))
    }

    pub async fn work_facts(&self, mbid: &str, allow_api: bool) -> Result<Fetched<WorkFacts>> {
        if let Some(v) = self.facts_cached("work", mbid).await {
            return Ok(Fetched::Known(v));
        }
        if let Some(pool) = &self.postgres_pool {
            if let Ok(v) = mirror_work_facts(pool, mbid).await {
                self.facts_store("work", mbid, &v).await;
                return Ok(Fetched::Known(v));
            }
        }
        if !allow_api {
            return Ok(Fetched::Unasked);
        }
        let v = self
            .facts_api(
                &format!("work/{mbid}?inc=tags+genres+work-rels+artist-rels&fmt=json"),
                parse_work_facts,
            )
            .await?;
        self.facts_store("work", mbid, &v).await;
        Ok(Fetched::Asked(v))
    }

    pub async fn release_facts(
        &self,
        mbid: &str,
        allow_api: bool,
    ) -> Result<Fetched<ReleaseFacts>> {
        if let Some(v) = self.facts_cached("release", mbid).await {
            return Ok(Fetched::Known(v));
        }
        if let Some(pool) = &self.postgres_pool {
            if let Ok(v) = mirror_release_facts(pool, mbid).await {
                self.facts_store("release", mbid, &v).await;
                return Ok(Fetched::Known(v));
            }
        }
        if !allow_api {
            return Ok(Fetched::Unasked);
        }
        let v = self
            .facts_api(
                &format!("release/{mbid}?inc=release-groups+recordings+artist-credits&fmt=json"),
                parse_release_facts,
            )
            .await?;
        self.facts_store("release", mbid, &v).await;
        Ok(Fetched::Asked(v))
    }

    /// Uncached: `release_facts` in the database keeps every answer for good.
    pub async fn release_issue(
        &self,
        mbid: &str,
        allow_api: bool,
    ) -> Result<Fetched<ReleaseIssue>> {
        if let Some(pool) = &self.postgres_pool {
            if let Ok(v) = mirror_release_issue(pool, mbid).await {
                return Ok(Fetched::Known(v));
            }
        }
        if !allow_api {
            return Ok(Fetched::Unasked);
        }
        self.facts_api(
            &format!("release/{mbid}?inc=labels+release-groups+media&fmt=json"),
            parse_release_issue,
        )
        .await
        .map(Fetched::Asked)
    }

    pub async fn artist_dates(&self, mbid: &str, allow_api: bool) -> Result<Fetched<ArtistDates>> {
        if let Some(v) = self.facts_cached("artist", mbid).await {
            return Ok(Fetched::Known(v));
        }
        if let Some(pool) = &self.postgres_pool {
            if let Ok(v) = mirror_artist_dates(pool, mbid).await {
                self.facts_store("artist", mbid, &v).await;
                return Ok(Fetched::Known(v));
            }
        }
        if !allow_api {
            return Ok(Fetched::Unasked);
        }
        let v = self.facts_api(&format!("artist/{mbid}?fmt=json"), parse_artist_dates).await?;
        self.facts_store("artist", mbid, &v).await;
        Ok(Fetched::Asked(v))
    }

    /// An artist's names and aliases (#154). Cache, then mirror, then API.
    pub async fn artist_names(&self, mbid: &str, allow_api: bool) -> Result<Fetched<ArtistNames>> {
        if let Some(v) = self.facts_cached("names", mbid).await {
            return Ok(Fetched::Known(v));
        }
        if let Some(pool) = &self.postgres_pool {
            if let Ok(v) = mirror_artist_names(pool, mbid).await {
                self.facts_store("names", mbid, &v).await;
                return Ok(Fetched::Known(v));
            }
        }
        if !allow_api {
            return Ok(Fetched::Unasked);
        }
        let v = self
            .facts_api(&format!("artist/{mbid}?inc=aliases&fmt=json"), parse_artist_names)
            .await?;
        self.facts_store("names", mbid, &v).await;
        Ok(Fetched::Asked(v))
    }

    pub async fn group_facts(&self, mbid: &str, allow_api: bool) -> Result<Fetched<GroupFacts>> {
        if let Some(v) = self.facts_cached("group", mbid).await {
            return Ok(Fetched::Known(v));
        }
        if let Some(pool) = &self.postgres_pool {
            if let Ok(v) = mirror_group_facts(pool, mbid).await {
                self.facts_store("group", mbid, &v).await;
                return Ok(Fetched::Known(v));
            }
        }
        if !allow_api {
            return Ok(Fetched::Unasked);
        }
        let v = self
            .facts_api(&format!("release-group/{mbid}?inc=tags+genres&fmt=json"), parse_group_facts)
            .await?;
        self.facts_store("group", mbid, &v).await;
        Ok(Fetched::Asked(v))
    }
}

// ── Who a recording MBID names ──
//
// Asked when a listen is edited by hand (`PATCH /api/v1/scrobbles/:id`): an
// MBID pasted into the Recording field is checked against the listen it is
// being given to, so a wrong paste cannot quietly turn one song into another
// wherever MBIDs decide (loves, works, the classical pieces, genres). Tapedeck
// #110. "Can't tell" is always an answer — no cache, no mirror and no contact
// means the edit goes through as it always did.

/// A recording's title and everyone its artist credit names.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RecordingIdentity {
    pub title: String,
    /// The artists as this recording credits them, in credit order — for the
    /// message only. Empty when no tier could read the credit.
    pub artists: Vec<String>,
}

impl RecordingIdentity {
    /// "Get Lucky" by Daft Punk, Pharrell Williams & Nile Rodgers — for a person.
    pub fn describe(&self) -> String {
        match self.artists.as_slice() {
            [] => format!("\u{201c}{}\u{201d}", self.title),
            [one] => format!("\u{201c}{}\u{201d} by {one}", self.title),
            [init @ .., last] => {
                format!("\u{201c}{}\u{201d} by {} & {last}", self.title, init.join(", "))
            }
        }
    }

    /// Does this recording plainly name another song than the listen's?
    ///
    /// **The title decides; the artists do not.** "Agree" is loose on
    /// purpose, because the field exists for corrections: case, accents,
    /// punctuation, a version suffix ("(Live)", "- Remastered 2011"), a
    /// featuring credit and a few characters of junk around the name all still
    /// agree ("Joga (corrected)" is Jóga). The artist is left out because a
    /// right MBID so often disagrees with the sent artist: a soundtrack sent as
    /// "A.R. Rahman" or "Victorious Cast" that MusicBrainz credits to the
    /// singers (the album-artist rule), and a cover, which performs the same
    /// work and so files the same everywhere a work decides.
    pub fn names_another_song(&self, title: &str) -> bool {
        !self.title.trim().is_empty() && !titles_agree(title, &self.title)
    }
}

/// The forms a title is compared in: whole, without a featuring credit, and
/// without a version suffix.
fn title_forms(t: &str) -> Vec<String> {
    let stripped = crate::db::strip_featuring(t);
    let cut = [" - ", " (", " ["].iter().filter_map(|sep| stripped.find(sep)).min();
    let base = cut.map_or(stripped, |i| &stripped[..i]);
    let mut forms: Vec<String> = Vec::new();
    for f in [t, stripped, base] {
        let n = crate::db::normalise_artist(f);
        if !n.is_empty() && !forms.contains(&n) {
            forms.push(n);
        }
    }
    forms
}

pub(crate) fn titles_agree(a: &str, b: &str) -> bool {
    let (fa, fb) = (title_forms(a), title_forms(b));
    fa.iter().any(|x| fb.iter().any(|y| contains_either(x, y, 4)))
}

/// Equal, or the shorter (at least `min` characters, so "Up" is not inside
/// every title with an "up" in it) is inside the longer.
fn contains_either(x: &str, y: &str, min: usize) -> bool {
    if x.is_empty() || y.is_empty() {
        return false;
    }
    if x == y {
        return true;
    }
    let (short, long) = if x.chars().count() <= y.chars().count() { (x, y) } else { (y, x) };
    short.chars().count() >= min && long.contains(short)
}

/// Is this a MusicBrainz id — a UUID in its hyphenated form?
pub fn is_mbid(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 36
        && b.iter().enumerate().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => *c == b'-',
            _ => c.is_ascii_hexdigit(),
        })
}

impl MusicBrainzClient {
    /// Who `mbid` names: the cache, then the mirror, then the API when this
    /// instance may ask it. `None` is "can't tell" — not cached, no mirror, no
    /// contact, MusicBrainz down, or a recording it does not know — and never
    /// a reason to refuse anything.
    pub async fn recording_identity(&self, mbid: &str) -> Option<RecordingIdentity> {
        if !is_mbid(mbid) {
            return None;
        }
        // `recording_facts` refuses the API by itself without a contact, so
        // `true` here costs nothing on an instance that may not ask.
        let facts = self.recording_facts(mbid, true).await.ok()?.into_value()?;
        if facts.title.trim().is_empty() {
            return None;
        }
        Some(RecordingIdentity { title: facts.title, artists: self.credit_names(mbid).await })
    }

    /// A recording's artist credit as it is written; empty when no tier could
    /// say.
    async fn credit_names(&self, mbid: &str) -> Vec<String> {
        if let Some(pool) = &self.postgres_pool {
            if let Ok(names) = mirror_credit_names(pool, mbid).await {
                if !names.is_empty() {
                    return names;
                }
            }
        }
        match self.fetch_recording_credits(mbid).await {
            Ok(c) => c
                .artists
                .into_iter()
                .map(|a| if a.credited_as.is_empty() { a.name } else { a.credited_as })
                .collect(),
            Err(_) => Vec::new(),
        }
    }
}

async fn mirror_credit_names(pool: &Pool<Postgres>, mbid: &str) -> Result<Vec<String>> {
    let rows: Vec<(String,)> = sqlx::query_as(&crate::sql!(
        "SELECT acn.name FROM recording r
           JOIN artist_credit_name acn ON acn.artist_credit = r.artist_credit
          WHERE r.gid = $1::uuid
          ORDER BY acn.position"
    ))
    .bind(mbid)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(|(n,)| n).collect())
}

/// Every artist's tags on the mirror, under its name and under each alias:
/// `(name, tags most votes first and ';'-joined, total votes)`. Only the
/// #159 bench reads the whole table (`session_stats::lb_bench`).
#[cfg(test)]
pub(crate) async fn mirror_every_artist_tags(
    pool: &Pool<Postgres>,
) -> Result<Vec<(String, String, i64)>> {
    Ok(sqlx::query_as(&crate::sql!(
        "WITH g AS (
           SELECT x.artist, string_agg(lower(trim(t.name)), ';' ORDER BY x.count DESC, t.name) AS tags,
                  sum(x.count)::bigint AS votes
             FROM artist_tag x JOIN tag t ON t.id = x.tag WHERE x.count > 0 GROUP BY x.artist)
         SELECT a.name, g.tags, g.votes FROM g JOIN artist a ON a.id = g.artist
         UNION ALL
         SELECT al.name, g.tags, g.votes FROM g JOIN artist_alias al ON al.artist = g.artist"
    ))
    .fetch_all(pool)
    .await?)
}

// The mirror's answers to the same four questions. Plain SQL against the
// MusicBrainz schema (`search_path` names it), `$1` placeholders because this
// pool is always Postgres. Link types by name rather than id, so a schema
// renumbering cannot silently change what is asked.

fn split_pairs(s: &str) -> Vec<(String, String)> {
    s.lines()
        .filter_map(|l| l.split_once('\t'))
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
}

fn split_tags(s: &str) -> Vec<(String, i64)> {
    split_pairs(s).into_iter().map(|(n, c)| (n, c.parse().unwrap_or(0))).collect()
}

async fn mirror_recording_facts(pool: &Pool<Postgres>, mbid: &str) -> Result<RecordingFacts> {
    let title: Option<(String,)> =
        sqlx::query_as(&crate::sql!("SELECT name FROM recording WHERE gid = $1::uuid"))
            .bind(mbid)
            .fetch_optional(pool)
            .await?;
    let Some((title,)) = title else { return Ok(RecordingFacts::default()) };

    #[allow(clippy::type_complexity)]
    let performers: Vec<(String, String, String, Option<String>, Option<String>, Option<String>)> = sqlx::query_as(&crate::sql!(
        "SELECT a.name, a.gid::text, lt.name,
                (SELECT string_agg(lat.name, E'\\n') FROM link_attribute la
                   JOIN link_attribute_type lat ON lat.id = la.attribute_type WHERE la.link = l.id),
                at.name,
                (SELECT i.code FROM iso_3166_1 i WHERE i.area = a.area LIMIT 1)
           FROM recording r
           JOIN l_artist_recording lar ON lar.entity1 = r.id
           JOIN link l ON l.id = lar.link
           JOIN link_type lt ON lt.id = l.link_type
           JOIN artist a ON a.id = lar.entity0
           LEFT JOIN artist_type at ON at.id = a.type
          WHERE r.gid = $1::uuid
            AND lt.name IN ('conductor', 'performing orchestra', 'instrument', 'vocal', 'performer')"
    ))
    .bind(mbid)
    .fetch_all(pool)
    .await?;

    #[allow(clippy::type_complexity)]
    let works: Vec<(
        String,
        String,
        Option<String>,
        String,
        String,
        bool,
        Option<String>,
        Option<String>,
        Option<String>,
    )> = sqlx::query_as(&crate::sql!(
        "SELECT w.gid::text, w.name, wt.name,
                    COALESCE((SELECT string_agg(lg.iso_code_3, ',') FROM work_language wl
                               JOIN language lg ON lg.id = wl.language WHERE wl.work = w.id), ''),
                    COALESCE((SELECT string_agg(a.name || E'\\t' || a.gid::text, E'\\n')
                                FROM l_artist_work law JOIN link l ON l.id = law.link
                                JOIN link_type lt ON lt.id = l.link_type AND lt.name = 'composer'
                                JOIN artist a ON a.id = law.entity0 WHERE law.entity1 = w.id), ''),
                    EXISTS (SELECT 1 FROM l_artist_work law JOIN link l ON l.id = law.link
                              JOIN link_type lt ON lt.id = l.link_type AND lt.name = 'lyricist'
                             WHERE law.entity1 = w.id),
                    p.gid::text, p.name, pt.name
               FROM recording r
               JOIN l_recording_work lrw ON lrw.entity0 = r.id
               JOIN link lk ON lk.id = lrw.link
               JOIN link_type lkt ON lkt.id = lk.link_type AND lkt.name = 'performance'
               JOIN work w ON w.id = lrw.entity1
               LEFT JOIN work_type wt ON wt.id = w.type
               LEFT JOIN LATERAL (
                    SELECT pw.gid, pw.name, pw.type FROM l_work_work lww
                      JOIN link l2 ON l2.id = lww.link
                      JOIN link_type lt2 ON lt2.id = l2.link_type AND lt2.name = 'parts'
                      JOIN work pw ON pw.id = lww.entity0
                     WHERE lww.entity1 = w.id LIMIT 1) p ON TRUE
               LEFT JOIN work_type pt ON pt.id = p.type
              WHERE r.gid = $1::uuid"
    ))
    .bind(mbid)
    .fetch_all(pool)
    .await?;

    let tags: Vec<(String, i64)> = sqlx::query_as(&crate::sql!(
        "SELECT t.name, rt.count::bigint FROM recording_tag rt
           JOIN tag t ON t.id = rt.tag JOIN recording r ON r.id = rt.recording
          WHERE r.gid = $1::uuid AND rt.count > 0"
    ))
    .bind(mbid)
    .fetch_all(pool)
    .await?;

    Ok(RecordingFacts {
        title,
        performers: performers
            .into_iter()
            .map(|(name, mbid, rel, attrs, artist_type, country)| Performer {
                name,
                mbid,
                rel,
                attribute: attrs.and_then(|a| {
                    a.lines().find(|x| !NOT_AN_INSTRUMENT.contains(x)).map(str::to_string)
                }),
                artist_type,
                country,
            })
            .collect(),
        works: works
            .into_iter()
            .map(|(mbid, title, work_type, langs, composers, lyricist, pg, pn, pt)| WorkRef {
                mbid,
                title,
                work_type,
                languages: langs.split(',').filter(|l| !l.is_empty()).map(str::to_string).collect(),
                composers: split_pairs(&composers),
                lyricist,
                parent: match (pg, pn) {
                    (Some(mbid), Some(title)) => Some(ParentWork { mbid, title, work_type: pt }),
                    _ => None,
                },
            })
            .collect(),
        tags,
    })
}

async fn mirror_work_facts(pool: &Pool<Postgres>, mbid: &str) -> Result<WorkFacts> {
    #[allow(clippy::type_complexity)]
    let row: Option<(String, Option<String>, i64, String, String, Option<i32>)> = sqlx::query_as(&crate::sql!(
        "SELECT w.name, wt.name,
                (SELECT count(*) FROM l_work_work lww JOIN link l ON l.id = lww.link
                   JOIN link_type lt ON lt.id = l.link_type AND lt.name = 'parts'
                  WHERE lww.entity0 = w.id),
                COALESCE((SELECT string_agg(t.name || E'\\t' || x.count, E'\\n') FROM work_tag x
                            JOIN tag t ON t.id = x.tag WHERE x.work = w.id AND x.count > 0), ''),
                COALESCE((SELECT string_agg(a.name || E'\\t' || a.gid::text, E'\\n')
                            FROM l_artist_work law JOIN link l ON l.id = law.link
                            JOIN link_type lt ON lt.id = l.link_type AND lt.name = 'composer'
                            JOIN artist a ON a.id = law.entity0 WHERE law.entity1 = w.id), ''),
                (SELECT COALESCE(l.end_date_year, l.begin_date_year)::int
                   FROM l_artist_work law JOIN link l ON l.id = law.link
                   JOIN link_type lt ON lt.id = l.link_type AND lt.name = 'composer'
                  WHERE law.entity1 = w.id AND COALESCE(l.end_date_year, l.begin_date_year) IS NOT NULL
                  LIMIT 1)
           FROM work w LEFT JOIN work_type wt ON wt.id = w.type
          WHERE w.gid = $1::uuid"
    ))
    .bind(mbid)
    .fetch_optional(pool)
    .await?;
    Ok(match row {
        Some((title, work_type, parts, tags, composers, composed)) => WorkFacts {
            mbid: mbid.to_string(),
            title,
            work_type,
            tags: split_tags(&tags),
            part_count: parts,
            composers: split_pairs(&composers),
            composed,
        },
        None => WorkFacts::default(),
    })
}

async fn mirror_artist_dates(pool: &Pool<Postgres>, mbid: &str) -> Result<ArtistDates> {
    #[allow(clippy::type_complexity)]
    let row: Option<(
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        bool,
    )> = sqlx::query_as(&crate::sql!(
        "SELECT a.name, at.name, lower(g.name),
                    (SELECT i.code FROM iso_3166_1 i WHERE i.area = a.area LIMIT 1),
                    CASE WHEN a.begin_date_year IS NULL THEN NULL ELSE
                        lpad(a.begin_date_year::text, 4, '0')
                        || COALESCE('-' || lpad(a.begin_date_month::text, 2, '0'), '')
                        || COALESCE('-' || lpad(a.begin_date_day::text, 2, '0'), '') END,
                    CASE WHEN a.end_date_year IS NULL THEN NULL ELSE
                        lpad(a.end_date_year::text, 4, '0')
                        || COALESCE('-' || lpad(a.end_date_month::text, 2, '0'), '')
                        || COALESCE('-' || lpad(a.end_date_day::text, 2, '0'), '') END,
                    a.ended
               FROM artist a LEFT JOIN artist_type at ON at.id = a.type
               LEFT JOIN gender g ON g.id = a.gender
              WHERE a.gid = $1::uuid"
    ))
    .bind(mbid)
    .fetch_optional(pool)
    .await?;
    Ok(match row {
        Some((name, kind, gender, country, begin, end, ended)) => {
            ArtistDates { name, kind, gender, country, begin, end, ended }
        }
        None => ArtistDates::default(),
    })
}

// The dump's `artist_alias` (name, locale, primary_for_locale, type). Not
// exercised by a test here — there is no mirror in CI — so a failure falls
// through to the API like every other mirror read.
async fn mirror_artist_names(pool: &Pool<Postgres>, mbid: &str) -> Result<ArtistNames> {
    let row: Option<(String, String)> = sqlx::query_as(&crate::sql!(
        "SELECT a.name, a.sort_name FROM artist a WHERE a.gid = $1::uuid"
    ))
    .bind(mbid)
    .fetch_optional(pool)
    .await?;
    let Some((name, sort_name)) = row else { return Ok(ArtistNames::default()) };
    let aliases: Vec<(String, Option<String>, bool, Option<String>)> =
        sqlx::query_as(&crate::sql!(
            "SELECT aa.name, aa.locale, aa.primary_for_locale, t.name
           FROM artist_alias aa JOIN artist a ON a.id = aa.artist
           LEFT JOIN artist_alias_type t ON t.id = aa.type
          WHERE a.gid = $1::uuid"
        ))
        .bind(mbid)
        .fetch_all(pool)
        .await?;
    Ok(ArtistNames {
        name,
        sort_name,
        aliases: aliases
            .into_iter()
            .map(|(name, locale, primary, kind)| ArtistAlias { name, locale, primary, kind })
            .collect(),
    })
}

async fn mirror_release_facts(pool: &Pool<Postgres>, mbid: &str) -> Result<ReleaseFacts> {
    #[allow(clippy::type_complexity)]
    let row: Option<(String, String, String, Option<String>, String, String, i64, i64)> =
        sqlx::query_as(&crate::sql!(
            "WITH rel AS (
                SELECT r.id, r.name, r.artist_credit, rg.id AS rgid, rg.gid::text AS rggid,
                       rg.name AS rgname, pt.name AS ptype
                  FROM release r JOIN release_group rg ON rg.id = r.release_group
                  LEFT JOIN release_group_primary_type pt ON pt.id = rg.type
                 WHERE r.gid = $1::uuid),
             own AS (SELECT acn.artist FROM rel JOIN artist_credit_name acn ON acn.artist_credit = rel.artist_credit),
             tr AS (SELECT t.recording FROM rel JOIN medium m ON m.release = rel.id JOIN track t ON t.medium = m.id)
             SELECT rel.name, rel.rggid, rel.rgname, rel.ptype,
                    COALESCE((SELECT string_agg(st.name, ',') FROM release_group_secondary_type_join j
                                JOIN release_group_secondary_type st ON st.id = j.secondary_type
                               WHERE j.release_group = rel.rgid), ''),
                    COALESCE((SELECT string_agg(a.gid::text, ',') FROM own JOIN artist a ON a.id = own.artist), ''),
                    (SELECT count(*) FROM tr),
                    (SELECT count(*) FROM tr WHERE NOT EXISTS (
                        SELECT 1 FROM recording rc JOIN artist_credit_name acn ON acn.artist_credit = rc.artist_credit
                         WHERE rc.id = tr.recording AND acn.artist NOT IN (SELECT artist FROM own)))
               FROM rel"
        ))
        .bind(mbid)
        .fetch_optional(pool)
        .await?;
    Ok(match row {
        Some((title, group, group_title, primary, secondary, artists, tracks, sole)) => {
            ReleaseFacts {
                title,
                group_mbid: Some(group),
                group_title,
                primary_type: primary,
                secondary_types: secondary
                    .split(',')
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect(),
                artist_mbids: artists
                    .split(',')
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect(),
                track_count: tracks,
                sole_tracks: sole,
            }
        }
        None => ReleaseFacts::default(),
    })
}

async fn mirror_release_issue(pool: &Pool<Postgres>, mbid: &str) -> Result<ReleaseIssue> {
    let row: Option<(String, String, Option<String>, Option<i64>)> = sqlx::query_as(&crate::sql!(
        "SELECT r.name, rg.gid::text,
                CASE WHEN m.first_release_date_year IS NULL THEN NULL ELSE
                    lpad(m.first_release_date_year::text, 4, '0')
                    || COALESCE('-' || lpad(m.first_release_date_month::text, 2, '0')
                        || COALESCE('-' || lpad(m.first_release_date_day::text, 2, '0'), ''), '') END,
                (SELECT SUM(d.track_count)::bigint FROM medium d WHERE d.release = r.id)
           FROM release r JOIN release_group rg ON rg.id = r.release_group
           LEFT JOIN release_group_meta m ON m.id = rg.id
          WHERE r.gid = $1::uuid"
    ))
    .bind(mbid)
    .fetch_optional(pool)
    .await?;
    let Some((title, group, released, tracks)) = row else { return Ok(ReleaseIssue::default()) };
    let mut r =
        ReleaseIssue { title, group_mbid: Some(group), released, labels: Vec::new(), tracks };
    let labels: Vec<(String, String)> = sqlx::query_as(&crate::sql!(
        "SELECT l.gid::text, l.name
           FROM release_label rl JOIN label l ON l.id = rl.label
           JOIN release r ON r.id = rl.release
          WHERE r.gid = $1::uuid ORDER BY rl.id"
    ))
    .bind(mbid)
    .fetch_all(pool)
    .await?;
    labels.iter().for_each(|(mbid, name)| r.add_label(mbid, name));
    Ok(r)
}

async fn mirror_group_facts(pool: &Pool<Postgres>, mbid: &str) -> Result<GroupFacts> {
    let rows: Vec<(String, i64, bool)> = sqlx::query_as(&crate::sql!(
        "SELECT t.name, x.count::bigint, EXISTS (SELECT 1 FROM genre g WHERE g.name = t.name)
           FROM release_group_tag x JOIN tag t ON t.id = x.tag
           JOIN release_group rg ON rg.id = x.release_group
          WHERE rg.gid = $1::uuid AND x.count > 0"
    ))
    .bind(mbid)
    .fetch_all(pool)
    .await?;
    Ok(GroupFacts {
        genres: rows.iter().filter(|r| r.2).map(|r| (r.0.clone(), r.1)).collect(),
        tags: rows.into_iter().map(|r| (r.0, r.1)).collect(),
    })
}

#[cfg(test)]
mod facts_parse_tests {
    use super::*;

    fn fixture(name: &str) -> serde_json::Value {
        let path = format!("{}/src/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    #[test]
    fn a_release_says_when_its_album_came_out_and_who_put_it_out() {
        let mut v = fixture("mb_release_ram_labels.json");
        let r = parse_release_issue(&v);
        assert_eq!(r.title, "Random Access Memories");
        assert_eq!(r.group_mbid.as_deref(), Some("aa997ea0-2936-40bd-884d-3af8a0e064dc"));
        assert_eq!(r.released.as_deref(), Some("2013-05-17"));
        assert_eq!(r.tracks, Some(13));
        let columbia = ("011d1192-6f65-45bd-85c4-0400dd45693e".to_string(), "Columbia".to_string());
        assert_eq!(r.labels, vec![columbia.clone()]);
        // A second catalogue number of one label, one with no label at all,
        // and MusicBrainz's stand-in for having none.
        let again = v["label-info"][0].clone();
        v["label-info"].as_array_mut().unwrap().extend([
            again,
            serde_json::json!({ "catalog-number": "X", "label": null }),
            serde_json::json!({ "label": { "id": NO_LABEL, "name": "[no label]" } }),
        ]);
        assert_eq!(parse_release_issue(&v).labels, vec![columbia]);
        assert_eq!(parse_release_issue(&serde_json::json!({})), ReleaseIssue::default());
    }

    #[test]
    fn a_classical_recording_names_its_performers_and_its_parent_work() {
        let f = parse_recording_facts(&fixture("mb_recording_hahn_mendelssohn.json"));
        let hahn = f.performers.iter().find(|p| p.name == "Hilary Hahn").unwrap();
        assert_eq!((hahn.rel.as_str(), hahn.attribute.as_deref()), ("instrument", Some("violin")));
        assert!(f.performers.iter().any(|p| p.rel == "conductor" && p.name == "Hugh Wolff"));
        assert!(f
            .performers
            .iter()
            .any(|p| p.rel == "performing orchestra"
                && p.artist_type.as_deref() == Some("Orchestra")));
        assert!(!f.performers.iter().any(|p| p.rel == "engineer"), "crew is not a performer");
        let w = &f.works[0];
        assert_eq!(w.languages, vec!["zxx"]);
        assert_eq!(w.composers[0].0, "Felix Mendelssohn");
        let parent = w.parent.as_ref().unwrap();
        assert_eq!(parent.mbid, "c230858f-8b2b-3e77-aa3e-777743980263");
        assert_eq!(parent.work_type.as_deref(), Some("Concerto"));
    }

    #[test]
    fn a_symphony_movement_points_at_its_symphony() {
        let f = parse_recording_facts(&fixture("mb_recording_facts_mackerras_prague.json"));
        let w = &f.works[0];
        assert_eq!(w.composers[0].1, "b972f589-fb0e-474e-b64a-803b0364fa75", "Mozart");
        assert!(w.parent.as_ref().unwrap().title.starts_with("Symphony no. 38"));
        // An `arrangement` relation is not the parent.
        assert_eq!(w.parent.as_ref().unwrap().mbid, "7a1a2491-ffda-3ce6-a0e2-f59748dee68e");
    }

    #[test]
    fn last_christmas_is_a_song_with_lyrics_and_tagged_christmas() {
        let f = parse_recording_facts(&fixture("mb_recording_facts_last_christmas.json"));
        let w = &f.works[0];
        assert_eq!(w.title, "Last Christmas");
        assert!(w.lyricist);
        assert!(w.languages.iter().any(|l| l == "eng"));
        let work = parse_work_facts(&fixture("mb_work_last_christmas.json"));
        assert!(work.tags.iter().any(|(t, n)| t == "christmas" && *n >= 2));
        assert_eq!(work.work_type.as_deref(), Some("Song"));
    }

    #[test]
    fn a_work_counts_its_movements() {
        let w = parse_work_facts(&fixture("mb_work_mendelssohn_concerto.json"));
        assert_eq!(w.part_count, 3);
        assert_eq!(w.work_type.as_deref(), Some("Concerto"));
        assert_eq!(w.composers[0].0, "Felix Mendelssohn");
    }

    #[test]
    fn tron_legacy_is_a_soundtrack_credited_to_daft_punk_alone() {
        let r = parse_release_facts(&fixture("mb_release_tron_legacy.json"));
        assert_eq!(r.secondary_types, vec!["Soundtrack"]);
        assert_eq!(r.track_count, 24);
        assert_eq!(r.sole_tracks, 24);
        assert_eq!(r.group_mbid.as_deref(), Some("b585e56e-69cb-4f53-9597-320af5e5f541"));
    }

    #[test]
    fn a_work_carries_the_year_it_was_finished() {
        let w = parse_work_facts(&fixture("mb_work_mendelssohn_concerto.json"));
        assert_eq!(w.composed, Some(1844), "begun 1838, finished 16 September 1844");
        assert_eq!(parse_work_facts(&fixture("mb_work_last_christmas.json")).composed, None);
    }

    #[test]
    fn performers_carry_their_country() {
        let f = parse_recording_facts(&fixture("mb_recording_hahn_mendelssohn.json"));
        let wolff = f.performers.iter().find(|p| p.name == "Hugh Wolff").unwrap();
        assert_eq!(wolff.country.as_deref(), Some("US"));
    }

    #[test]
    fn artist_names_read_aliases_and_the_english_one() {
        // Captured 2026-12-16 from /ws/2/artist/<mbid>?inc=aliases (#154).
        let yuja = parse_artist_names(&fixture("mb_artist_aliases_yuja_wang.json"));
        assert_eq!(yuja.name, "王羽佳");
        assert_eq!(yuja.english(), Some("Yuja Wang"));
        assert!(yuja.knows("Yuja Wang") && yuja.knows("yuja  wang") && yuja.knows("Wang Yujia"));
        assert!(yuja.knows("Wang, Yuja"), "the sort name");
        assert!(!yuja.knows("Yuja"), "never a part of a name");

        let lee = parse_artist_names(&fixture("mb_artist_aliases_lee_moon_sae.json"));
        assert_eq!(lee.name, "이문세");
        assert_eq!(lee.english(), None, "no alias carries a locale: fall back to the most played");
        assert!(lee.knows("Lee Moon Sae") && lee.knows("Moon Sae Lee") && lee.knows("이문세"));
        assert!(!lee.knows("I Mun-se"), "no romaniser");
    }

    #[test]
    fn artist_dates_for_a_person_and_a_band() {
        let ravel = parse_artist_dates(&fixture("mb_artist_ravel.json"));
        assert_eq!(ravel.kind.as_deref(), Some("Person"));
        assert_eq!(ravel.gender.as_deref(), Some("male"));
        assert_eq!(ravel.begin.as_deref(), Some("1875-03-07"));
        assert_eq!(ravel.end.as_deref(), Some("1937-12-28"));
        assert!(ravel.ended);
        let radiohead = parse_artist_dates(&fixture("mb_artist_radiohead.json"));
        assert_eq!(radiohead.kind.as_deref(), Some("Group"));
        assert_eq!(radiohead.gender, None);
        assert_eq!(radiohead.country.as_deref(), Some("GB"));
        assert!(!radiohead.ended);
    }

    #[test]
    fn release_group_genres_carry_their_votes() {
        let saw = parse_group_facts(&fixture("mb_release_group_saw2.json"));
        assert!(saw.genres.contains(&("ambient".to_string(), 18)));
        assert!(crate::classify::ambient_album(&saw));
        let tron = parse_group_facts(&fixture("mb_release_group_tron_legacy.json"));
        assert!(!crate::classify::ambient_album(&tron));
    }
}

/// Tapedeck #110: which hand-pasted recording MBIDs are another song.
#[cfg(test)]
mod recording_identity_tests {
    use super::*;

    fn fixture(name: &str) -> serde_json::Value {
        let path = format!("{}/src/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    /// Read from a captured lookup, the way the API tier would see it.
    fn identity(name: &str) -> RecordingIdentity {
        let v = fixture(name);
        let facts = parse_recording_facts(&v);
        let credits = parse_recording_credits(&v);
        RecordingIdentity {
            title: facts.title,
            artists: credits.artists.into_iter().map(|a| a.credited_as).collect(),
        }
    }

    fn get_lucky() -> RecordingIdentity {
        RecordingIdentity { title: "Get Lucky".into(), artists: vec!["Daft Punk".into()] }
    }

    /// The issue's own case: Get Lucky's id on a made-up track.
    #[test]
    fn another_title_is_another_song() {
        assert!(get_lucky().names_another_song("Made Up Song k3x"));
        // The same artist doesn't rescue a different song.
        assert!(get_lucky().names_another_song("Around the World"));
    }

    /// What the field is for: a listen sent with poor tags, given its id.
    #[test]
    fn a_correction_of_a_misspelt_title_is_kept() {
        let joga = RecordingIdentity { title: "Jóga".into(), artists: vec!["Björk".into()] };
        assert!(!joga.names_another_song("Joga (corrected)"));
        assert!(!joga.names_another_song("JOGA"));
        assert!(!joga.names_another_song("Jóga - Remastered 2011"));
        assert!(!get_lucky().names_another_song("Get Lucky (feat. Pharrell Williams)"));
        assert!(!get_lucky().names_another_song("Get Lucky [Radio Edit]"));
    }

    /// A movement sent by its tempo marking alone is the recording MusicBrainz
    /// titles with the whole concerto in front.
    #[test]
    fn a_movement_sent_by_its_tempo_marking_is_the_same_recording() {
        let hahn = identity("mb_recording_hahn_mendelssohn.json");
        assert!(!hahn.names_another_song("I. Allegro molto appassionato"));
        assert!(!hahn.names_another_song("Allegro Molto Appassionato"));
        assert!(hahn.names_another_song("II. Andante"));
    }

    /// The album-artist rule's case: sent as "Victorious Cast", credited by
    /// MusicBrainz to the singers. Right id, other artists — kept.
    #[test]
    fn other_artists_on_the_same_title_are_not_refused() {
        let give = identity("mb_recording_victorious_give_it_up.json");
        assert!(!give.names_another_song("Give It Up"));
        assert!(give.names_another_song("Freak the Freak Out"));
    }

    /// Two letters is in half the titles there are: "Up" is not "Give It Up".
    #[test]
    fn a_short_title_is_not_found_inside_a_long_one() {
        let give = identity("mb_recording_victorious_give_it_up.json");
        assert!(give.names_another_song("Up"));
        assert!(get_lucky().names_another_song("Get"));
    }

    /// A recording MusicBrainz no longer has (a cached 404) can't be compared.
    #[test]
    fn an_unknown_recording_never_refuses() {
        assert!(!RecordingIdentity::default().names_another_song("Anything"));
    }

    #[test]
    fn the_message_names_the_song_and_who_it_is_by() {
        assert_eq!(get_lucky().describe(), "\u{201c}Get Lucky\u{201d} by Daft Punk");
        // As the recording credits her, not her canonical "Liz Gillies".
        assert_eq!(
            identity("mb_recording_victorious_give_it_up.json").describe(),
            "\u{201c}Give It Up\u{201d} by Elizabeth Gillies & Ariana Grande"
        );
        assert_eq!(
            identity("mb_recording_dans_la_nuit.json").describe(),
            "\u{201c}Dans la nuit\u{201d} by Cœur de pirate & Loud"
        );
    }

    #[test]
    fn only_a_hyphenated_uuid_is_an_mbid() {
        assert!(is_mbid("b9ad642e-b012-41c7-b72a-42cf4911f9ff"));
        assert!(is_mbid("B9AD642E-B012-41C7-B72A-42CF4911F9FF"));
        assert!(!is_mbid("b9ad642eb01241c7b72a42cf4911f9ff"));
        assert!(!is_mbid("https://musicbrainz.org/recording/b9ad642e-b012-41c7-b72a-42cf4911f9ff"));
        assert!(!is_mbid("b9ad642e-b012-41c7-b72a-42cf4911f9fg"));
        assert!(!is_mbid(""));
    }
}

/// The tiers `recording_identity` reads, against a real client.
#[cfg(test)]
mod identity_lookup_tests {
    use super::*;

    const GET_LUCKY: &str = "b2a2f4a5-8c4b-4f4a-9b2f-6e0f2e3f8a11";

    /// No contact, an unreachable API: only the cache can answer.
    async fn client() -> MusicBrainzClient {
        let pool = crate::db::testing::empty_pool().await;
        let c = MusicBrainzClient::new(
            MusicBrainzConfig {
                api_base_url: "http://127.0.0.1:1/ws/2".into(),
                user_agent: "Tapedeck/1.0 ( your-email@example.com )".into(),
                rate_limit_per_second: 1000,
                postgres_url: None,
                enable_postgres: false,
            },
            pool,
        )
        .await
        .unwrap();
        c.initialize_schema().await.unwrap();
        c
    }

    #[tokio::test]
    #[cfg_attr(feature = "postgres", ignore = "needs TAPEDECK_TEST_POSTGRES_URL")]
    async fn a_cached_recording_is_named_with_its_credit() {
        let c = client().await;
        let facts = RecordingFacts { title: "Get Lucky".into(), ..Default::default() };
        c.facts_store("recording", GET_LUCKY, &facts).await;
        let credits = RecordingCredits {
            artists: vec![CreditedArtist {
                name: "Daft Punk".into(),
                mbid: "056e4f3e-d505-4dad-8ec1-d04f521cbb56".into(),
                join: String::new(),
                credited_as: "Daft Punk".into(),
            }],
            composers: vec![],
        };
        sqlx::query(&crate::sql!(
            "INSERT INTO mb_credit_cache (recording_mbid, credits, fetched_at) VALUES (?, ?, 0)",
        ))
        .bind(GET_LUCKY)
        .bind(serde_json::to_string(&credits).unwrap())
        .execute(&c.sqlite_pool)
        .await
        .unwrap();

        let known = c.recording_identity(GET_LUCKY).await.expect("the cache knows it");
        assert_eq!(known.title, "Get Lucky");
        assert!(known.artists.iter().any(|a| a == "Daft Punk"));
        assert!(known.names_another_song("Made Up Song"));
    }

    /// Nothing cached, no mirror, no contact: "can't tell", and no request.
    /// That `None` is what lets the edit through as before.
    #[tokio::test]
    #[cfg_attr(feature = "postgres", ignore = "needs TAPEDECK_TEST_POSTGRES_URL")]
    async fn an_instance_that_cannot_ask_cannot_tell() {
        let c = client().await;
        assert_eq!(c.recording_identity(GET_LUCKY).await, None);
    }

    /// A cached title with no cached credit still decides; the message just
    /// names no one.
    #[tokio::test]
    #[cfg_attr(feature = "postgres", ignore = "needs TAPEDECK_TEST_POSTGRES_URL")]
    async fn the_title_decides_without_a_credit() {
        let c = client().await;
        let facts = RecordingFacts { title: "Get Lucky".into(), ..Default::default() };
        c.facts_store("recording", GET_LUCKY, &facts).await;
        let known = c.recording_identity(GET_LUCKY).await.unwrap();
        assert!(known.artists.is_empty());
        assert_eq!(known.describe(), "\u{201c}Get Lucky\u{201d}");
    }

    #[tokio::test]
    #[cfg_attr(feature = "postgres", ignore = "needs TAPEDECK_TEST_POSTGRES_URL")]
    async fn something_that_is_not_an_mbid_is_never_looked_up() {
        let c = client().await;
        assert_eq!(c.recording_identity("not-an-id").await, None);
    }
}
