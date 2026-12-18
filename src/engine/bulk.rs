//! Whether a bulk import is writing right now, so the backfills can stay out
//! of its way (#177).
//!
//! SQLite has one writer. Measured by the ListenBrainz sessions bench: an
//! import into a populated instance fell from ~1,800 listens/s to ~15/s, about
//! 5 s per insert spent waiting for the write lock, much of it held by the
//! enrichment backfills writing "not found" tombstones every round. The
//! backfills can wait: they run forever, and an import is over in hours.
//!
//! Two signals, either is enough:
//!
//! * **A submitted batch large enough to be an import** (`/1/submit-listens`
//!   with [`BULK_BATCH`] listens or more). Remembered in memory for
//!   [`QUIET_SECS`], since the next batch is usually seconds away.
//! * **An import job running** (`import_jobs.state = 'running'`): the
//!   Spotify, Last.fm and ListenBrainz file imports. Read by the caller.

use std::sync::atomic::{AtomicI64, Ordering};

/// A batch this big is an import, not a player reporting what it played.
/// Players send one listen at a time; ListenBrainz's own importers send up to
/// 1,000.
pub const BULK_BATCH: usize = 50;

/// How long after the last bulk batch the backfills stay paused.
pub const QUIET_SECS: i64 = 60;

static LAST_BULK_AT: AtomicI64 = AtomicI64::new(0);

/// A bulk batch was just written.
pub fn note_batch(listens: usize) {
    if listens >= BULK_BATCH {
        LAST_BULK_AT.store(crate::db::Database::now_secs(), Ordering::Relaxed);
    }
}

/// A bulk batch landed within the last [`QUIET_SECS`].
pub fn recent() -> bool {
    recent_at(crate::db::Database::now_secs())
}

fn recent_at(now: i64) -> bool {
    let at = LAST_BULK_AT.load(Ordering::Relaxed);
    at > 0 && now - at < QUIET_SECS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_bulk_batch_pauses_and_only_for_a_while() {
        let before = LAST_BULK_AT.load(Ordering::Relaxed);
        note_batch(1);
        assert_eq!(LAST_BULK_AT.load(Ordering::Relaxed), before, "a player's one listen");
        note_batch(BULK_BATCH);
        let at = LAST_BULK_AT.load(Ordering::Relaxed);
        assert!(recent_at(at + QUIET_SECS - 1));
        assert!(!recent_at(at + QUIET_SECS), "it ends");
    }
}
