//! Lyrics from [LRCLIB](https://lrclib.net), cached beside the other
//! third-party metadata.
//!
//! **Primarily a language signal**, and that is what decides the design.
//! `language::script_language` resolves any non-Latin script with certainty and
//! gives up on Latin text — so a *transliterated* title ("Bam Haneul-ui Jeo
//! Byeolcheoreom") falls through to `DEFAULT_LANGUAGE`, which is 45% of a real
//! window and is a shrug drawn next to real categories. The elegant part, and
//! the reason this is worth a network call at all: **the same detector works
//! unchanged on the lyric text**, where a romanised Korean title has Hangul
//! lyrics.
//!
//! **They live in the MusicBrainz cache database, not in `scrobbles.db`.** Same
//! reasoning as the Every Noise map: this is somebody else's copyrighted text
//! rather than the user's listening, and `GET /api/v1/backup` is a
//! `VACUUM INTO` of the listening database — which is exactly what should not
//! carry a cache of third-party lyrics. That placement is the whole of how the
//! "never redistributed" property is enforced, rather than a rule somebody has
//! to remember at each export.
//!
//! ## What the API asks of a client, and it asks politely
//!
//! No key, no registration, and in return three things the docs state as
//! requirements rather than suggestions:
//!
//! * **Identify yourself** in `User-Agent` — name, version and a link.
//! * **Honour `Retry-After` on a 429.** Ignoring it "may result in a temporary
//!   ban", which would take the feature away from every Tapedeck instance
//!   rather than only this one.
//! * **Sequential requests with a short gap** (200–500ms), which the backfill's
//!   own budget already enforces at a far slower rate.
//!
//! A **404 is a normal answer**, not a failure: LRCLIB says a missing track may
//! be picked up by its own background fetcher and appear later, so a miss is a
//! tombstone with a TTL rather than a permanent verdict.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::db::Db;
use serde::Deserialize;
use sqlx::Pool;

/// LRCLIB itself; `lyrics.lrclib-url` may name a mirror.
pub(crate) const HOME: &str = "https://lrclib.net";

/// How long a miss is believed before asking again.
///
/// LRCLIB fills in gaps on its own, so "nobody has this" is a fact about today.
/// Long enough not to re-ask a large history often; short enough that a track
/// that gains lyrics is picked up within a month.
const MISS_TTL_SECS: i64 = 30 * 24 * 3600;

/// How long "your library had no words for this" is believed before the
/// reader asks your server again. A day, not a month: it is your own server,
/// with no rate limit to be polite to, and a miss there may only mean it was
/// down when asked.
const LIBRARY_MISS_TTL_SECS: i64 = 24 * 3600;

/// What the reader calls words that came out of someone else's library. Never
/// their server's name: that would tell you what another member runs (#137).
pub const ANOTHER_LISTENER: &str = "another listener's library";

/// The gap between requests.
///
/// The docs ask for 200–500ms and for requests to be made sequentially. The
/// backfill's budget makes the real rate far slower than this, so for that path
/// it is a floor rather than the pacing — but the backfill is no longer the only
/// caller. `/api/v1/lyrics/fetch` puts a **button** in front of this, and a
/// button can be pressed twice in a second, so the gap has to be enforced
/// *across* callers rather than by each one sleeping on its own.
///
/// See [`LyricsClient::pace`]: the sleep is taken under a lock, so two
/// concurrent callers start their requests at least this far apart instead of
/// both sleeping 350ms and then firing together.
const REQUEST_GAP: Duration = Duration::from_millis(350);

/// Bounded like every other outbound call made from inside this process.
const TIMEOUT: Duration = Duration::from_secs(15);

/// A 429 tells us how long to wait; this caps how long we will believe it
/// inside one backfill pass. A longer wait is honoured by simply stopping —
/// the next tick tries again — rather than by sleeping through it and holding
/// the budget.
const MAX_WAIT_SECS: u64 = 30;

/// What LRCLIB returns for a track. Only the fields Tapedeck reads.
/// Several fields here are read only by `the_response_shape_is_the_one_the_api_documents`,
/// and that is the point of keeping them: a wrong camelCase spelling is
/// *silent* — the field simply stays `None` for ever, which is the class of bug
/// that has cost this codebase a whole audio-quality record once already. The
/// test is the thing that fails when LRCLIB renames something.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)]
pub struct LrcResponse {
    pub id: Option<i64>,
    pub track_name: Option<String>,
    pub artist_name: Option<String>,
    /// Shown when choosing between records: two uploads of one song are most
    /// often told apart by the release they were filed under.
    pub album_name: Option<String>,
    pub duration: Option<f64>,
    /// **A real third state, not a missing value.** An instrumental has no
    /// lyrics *and no language*, which the vocabulary could not previously
    /// express — every track was either classified or shrugged at.
    #[serde(default)]
    pub instrumental: bool,
    pub plain_lyrics: Option<String>,
    pub synced_lyrics: Option<String>,
}

/// What a lookup concluded, which is three states rather than two.
#[derive(Debug, Clone, PartialEq)]
pub enum Found {
    /// Lyrics, and whatever language they are written in.
    Lyrics { plain: Option<String>, synced: Option<String>, language: Option<String> },
    /// LRCLIB knows the track and says it has no words.
    Instrumental,
    /// LRCLIB has never heard of it. Believed for `MISS_TTL_SECS`.
    Missing,
}

/// Strip the `[mm:ss.xx]` cues out of a synced lyric.
///
/// Only ever used to *read* a synced lyric as text when there is no plain one.
/// The cues are ASCII digits, so they cannot fool the script detector — but
/// they are noise in anything that displays the text, and stripping them here
/// means one definition rather than one per reader.
pub fn strip_cues(synced: &str) -> String {
    synced
        .lines()
        .map(|line| {
            let mut rest = line;
            // A line can carry several cues; only a leading run is a cue.
            while rest.starts_with('[') {
                match rest.find(']') {
                    Some(end) => {
                        let inside = &rest[1..end];
                        // A cue is digits, colons and dots. Anything else is a
                        // metadata tag (`[ar: …]`) or part of the words.
                        if !inside.is_empty()
                            && inside.chars().all(|c| c.is_ascii_digit() || c == ':' || c == '.')
                        {
                            rest = rest[end + 1..].trim_start();
                        } else {
                            break;
                        }
                    }
                    None => break,
                }
            }
            rest
        })
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

/// One numbered line of a lyric.
///
/// **The index is the whole point.** A note refers to a line by its number, not
/// by its words, so correcting a fetched lyric later corrects every quote with
/// it rather than orphaning them — the same call `notes.rs` already makes for
/// entities, and the first of the four rules the design states.
#[derive(Debug, Clone, PartialEq)]
pub struct LyricLine {
    /// 1-based, and **blank lines are numbered**. A stanza break is a line, or
    /// renumbering breaks every reference already written — the design's second
    /// rule, and it has to be true of the parse rather than only of the
    /// renderer.
    pub index: usize,
    /// Seconds into the track, when the lyric is timed.
    pub at: Option<f64>,
    /// The words. Empty for a stanza break, which is a real line.
    pub text: String,
}

/// Split a lyric into numbered lines, preferring the timed form.
///
/// The synced lyric is preferred when there is one, because it carries the
/// timestamps *and* the same words — taking the plain one and trying to pair
/// them up afterwards would be inventing an alignment nobody measured.
pub fn parse_lines(plain: Option<&str>, synced: Option<&str>) -> Vec<LyricLine> {
    if let Some(sy) = synced.filter(|s| !s.trim().is_empty()) {
        return sy
            .lines()
            .enumerate()
            .map(|(i, raw)| {
                let (at, text) = split_cue(raw);
                LyricLine { index: i + 1, at, text }
            })
            .collect();
    }
    plain
        .filter(|p| !p.trim().is_empty())
        .map(|p| {
            p.lines()
                .enumerate()
                .map(|(i, l)| LyricLine { index: i + 1, at: None, text: l.trim_end().to_string() })
                .collect()
        })
        .unwrap_or_default()
}

/// `[01:04.20] the words` → `(Some(64.2), "the words")`.
///
/// A line whose leading bracket is not a cue keeps it: `[Chorus]` is a lyric in
/// a great many songs, and eating it would quietly rewrite the words.
fn split_cue(raw: &str) -> (Option<f64>, String) {
    let line = raw.trim_end();
    let Some(rest) = line.strip_prefix('[') else { return (None, line.trim().to_string()) };
    let Some(end) = rest.find(']') else { return (None, line.trim().to_string()) };
    let inside = &rest[..end];
    let mut parts = inside.split(':');
    let (Some(m), Some(s)) = (parts.next(), parts.next()) else {
        return (None, line.trim().to_string());
    };
    if parts.next().is_some() {
        return (None, line.trim().to_string());
    }
    let (Ok(mins), Ok(secs)) = (m.trim().parse::<f64>(), s.trim().parse::<f64>()) else {
        return (None, line.trim().to_string());
    };
    (Some(mins * 60.0 + secs), rest[end + 1..].trim().to_string())
}

/// The language of a lyric, by the script it is mostly written in.
///
/// **By weight, not by presence**, which is the difference between this and the
/// detector the titles use. `script_language` asks "does this script appear",
/// and on a title — a handful of words — that is decisive. On a lyric it is
/// not: measured against the live API, a Korean lyric is 88% Hangul while an
/// English one quoting a single foreign name is under 1%, and an existence test
/// calls both of them Korean. `dominant_script` counts.
///
/// Latin text still resolves to `None`. Telling French from English needs a
/// statistical detector, which is its own dependency and its own decision; the
/// bucket this exists to empty is *transliterated* non-Latin, where the title
/// gives nothing away and the lyric gives everything.
pub fn language_of(plain: Option<&str>, synced: Option<&str>) -> Option<&'static str> {
    let text = match (plain, synced) {
        (Some(p), _) if !p.trim().is_empty() => p.to_string(),
        (_, Some(s)) if !s.trim().is_empty() => strip_cues(s),
        _ => return None,
    };
    crate::language::dominant_script(&text)
}

/// How a track's stored words came to be here.
#[derive(Debug, Clone, PartialEq)]
pub struct Held {
    /// Typed here.
    pub edited: bool,
    /// An LRCLIB record picked by hand from *Other versions*.
    pub chosen: bool,
    pub source: Option<String>,
    /// The LRCLIB record the words are, when they are one.
    pub lrclib_id: Option<i64>,
    /// Whose library these shared words came out of, when they came out of
    /// one (#137). `None` for LRCLIB, a correction, a pick — and for library
    /// words stored before this was recorded, whose owner is not known.
    pub library_user_id: Option<i64>,
}

impl Held {
    /// Whether the shared words came out of somebody's library rather than
    /// LRCLIB or a person. A row from before `library_user_id` was recorded
    /// is judged by its label: anything but LRCLIB or "You" was a library.
    pub fn came_from_a_library(&self) -> bool {
        self.library_user_id.is_some()
            || (!self.edited
                && !self.chosen
                && !matches!(self.source.as_deref(), None | Some("LRCLIB") | Some("You")))
    }
}

/// Whose words one listener is shown (#137).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Whose {
    /// Out of this listener's own library. Always first for them.
    Own,
    /// A copy of another listener's library words that this listener kept.
    Kept,
    /// The words everyone shares: LRCLIB's, a correction, a pick.
    Shared,
    /// Another listener's library words, shown because this listener's own
    /// library had none.
    AnotherListener,
}

/// The words one listener is shown, and whose they are.
#[derive(Debug, Clone)]
pub struct View {
    pub found: Found,
    pub whose: Whose,
    /// The label under the words. For [`Whose::Kept`] and
    /// [`Whose::AnotherListener`] it is [`ANOTHER_LISTENER`], never a server.
    pub source: Option<String>,
}

/// An LRCLIB record kept beside the held words, in the script they were
/// romanised from.
#[derive(Debug, Clone)]
pub struct Companion {
    pub language: Option<String>,
    /// Its lines, numbered as [`parse_lines`] numbers them.
    pub lines: Vec<String>,
    pub lrclib_id: Option<i64>,
    /// Same line count as the held words. When it is not, it is not used.
    pub lines_up: bool,
}

/// A lyric in Latin letters.
#[derive(Debug, Clone)]
pub struct Romanized {
    /// One per line of the held words; `None` where a line needs none.
    pub lines: Vec<Option<crate::romanize::RomanLine>>,
    /// The language it was romanized as.
    pub language: Option<String>,
    /// Made from the original-script companion rather than the held words.
    pub from_companion: bool,
}

/// Reads lyrics, and remembers what it read.
pub struct LyricsClient {
    http: reqwest::Client,
    pool: Pool<Db>,
    base: String,
    /// When the last outbound request was *started*, so [`Self::pace`] can
    /// space the next one. `Mutex` rather than an atomic because the wait is
    /// taken while holding it — that is the whole mechanism.
    last_request: tokio::sync::Mutex<Option<Instant>>,
}

impl LyricsClient {
    /// `base` is LRCLIB, or a mirror of it (`lyrics.lrclib-url`).
    pub async fn new(pool: Pool<Db>, base: &str) -> Result<Self, Box<dyn std::error::Error>> {
        // The docs require a name, a version and a link. A project URL rather
        // than an address, so this needs no configuration and cannot ship a
        // made-up contact — the objection the Every Noise scraper answers by
        // refusing to start without one.
        let ua =
            format!("Tapedeck/{} (https://codeberg.org/abksh/tapedeck)", env!("CARGO_PKG_VERSION"));
        let http = crate::outbound::builder().user_agent(ua).timeout(TIMEOUT).build()?;
        let base = base.trim().trim_end_matches('/').to_string();
        let c = LyricsClient { http, pool, base, last_request: tokio::sync::Mutex::new(None) };
        c.init().await?;
        Ok(c)
    }

    /// A client aimed at a stub LRCLIB, for tests that walk the backfill.
    #[cfg(test)]
    pub(crate) async fn for_test(pool: Pool<Db>, base: &str) -> Result<Self, sqlx::Error> {
        let c = LyricsClient {
            // The real client's timeout, so a stub that stops answering fails
            // the test instead of hanging it.
            http: crate::outbound::builder()
                .timeout(TIMEOUT)
                .build()
                .expect("a reqwest client with a timeout builds"),
            pool,
            base: base.to_string(),
            last_request: tokio::sync::Mutex::new(None),
        };
        c.init().await?;
        Ok(c)
    }

    /// Record a miss without asking anyone, as a lookup that found nothing would.
    #[cfg(test)]
    pub(crate) async fn remember_miss(&self, artist: &str, title: &str) {
        self.remember(artist, title, None).await;
    }

    async fn init(&self) -> Result<(), sqlx::Error> {
        crate::db::run_ddl(
            &self.pool,
            r#"
            CREATE TABLE IF NOT EXISTS lyrics_cache (
                track_key TEXT PRIMARY KEY,   -- artist_key + '|' + folded title
                lrclib_id INTEGER,
                instrumental INTEGER NOT NULL DEFAULT 0,
                plain TEXT,
                synced TEXT,
                language TEXT,                -- by script, NULL for Latin text
                found INTEGER NOT NULL,       -- 0 = LRCLIB has nothing (yet)
                fetched_at INTEGER NOT NULL,
                edited INTEGER NOT NULL DEFAULT 0,  -- corrected here; a fetch must not overwrite
                source TEXT,                       -- who these words came from
                chosen INTEGER NOT NULL DEFAULT 0  -- an LRCLIB record picked by hand; likewise kept
            );
            "#,
        )
        .await?;
        // A cache that predates "Fix the words" has no `edited` column, and
        // this table is created by `CREATE TABLE IF NOT EXISTS` so the line
        // above never reaches it. Unguarded and ignored on failure: the only
        // way this errors is the column already being there.
        let _ = sqlx::query(&crate::sql!(
            "ALTER TABLE lyrics_cache ADD COLUMN edited INTEGER NOT NULL DEFAULT 0",
        ))
        .execute(&self.pool)
        .await;
        // Same again for provenance. A row written before this column existed
        // came from LRCLIB, because that was the only source — but it is left
        // NULL rather than backfilled to say so, since "we did not record it"
        // and "we know it was LRCLIB" are different claims and the reader can
        // say the first honestly.
        let _ = sqlx::query(&crate::sql!("ALTER TABLE lyrics_cache ADD COLUMN source TEXT"))
            .execute(&self.pool)
            .await;
        // And for *Other versions*. Before it, picking a record went through
        // `set_words`, which credited LRCLIB's words to "You"; `chosen` keeps a
        // pick safe from later fetches without that claim.
        let _ = sqlx::query(&crate::sql!(
            "ALTER TABLE lyrics_cache ADD COLUMN chosen INTEGER NOT NULL DEFAULT 0",
        ))
        .execute(&self.pool)
        .await;
        // The original-script companion: LRCLIB's Hangul (or kana, or Tamil)
        // for a lyric held only in Latin letters — the JISOO 꽃 case, tagged
        // romanised in the user's own files. Kept beside the held words rather
        // than replacing them: the tags stay what a note quotes, and the
        // companion is what romanization is made from.
        for col in ["native_plain TEXT", "native_synced TEXT", "native_lrclib_id BIGINT"] {
            let stmt = format!("ALTER TABLE lyrics_cache ADD COLUMN {col}");
            let _ = sqlx::query(&crate::sql!(&stmt)).execute(&self.pool).await;
        }
        // It was INTEGER until v0.143.0, which is 32 bits on Postgres: read as
        // an i64 it failed, and every companion there went unused.
        #[cfg(feature = "postgres")]
        sqlx::query(&crate::sql!(
            "ALTER TABLE lyrics_cache ALTER COLUMN native_lrclib_id TYPE BIGINT",
        ))
        .execute(&self.pool)
        .await?;
        // Whose library the shared words came out of, so the reader can tell
        // a listener's own words from someone else's (#137).
        let _ = sqlx::query(&crate::sql!(
            "ALTER TABLE lyrics_cache ADD COLUMN library_user_id BIGINT",
        ))
        .execute(&self.pool)
        .await;
        // Each listener's own words for a track (#137). `lyrics_cache` is one
        // row per track for everyone, so the first member whose library had
        // words decided what every other member saw, labelled with that
        // member's server. Library words now also land here, per listener,
        // and the reader prefers them. `kind`:
        //   library  their own server's words
        //   kept     a copy of another listener's library words they kept
        //   yielded  they chose the shared words (a correction, a pick, a fresh
        //            LRCLIB lookup) over their own; a library poll leaves it
        //   missing  their server was asked and had none (or did not answer)
        crate::db::run_ddl(
            &self.pool,
            r#"
            CREATE TABLE IF NOT EXISTS lyrics_personal (
                user_id BIGINT NOT NULL,
                track_key TEXT NOT NULL,
                kind TEXT NOT NULL,
                plain TEXT,
                synced TEXT,
                language TEXT,
                source TEXT,
                fetched_at BIGINT NOT NULL,
                PRIMARY KEY (user_id, track_key)
            );
            "#,
        )
        .await?;
        // Romanizations, made on first read and kept. Beside the lyrics for the
        // same reason the lyrics are here: derived from third-party text, so not
        // in a backup either. `version` and `source_hash` say when one is stale
        // — a better romanizer, or different words.
        crate::db::run_ddl(
            &self.pool,
            r#"
            CREATE TABLE IF NOT EXISTS lyrics_romanized (
                track_key TEXT NOT NULL,
                options TEXT NOT NULL,
                version INTEGER NOT NULL,
                source_hash TEXT NOT NULL,
                lines TEXT NOT NULL,
                created_at INTEGER NOT NULL,
                PRIMARY KEY (track_key, options)
            );
            "#,
        )
        .await?;
        Ok(())
    }

    /// Replace the words by hand, and stop asking LRCLIB for them.
    ///
    /// **A value you supplied is never overwritten by a lookup** — the rule the
    /// shelf's running times already follow, and the answer to the collision
    /// between this and *newest fetch wins*: a later fetch is newer, and a
    /// correction somebody typed is better. `edited` is what carries that, and
    /// [`Self::remember`] refuses to write over a row holding it.
    ///
    /// The language is re-read from the new words, because correcting a lyric
    /// is exactly the case where the old reading may have been wrong — a
    /// placeholder in the wrong script is precisely what somebody would be
    /// fixing.
    ///
    /// Instance-wide rather than per user, like everything else in this cache:
    /// these are one track's words, not one person's opinion of them.
    pub async fn set_words(
        &self,
        artist: &str,
        title: &str,
        plain: Option<&str>,
        synced: Option<&str>,
    ) -> Result<Found, sqlx::Error> {
        let plain = plain.map(str::trim).filter(|t| !t.is_empty()).map(str::to_string);
        let synced = synced.map(str::trim).filter(|t| !t.is_empty()).map(str::to_string);
        let language = language_of(plain.as_deref(), synced.as_deref()).map(str::to_string);
        let key = Self::track_key(artist, title);
        let now = crate::db::Database::now_secs();
        // `found` is 1 even for an empty correction: somebody has answered for
        // this track, and re-asking LRCLIB would undo the answer.
        sqlx::query(&crate::sql!("INSERT INTO lyrics_cache
                (track_key, lrclib_id, instrumental, plain, synced, language, found, fetched_at, edited, source, chosen)
             VALUES (?, NULL, 0, ?, ?, ?, 1, ?, 1, 'You', 0)
             ON CONFLICT(track_key) DO UPDATE SET
                plain = excluded.plain, synced = excluded.synced,
                language = excluded.language, instrumental = 0, found = 1,
                fetched_at = excluded.fetched_at, edited = 1, chosen = 0,
                lrclib_id = NULL,
                -- The words are yours now. Leaving the old provenance would
                -- have the reader credit a server for something typed here,
                -- which is a small lie about whose text it is.
                source = 'You', library_user_id = NULL",))
        .bind(&key)
        .bind(&plain)
        .bind(&synced)
        .bind(&language)
        .bind(now)
        .execute(&self.pool)
        .await?;
        Ok(Found::Lyrics { plain, synced, language })
    }

    /// Store words that came out of the user's own library.
    ///
    /// **Not `set_words`**, which is for a correction and sets `edited`. These
    /// are fetched, so a later fetch may legitimately replace them — what must
    /// not happen is a fetch of any kind overwriting something a person typed
    /// or picked, which is why this refuses a row holding `edited` or `chosen`
    /// exactly as [`Self::remember`] does.
    ///
    /// `source` is recorded rather than assumed: the reader says where a lyric
    /// came from, and "your Plex" is a materially different statement from
    /// "LRCLIB" — one of them is the pressing you actually played.
    ///
    /// **Whose library, too** (#137): the words are kept as `user_id`'s own,
    /// which the reader shows them before anything shared, and the shared row
    /// records whose they were so nobody else is told they are theirs.
    pub async fn remember_library(
        &self,
        user_id: i64,
        artist: &str,
        title: &str,
        plain: Option<String>,
        synced: Option<String>,
        source: &str,
    ) -> Result<Found, sqlx::Error> {
        let plain = plain.map(|t| t.trim().to_string()).filter(|t| !t.is_empty());
        let synced = synced.map(|t| t.trim().to_string()).filter(|t| !t.is_empty());
        let language = language_of(plain.as_deref(), synced.as_deref()).map(str::to_string);
        let found = Found::Lyrics {
            plain: plain.clone(),
            synced: synced.clone(),
            language: language.clone(),
        };
        let key = Self::track_key(artist, title);
        let now = crate::db::Database::now_secs();
        // Their own copy first. A listener who chose the shared words over
        // theirs (`yielded`) keeps that choice; a kept copy of someone else's
        // gives way, because their own server wins.
        sqlx::query(&crate::sql!(
            "INSERT INTO lyrics_personal
                (user_id, track_key, kind, plain, synced, language, source, fetched_at)
             VALUES (?, ?, 'library', ?, ?, ?, ?, ?)
             ON CONFLICT(user_id, track_key) DO UPDATE SET
                kind = 'library', plain = excluded.plain, synced = excluded.synced,
                language = excluded.language, source = excluded.source,
                fetched_at = excluded.fetched_at
              WHERE lyrics_personal.kind <> 'yielded'",
        ))
        .bind(user_id)
        .bind(&key)
        .bind(&plain)
        .bind(&synced)
        .bind(&language)
        .bind(source)
        .bind(now)
        .execute(&self.pool)
        .await?;
        if self.is_kept(artist, title).await {
            return Ok(found);
        }
        sqlx::query(&crate::sql!("INSERT INTO lyrics_cache
                (track_key, lrclib_id, instrumental, plain, synced, language, found, fetched_at, edited, source, library_user_id)
             VALUES (?, NULL, 0, ?, ?, ?, 1, ?, 0, ?, ?)
             ON CONFLICT(track_key) DO UPDATE SET
                plain = excluded.plain, synced = excluded.synced,
                language = excluded.language, instrumental = 0, found = 1,
                fetched_at = excluded.fetched_at, source = excluded.source,
                lrclib_id = NULL, library_user_id = excluded.library_user_id
              WHERE lyrics_cache.edited = 0 AND lyrics_cache.chosen = 0",))
        .bind(&key)
        .bind(&plain)
        .bind(&synced)
        .bind(&language)
        .bind(now)
        .bind(source)
        .bind(user_id)
        .execute(&self.pool)
        .await?;
        Ok(found)
    }

    /// Their library was asked and had nothing (or did not answer). Believed
    /// for a day, and never written over words they hold or a choice they
    /// made.
    pub async fn remember_library_miss(
        &self,
        user_id: i64,
        artist: &str,
        title: &str,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(&crate::sql!(
            "INSERT INTO lyrics_personal (user_id, track_key, kind, fetched_at)
             VALUES (?, ?, 'missing', ?)
             ON CONFLICT(user_id, track_key) DO UPDATE SET fetched_at = excluded.fetched_at
              WHERE lyrics_personal.kind = 'missing'",
        ))
        .bind(user_id)
        .bind(Self::track_key(artist, title))
        .bind(crate::db::Database::now_secs())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Whether the reader need not ask this listener's library again yet:
    /// they hold words, kept or chose some, or it missed within a day.
    pub async fn library_settled(&self, user_id: i64, artist: &str, title: &str) -> bool {
        let row: Option<(String, i64)> = sqlx::query_as(&crate::sql!(
            "SELECT kind, fetched_at FROM lyrics_personal WHERE user_id = ? AND track_key = ?",
        ))
        .bind(user_id)
        .bind(Self::track_key(artist, title))
        .fetch_optional(&self.pool)
        .await
        .ok()
        .flatten();
        match row {
            None => false,
            Some((kind, at)) if kind == "missing" => {
                crate::db::Database::now_secs() - at < LIBRARY_MISS_TTL_SECS
            }
            // Library words with no lines are not words: ask again.
            Some(_) => true,
        }
    }

    /// Keep a copy of the words as this listener's own, so they stay what
    /// they read even if the other listener's change (#137). Still labelled
    /// as another listener's: keeping them does not make them yours.
    pub async fn keep_for(
        &self,
        user_id: i64,
        artist: &str,
        title: &str,
        plain: Option<&str>,
        synced: Option<&str>,
        language: Option<&str>,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(&crate::sql!(
            "INSERT INTO lyrics_personal
                (user_id, track_key, kind, plain, synced, language, source, fetched_at)
             VALUES (?, ?, 'kept', ?, ?, ?, NULL, ?)
             ON CONFLICT(user_id, track_key) DO UPDATE SET
                kind = 'kept', plain = excluded.plain, synced = excluded.synced,
                language = excluded.language, source = NULL,
                fetched_at = excluded.fetched_at",
        ))
        .bind(user_id)
        .bind(Self::track_key(artist, title))
        .bind(plain)
        .bind(synced)
        .bind(language)
        .bind(crate::db::Database::now_secs())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// This listener chose the shared words over their own or a kept copy: a
    /// correction typed, a record picked, LRCLIB asked instead. Their library
    /// is not put back over that choice by a later poll.
    pub async fn yield_to_shared(
        &self,
        user_id: i64,
        artist: &str,
        title: &str,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(&crate::sql!(
            "INSERT INTO lyrics_personal (user_id, track_key, kind, fetched_at)
             VALUES (?, ?, 'yielded', ?)
             ON CONFLICT(user_id, track_key) DO UPDATE SET
                kind = 'yielded', plain = NULL, synced = NULL, language = NULL,
                source = NULL, fetched_at = excluded.fetched_at",
        ))
        .bind(user_id)
        .bind(Self::track_key(artist, title))
        .bind(crate::db::Database::now_secs())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Everything one listener's words were kept under, for deleting them.
    pub async fn forget_listener(&self, user_id: i64) -> Result<(), sqlx::Error> {
        sqlx::query(&crate::sql!("DELETE FROM lyrics_personal WHERE user_id = ?"))
            .bind(user_id)
            .execute(&self.pool)
            .await?;
        sqlx::query(&crate::sql!(
            "UPDATE lyrics_cache SET library_user_id = NULL WHERE library_user_id = ?",
        ))
        .bind(user_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// The words this listener is shown, and whose they are (#137).
    ///
    /// Their own library first, always — with the one exception the fetch
    /// order already makes: an untimed library lyric gives way to an LRCLIB
    /// record with cues, which is what they would have got before. Then a copy
    /// they kept, then the shared words. Shared words that came out of somebody
    /// else's library, or (when nothing is shared) another listener's own
    /// copy, are shown as [`Whose::AnotherListener`], never with that
    /// listener's server named.
    pub async fn words_for(&self, user_id: i64, artist: &str, title: &str) -> Option<View> {
        let key = Self::track_key(artist, title);
        type Row = (String, Option<String>, Option<String>, Option<String>, Option<String>);
        let mine: Option<Row> = sqlx::query_as(&crate::sql!(
            "SELECT kind, plain, synced, language, source FROM lyrics_personal
              WHERE user_id = ? AND track_key = ?",
        ))
        .bind(user_id)
        .bind(&key)
        .fetch_optional(&self.pool)
        .await
        .ok()
        .flatten();
        let shared = self.cached(artist, title).await;
        let held = self.held(artist, title).await;

        if let Some((kind, plain, synced, language, source)) = mine {
            let has_words = plain.as_deref().is_some_and(|t| !t.trim().is_empty())
                || synced.as_deref().is_some_and(|t| !t.trim().is_empty());
            if has_words && kind == "library" {
                let cues_from_lrclib = synced.is_none()
                    && matches!(&shared, Some(Found::Lyrics { synced: Some(_), .. }))
                    && held.as_ref().is_some_and(|h| {
                        !h.edited && !h.chosen && h.source.as_deref() == Some("LRCLIB")
                    });
                if !cues_from_lrclib {
                    return Some(View {
                        found: Found::Lyrics { plain, synced, language },
                        whose: Whose::Own,
                        source,
                    });
                }
            } else if has_words && kind == "kept" {
                return Some(View {
                    found: Found::Lyrics { plain, synced, language },
                    whose: Whose::Kept,
                    source: Some(ANOTHER_LISTENER.to_string()),
                });
            }
        }

        match shared {
            Some(found @ Found::Lyrics { .. }) => {
                let h = held?;
                let someone_elses = h.came_from_a_library() && h.library_user_id != Some(user_id);
                Some(if someone_elses {
                    View {
                        found,
                        whose: Whose::AnotherListener,
                        source: Some(ANOTHER_LISTENER.to_string()),
                    }
                } else {
                    View { found, whose: Whose::Shared, source: h.source }
                })
            }
            Some(Found::Instrumental) => Some(View {
                found: Found::Instrumental,
                whose: Whose::Shared,
                source: held?.source,
            }),
            other => {
                // Nothing shared: another listener's own copy, if one has it.
                let theirs: Option<(Option<String>, Option<String>, Option<String>)> =
                    sqlx::query_as(&crate::sql!(
                        "SELECT plain, synced, language FROM lyrics_personal
                          WHERE track_key = ? AND user_id <> ? AND kind = 'library'
                            AND (COALESCE(plain, '') <> '' OR COALESCE(synced, '') <> '')
                          ORDER BY fetched_at DESC LIMIT 1",
                    ))
                    .bind(&key)
                    .bind(user_id)
                    .fetch_optional(&self.pool)
                    .await
                    .ok()
                    .flatten();
                match theirs {
                    Some((plain, synced, language)) => Some(View {
                        found: Found::Lyrics { plain, synced, language },
                        whose: Whose::AnotherListener,
                        source: Some(ANOTHER_LISTENER.to_string()),
                    }),
                    None => other.map(|found| View { found, whose: Whose::Shared, source: None }),
                }
            }
        }
    }

    /// Where a track's stored words came from, for the line the reader prints
    /// under them.
    ///
    /// `None` for a row written before provenance was recorded. Reported as
    /// unknown rather than assumed to be LRCLIB: it almost certainly was, but
    /// "we did not record it" is the true statement and the reader can make it.
    pub async fn source_of(&self, artist: &str, title: &str) -> Option<String> {
        let key = Self::track_key(artist, title);
        sqlx::query_as::<_, (Option<String>,)>(&crate::sql!(
            "SELECT source FROM lyrics_cache WHERE track_key = ?",
        ))
        .bind(&key)
        .fetch_optional(&self.pool)
        .await
        .ok()
        .flatten()
        .and_then(|r| r.0)
    }

    /// Whether a person settled these words — typed them, or picked an LRCLIB
    /// record — so no fetch and no library poll may replace them.
    ///
    /// Two flags rather than one because they make different claims: `edited`
    /// says *you wrote this*, `chosen` says *you chose this stranger's upload*,
    /// and the reader credits them differently. Only their effect on a fetch
    /// is the same.
    pub async fn is_kept(&self, artist: &str, title: &str) -> bool {
        self.held(artist, title).await.is_some_and(|h| h.edited || h.chosen)
    }

    /// How the stored words came to be here, in one read.
    pub async fn held(&self, artist: &str, title: &str) -> Option<Held> {
        let key = Self::track_key(artist, title);
        sqlx::query_as::<_, (i64, i64, Option<String>, Option<i64>, Option<i64>)>(&crate::sql!(
            "SELECT edited, chosen, source, lrclib_id, library_user_id
               FROM lyrics_cache WHERE track_key = ?",
        ))
        .bind(&key)
        .fetch_optional(&self.pool)
        .await
        .ok()
        .flatten()
        .map(|(edited, chosen, source, lrclib_id, library_user_id)| Held {
            edited: edited != 0,
            chosen: chosen != 0,
            source,
            lrclib_id,
            library_user_id,
        })
    }

    /// What is known about each of a handful of tracks, in one query.
    ///
    /// For the reader's tracklist, which wants to mark the instrumentals — the
    /// design's `· instrumental` — and dim the ones there is nothing to open.
    /// One `IN` rather than a lookup per track: a record is ten to twenty
    /// tracks and twenty round trips to decorate a sidebar is not the way.
    ///
    /// Three answers, matching [`Found`]: `"words"`, `"instrumental"`, and
    /// absent for a track nobody has asked about — which is a different thing
    /// from one that has no words, and the sidebar says so differently.
    pub async fn states_for(&self, tracks: &[(String, String)]) -> HashMap<String, &'static str> {
        let mut out = HashMap::new();
        if tracks.is_empty() {
            return out;
        }
        let keys: Vec<String> = tracks.iter().map(|(a, t)| Self::track_key(a, t)).collect();
        let holes = std::iter::repeat_n("?", keys.len()).collect::<Vec<_>>().join(",");
        let sql = format!(
            "SELECT track_key, instrumental,
                    (COALESCE(plain, '') <> '' OR COALESCE(synced, '') <> '') AS has_words
               FROM lyrics_cache WHERE found = 1 AND track_key IN ({holes})"
        );
        let stmt = crate::sql!(&sql);
        // `has_words` is a comparison: a BOOLEAN on Postgres, 0 or 1 on
        // SQLite, and `bool` reads both. Read as a number, Postgres refused
        // the row and every track looked unasked there (#147).
        let mut q = sqlx::query_as::<_, (String, i64, bool)>(&stmt);
        for k in &keys {
            q = q.bind(k);
        }
        for (key, instrumental, has_words) in q.fetch_all(&self.pool).await.unwrap_or_default() {
            if instrumental != 0 {
                out.insert(key, "instrumental");
            } else if has_words {
                out.insert(key, "words");
            }
        }
        out
    }

    /// Every track this instance holds words for, as folded track keys.
    ///
    /// One request for the whole set rather than a lookup per row, which is
    /// exactly the shape `GET /api/v1/loves/keys` already has and for the same
    /// reason: a history page wants to know which of fifty rows has something
    /// to read, and fifty questions is not the way to ask.
    ///
    /// **Only tracks with words.** An instrumental is a real answer and a
    /// finished lookup, but there is nothing to open a reader on, so offering
    /// one would be offering an empty page.
    pub async fn keys_with_lyrics(&self) -> Vec<String> {
        sqlx::query_as::<_, (String,)>(&crate::sql!(
            "SELECT track_key FROM lyrics_cache
              WHERE found = 1 AND instrumental = 0
                AND (COALESCE(plain, '') <> '' OR COALESCE(synced, '') <> '')",
        ))
        .fetch_all(&self.pool)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|(k,)| k)
        .collect()
    }

    /// `artist|title`, folded the way the rest of the application folds both.
    ///
    /// `Database::artist_key` for the artist so a lyric found for "Cœur de
    /// pirate" is not looked up again for "Coeur de pirate", and a plain
    /// trim-lowercase for the title, which is what every track grouping uses.
    pub fn track_key(artist: &str, title: &str) -> String {
        format!("{}|{}", crate::db::Database::artist_key(artist), title.trim().to_lowercase())
    }

    /// What is already known, if it is still worth believing.
    pub async fn cached(&self, artist: &str, title: &str) -> Option<Found> {
        let key = Self::track_key(artist, title);
        /// `(found, instrumental, plain, synced, language, fetched_at)`.
        type CachedRow = (i64, i64, Option<String>, Option<String>, Option<String>, i64);
        let row: Option<CachedRow> = sqlx::query_as(&crate::sql!(
            "SELECT found, instrumental, plain, synced, language, fetched_at
                   FROM lyrics_cache WHERE track_key = ?",
        ))
        .bind(&key)
        .fetch_optional(&self.pool)
        .await
        .ok()
        .flatten();
        let (found, instrumental, plain, synced, language, fetched_at) = row?;
        if found == 0 {
            // A miss is believed for a while and then re-asked: LRCLIB fills
            // its own gaps in the background, so "nobody has this" is a fact
            // about the day it was asked.
            let age = crate::db::Database::now_secs() - fetched_at;
            return (age < MISS_TTL_SECS).then_some(Found::Missing);
        }
        if instrumental != 0 {
            return Some(Found::Instrumental);
        }
        Some(Found::Lyrics { plain, synced, language })
    }

    /// Ask LRCLIB, and remember the answer.
    ///
    /// `duration` is optional and strongly recommended: LRCLIB matches it
    /// within ±2s and will otherwise hand back a different recording of the
    /// same title. A listen whose source reported no length still gets a
    /// lookup, and the match is simply less certain — which is the same trade
    /// the playlist push makes when it searches by name.
    /// Wait our turn, and space this request from the last one.
    ///
    /// **The wait is taken under the lock**, which is the only part that
    /// matters: a bare `sleep(REQUEST_GAP)` per caller means two concurrent
    /// callers both sleep and then fire simultaneously, which is exactly what
    /// LRCLIB asks clients not to do. Holding it means the second caller starts
    /// its wait where the first one finished.
    ///
    /// This was a per-call sleep while the backfill was the only caller and it
    /// was sequential, so nothing could overlap. `/api/v1/lyrics/fetch` ended
    /// that: a person can press a button twice, and a bounded rate that depends
    /// on nobody clicking quickly is not a bounded rate.
    async fn pace(&self) {
        let mut last = self.last_request.lock().await;
        if let Some(prev) = *last {
            let since = prev.elapsed();
            if since < REQUEST_GAP {
                tokio::time::sleep(REQUEST_GAP - since).await;
            }
        } else {
            // Nothing to space from, but still the documented courtesy gap
            // before the first request of a run.
            tokio::time::sleep(REQUEST_GAP).await;
        }
        *last = Some(Instant::now());
    }

    pub async fn fetch(
        &self,
        artist: &str,
        title: &str,
        album: Option<&str>,
        duration: Option<i64>,
    ) -> Result<Found, LyricsError> {
        use crate::heartbeat::{self, Worker};
        let out = self.fetch_uncounted(artist, title, album, duration).await;
        match &out {
            Ok(Found::Missing) => {
                // Logged like a hit (#150): without it a pass of misses left
                // no trace of what was asked, or with which running time.
                tracing::debug!(
                    "📝 Lyrics: \"{artist} – {title}\" not found (album {}, {} s sent)",
                    album.unwrap_or("none"),
                    duration.map_or_else(|| "no length".to_string(), |d| d.to_string())
                );
                heartbeat::miss(Worker::Lyrics)
            }
            Ok(_) => heartbeat::hit(Worker::Lyrics),
            Err(LyricsError::RateLimited(s)) => heartbeat::rate_limited(
                Worker::Lyrics,
                format!("LRCLIB asked us to wait {s}s"),
                Some(*s),
            ),
            Err(e) => heartbeat::error(Worker::Lyrics, e.to_string()),
        }
        out
    }

    /// [`Self::fetch`] without the Operations heartbeat.
    async fn fetch_uncounted(
        &self,
        artist: &str,
        title: &str,
        album: Option<&str>,
        duration: Option<i64>,
    ) -> Result<Found, LyricsError> {
        let mut url = format!(
            "{}/api/get?artist_name={}&track_name={}",
            self.base,
            urlencoding::encode(artist.trim()),
            urlencoding::encode(title.trim())
        );
        if let Some(a) = album.map(str::trim).filter(|a| !a.is_empty()) {
            url.push_str(&format!("&album_name={}", urlencoding::encode(a)));
        }
        // The API rejects anything outside 1–3600.
        if let Some(d) = duration.filter(|d| (1..=3600).contains(d)) {
            url.push_str(&format!("&duration={d}"));
        }

        self.pace().await;
        let resp =
            self.http.get(&url).send().await.map_err(|e| LyricsError::Network(e.to_string()))?;

        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            if let Some(found) = self.fetch_loosely(artist, title, album, duration).await? {
                return Ok(found);
            }
            self.remember(artist, title, None).await;
            return Ok(Found::Missing);
        }
        if resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
            // **Honoured, not ignored.** The docs say a client that keeps going
            // may be banned — which would cost every Tapedeck instance the
            // feature, not only this one. Nothing is cached: we learned nothing
            // about the track.
            let wait = resp
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.trim().parse::<u64>().ok())
                .unwrap_or(5);
            return Err(LyricsError::RateLimited(wait.min(MAX_WAIT_SECS)));
        }
        if !resp.status().is_success() {
            return Err(LyricsError::Network(format!("LRCLIB returned {}", resp.status())));
        }

        let body: LrcResponse =
            resp.json().await.map_err(|e| LyricsError::Network(e.to_string()))?;
        let found = if body.instrumental {
            Found::Instrumental
        } else {
            let language = language_of(body.plain_lyrics.as_deref(), body.synced_lyrics.as_deref())
                .map(str::to_string);
            Found::Lyrics { plain: body.plain_lyrics, synced: body.synced_lyrics, language }
        };
        self.remember(artist, title, Some((&found, body.id))).await;
        Ok(found)
    }

    /// After `/api/get` found nothing for the names as sent: one search with
    /// the edition decoration off and the primary artist alone ("Song -
    /// Remastered 2011" by "A feat. B" → "Song" by "A"), every record scored
    /// by `crate::matcher` against the listen, length included. Only a
    /// confident record is used, and remembered under the names as sent; a
    /// close one is not — that is what *Other versions* is for. One request
    /// at most, and none when the names have nothing to loosen.
    async fn fetch_loosely(
        &self,
        artist: &str,
        title: &str,
        album: Option<&str>,
        duration: Option<i64>,
    ) -> Result<Option<Found>, LyricsError> {
        use crate::matcher::{decide, plan, score_words as score, Candidate, Verdict, Wanted};
        let wanted = Wanted {
            title: title.to_string(),
            artist: artist.to_string(),
            album: album.map(str::to_string),
            duration_secs: duration,
        };
        let Some(q) = plan(&wanted).into_iter().find(|q| q.tier > 0 && q.artist.is_some()) else {
            return Ok(None);
        };
        let records = self.search(q.artist.as_deref().unwrap_or(artist), &q.title).await?;
        let scored: Vec<(usize, f64)> = records
            .iter()
            .enumerate()
            .map(|(i, r)| {
                let c = Candidate {
                    title: r.track_name.clone().unwrap_or_default(),
                    artists: crate::matcher::credited(r.artist_name.as_deref().unwrap_or("")),
                    album: r.album_name.clone(),
                    duration_secs: r.duration.map(|d| d.round() as i64),
                };
                (i, score(&wanted, &c).0)
            })
            .collect();
        let Verdict::Accept(i, s) = decide(scored) else { return Ok(None) };
        let body = &records[i];
        tracing::debug!(
            "📝 Lyrics: \"{artist} – {title}\" found as \"{} – {}\" ({s:.2})",
            body.artist_name.as_deref().unwrap_or("?"),
            body.track_name.as_deref().unwrap_or("?")
        );
        let language = language_of(body.plain_lyrics.as_deref(), body.synced_lyrics.as_deref())
            .map(str::to_string);
        let found = Found::Lyrics {
            plain: body.plain_lyrics.clone(),
            synced: body.synced_lyrics.clone(),
            language,
        };
        self.remember(artist, title, Some((&found, body.id))).await;
        Ok(Some(found))
    }

    /// One LRCLIB record, by its id.
    ///
    /// For adopting a record from *Other versions*: the server fetches the
    /// words itself rather than storing whatever a client sends, so what is
    /// credited to LRCLIB is what LRCLIB actually holds. `None` is a 404 — the
    /// record was removed or never existed.
    pub async fn record(&self, id: i64) -> Result<Option<LrcResponse>, LyricsError> {
        let url = format!("{}/api/get/{id}", self.base);
        self.pace().await;
        let resp =
            self.http.get(&url).send().await.map_err(|e| LyricsError::Network(e.to_string()))?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
            let wait = resp
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.trim().parse::<u64>().ok())
                .unwrap_or(5);
            return Err(LyricsError::RateLimited(wait.min(MAX_WAIT_SECS)));
        }
        if !resp.status().is_success() {
            return Err(LyricsError::Network(format!("LRCLIB returned {}", resp.status())));
        }
        resp.json().await.map(Some).map_err(|e| LyricsError::Network(e.to_string()))
    }

    /// Hold an LRCLIB record picked by hand, in place of whatever was here.
    ///
    /// **Credited to LRCLIB, not to you.** This used to go through
    /// [`Self::set_words`], which stamps `source = 'You'` and drops the record
    /// id — the reader then credited a stranger's upload to the person who
    /// merely chose it. `chosen` gives the pick the same protection a
    /// correction has (no fetch and no library poll replaces it) without that
    /// claim.
    ///
    /// It replaces a hand correction too: choosing a record is as deliberate
    /// as typing one, and the later act wins.
    pub async fn adopt(
        &self,
        artist: &str,
        title: &str,
        record: &LrcResponse,
    ) -> Result<Found, sqlx::Error> {
        let plain = record
            .plain_lyrics
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(String::from);
        let synced = record
            .synced_lyrics
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(String::from);
        let language = language_of(plain.as_deref(), synced.as_deref()).map(str::to_string);
        let key = Self::track_key(artist, title);
        let now = crate::db::Database::now_secs();
        sqlx::query(&crate::sql!("INSERT INTO lyrics_cache
                (track_key, lrclib_id, instrumental, plain, synced, language, found, fetched_at, edited, source, chosen)
             VALUES (?, ?, 0, ?, ?, ?, 1, ?, 0, 'LRCLIB', 1)
             ON CONFLICT(track_key) DO UPDATE SET
                lrclib_id = excluded.lrclib_id, plain = excluded.plain, synced = excluded.synced,
                language = excluded.language, instrumental = 0, found = 1,
                fetched_at = excluded.fetched_at, edited = 0, source = 'LRCLIB', chosen = 1,
                library_user_id = NULL",))
        .bind(&key)
        .bind(record.id)
        .bind(&plain)
        .bind(&synced)
        .bind(&language)
        .bind(now)
        .execute(&self.pool)
        .await?;
        Ok(Found::Lyrics { plain, synced, language })
    }

    /// Keep an LRCLIB record as the original-script companion of the words
    /// held, without replacing them.
    ///
    /// For a lyric the user's own files hold in Latin letters: their words
    /// stay the lyric (what a note quotes, what *Fix the words* edits), and
    /// romanization is made from the companion instead. The caller has checked
    /// that the two line up; [`Self::companion`] checks again on every read, so
    /// held words that change later simply stop using it.
    pub async fn set_companion(
        &self,
        artist: &str,
        title: &str,
        record: &LrcResponse,
    ) -> Result<(), sqlx::Error> {
        let key = Self::track_key(artist, title);
        sqlx::query(&crate::sql!(
            "UPDATE lyrics_cache SET native_plain = ?, native_synced = ?, native_lrclib_id = ?
              WHERE track_key = ?",
        ))
        .bind(record.plain_lyrics.as_deref().map(str::trim).filter(|t| !t.is_empty()))
        .bind(record.synced_lyrics.as_deref().map(str::trim).filter(|t| !t.is_empty()))
        .bind(record.id)
        .bind(&key)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Forget the original-script companion.
    pub async fn clear_companion(&self, artist: &str, title: &str) -> Result<(), sqlx::Error> {
        let key = Self::track_key(artist, title);
        sqlx::query(&crate::sql!(
            "UPDATE lyrics_cache SET native_plain = NULL, native_synced = NULL, native_lrclib_id = NULL
              WHERE track_key = ?",
        ))
        .bind(&key)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// The original-script companion, when one is held **and still lines up**
    /// with the words: same number of lines, or it is not used. A companion
    /// paired to words that have since changed would put each romanized line
    /// under a different line of the song — an alignment nobody measured.
    pub async fn companion(&self, artist: &str, title: &str) -> Option<Companion> {
        let key = Self::track_key(artist, title);
        type Row = (Option<String>, Option<String>, Option<String>, Option<String>, Option<i64>);
        let (plain, synced, nplain, nsynced, id): Row = sqlx::query_as(&crate::sql!(
            "SELECT plain, synced, native_plain, native_synced, native_lrclib_id
               FROM lyrics_cache WHERE track_key = ? AND found = 1",
        ))
        .bind(&key)
        .fetch_optional(&self.pool)
        .await
        .ok()
        .flatten()?;
        if nplain.is_none() && nsynced.is_none() {
            return None;
        }
        let held = parse_lines(plain.as_deref(), synced.as_deref()).len();
        let lines = parse_lines(nplain.as_deref(), nsynced.as_deref());
        let lines_up = lines.len() == held;
        Some(Companion {
            language: language_of(nplain.as_deref(), nsynced.as_deref()).map(str::to_string),
            lines: lines.into_iter().map(|l| l.text).collect(),
            lrclib_id: id,
            lines_up,
        })
    }

    /// The lyric in Latin letters, line for line with [`parse_lines`] — `None`
    /// where a line had nothing to romanize, and `None` overall when the lyric
    /// is in no script this romanizes (or there are no words).
    ///
    /// Made on first read and stored; a stored one is served while its
    /// romanizer version and the words it was made from are unchanged.
    pub async fn romanized(
        &self,
        artist: &str,
        title: &str,
        opts: crate::romanize::Options,
    ) -> Option<Romanized> {
        let words = self.cached(artist, title).await?;
        self.romanized_words(artist, title, &words, true, opts).await
    }

    /// [`Self::romanized`] for words given rather than the shared ones: what
    /// one listener is shown (#137). The companion belongs to the shared
    /// words, so `with_companion` is false for anyone else's.
    pub async fn romanized_words(
        &self,
        artist: &str,
        title: &str,
        words: &Found,
        with_companion: bool,
        opts: crate::romanize::Options,
    ) -> Option<Romanized> {
        let Found::Lyrics { plain, synced, language } = words.clone() else {
            return None;
        };
        // From the original-script companion when one lines up with the words,
        // otherwise from the words themselves.
        let companion = if with_companion { self.companion(artist, title).await } else { None };
        let companion = companion.filter(|c| c.lines_up).and_then(|c| {
            let language = crate::romanize::language_for(c.language.as_deref(), &c.lines)?;
            Some((c.lines, language))
        });
        let (texts, language, from_companion) = match companion {
            Some((lines, language)) => (lines, language, true),
            None => {
                let texts: Vec<String> = parse_lines(plain.as_deref(), synced.as_deref())
                    .into_iter()
                    .map(|l| l.text)
                    .collect();
                let language = crate::romanize::language_for(language.as_deref(), &texts)?;
                (texts, language, false)
            }
        };
        let language = Some(language);

        let key = Self::track_key(artist, title);
        let hash = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            texts.hash(&mut h);
            language.hash(&mut h);
            format!("{:016x}", h.finish())
        };
        let stored: Option<(i64, String, String)> = sqlx::query_as(&crate::sql!(
            "SELECT version, source_hash, lines FROM lyrics_romanized
              WHERE track_key = ? AND options = ?",
        ))
        .bind(&key)
        .bind(opts.key())
        .fetch_optional(&self.pool)
        .await
        .ok()
        .flatten();
        if let Some((version, h, json)) = stored {
            if version == crate::romanize::VERSION && h == hash {
                if let Ok(lines) = serde_json::from_str(&json) {
                    return Some(Romanized { lines, language, from_companion });
                }
            }
        }

        let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
        let lines = crate::romanize::lyric(&refs, language.as_deref(), opts);
        let json = serde_json::to_string(&lines).ok()?;
        // Not stored is not fatal: it is made again next time.
        let _ = sqlx::query(&crate::sql!(
            "INSERT INTO lyrics_romanized (track_key, options, version, source_hash, lines, created_at)
             VALUES (?, ?, ?, ?, ?, ?)
             ON CONFLICT(track_key, options) DO UPDATE SET
                version = excluded.version, source_hash = excluded.source_hash,
                lines = excluded.lines, created_at = excluded.created_at",
        ))
        .bind(&key)
        .bind(opts.key())
        .bind(crate::romanize::VERSION)
        .bind(&hash)
        .bind(&json)
        .bind(crate::db::Database::now_secs())
        .execute(&self.pool)
        .await;
        Some(Romanized { lines, language, from_companion })
    }

    /// What else LRCLIB holds for this track.
    ///
    /// **Not a version history**, which is what the design's `LRCLIB v3 ▾`
    /// label implies and what LRCLIB does not have: `/api/get` returns one
    /// record and there is no history behind it. `/api/search` returns up to
    /// twenty *different records* — other uploads, other pressings, a live
    /// take filed under the same name — and picking a better one is the real
    /// need underneath that control. So it is offered as what it is.
    ///
    /// Candidates with no words are dropped rather than shown: the whole
    /// gesture is "these are the wrong words, give me the other ones", and an
    /// instrumental record cannot answer it. Adopting one is [`Self::adopt`],
    /// by record id: it is marked `chosen` and survives every later fetch, and
    /// the endpoint reports the line count either side, because a reference is
    /// an index and a different record renumbers every quote.
    pub async fn search(&self, artist: &str, title: &str) -> Result<Vec<LrcResponse>, LyricsError> {
        let url = format!(
            "{}/api/search?artist_name={}&track_name={}",
            self.base,
            urlencoding::encode(artist.trim()),
            urlencoding::encode(title.trim())
        );

        self.pace().await;
        let resp =
            self.http.get(&url).send().await.map_err(|e| LyricsError::Network(e.to_string()))?;

        if resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
            let wait = resp
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.trim().parse::<u64>().ok())
                .unwrap_or(5);
            return Err(LyricsError::RateLimited(wait.min(MAX_WAIT_SECS)));
        }
        // A search that finds nothing is a 200 with an empty array; a 404 here
        // would be the endpoint being wrong, not the track being unknown.
        if !resp.status().is_success() {
            return Err(LyricsError::Network(format!("LRCLIB returned {}", resp.status())));
        }

        let body: Vec<LrcResponse> =
            resp.json().await.map_err(|e| LyricsError::Network(e.to_string()))?;
        Ok(body
            .into_iter()
            .filter(|r| {
                !r.instrumental
                    && (r.plain_lyrics.as_deref().is_some_and(|t| !t.trim().is_empty())
                        || r.synced_lyrics.as_deref().is_some_and(|t| !t.trim().is_empty()))
            })
            .collect())
    }

    async fn remember(&self, artist: &str, title: &str, hit: Option<(&Found, Option<i64>)>) {
        let key = Self::track_key(artist, title);
        // **A correction outlives every later fetch.** *Newest fetch wins* is
        // the rule for two fetches; between a fetch and something a person
        // typed, the person wins — the same trade `apply_durations` makes on
        // the shelf, where a running time somebody supplied survives every
        // lookup after it. A record picked from *Other versions* is the same
        // kind of answer.
        if self.is_kept(artist, title).await {
            return;
        }
        // **LRCLIB having nothing does not erase a library's words** (#137):
        // asking LRCLIB instead of reading another listener's words must not
        // take those words from everyone else when LRCLIB has none.
        if hit.is_none()
            && matches!(self.cached(artist, title).await, Some(Found::Lyrics { .. }))
            && self.held(artist, title).await.is_some_and(|h| h.came_from_a_library())
        {
            return;
        }
        let now = crate::db::Database::now_secs();
        let (found, instrumental, plain, synced, language, id) = match hit {
            None => (0, 0, None, None, None, None),
            Some((Found::Instrumental, id)) => (1, 1, None, None, None, id),
            Some((Found::Lyrics { plain, synced, language }, id)) => {
                (1, 0, plain.clone(), synced.clone(), language.clone(), id)
            }
            Some((Found::Missing, _)) => (0, 0, None, None, None, None),
        };
        // **Say who these words came from.** This wrote no `source` at all when
        // the column landed in v0.104.0 — only the library path and a hand
        // correction did — so every lyric fetched from LRCLIB since then read
        // as *"where these words came from was not recorded"*, and a row whose
        // library words LRCLIB later displaced with cues kept the **old
        // server's name** over somebody else's text. Both are the reader
        // crediting the wrong party, which is the one thing provenance exists
        // to stop.
        //
        // NULL on a miss: nothing was stored, so there is nobody to credit.
        let source = if found == 1 { Some("LRCLIB") } else { None };
        let _ = sqlx::query(&crate::sql!("INSERT INTO lyrics_cache
                (track_key, lrclib_id, instrumental, plain, synced, language, found, fetched_at, source)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT(track_key) DO UPDATE SET
                lrclib_id = excluded.lrclib_id, instrumental = excluded.instrumental,
                plain = excluded.plain, synced = excluded.synced,
                language = excluded.language, found = excluded.found,
                fetched_at = excluded.fetched_at, source = excluded.source,
                library_user_id = NULL",))
        .bind(&key)
        .bind(id)
        .bind(instrumental)
        .bind(plain)
        .bind(synced)
        .bind(language)
        .bind(found)
        .bind(now)
        .bind(source)
        .execute(&self.pool)
        .await;
    }

    /// How much of the library has been asked about, for the progress readout.
    ///
    /// `None` means the cache could not be **read**, which is not the same
    /// thing as a cache with nothing in it and must never be reported as one.
    /// This returned `(0, 0, 0)` for both until the Settings card gave it a
    /// reader, at which point a broken cache would have said "0 tracks asked
    /// about" in as many words — a failed read rendered as a measurement, the
    /// shape `needs_setup` took down the instance with in v0.81.0.
    ///
    /// The `COALESCE` is not load-bearing today and is kept deliberately.
    /// `SUM` over zero rows is NULL rather than 0, and this driver was
    /// **measured** decoding a NULL into a bare `i64` as `0` rather than
    /// refusing it — so an empty table happens to come back `(0, 0, 0)` on its
    /// own. That is undocumented driver behaviour to be leaning on: were it
    /// ever to become the decode error it looks like it should be, an empty
    /// cache would start reporting as an unreadable one, which is precisely
    /// the distinction above collapsing again in the other direction. The
    /// `COALESCE` makes the SQL say what it means and removes the dependency.
    /// Every track key with an answer still worth believing, and whether that
    /// answer carries a language. `None` when the cache cannot be read: a
    /// failed read is never "nothing answered".
    ///
    /// The same rule as [`Self::cached`]: a hit is kept, a miss only for
    /// `MISS_TTL_SECS`. One scan of a table with one row per track asked.
    pub async fn answered(&self) -> Option<HashMap<String, bool>> {
        let rows: Vec<(String, i64, i64, Option<String>, i64)> = sqlx::query_as(&crate::sql!(
            "SELECT track_key, found, instrumental, language, fetched_at FROM lyrics_cache",
        ))
        .fetch_all(&self.pool)
        .await
        .map_err(|e| tracing::warn!("🎤 Lyrics cache could not be read: {e}"))
        .ok()?;
        let now = crate::db::Database::now_secs();
        Some(
            rows.into_iter()
                .filter(|(_, found, _, _, at)| *found != 0 || now - at < MISS_TTL_SECS)
                .map(|(key, found, instrumental, language, _)| {
                    let decides = found != 0
                        && (instrumental != 0 || language.is_some_and(|l| !l.is_empty()));
                    (key, decides)
                })
                .collect(),
        )
    }

    /// Split the language queue (#150): the tracks LRCLIB has **not been
    /// asked about yet**, newest first, and how many were asked and answered
    /// without deciding a language (Latin-script words, or a miss still
    /// believed). An answer that *does* carry a language stays with the
    /// first group: re-reading it costs nothing and writes the language to
    /// listens that arrived after it was asked.
    pub fn split_queue(
        queue: Vec<crate::db::LanguageQueueRow>,
        answered: &HashMap<String, bool>,
    ) -> (Vec<crate::db::LanguageQueueRow>, i64) {
        let mut settled = 0i64;
        let waiting = queue
            .into_iter()
            .filter(|row| match answered.get(&Self::track_key(&row.2, &row.1)) {
                Some(false) => {
                    settled += 1;
                    false
                }
                _ => true,
            })
            .collect();
        (waiting, settled)
    }

    pub async fn coverage(&self) -> Option<(i64, i64, i64)> {
        sqlx::query_as(&crate::sql!(
            "SELECT COUNT(*),
                    COALESCE(SUM(CASE WHEN found = 1 AND instrumental = 0 THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN instrumental = 1 THEN 1 ELSE 0 END), 0)
               FROM lyrics_cache",
        ))
        // An aggregate with no GROUP BY always returns exactly one row, so
        // `fetch_one` is the honest shape here — and this is a read, not one
        // of the `RETURNING` writes that must not be consumed this way.
        .fetch_one(&self.pool)
        .await
        .map_err(|e| tracing::warn!("🎤 Lyrics cache could not be read: {e}"))
        .ok()
    }
}

#[derive(Debug)]
pub enum LyricsError {
    /// Wait this many seconds. The backfill stops for the rest of its pass
    /// rather than sleeping through it and holding its budget open.
    RateLimited(u64),
    Network(String),
}

impl std::fmt::Display for LyricsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LyricsError::RateLimited(s) => write!(f, "LRCLIB asked us to wait {s}s"),
            LyricsError::Network(e) => write!(f, "{e}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::db::testing::empty_pool as testpool;

    fn record(id: i64, plain: &str) -> LrcResponse {
        LrcResponse {
            id: Some(id),
            track_name: Some("꽃".into()),
            artist_name: Some("JISOO".into()),
            album_name: Some("ME".into()),
            duration: Some(173.0),
            instrumental: false,
            plain_lyrics: Some(plain.into()),
            synced_lyrics: None,
        }
    }

    /// A record picked from *Other versions* is LRCLIB's, it survives what
    /// comes after it, and typing over it is still possible.
    ///
    /// The bug this pins: adopting went through `set_words`, so the reader
    /// said "Words via You" about a stranger's upload and the record id was
    /// lost. And the case that made it urgent — library words (a Plex tag)
    /// arriving on the next poll — must not quietly undo the pick.
    #[tokio::test]
    #[cfg_attr(feature = "postgres", ignore = "needs TAPEDECK_TEST_POSTGRES_URL")]
    async fn a_chosen_record_is_credited_to_lrclib_and_kept() {
        let pool = testpool().await;
        let c = LyricsClient::new(pool, HOME).await.unwrap();

        c.remember_library(1, "JISOO", "꽃", Some("Kkothyanggiman".into()), None, "Plex")
            .await
            .unwrap();
        c.adopt("JISOO", "꽃", &record(2312642, "꽃향기만 남기고 갔단다")).await.unwrap();

        let held = c.held("JISOO", "꽃").await.unwrap();
        assert_eq!(held.source.as_deref(), Some("LRCLIB"), "a pick is LRCLIB's words, not yours");
        assert_eq!(held.lrclib_id, Some(2312642));
        assert!(held.chosen && !held.edited);
        assert!(matches!(
            c.cached("JISOO", "꽃").await,
            Some(Found::Lyrics { language: Some(ref l), .. }) if l == "Korean"
        ));

        // The next library poll and the next fetch both leave it alone.
        c.remember_library(1, "JISOO", "꽃", Some("Kkothyanggiman".into()), None, "Plex")
            .await
            .unwrap();
        c.remember("JISOO", "꽃", Some((&Found::Instrumental, Some(1)))).await;
        let held = c.held("JISOO", "꽃").await.unwrap();
        assert_eq!((held.source.as_deref(), held.lrclib_id), (Some("LRCLIB"), Some(2312642)));
        assert!(matches!(c.cached("JISOO", "꽃").await, Some(Found::Lyrics { .. })));

        // Typing over a pick is a correction like any other, and it is yours.
        c.set_words("JISOO", "꽃", Some("my own words"), None).await.unwrap();
        let held = c.held("JISOO", "꽃").await.unwrap();
        assert_eq!(held.source.as_deref(), Some("You"));
        assert_eq!(held.lrclib_id, None, "typed words are no LRCLIB record");
        assert!(held.edited && !held.chosen);
    }

    /// The 꽃 case end to end in the cache: tagged words in Latin letters give
    /// no romanization; an original-script companion that lines up does, line
    /// for line; and one that stops lining up is not used.
    #[tokio::test]
    #[cfg_attr(feature = "postgres", ignore = "needs TAPEDECK_TEST_POSTGRES_URL")]
    async fn a_companion_romanizes_words_held_in_latin_letters() {
        let pool = testpool().await;
        let c = LyricsClient::new(pool, HOME).await.unwrap();
        let opts = crate::romanize::Options::default();
        c.remember_library(
            1,
            "JISOO",
            "꽃",
            Some("Kkothyanggiman\n\nnamgigo gatdanda".into()),
            None,
            "Plex",
        )
        .await
        .unwrap();
        assert!(
            c.romanized("JISOO", "꽃", opts).await.is_none(),
            "Latin words have nothing to romanize"
        );

        c.set_companion("JISOO", "꽃", &record(2312642, "꽃향기만\n\n남기고 갔단다"))
            .await
            .unwrap();
        let r = c.romanized("JISOO", "꽃", opts).await.expect("romanized from the companion");
        assert!(r.from_companion);
        assert_eq!(r.lines.len(), 3, "one per line of the held words, blanks included");
        assert_eq!(r.lines[0].as_ref().unwrap().text, "kkotyanggiman");
        assert!(r.lines[1].is_none(), "a stanza break needs none");
        assert_eq!(r.lines[2].as_ref().unwrap().text, "namgigo gattanda");
        // Served from storage the second time, the same.
        assert_eq!(c.romanized("JISOO", "꽃", opts).await.unwrap().lines, r.lines);

        // The held words change to a different line count: the companion no
        // longer lines up and is not used.
        c.remember_library(1, "JISOO", "꽃", Some("one line now".into()), None, "Plex")
            .await
            .unwrap();
        assert!(!c.companion("JISOO", "꽃").await.unwrap().lines_up);
        assert!(c.romanized("JISOO", "꽃", opts).await.is_none());
    }

    /// Library words are not an LRCLIB record, so they must not inherit the
    /// id of the record they replace — or *Other versions* would mark that
    /// record "held now" over a Plex lyric.
    #[tokio::test]
    #[cfg_attr(feature = "postgres", ignore = "needs TAPEDECK_TEST_POSTGRES_URL")]
    async fn library_words_drop_the_lrclib_id_they_replace() {
        let pool = testpool().await;
        let c = LyricsClient::new(pool, HOME).await.unwrap();
        let found = Found::Lyrics { plain: Some("words".into()), synced: None, language: None };
        c.remember("A", "t", Some((&found, Some(77)))).await;
        assert_eq!(c.held("A", "t").await.unwrap().lrclib_id, Some(77));

        c.remember_library(1, "A", "t", Some("tagged words".into()), None, "Plex").await.unwrap();
        let held = c.held("A", "t").await.unwrap();
        assert_eq!((held.source.as_deref(), held.lrclib_id), (Some("Plex"), None));
    }

    fn plain_of(v: &View) -> Option<&str> {
        match &v.found {
            Found::Lyrics { plain, .. } => plain.as_deref(),
            _ => None,
        }
    }

    /// #137: two members whose libraries both hold a track each read their
    /// own, labelled with their own server; a third, with none, reads one of
    /// theirs labelled as another listener's, never with a server's name.
    #[tokio::test]
    #[cfg_attr(feature = "postgres", ignore = "needs TAPEDECK_TEST_POSTGRES_URL")]
    async fn each_listener_reads_their_own_library_first() {
        let c = LyricsClient::new(testpool().await, HOME).await.unwrap();
        c.remember_library(1, "Elvis", "Hound Dog", Some("emby words".into()), None, "Emby")
            .await
            .unwrap();
        c.remember_library(2, "Elvis", "Hound Dog", Some("plex words".into()), None, "Plex")
            .await
            .unwrap();

        let a = c.words_for(1, "Elvis", "Hound Dog").await.unwrap();
        assert_eq!(
            (a.whose, a.source.as_deref(), plain_of(&a)),
            (Whose::Own, Some("Emby"), Some("emby words"))
        );
        let b = c.words_for(2, "Elvis", "Hound Dog").await.unwrap();
        assert_eq!(
            (b.whose, b.source.as_deref(), plain_of(&b)),
            (Whose::Own, Some("Plex"), Some("plex words"))
        );

        let other = c.words_for(3, "Elvis", "Hound Dog").await.unwrap();
        assert_eq!(other.whose, Whose::AnotherListener);
        assert_eq!(other.source.as_deref(), Some(ANOTHER_LISTENER));
    }

    /// Keeping another listener's words makes a copy that stays when theirs
    /// change, still labelled as theirs; the keeper's own library still wins.
    #[tokio::test]
    #[cfg_attr(feature = "postgres", ignore = "needs TAPEDECK_TEST_POSTGRES_URL")]
    async fn kept_words_stay_and_your_own_library_still_wins() {
        let c = LyricsClient::new(testpool().await, HOME).await.unwrap();
        c.remember_library(1, "A", "t", Some("first".into()), None, "Emby").await.unwrap();
        c.keep_for(3, "A", "t", Some("first"), None, None).await.unwrap();
        c.remember_library(1, "A", "t", Some("changed".into()), None, "Emby").await.unwrap();

        let kept = c.words_for(3, "A", "t").await.unwrap();
        assert_eq!((kept.whose, plain_of(&kept)), (Whose::Kept, Some("first")));
        assert_eq!(kept.source.as_deref(), Some(ANOTHER_LISTENER));

        c.remember_library(3, "A", "t", Some("mine".into()), None, "Jellyfin").await.unwrap();
        let mine = c.words_for(3, "A", "t").await.unwrap();
        assert_eq!((mine.whose, plain_of(&mine)), (Whose::Own, Some("mine")));
    }

    /// LRCLIB having nothing never erases a library's words, and a listener
    /// who chose the shared words is not put back on their library by a poll.
    #[tokio::test]
    #[cfg_attr(feature = "postgres", ignore = "needs TAPEDECK_TEST_POSTGRES_URL")]
    async fn a_miss_keeps_library_words_and_a_choice_outlives_a_poll() {
        let c = LyricsClient::new(testpool().await, HOME).await.unwrap();
        c.remember_library(1, "A", "t", Some("library".into()), None, "Plex").await.unwrap();
        c.remember("A", "t", None).await;
        assert!(matches!(c.cached("A", "t").await, Some(Found::Lyrics { .. })));

        c.set_words("A", "t", Some("corrected"), None).await.unwrap();
        c.yield_to_shared(1, "A", "t").await.unwrap();
        c.remember_library(1, "A", "t", Some("library again".into()), None, "Plex").await.unwrap();
        let v = c.words_for(1, "A", "t").await.unwrap();
        assert_eq!((v.whose, plain_of(&v)), (Whose::Shared, Some("corrected")));
    }

    /// Nothing shared, but another listener's library has words: they are
    /// offered, labelled. A miss of your own library is believed for a day.
    #[tokio::test]
    #[cfg_attr(feature = "postgres", ignore = "needs TAPEDECK_TEST_POSTGRES_URL")]
    async fn another_listeners_copy_answers_when_nothing_is_shared() {
        let c = LyricsClient::new(testpool().await, HOME).await.unwrap();
        c.remember_library(1, "A", "t", Some("theirs".into()), None, "Emby").await.unwrap();
        sqlx::query(&crate::sql!("DELETE FROM lyrics_cache")).execute(&c.pool).await.unwrap();
        c.remember_library_miss(2, "A", "t").await.unwrap();
        assert!(c.library_settled(2, "A", "t").await);
        let v = c.words_for(2, "A", "t").await.unwrap();
        assert_eq!((v.whose, plain_of(&v)), (Whose::AnotherListener, Some("theirs")));
    }

    /// Words carry who they came from, and a miss carries nobody.
    ///
    /// `source` landed with the library tier and only the library path wrote
    /// it, so **everything fetched from LRCLIB read as "not recorded"** — and a
    /// row whose plain library words LRCLIB later displaced with cues kept the
    /// *server's* name over somebody else's text. Nothing errors either way;
    /// the reader simply credits the wrong party under words that are not ours,
    /// which is the whole reason the column exists.
    #[tokio::test]
    #[cfg_attr(feature = "postgres", ignore = "needs TAPEDECK_TEST_POSTGRES_URL")]
    async fn a_fetched_lyric_says_where_it_came_from() {
        let c = LyricsClient {
            http: crate::outbound::builder().build().unwrap(),
            pool: testpool().await,
            base: "http://127.0.0.1:1".into(),
            last_request: tokio::sync::Mutex::new(None),
        };
        c.init().await.unwrap();

        let found = Found::Lyrics { plain: Some("a line".into()), synced: None, language: None };
        c.remember("Massive Attack", "Teardrop", Some((&found, Some(7)))).await;
        assert_eq!(c.source_of("Massive Attack", "Teardrop").await.as_deref(), Some("LRCLIB"));

        // A library lyric names the server it came off, and LRCLIB not having
        // displaced it must not rewrite that.
        c.remember_library(1, "Burial", "Archangel", Some("words".into()), None, "Plex")
            .await
            .unwrap();
        assert_eq!(c.source_of("Burial", "Archangel").await.as_deref(), Some("Plex"));

        // Nothing found is nobody to credit, not "LRCLIB said nothing".
        c.remember("Nobody", "Nothing", None).await;
        assert_eq!(c.source_of("Nobody", "Nothing").await, None);
    }

    /// A decorated title LRCLIB does not know as sent is found by its plain
    /// title and primary artist, and only when the record fits (the
    /// v0.139.0 matcher): the same title by someone else is not taken.
    #[tokio::test]
    #[cfg_attr(feature = "postgres", ignore = "needs TAPEDECK_TEST_POSTGRES_URL")]
    async fn a_decorated_title_is_found_loosely_and_only_when_it_fits() {
        use axum::{extract::Query, http::Uri, response::IntoResponse, Json, Router};
        use std::collections::HashMap;
        // One fallback handler rather than routes: the OpenAPI drift check
        // reads `.route(` textually and would take these for Tapedeck's own.
        async fn lrclib(
            uri: Uri,
            Query(q): Query<HashMap<String, String>>,
        ) -> axum::response::Response {
            if uri.path() == "/api/get" {
                return axum::http::StatusCode::NOT_FOUND.into_response();
            }
            let artist = q.get("artist_name").cloned().unwrap_or_default();
            let title = q.get("track_name").cloned().unwrap_or_default();
            if title == "Here Comes the Sun" && artist == "The Beatles" {
                return Json(serde_json::json!([
                    {"id": 11, "trackName": "Here Comes the Sun", "artistName": "Richie Havens",
                     "albumName": "Alarm Clock", "duration": 240, "instrumental": false,
                     "plainLyrics": "a cover", "syncedLyrics": null},
                    {"id": 12, "trackName": "Here Comes the Sun", "artistName": "The Beatles",
                     "albumName": "Abbey Road", "duration": 185, "instrumental": false,
                     "plainLyrics": "little darling", "syncedLyrics": null}
                ]))
                .into_response();
            }
            Json(serde_json::json!([
                {"id": 21, "trackName": title, "artistName": "Somebody Else", "duration": 200,
                 "instrumental": false, "plainLyrics": "not theirs", "syncedLyrics": null}
            ]))
            .into_response()
        }
        let app = Router::new().fallback(lrclib);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let c = LyricsClient::for_test(testpool().await, &base).await.unwrap();

        let found = c
            .fetch(
                "The Beatles",
                "Here Comes the Sun - Remastered 2009",
                Some("Abbey Road"),
                Some(186),
            )
            .await
            .unwrap();
        assert_eq!(
            found,
            Found::Lyrics { plain: Some("little darling".into()), synced: None, language: None }
        );
        assert_eq!(
            c.source_of("The Beatles", "Here Comes the Sun - Remastered 2009").await.as_deref(),
            Some("LRCLIB")
        );

        let other = c.fetch("Nobody Known", "Song (Deluxe Version)", None, None).await.unwrap();
        assert_eq!(other, Found::Missing, "another artist's words are never taken");
        let plain = c.fetch("Nobody Known", "Song", None, None).await.unwrap();
        assert_eq!(plain, Found::Missing, "nothing to loosen: no second request");
    }

    /// **Two callers do not get to fire at the same instant.**
    ///
    /// LRCLIB asks for requests to be made sequentially, 200–500ms apart, and
    /// ignoring that "may result in a temporary ban" — which would cost every
    /// Tapedeck instance the feature rather than only this one. That was safe
    /// for free while the backfill was the sole caller and ran a track at a
    /// time; `/api/v1/lyrics/fetch` put a **button** in front of it, and a
    /// button can be pressed twice.
    ///
    /// The tempting spelling — `sleep(REQUEST_GAP)` at the top of each call —
    /// looks identical in review and enforces nothing: two callers both sleep
    /// 350ms and then fire together. The sleep has to be taken *under the
    /// lock*, which is what this asserts, and it fails against that spelling
    /// with a gap of about zero.
    #[tokio::test]
    #[cfg_attr(feature = "postgres", ignore = "needs TAPEDECK_TEST_POSTGRES_URL")]
    async fn two_lookups_at_once_are_still_spaced_apart() {
        let c = std::sync::Arc::new(LyricsClient {
            http: crate::outbound::builder().build().unwrap(),
            pool: testpool().await,
            base: "http://127.0.0.1:1".into(),
            last_request: tokio::sync::Mutex::new(None),
        });

        let (a, b) = (c.clone(), c.clone());
        let one = tokio::spawn(async move {
            a.pace().await;
            Instant::now()
        });
        let two = tokio::spawn(async move {
            b.pace().await;
            Instant::now()
        });
        let (x, y) = (one.await.unwrap(), two.await.unwrap());

        let gap = if x > y { x - y } else { y - x };
        assert!(
            gap >= REQUEST_GAP,
            "two concurrent lookups started {gap:?} apart, which is inside the gap LRCLIB asks for"
        );
    }

    /// A cache nobody has filled yet is an answer; one that cannot be read is not.
    ///
    /// These were the *same* value — `(0, 0, 0)` — until the Settings card gave
    /// `coverage` a reader, and then a broken cache would have reported "0
    /// tracks asked about" as a finding. Never report a failed read as an
    /// absence; the instance-wide version of this mistake is what made v0.80.0
    /// tell its owner their history was gone.
    ///
    /// The empty half is asserted in its own right rather than as a guard on
    /// the `COALESCE`: it pins that a cache with nothing in it is an *answer*,
    /// so this cannot later be "tidied" into returning `None` for zero rows —
    /// which would make every fresh instance report itself broken.
    #[tokio::test]
    #[cfg_attr(feature = "postgres", ignore = "needs TAPEDECK_TEST_POSTGRES_URL")]
    async fn an_unreadable_lyrics_cache_is_not_an_empty_one() {
        let pool = testpool().await;
        let c = LyricsClient::new(pool.clone(), HOME).await.unwrap();

        assert_eq!(
            c.coverage().await,
            Some((0, 0, 0)),
            "an empty cache reports zeros rather than failing to be read"
        );

        let now = 1_700_000_000i64;
        for (key, instrumental, found) in
            [("a|one", 0, 1), ("a|two", 0, 1), ("a|three", 1, 1), ("a|four", 0, 0)]
        {
            sqlx::query(&crate::sql!(
                "INSERT INTO lyrics_cache (track_key, instrumental, found, fetched_at)
                 VALUES (?, ?, ?, ?)",
            ))
            .bind(key)
            .bind(instrumental)
            .bind(found)
            .bind(now)
            .execute(&pool)
            .await
            .unwrap();
        }
        assert_eq!(
            c.coverage().await,
            Some((4, 2, 1)),
            "asked, with words, instrumental — the fourth is one LRCLIB does not have"
        );

        // The table going away stands in for any unreadable cache. The point is
        // the *shape* of the answer, not this particular cause.
        sqlx::query(&crate::sql!("DROP TABLE lyrics_cache")).execute(&pool).await.unwrap();
        assert_eq!(
            c.coverage().await,
            None,
            "a cache that cannot be read must not read as a cache with nothing in it"
        );
    }

    /// Blank lines are numbered, because a reference is an index.
    ///
    /// The design's second rule, and it has to hold in the *parse*: a stanza
    /// break that is skipped renumbers every line after it, which silently
    /// re-points every quote already written. This is the assertion that fails
    /// if somebody filters empties out for tidiness.
    #[test]
    fn a_stanza_break_is_a_numbered_line() {
        let plain = "first\n\nthird";
        let lines = parse_lines(Some(plain), None);
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[1], LyricLine { index: 2, at: None, text: String::new() });
        assert_eq!(lines[2].index, 3, "the line after a break keeps its number");
    }

    /// Timed lyrics carry their cue as a number, and keep the words.
    #[test]
    fn a_timed_lyric_is_numbered_and_timed() {
        let synced = "[00:17.12] first line\n[01:04.20] second line";
        let lines = parse_lines(None, Some(synced));
        assert_eq!(lines[0].at, Some(17.12));
        assert_eq!(lines[0].text, "first line");
        assert_eq!(lines[1].at, Some(64.2));
        assert_eq!(lines[1].index, 2);
    }

    /// A bracket that is not a cue is part of the song.
    #[test]
    fn a_section_heading_is_not_eaten_as_a_timestamp() {
        let lines = parse_lines(None, Some("[Chorus]\n[00:10.00] words"));
        assert_eq!(lines[0].text, "[Chorus]", "a section heading is a line of the lyric");
        assert_eq!(lines[0].at, None);
        assert_eq!(lines[1].at, Some(10.0));
    }

    /// The timed form wins when there is one — it has the same words *and* the
    /// cues, so pairing a plain lyric against it would invent an alignment.
    #[test]
    fn the_timed_form_is_preferred_and_an_absent_lyric_is_no_lines() {
        let both = parse_lines(Some("plain"), Some("[00:01.00] timed"));
        assert_eq!(both.len(), 1);
        assert_eq!(both[0].text, "timed");
        assert!(parse_lines(None, None).is_empty());
        assert!(parse_lines(Some("   "), None).is_empty());
    }

    /// The cues come off, and only the cues.
    ///
    /// A leading `[…]` that is not digits is a metadata tag or part of the
    /// words — `[Chorus]` is a lyric line in a great many songs, and eating it
    /// would quietly rewrite the text.
    #[test]
    fn stripping_cues_leaves_the_words_and_the_brackets_that_are_words() {
        let synced = "[00:17.12] first line\n[00:21.40] second line\n[Chorus]\n[ar: Somebody]";
        let out = strip_cues(synced);
        assert_eq!(out, "first line\nsecond line\n[Chorus]\n[ar: Somebody]");
        // Nothing to strip is not a reason to change anything.
        assert_eq!(strip_cues("plain line"), "plain line");
        assert_eq!(strip_cues(""), "");
    }

    /// The point of the whole path: a romanised title has native-script lyrics.
    ///
    /// This is the case `script_language` cannot reach from the title, and it
    /// is 45% of a real listening window sitting in `English/Other`.
    fn korean(n: usize) -> String {
        "\u{BC24}\u{D558}\u{B298}".repeat(n)
    }

    #[test]
    fn a_transliterated_title_is_resolved_by_the_script_of_its_lyrics() {
        // The title gives nothing away — Latin script, so the detector passes.
        assert_eq!(crate::language::script_language("Bam Haneului Jeo Byeolcheoreom", None), None);
        // The lyric does. Measured on the real thing: "Heize — Star" comes back
        // with a romanised title and artist and 504 Hangul characters to 69
        // Latin, which is the whole case this path exists for.
        assert_eq!(language_of(Some(&korean(40)), None), Some("Korean"));
        // And through a synced lyric, cues and all.
        assert_eq!(language_of(None, Some(&format!("[00:12.00] {}", korean(40)))), Some("Korean"));
    }

    /// One borrowed word does not make a song Korean.
    ///
    /// The reason `language_of` counts instead of reusing the title detector: a
    /// lyric is a thousand characters, and an existence test on a block is
    /// flipped by a single quoted name. This is the assertion that fails if
    /// somebody "simplifies" it back to `script_language`.
    #[test]
    fn a_loanword_does_not_decide_the_language_of_a_lyric() {
        let mostly_english =
            format!("{} {}", "we were young and it was summer ".repeat(12), korean(1));
        assert_eq!(language_of(Some(&mostly_english), None), None);
        // Ten times as much Hangul, and it is a Korean song with an English
        // chorus rather than the other way round.
        let mostly_korean = format!("{} {}", korean(40), "and I know ".repeat(3));
        assert_eq!(language_of(Some(&mostly_korean), None), Some("Korean"));
    }

    /// Latin lyrics stay unresolved rather than being guessed at.
    ///
    /// Telling French from English needs a statistical detector, which is its
    /// own dependency and its own decision. Returning `None` leaves the listen
    /// where it was instead of asserting a language nothing measured.
    #[test]
    fn latin_lyrics_are_left_unresolved_rather_than_guessed() {
        assert_eq!(language_of(Some("we were young and it was summer"), None), None);
        assert_eq!(language_of(Some("   "), None), None, "whitespace is not a lyric");
        assert_eq!(language_of(None, None), None);
    }

    /// The key folds case and whitespace, and **deliberately not accents**.
    ///
    /// `Database::artist_key` is the trim-and-lowercase fold, not
    /// `normalise_artist` — the codebase has one artist-identity function and
    /// this is not the place to reach for the aggressive one. The trade is
    /// asymmetric: an accent variant costs a *second lookup*, which is one
    /// request for a spelling the sanitiser exists to merge anyway, whereas
    /// over-folding would serve one artist's words under another's name.
    #[test]
    fn the_track_key_folds_case_and_space_but_never_accents() {
        assert_eq!(
            LyricsClient::track_key("Coeur de pirate", "Adieu"),
            LyricsClient::track_key("COEUR DE PIRATE", "  adieu  ")
        );
        assert_ne!(
            LyricsClient::track_key("Cœur de pirate", "Adieu"),
            LyricsClient::track_key("Coeur de pirate", "Adieu"),
            "an accent is a different key, and a second lookup is the cheap side"
        );
        assert_ne!(
            LyricsClient::track_key("Burial", "Archangel"),
            LyricsClient::track_key("Burial", "Shell of Light")
        );
        // The **literal shape**, because `GET /api/v1/lyrics/keys` hands this
        // string to the browser and `lyricKey` in `web/src/lib/api.ts` builds
        // the same one from a row in hand. Nothing links the two, so a change
        // to the separator or the fold here silently stops "Read the words"
        // appearing on rows that do have words. Same standing trap as
        // `loveKey`, and this is the half of it that can be pinned.
        assert_eq!(LyricsClient::track_key("Burial", "Archangel"), "burial|archangel");
    }

    /// `instrumental` is an answer, not an absence.
    #[test]
    fn an_instrumental_is_its_own_state() {
        let r: LrcResponse = serde_json::from_str(
            r#"{"id":1,"trackName":"Untitled","artistName":"X","duration":200,
                "instrumental":true,"plainLyrics":null,"syncedLyrics":null}"#,
        )
        .unwrap();
        assert!(r.instrumental);
        assert_eq!(language_of(r.plain_lyrics.as_deref(), r.synced_lyrics.as_deref()), None);
    }

    /// The camelCase spellings are what LRCLIB actually sends, and a wrong one
    /// is silent — the field simply stays `None` forever.
    #[test]
    fn the_response_shape_is_the_one_the_api_documents() {
        let r: LrcResponse = serde_json::from_str(
            r#"{"id":3396226,"name":"I Want to Live","trackName":"I Want to Live",
                "artistName":"Borislav Slavov","albumName":"Baldur's Gate 3",
                "duration":233,"instrumental":false,
                "plainLyrics":"a line","syncedLyrics":"[00:17.12] a line"}"#,
        )
        .unwrap();
        assert_eq!(r.id, Some(3396226));
        assert_eq!(r.track_name.as_deref(), Some("I Want to Live"));
        assert_eq!(r.artist_name.as_deref(), Some("Borislav Slavov"));
        assert_eq!(r.album_name.as_deref(), Some("Baldur's Gate 3"));
        assert_eq!(r.duration, Some(233.0));
        assert!(r.plain_lyrics.is_some() && r.synced_lyrics.is_some());
    }
}
