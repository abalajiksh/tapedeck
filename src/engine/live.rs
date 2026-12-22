//! The live half of every polled source: what is playing right now.
//!
//! Each source answers in its own shape — Plex sessions, Jellyfin and Emby
//! sessions, Subsonic's `getNowPlaying`, Roon zones — and turns that answer
//! into a [`LiveReading`]. Everything after that is here, once:
//!
//! * **When it was measured.** A reading is stamped with the moment its
//!   request went out ([`LiveReading::measured_at_ms`]), not the moment it is
//!   written to the deck. The two used to be the same number by accident, and
//!   anything slow in between (a history walk, a database read, another
//!   source) aged the reading without the deck knowing.
//! * **Ordering.** [`apply`] hands each entry to the now-playing registry,
//!   whose `DeckClock` drops progress a newer reading has overtaken and
//!   applies start, pause, resume and stop in the order they happened.
//! * **No waiting behind other servers.** [`each_as_it_lands`] runs every due
//!   source's read at once and applies each one the moment it answers, so a
//!   stop on one server is not held behind another server's slow response.
//!
//! What gets scrobbled is not decided here. That stays with each source's own
//! state machine and the engine's banking code.

use std::future::Future;

use futures_util::stream::{FuturesUnordered, StreamExt};

use crate::models::{AudioQuality, Play};
use crate::server::now_playing::{Applied, NowPlaying, NowPlayingRegistry, Progress};

/// One track a source says is on, as of its reading.
#[derive(Debug, Clone)]
pub struct LiveEntry {
    pub play: Play,
    pub quality: Option<AudioQuality>,
    pub progress: Progress,
    /// Paused, buffering or loading: anything the player says is not playing.
    pub paused: bool,
    /// The chain its eventual listen will get, resolved read-only.
    pub chain_id: Option<i64>,
}

/// What one poll of one source found.
#[derive(Debug, Clone)]
pub struct LiveReading {
    pub user_id: i64,
    /// The deck's source label (`Plex`, `Jellyfin`, `Emby`, `Navidrome`,
    /// `Roon`), which is also the key a stop clears by.
    pub label: &'static str,
    /// `user_sources.id`. Two servers of one kind share a label, and one of
    /// them falling silent says nothing about the other.
    pub source_ref: i64,
    /// Unix milliseconds when the request went out: the earliest moment the
    /// answer can describe.
    pub measured_at_ms: i64,
    /// Empty is an answer — nothing is playing, which is a stop. A read that
    /// *failed* is no reading at all and never reaches [`apply`]: a failed
    /// read must not be reported as an absence.
    pub entries: Vec<LiveEntry>,
}

/// Put a reading on the deck. Returns the plays whose track changed, which are
/// the only ones the user's sinks are told about.
pub fn apply(registry: &NowPlayingRegistry, reading: LiveReading) -> Vec<Play> {
    let LiveReading { user_id, label, source_ref, measured_at_ms, entries } = reading;
    if entries.is_empty() {
        // Authoritative "stopped" for this source only, so an ingest client
        // reporting for the same user survives it.
        registry.stop_source(user_id, label, source_ref, measured_at_ms);
        return Vec::new();
    }
    let mut changed = Vec::new();
    let shown = registry.get(user_id).map(|(np, _)| np);
    for entry in settle(entries, shown.as_ref()) {
        let mut np =
            NowPlaying::from_play(&entry.play, label, entry.quality.as_ref(), entry.progress);
        np.paused = entry.paused;
        np.polled = true;
        np.source_ref = Some(source_ref);
        np.chain_id = entry.chain_id;
        np.updated_at_ms = measured_at_ms;
        np.updated_at = measured_at_ms / 1000;
        if registry.apply(user_id, np) == Applied::NewTrack {
            changed.push(entry.play);
        }
    }
    changed
}

/// Settle one reading as a whole: which of its entries the deck should hear.
///
/// **The deck has one slot per user, and a reading can carry several sessions**
/// (#170: Sonora playing on one machine, Plexamp paused on another, both on the
/// same Plex account). Handed over one by one, the paused one reached the
/// registry's polled-pause rule, which clears the deck when its track has
/// changed, and so wiped the session that was playing. What won depended on
/// the order Plex listed them in.
///
/// So: **playing beats paused**, whatever the order. Among several playing,
/// the one already on the deck stays (no flapping between two players), else
/// the newest-started. Only when every entry is paused does a paused one go
/// through, and then the deck's own track if it is among them, so the pause
/// rule fires only for the session the deck was showing.
fn settle(entries: Vec<LiveEntry>, shown: Option<&NowPlaying>) -> Vec<LiveEntry> {
    if entries.len() < 2 {
        return entries;
    }
    let on_deck = |e: &LiveEntry| {
        shown.is_some_and(|np| {
            np.title == e.play.title && np.artist == e.play.artist && np.album == e.play.album
        })
    };
    let (playing, paused): (Vec<_>, Vec<_>) = entries.into_iter().partition(|e| !e.paused);
    let pool = if playing.is_empty() { paused } else { playing };
    let pick = match pool.iter().position(on_deck) {
        Some(i) => i,
        // Newest-started; ties keep the reading's own order.
        None => pool
            .iter()
            .enumerate()
            .max_by_key(|(i, e)| (e.play.timestamp, std::cmp::Reverse(*i)))
            .map(|(i, _)| i)
            .unwrap_or(0),
    };
    pool.into_iter().nth(pick).into_iter().collect()
}

/// Run every read at once and hand each result to `on_ready` the moment it
/// lands, in the order they finish rather than the order they started.
///
/// `on_ready` is synchronous on purpose: anything it awaited would stop the
/// remaining reads being driven, which is the head-of-line wait this exists to
/// remove. Slow follow-up work (MusicBrainz, sinks) belongs after.
pub async fn each_as_it_lands<F, T>(reads: Vec<F>, mut on_ready: impl FnMut(T))
where
    F: Future<Output = T>,
{
    let mut pending: FuturesUnordered<F> = reads.into_iter().collect();
    while let Some(done) = pending.next().await {
        on_ready(done);
    }
}

/// Unix milliseconds now.
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const USER: i64 = 7;

    fn play(title: &str) -> Play {
        let mut p =
            Play::new(title.into(), "Artist".into(), 0, format!("np-{title}"), "plex".into());
        p.album = Some("Album".into());
        p.duration = Some(3600);
        p
    }

    fn entry(title: &str, at_ms: u64, paused: bool) -> LiveEntry {
        LiveEntry {
            play: play(title),
            quality: None,
            progress: Progress::Reported { ms: at_ms },
            paused,
            chain_id: None,
        }
    }

    fn reading(measured_at_ms: i64, entries: Vec<LiveEntry>) -> LiveReading {
        LiveReading { user_id: USER, label: "Plex", source_ref: 1, measured_at_ms, entries }
    }

    /// A base far enough in the past that `is_live` keeps the entry: the deck
    /// expires a track that has run off its end.
    fn base() -> i64 {
        now_ms() - 60_000
    }

    fn deck(r: &NowPlayingRegistry) -> Option<NowPlaying> {
        r.get(USER).map(|(np, _)| np)
    }

    fn started(title: &str, at_ms: u64, paused: bool, started: u64) -> LiveEntry {
        let mut e = entry(title, at_ms, paused);
        e.play.timestamp = started;
        e
    }

    // #170: one Plex account, Sonora playing A, Plexamp paused on B.
    #[test]
    fn a_paused_second_session_never_clears_the_one_that_is_playing() {
        for order in [false, true] {
            let r = NowPlayingRegistry::default();
            let t = base();
            let mut forwarded = 0;
            for tick in 0..4 {
                let (a, b) = (entry("A", 10_000 + tick * 5_000, false), entry("B", 3_000, true));
                let entries = if order { vec![b, a] } else { vec![a, b] };
                forwarded += apply(&r, reading(t + tick as i64 * 5_000, entries)).len();
                let np = deck(&r).expect("the playing session is on the deck");
                assert_eq!(np.title, "A", "order {order}, tick {tick}");
                assert!(!np.paused);
            }
            assert_eq!(forwarded, 1, "A's start is forwarded once, not every tick");
        }
    }

    /// Two renderers are two sources with one label. The quiet one used to
    /// wipe the one that was playing at every poll.
    #[test]
    fn a_second_source_of_the_same_kind_leaves_the_first_alone() {
        let r = NowPlayingRegistry::default();
        let t = base();
        let other = |at, entries| LiveReading { source_ref: 2, ..reading(at, entries) };
        apply(&r, reading(t, vec![entry("A", 1_000, false)]));
        apply(&r, other(t + 10, vec![]));
        assert_eq!(deck(&r).unwrap().title, "A", "nothing on the other one");
        apply(&r, other(t + 20, vec![entry("B", 1_000, true)]));
        assert_eq!(deck(&r).unwrap().title, "A", "something paused on the other one");
        apply(&r, reading(t + 30, vec![]));
        assert!(deck(&r).is_none(), "its own stop still counts");
    }

    #[test]
    fn of_two_playing_sessions_the_one_on_the_deck_stays() {
        let r = NowPlayingRegistry::default();
        let t = base();
        apply(&r, reading(t, vec![started("A", 10_000, false, 100)]));
        // B started later, but A is already showing: no flapping.
        apply(
            &r,
            reading(
                t + 5_000,
                vec![started("B", 1_000, false, 200), started("A", 15_000, false, 100)],
            ),
        );
        assert_eq!(deck(&r).unwrap().title, "A");
    }

    #[test]
    fn with_nothing_on_the_deck_the_newest_started_wins() {
        let r = NowPlayingRegistry::default();
        let t = base();
        apply(
            &r,
            reading(t, vec![started("A", 10_000, false, 100), started("B", 1_000, false, 200)]),
        );
        assert_eq!(deck(&r).unwrap().title, "B");
    }

    #[test]
    fn when_every_session_is_paused_the_decks_own_track_is_the_one_paused() {
        let r = NowPlayingRegistry::default();
        let t = base();
        apply(&r, reading(t, vec![entry("A", 10_000, false)]));
        // A pauses; B was already paused elsewhere and is listed first.
        apply(&r, reading(t + 5_000, vec![entry("B", 3_000, true), entry("A", 15_000, true)]));
        let np = deck(&r).expect("A is held, paused");
        assert_eq!(np.title, "A");
        assert!(np.paused);
    }

    #[test]
    fn a_slow_response_that_lands_after_a_newer_one_leaves_the_newer_state() {
        let r = NowPlayingRegistry::default();
        let t = base();
        apply(&r, reading(t, vec![entry("A", 10_000, false)]));
        // The newer reading (asked at t+10 s) lands first …
        apply(&r, reading(t + 10_000, vec![entry("A", 20_000, false)]));
        // … and the slow one asked at t+5 s lands after it.
        apply(&r, reading(t + 5_000, vec![entry("A", 15_000, false)]));
        let np = deck(&r).expect("still playing");
        assert_eq!(np.reported_ms, Some(20_000), "the newer reading stands");
        assert_eq!(np.updated_at_ms, t + 10_000);
    }

    #[test]
    fn a_stop_behind_stale_progress_is_applied_and_the_progress_never_lands() {
        let r = NowPlayingRegistry::default();
        let t = base();
        apply(&r, reading(t, vec![entry("A", 10_000, false)]));
        // The stop was asked after the progress below, but answered first.
        apply(&r, reading(t + 6_000, vec![]));
        assert!(deck(&r).is_none(), "the stop is applied at once");
        let forwarded = apply(&r, reading(t + 3_000, vec![entry("A", 13_000, false)]));
        assert!(deck(&r).is_none(), "stale progress does not bring the track back");
        assert!(forwarded.is_empty(), "and nothing is forwarded for it");
    }

    #[test]
    fn a_pause_in_a_backlog_of_progress_is_applied() {
        let r = NowPlayingRegistry::default();
        let t = base();
        apply(&r, reading(t, vec![entry("A", 10_000, false)]));
        apply(&r, reading(t + 5_000, vec![entry("A", 15_000, true)]));
        // A backlog of playing reports from before the pause lands after it.
        for k in 1..5 {
            apply(&r, reading(t + k * 1_000, vec![entry("A", 10_000 + k as u64 * 1_000, false)]));
        }
        let np = deck(&r).expect("paused, not gone");
        assert!(np.paused, "the pause is what the deck shows");
        assert_eq!(np.progress_ms, 15_000, "held where the player stopped");
    }

    #[test]
    fn a_pause_holds_the_clock_where_the_player_stopped() {
        // Before #60 a polled pause never reached the deck: the clock ran on
        // through it, and Plex left a paused session out entirely.
        let r = NowPlayingRegistry::default();
        let t = base();
        apply(&r, reading(t, vec![entry("A", 10_000, false)]));
        apply(&r, reading(t + 5_000, vec![entry("A", 14_000, true)]));
        let (np, position) = r.get(USER).expect("on the deck");
        assert!(np.paused);
        assert_eq!(position, 14, "seconds in, and not counting on");
    }

    #[test]
    fn a_resume_is_a_state_change_and_restarts_from_the_report() {
        let r = NowPlayingRegistry::default();
        let t = base();
        apply(&r, reading(t, vec![entry("A", 4_000, false)]));
        apply(&r, reading(t + 6_000, vec![entry("A", 10_000, true)]));
        let mut resumed =
            NowPlaying::from_play(&play("A"), "Plex", None, Progress::Reported { ms: 10_000 });
        resumed.polled = true;
        resumed.updated_at_ms = t + 30_000;
        assert_eq!(r.apply(USER, resumed), Applied::StateChange);
        let np = deck(&r).unwrap();
        assert!(!np.paused);
        assert_eq!(np.progress_ms, 10_000, "resumed from where it was held");
    }

    #[test]
    fn a_polled_pause_never_puts_a_track_on_the_deck() {
        // After a restart, or once a long pause has run out, a paused session
        // is an idle one: nothing to show, and nothing to tell the sinks.
        let r = NowPlayingRegistry::default();
        let forwarded = apply(&r, reading(base(), vec![entry("A", 4_000, true)]));
        assert!(deck(&r).is_none());
        assert!(forwarded.is_empty());
    }

    #[test]
    fn a_long_pause_runs_out_and_does_not_come_back_while_paused() {
        let r = NowPlayingRegistry::default();
        // Paused for eleven minutes, still reported every poll.
        let t = now_ms() - 700_000;
        apply(&r, reading(t, vec![entry("A", 4_000, false)]));
        apply(&r, reading(t + 5_000, vec![entry("A", 9_000, true)]));
        for k in 2..10 {
            apply(&r, reading(t + k * 60_000, vec![entry("A", 9_000, true)]));
        }
        assert_eq!(
            deck(&r).map(|np| np.updated_at_ms),
            None,
            "held from the moment it paused, so it has run out"
        );
        assert!(apply(&r, reading(now_ms(), vec![entry("A", 9_000, true)])).is_empty());
        assert!(deck(&r).is_none(), "and a repeated pause does not restart it");
        let forwarded = apply(&r, reading(now_ms() + 1, vec![entry("A", 9_500, false)]));
        assert_eq!(forwarded.len(), 1, "playing again is a start");
    }

    #[test]
    fn a_short_pause_keeps_the_track_on_the_deck() {
        let r = NowPlayingRegistry::default();
        let t = base();
        apply(&r, reading(t, vec![entry("A", 4_000, false)]));
        apply(&r, reading(t + 5_000, vec![entry("A", 9_000, true)]));
        apply(&r, reading(t + 30_000, vec![entry("A", 9_000, true)]));
        let np = deck(&r).expect("held");
        assert!(np.paused);
        assert_eq!(np.updated_at_ms, t + 5_000, "counted from when it paused");
    }

    #[test]
    fn state_changes_land_in_the_order_they_happened() {
        let r = NowPlayingRegistry::default();
        let t = base();
        apply(&r, reading(t, vec![entry("A", 1_000, false)]));
        apply(&r, reading(t + 8_000, vec![entry("B", 1_000, false)]));
        // An older change (A paused, asked before B started) lands late.
        apply(&r, reading(t + 4_000, vec![entry("A", 5_000, true)]));
        assert_eq!(deck(&r).unwrap().title, "B", "the later change stands");
    }

    #[test]
    fn only_a_new_track_is_forwarded() {
        let r = NowPlayingRegistry::default();
        let t = base();
        assert_eq!(apply(&r, reading(t, vec![entry("A", 0, false)])).len(), 1);
        assert!(apply(&r, reading(t + 5_000, vec![entry("A", 5_000, false)])).is_empty());
        assert!(apply(&r, reading(t + 6_000, vec![entry("A", 6_000, true)])).is_empty());
        assert_eq!(apply(&r, reading(t + 9_000, vec![entry("B", 0, false)])).len(), 1);
    }

    #[test]
    fn a_stop_from_one_source_leaves_another_sources_track() {
        let r = NowPlayingRegistry::default();
        let t = base();
        let mut np =
            NowPlaying::from_play(&play("Pushed"), "ingest", None, Progress::Exact { ms: 1_000 });
        np.updated_at_ms = t;
        r.set(USER, np);
        apply(&r, reading(t + 5_000, vec![]));
        assert_eq!(deck(&r).unwrap().title, "Pushed");
    }

    #[test]
    fn older_progress_from_another_writer_does_not_overwrite_a_newer_report() {
        // A phone pushing over ingest and the server it streams from both
        // report the same play: the fresher measurement holds the deck.
        let r = NowPlayingRegistry::default();
        let t = base();
        apply(&r, reading(t, vec![entry("A", 10_000, false)]));
        let mut pushed =
            NowPlaying::from_play(&play("A"), "ingest", None, Progress::Exact { ms: 15_000 });
        pushed.updated_at_ms = t + 5_000;
        r.set(USER, pushed);
        apply(&r, reading(t + 4_000, vec![entry("A", 12_000, false)]));
        let np = deck(&r).unwrap();
        assert_eq!(np.source, "ingest");
        assert_eq!(np.reported_ms, Some(15_000));
    }

    #[tokio::test]
    async fn a_fast_stop_is_not_held_behind_a_slow_server() {
        // Two servers polled in one tick. The slow one cannot answer until the
        // stop from the fast one has reached the deck: read one after the
        // other, the way the engine used to, this never finishes.
        let r = NowPlayingRegistry::default();
        let t = base();
        apply(&r, reading(t, vec![entry("A", 10_000, false)]));
        let (release, held) = tokio::sync::oneshot::channel::<()>();
        type Read = std::pin::Pin<Box<dyn Future<Output = LiveReading>>>;
        let slow: Read = Box::pin(async move {
            let _ = held.await;
            LiveReading {
                user_id: USER + 1,
                label: "Navidrome",
                source_ref: 1,
                measured_at_ms: t + 1_000,
                entries: vec![entry("Other", 0, false)],
            }
        });
        let fast: Read = Box::pin(async move { reading(t + 1_000, vec![]) });
        let mut release = Some(release);
        let mut order = Vec::new();
        let all = each_as_it_lands(vec![slow, fast], |reading| {
            order.push(reading.label);
            let stop = reading.label == "Plex";
            apply(&r, reading);
            if stop {
                assert!(r.get(USER).is_none(), "stopped on the deck");
                release.take().map(|tx| tx.send(()));
            }
        });
        tokio::time::timeout(Duration::from_secs(5), all)
            .await
            .expect("the stop waited behind the slow server");
        assert_eq!(order, ["Plex", "Navidrome"]);
    }
}
