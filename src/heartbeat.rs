//! Heartbeats for the three enrichment workers: lyrics (LRCLIB), MusicBrainz
//! enrichment, and cover art (v0.139.0).
//!
//! Each one runs as a pass inside the engine's backfill round, and until now
//! the only way to learn whether one was working was to read the log. The
//! Operations page shows, per worker: when its pass last ran and how long it
//! took, how much is waiting, what the service answered in the last hour, the
//! last error, and whether the service asked us to slow down.
//!
//! In memory only, like the sink breakers: a restart starts every count again,
//! which is what "since this process started" means everywhere on that page.
//! Recorded where each service actually answers, so a lookup a person starts
//! from the UI counts the same as one the backfill makes.

use serde::Serialize;
use std::collections::VecDeque;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use utoipa::ToSchema;

/// The three workers, in the order the page shows them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Worker {
    Lyrics,
    MusicBrainz,
    Artwork,
}

impl Worker {
    pub const ALL: [Worker; 3] = [Worker::Lyrics, Worker::MusicBrainz, Worker::Artwork];

    fn index(self) -> usize {
        self as usize
    }

    pub fn key(self) -> &'static str {
        match self {
            Worker::Lyrics => "lyrics",
            Worker::MusicBrainz => "musicbrainz",
            Worker::Artwork => "artwork",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Worker::Lyrics => "Lyrics",
            Worker::MusicBrainz => "MusicBrainz enrichment",
            Worker::Artwork => "Cover art",
        }
    }
}

/// An hour, the window the hit and miss counts cover.
const WINDOW_SECS: i64 = 3_600;
/// A service that said "slow down" without saying for how long is shown as
/// rate-limited for this long afterwards.
const RATE_LIMIT_SHOWN_SECS: i64 = 60;
/// Caps the event ring so a runaway caller cannot grow it without bound. At
/// one lookup a second (MusicBrainz's own limit) an hour is 3,600.
const MAX_EVENTS: usize = 20_000;
/// How long a queue count is believed before it is counted again. These are
/// `COUNT(*)`s over the listens table, and the page polls every five seconds.
pub const QUEUE_TTL: Duration = Duration::from_secs(300);

#[derive(Default)]
struct Beat {
    last_tick: Option<i64>,
    last_tick_ms: u64,
    ticks: u64,
    /// (when, hit) for every answer in the last hour.
    events: VecDeque<(i64, bool)>,
    last_error: Option<(i64, String)>,
    rate_limited_at: Option<i64>,
    rate_limited_until: Option<i64>,
    rate_limit_note: Option<String>,
}

// The bookkeeping lives on `Beat`, taking `now`, so a test can drive its own
// beats: the registry is process-wide, and lyrics, enrichment and Deezer tests
// record into it from other threads (v0.139.0 failed on arm64 that way).
impl Beat {
    fn prune(&mut self, now: i64) {
        while self.events.front().is_some_and(|(t, _)| now - *t > WINDOW_SECS) {
            self.events.pop_front();
        }
    }

    fn tick(&mut self, now: i64, took: Duration) {
        self.last_tick = Some(now);
        self.last_tick_ms = took.as_millis() as u64;
        self.ticks += 1;
    }

    fn event(&mut self, now: i64, hit: bool) {
        self.prune(now);
        if self.events.len() >= MAX_EVENTS {
            self.events.pop_front();
        }
        self.events.push_back((now, hit));
    }

    fn error(&mut self, now: i64, msg: &str) {
        self.last_error = Some((now, msg.chars().take(500).collect()));
    }

    fn rate_limited(&mut self, now: i64, note: String, wait: Option<u64>) {
        self.rate_limited_at = Some(now);
        self.rate_limited_until = Some(now + wait.map_or(RATE_LIMIT_SHOWN_SECS, |s| s as i64));
        self.rate_limit_note = Some(note);
    }

    fn heartbeat(
        &mut self,
        w: Worker,
        now: i64,
        queue: Option<i64>,
        queue_settled: Option<i64>,
        queue_counted_at: Option<i64>,
    ) -> Heartbeat {
        self.prune(now);
        let hits = self.events.iter().filter(|(_, h)| *h).count() as u32;
        Heartbeat {
            worker: w.key(),
            label: w.label(),
            last_tick: self.last_tick,
            last_tick_ms: self.last_tick_ms,
            ticks: self.ticks,
            queue,
            queue_settled,
            queue_counted_at,
            hits_hour: hits,
            misses_hour: self.events.len() as u32 - hits,
            last_error: self.last_error.as_ref().map(|(_, m)| m.clone()),
            last_error_at: self.last_error.as_ref().map(|(at, _)| *at),
            rate_limited: self.rate_limited_until.is_some_and(|u| u > now),
            rate_limited_at: self.rate_limited_at,
            rate_limited_until: self.rate_limited_until,
            rate_limit_note: self.rate_limit_note.clone(),
            off: None,
        }
    }
}

/// When the queues were counted, the three counts, and the lyrics tracks
/// asked and answered without a language.
type Counted = (Instant, [Option<i64>; 3], Option<i64>);

struct Registry {
    beats: Mutex<[Beat; 3]>,
    /// The three queue counts, then the lyrics tracks asked and answered
    /// without a language (#150).
    queues: Mutex<Option<Counted>>,
    counting: tokio::sync::Mutex<()>,
}

fn registry() -> &'static Registry {
    static R: OnceLock<Registry> = OnceLock::new();
    R.get_or_init(|| Registry {
        beats: Mutex::new(Default::default()),
        queues: Mutex::new(None),
        counting: tokio::sync::Mutex::new(()),
    })
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

fn with<R>(w: Worker, f: impl FnOnce(&mut Beat, i64) -> R) -> R {
    let mut beats = registry().beats.lock().unwrap_or_else(|p| p.into_inner());
    f(&mut beats[w.index()], now())
}

/// The worker's pass ran, and took this long.
pub fn tick(w: Worker, took: Duration) {
    with(w, |b, now| b.tick(now, took));
}

fn event(w: Worker, hit: bool) {
    with(w, |b, now| b.event(now, hit));
}

/// The service had what was asked for.
pub fn hit(w: Worker) {
    event(w, true);
}

/// The service answered, and had nothing (or nothing sure enough to use).
pub fn miss(w: Worker) {
    event(w, false);
}

/// The service could not be asked, or did not answer. Kept once, verbatim.
pub fn error(w: Worker, msg: impl Into<String>) {
    let msg: String = msg.into();
    with(w, |b, now| b.error(now, &msg));
}

/// The service asked us to slow down: `wait` when it said for how long.
pub fn rate_limited(w: Worker, note: impl Into<String>, wait: Option<u64>) {
    let note = note.into();
    with(w, |b, now| b.rate_limited(now, note, wait));
}

/// One worker, as the Operations page shows it. Times are Unix seconds.
#[derive(Serialize, ToSchema, Debug)]
pub struct Heartbeat {
    /// `lyrics`, `musicbrainz` or `artwork`.
    pub worker: &'static str,
    pub label: &'static str,
    /// When its pass last ran. Null until the first one this process.
    pub last_tick: Option<i64>,
    pub last_tick_ms: u64,
    /// Passes since the process started.
    pub ticks: u64,
    /// What is waiting, as last counted (at most five minutes old). Lyrics:
    /// tracks LRCLIB has not been asked about yet (#150; until v0.140.0 every
    /// track without a language, which a Latin-script library never empties).
    /// MusicBrainz: listens without a recording ID. Cover art: listens whose
    /// artwork was never looked up.
    pub queue: Option<i64>,
    /// Lyrics only: tracks already looked up whose answer decides no language
    /// (Latin-script words, or a miss still believed). Done, not waiting.
    pub queue_settled: Option<i64>,
    pub queue_counted_at: Option<i64>,
    /// Answers in the last hour that had what was asked for…
    pub hits_hour: u32,
    /// …and answers that had nothing.
    pub misses_hour: u32,
    pub last_error: Option<String>,
    pub last_error_at: Option<i64>,
    /// The service asked us to slow down and the wait is not over.
    pub rate_limited: bool,
    pub rate_limited_at: Option<i64>,
    pub rate_limited_until: Option<i64>,
    pub rate_limit_note: Option<String>,
    /// Why the worker is not running, when it is switched off.
    pub off: Option<String>,
}

/// Every worker, with the last queue counts. Never waits on the database.
pub fn snapshot() -> Vec<Heartbeat> {
    let t = now();
    let queues = *registry().queues.lock().unwrap_or_else(|p| p.into_inner());
    let counted_at = queues.map(|(at, _, _)| t - at.elapsed().as_secs() as i64);
    let mut beats = registry().beats.lock().unwrap_or_else(|p| p.into_inner());
    Worker::ALL
        .iter()
        .map(|&w| {
            let settled = queues.and_then(|(_, _, s)| s).filter(|_| w == Worker::Lyrics);
            beats[w.index()].heartbeat(
                w,
                t,
                queues.and_then(|(_, q, _)| q[w.index()]),
                settled,
                counted_at,
            )
        })
        .collect()
}

/// The queue counts are older than [`QUEUE_TTL`], or were never taken.
pub fn queues_stale() -> bool {
    registry()
        .queues
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .is_none_or(|(at, _, _)| at.elapsed() >= QUEUE_TTL)
}

/// Count the queues again, unless a count is already running. Called off the
/// request path, so the page never waits on a `COUNT(*)`.
///
/// The lyrics queue is split the way the pass reads it (#150): the queue's
/// keys from the listening database, the answered ones from the lyrics cache,
/// folded in Rust. Without a lyrics cache there is nothing to split, and the
/// count is the plain language queue.
pub async fn recount(
    db: &crate::db::Database,
    lyrics_client: Option<&crate::lyrics::LyricsClient>,
) {
    let Ok(_guard) = registry().counting.try_lock() else { return };
    if !queues_stale() {
        return;
    }
    let (lyrics, settled) = match lyrics_client {
        Some(client) => match (db.language_queue().await, client.answered().await) {
            (Ok(queue), Some(answered)) => {
                let (waiting, settled) = crate::lyrics::LyricsClient::split_queue(queue, &answered);
                (Some(waiting.len() as i64), Some(settled))
            }
            (Err(e), _) => {
                tracing::warn!("heartbeat: could not count the lyrics queue: {e}");
                (None, None)
            }
            // The cache could not be read: "unknown", never "nothing answered".
            (Ok(_), None) => (None, None),
        },
        None => (
            crate::logging::OrWarn::or_warn(
                db.count_tracks_wanting_language().await,
                "heartbeat: could not count the lyrics queue",
            ),
            None,
        ),
    };
    let (mb, art) = match db.enrichment_queues().await {
        Ok((m, a)) => (Some(m), Some(a)),
        Err(e) => {
            tracing::warn!("heartbeat: could not count the enrichment queues: {e}");
            (None, None)
        }
    };
    *registry().queues.lock().unwrap_or_else(|p| p.into_inner()) =
        Some((Instant::now(), [lyrics, mb, art], settled));
}

#[cfg(test)]
mod tests {
    use super::*;

    // Never the process-wide registry: lyrics, enrichment and Deezer tests
    // record into it from other threads, so its counts are not this test's.
    // The v0.139.0 arm64 run read a lyrics test's hit as `hits_hour = 1`.
    #[test]
    fn the_hour_counts_answers_and_a_wait_is_shown_until_it_ends() {
        let now = 1_800_000_000;
        let mut art = Beat::default();
        art.tick(now, Duration::from_millis(1234));
        art.event(now, true);
        art.event(now, true);
        art.event(now, false);
        art.error(now, "Deezer returned 500");
        art.rate_limited(now, "Deezer quota".into(), Some(30));
        let h = art.heartbeat(Worker::Artwork, now, Some(7), None, Some(now));
        assert_eq!((h.worker, h.last_tick_ms, h.ticks), ("artwork", 1234, 1));
        assert_eq!((h.hits_hour, h.misses_hour), (2, 1));
        assert_eq!(h.last_error.as_deref(), Some("Deezer returned 500"));
        assert_eq!(h.queue, Some(7));
        assert!(h.rate_limited);
        assert_eq!(h.rate_limited_until.unwrap() - h.rate_limited_at.unwrap(), 30);

        // The wait ends when it said it would.
        assert!(!art.heartbeat(Worker::Artwork, now + 30, None, None, None).rate_limited);
        // A slow-down with no wait named is shown for the default stretch.
        let mut lyr = Beat::default();
        lyr.rate_limited(now, "LRCLIB 429".into(), None);
        assert!(
            lyr.heartbeat(Worker::Lyrics, now + RATE_LIMIT_SHOWN_SECS - 1, None, None, None)
                .rate_limited
        );
        assert!(
            !lyr.heartbeat(Worker::Lyrics, now + RATE_LIMIT_SHOWN_SECS, None, None, None)
                .rate_limited
        );

        // An hour-old answer leaves the window; one exactly an hour old stays.
        let mut mb = Beat::default();
        mb.event(now - WINDOW_SECS - 1, true);
        mb.event(now - WINDOW_SECS, false);
        let h = mb.heartbeat(Worker::MusicBrainz, now, None, None, None);
        assert_eq!((h.hits_hour, h.misses_hour), (0, 1));
    }

    // The public functions reach the right worker's beat. Only `ticks`, which
    // nothing but the engine's backfill round writes, so no other test races it.
    #[test]
    fn the_registry_records_per_worker() {
        let before = snapshot().into_iter().find(|h| h.worker == "artwork").unwrap().ticks;
        tick(Worker::Artwork, Duration::from_millis(5));
        let after = snapshot().into_iter().find(|h| h.worker == "artwork").unwrap().ticks;
        assert!(after > before);
    }
}
