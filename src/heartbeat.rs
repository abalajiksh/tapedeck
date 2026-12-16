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

impl Beat {
    fn prune(&mut self, now: i64) {
        while self.events.front().is_some_and(|(t, _)| now - *t > WINDOW_SECS) {
            self.events.pop_front();
        }
    }
}

struct Registry {
    beats: Mutex<[Beat; 3]>,
    queues: Mutex<Option<(Instant, [Option<i64>; 3])>>,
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
    with(w, |b, now| {
        b.last_tick = Some(now);
        b.last_tick_ms = took.as_millis() as u64;
        b.ticks += 1;
    });
}

fn event(w: Worker, hit: bool) {
    with(w, |b, now| {
        b.prune(now);
        if b.events.len() >= MAX_EVENTS {
            b.events.pop_front();
        }
        b.events.push_back((now, hit));
    });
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
    with(w, |b, now| b.last_error = Some((now, msg.chars().take(500).collect())));
}

/// The service asked us to slow down: `wait` when it said for how long.
pub fn rate_limited(w: Worker, note: impl Into<String>, wait: Option<u64>) {
    let note = note.into();
    with(w, |b, now| {
        b.rate_limited_at = Some(now);
        b.rate_limited_until = Some(now + wait.map_or(RATE_LIMIT_SHOWN_SECS, |s| s as i64));
        b.rate_limit_note = Some(note);
    });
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
    /// tracks whose language is unresolved. MusicBrainz: listens without a
    /// recording ID. Cover art: listens whose artwork was never looked up.
    pub queue: Option<i64>,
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
    let counted_at = queues.map(|(at, _)| t - at.elapsed().as_secs() as i64);
    let mut beats = registry().beats.lock().unwrap_or_else(|p| p.into_inner());
    Worker::ALL
        .iter()
        .map(|&w| {
            let b = &mut beats[w.index()];
            b.prune(t);
            let hits = b.events.iter().filter(|(_, h)| *h).count() as u32;
            Heartbeat {
                worker: w.key(),
                label: w.label(),
                last_tick: b.last_tick,
                last_tick_ms: b.last_tick_ms,
                ticks: b.ticks,
                queue: queues.and_then(|(_, q)| q[w.index()]),
                queue_counted_at: counted_at,
                hits_hour: hits,
                misses_hour: b.events.len() as u32 - hits,
                last_error: b.last_error.as_ref().map(|(_, m)| m.clone()),
                last_error_at: b.last_error.as_ref().map(|(at, _)| *at),
                rate_limited: b.rate_limited_until.is_some_and(|u| u > t),
                rate_limited_at: b.rate_limited_at,
                rate_limited_until: b.rate_limited_until,
                rate_limit_note: b.rate_limit_note.clone(),
                off: None,
            }
        })
        .collect()
}

/// The queue counts are older than [`QUEUE_TTL`], or were never taken.
pub fn queues_stale() -> bool {
    registry()
        .queues
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .is_none_or(|(at, _)| at.elapsed() >= QUEUE_TTL)
}

/// Count the queues again, unless a count is already running. Called off the
/// request path, so the page never waits on a `COUNT(*)`.
pub async fn recount(db: &crate::db::Database) {
    let Ok(_guard) = registry().counting.try_lock() else { return };
    if !queues_stale() {
        return;
    }
    let lyrics = crate::logging::OrWarn::or_warn(
        db.count_tracks_wanting_language().await,
        "heartbeat: could not count the lyrics queue",
    );
    let (mb, art) = match db.enrichment_queues().await {
        Ok((m, a)) => (Some(m), Some(a)),
        Err(e) => {
            tracing::warn!("heartbeat: could not count the enrichment queues: {e}");
            (None, None)
        }
    };
    *registry().queues.lock().unwrap_or_else(|p| p.into_inner()) =
        Some((Instant::now(), [lyrics, mb, art]));
}

#[cfg(test)]
mod tests {
    use super::*;

    // One test touches the registry, because it is process-wide.
    #[test]
    fn the_hour_counts_answers_and_a_wait_is_shown_until_it_ends() {
        tick(Worker::Artwork, Duration::from_millis(1234));
        hit(Worker::Artwork);
        hit(Worker::Artwork);
        miss(Worker::Artwork);
        error(Worker::Artwork, "Deezer returned 500");
        rate_limited(Worker::Artwork, "Deezer quota", Some(30));
        let s = snapshot();
        let art = s.iter().find(|h| h.worker == "artwork").unwrap();
        assert_eq!(art.last_tick_ms, 1234);
        assert!(art.ticks >= 1);
        assert!(art.hits_hour >= 2 && art.misses_hour >= 1);
        assert_eq!(art.last_error.as_deref(), Some("Deezer returned 500"));
        assert!(art.rate_limited);
        assert_eq!(art.rate_limited_until.unwrap() - art.rate_limited_at.unwrap(), 30);
        let lyr = s.iter().find(|h| h.worker == "lyrics").unwrap();
        assert!(!lyr.rate_limited);

        // An hour-old answer leaves the window.
        with(Worker::Lyrics, |b, now| b.events.push_back((now - WINDOW_SECS - 1, true)));
        let lyr = snapshot().into_iter().find(|h| h.worker == "lyrics").unwrap();
        assert_eq!(lyr.hits_hour, 0);
    }
}
