use crate::logging::OrWarn;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::time::sleep;
use tracing::{debug, error, info, warn};

use crate::db::Database;
use crate::models::{ListenDisposition, Play, PlaybackReport};
use crate::musicbrainz::MusicBrainzClient;
use crate::server::now_playing::{NowPlayingRegistry, Progress};
use crate::sinks;
use crate::sources::mediabrowser::MediaBrowserSessions;
use crate::sources::plex::SessionResult;
use crate::sources::roon::RoonZones;
use crate::sources::zones::{Board, ZoneTrack, ZonesPoll};
use crate::sources::{lyrion, mpd, music_assistant, upnp, StreamerSource};
use crate::sources::{
    MediaBrowserSource, MusicSource, NavidromeSource, PlexFilters, PlexSource, RoonSource,
};

use super::enrichment::enrich_play;
use super::live::{self, LiveEntry, LiveReading};

/// How long a displaced ingest track waits before it is written off as a skip.
///
/// This is the whole mechanism for the submitting path: a client may announce
/// the next track before sending the scrobble for the last one, so the verdict
/// has to stay revocable long enough for that scrobble to land and cancel it.
/// Generous on purpose — a skip written in error sits on a permanent record,
/// while a skip written a minute late costs nothing at all.
const SKIP_GRACE_SECS: i64 = 90;

/// Longest a single MusicBrainz lookup may hold the flush.
///
/// Deliberately well under the flush budget: this is the one call in the loop
/// that can be slow without anything being wrong (the client is rate limited to
/// one request a second and its own timeout is thirty), and it is the one whose
/// result is optional. A listen forwards fine with no MBID and the backfill
/// fills it in later, off the tick entirely.
const ENRICH_BUDGET: Duration = Duration::from_secs(4);

/// Write a track that was playing and got replaced before it ever counted.
///
/// A skip is the one thing a session-shaped source can say about how a listen
/// *ended*; everything else in this file is about one beginning. Three
/// deliberate differences from banking a real listen:
///
/// * **No enrichment.** There is no point spending a rate-limited MusicBrainz
///   lookup on a track the listener just rejected, which is the rule the
///   enrichment backfills already follow by filtering `skipped = FALSE`.
/// * **`listened_ms` is written**, because that is the half that makes the flag
///   mean anything: bailing three seconds in and bailing with thirty seconds
///   left are opposite behaviours and the bool stores them identically.
/// * **The device and chain still resolve.** Which gear a track was rejected on
///   is exactly the kind of thing this application exists to record, and a skip
///   accrues no chain hours anyway — `CHAIN_COLUMNS` filters them out.
#[allow(clippy::too_many_arguments)]
async fn bank_skip(
    db: &Database,
    user_id: i64,
    play: &Play,
    // `None` when nothing measured a playhead — an ingest client that reports
    // no position. The row still records *that* it was skipped; it just does
    // not claim to know how far in, which is better than storing wall-clock
    // arithmetic as though it were a measurement.
    listened_secs: Option<u64>,
    device_id: Option<i64>,
    chain_id: Option<i64>,
    listening_context: Option<&str>,
    label: &str,
    row_id: i64,
) {
    // Like-for-like against stored skips only, so a skip cannot be confused
    // with a real listen of the same track in either direction.
    match already_banked(db, user_id, play, true).await {
        Ok(true) => return,
        Ok(false) => {}
        Err(e) => {
            warn!("Could not check for a duplicate skip ({}) — not banking it this pass", e);
            return;
        }
    }
    let disposition =
        ListenDisposition { imported: false, skipped: true, skip_unknown: false, short: false };
    match db
        .save_scrobble(
            user_id,
            play,
            None,
            device_id,
            chain_id,
            None,
            listening_context,
            Some(label),
            Some(row_id),
            disposition,
        )
        .await
    {
        Ok(true) => {
            // A follow-up write rather than another argument on `save_scrobble`,
            // which has 53 call sites and a documented history of positional
            // arguments landing in the wrong slot. The usual objection to
            // insert-then-update does not reach here: a skipped row is filed
            // `'imported'` from the first statement, so no flush tick can catch
            // it half-written and forward it.
            let report = PlaybackReport {
                listened_ms: listened_secs.map(|s| s as i64 * 1000),
                ..Default::default()
            };
            if !report.is_empty() {
                if let Err(e) = db
                    .set_listen_playback(user_id, &play.source_id, &play.source_name, &report)
                    .await
                {
                    warn!("Could not record how far into the skipped track we got: {}", e);
                }
            }
            match listened_secs {
                Some(s) => info!(
                    "⏭️  Skipped for user {}: {} - {} ({}s in)",
                    user_id, play.artist, play.title, s
                ),
                None => info!(
                    "⏭️  Skipped for user {}: {} - {} (position not reported)",
                    user_id, play.artist, play.title
                ),
            }
        }
        Ok(false) => {}
        Err(e) => error!("Database error recording a skip: {}", e),
    }
}

/// Has this listen already been banked?
///
/// Three answers, not two — the third is the point. Both halves used to be
/// `.unwrap_or(false)`, so a busy database answered *"no, this is new"* and the
/// caller banked a second copy. The two halves fail differently and only one of
/// them was ever safe:
///
/// * `exists` is backstopped by `UNIQUE(user_id, source_id, source_name)`, so
///   the worst a wrong answer costs is a refused insert.
/// * `fuzzy_exists` has **no constraint behind it**. It is the only thing
///   catching the live/history double-report — the class of bug v0.13.3 and
///   v0.65.0 were both about — so failing open here writes a duplicate listen
///   that nothing will ever reconcile, and `flush_pending` then forwards it to
///   the user's permanent public record.
///
/// So the error propagates and the caller skips this pass. Nothing is lost: the
/// play is still in the session or the history walk, and the next tick asks
/// again. A late listen is recoverable; a duplicate on Last.fm is not.
async fn already_banked(
    db: &Database,
    user_id: i64,
    play: &Play,
    like_for_like_skip: bool,
) -> Result<bool, sqlx::Error> {
    if db.exists(user_id, &play.source_id, &play.source_name).await? {
        return Ok(true);
    }
    db.fuzzy_exists(user_id, play, like_for_like_skip).await
}

pub struct ScrobbleEngine {
    /// Live sources, one per (user, kind) row in `user_sources`. Reconciled at
    /// the top of every tick against the database.
    sources: Vec<ActiveSource>,
    db: Arc<Database>,
    mb_client: Arc<MusicBrainzClient>,
    /// How often the tick itself runs. Individual sources are polled on their
    /// own schedule, which may be slower than this. Short, because a session
    /// source polled on this cadence is what makes the deck feel live — the
    /// expensive work is throttled separately rather than by slowing the tick.
    poll_interval: Duration,
    /// Next wall-clock second the enrichment backfills may run.
    next_backfill_at: i64,
    /// Which pass the next round starts from. See [`Self::run_backfills`].
    backfill_cursor: usize,
    /// When each backfill pass last said at WARN that it is slow.
    slow_pass_warned_at: [i64; BACKFILL_PASS_NAMES.len()],
    /// Next wall-clock second the per-user scrobble thresholds are re-read.
    next_threshold_refresh_at: i64,
    /// ListenBrainz endpoint (self-hosted instances override the default).
    listenbrainz_url: String,
    /// Shared with the HTTP layer so the dashboard deck reflects Plex sessions.
    now_playing: NowPlayingRegistry,
    /// Artwork lookup chain, cheapest first. Built once — each provider holds a
    /// pooled HTTP client.
    artwork_providers: Vec<Box<dyn crate::metadata::ArtworkProvider>>,
    /// LRCLIB, for the language tier that reads a lyric's script. `None` when
    /// the cache database could not be opened, which is a degraded state rather
    /// than a fatal one — every other backfill still runs.
    lyrics: Option<Arc<crate::lyrics::LyricsClient>>,
    /// Rung by a push-shaped source that has something new to say, so the tick
    /// happens sooner than the interval.
    ///
    /// Only Roon uses it today. It is engine-level rather than Roon-specific
    /// because the *state* still comes from a poll — the bell only shortens the
    /// wait, so any future push source gets the same benefit without a second
    /// mechanism. A missed notify costs latency and nothing else, which is what
    /// makes it safe to treat as a hint.
    wake: Arc<tokio::sync::Notify>,
    /// Where UPnP renderers reach this server with their events.
    upnp_callback: Option<String>,
}

/// A built, polling source and the bookkeeping the engine needs around it.
struct ActiveSource {
    /// `user_sources.id` — for writing poll outcomes back.
    row_id: i64,
    /// The Tapedeck user this source belongs to. Listens from it are *theirs*;
    /// there is no name-matching and no fallback user any more.
    user_id: i64,
    kind: String,
    /// `updated_at` of the row this was built from; a newer value means rebuild.
    stamp: i64,
    source: Box<dyn MusicSource>,
    /// Staggered so N users × M sources don't all fire on the same tick.
    next_poll_at: i64,
    poll_interval: i64,
    /// Set after reporting a failure, so a source that stays down doesn't fill
    /// the log at every interval.
    error_logged: bool,
}

/// One source's answer, held for the slow half of the tick once its live
/// reading has gone on the deck. Errors are strings by then: a boxed error is
/// not `Send` and the reads run side by side.
enum Fetched {
    Plex(Result<SessionResult, String>),
    MediaBrowser(Result<MediaBrowserSessions, String>),
    /// Only the live read's outcome; the history walk happens afterwards.
    Navidrome(Result<(), String>),
    Roon(Result<RoonZones, String>),
    /// A player watched by its own task: UPnP, MPD, Lyrion, Music Assistant.
    Zones(ZonesPoll),
    Nothing,
}

/// Ask one source what is playing, and turn the answer into the shared
/// [`LiveReading`]. This is the only per-source step of the live path: what
/// happens to a reading is [`live::apply`], for every source alike.
///
/// `None` for the reading when the read failed, which is never an absence.
async fn read_source(slot: &mut ActiveSource, db: &Database) -> (Fetched, Option<LiveReading>) {
    let user_id = slot.user_id;
    let source_ref = slot.row_id;
    let sent = live::now_ms();
    let kind = slot.kind.as_str();
    let reading = |label: &'static str, entries: Vec<LiveEntry>| LiveReading {
        user_id,
        label,
        source_ref,
        measured_at_ms: sent,
        entries,
    };
    // Read-only (`device_chain_by_key`, not `upsert_device`): the chain this
    // listen *will* get, so Patch's live strip applies the same shared-chain
    // rule the Reel does. Creating a device row is right once per banked
    // listen and wrong every five seconds for something still playing.
    let chain = |key: Option<String>| async move {
        match key {
            Some(k) => db
                .device_chain_by_key(user_id, &k)
                .await
                .or_warn("read_source: device_chain_by_key")
                .flatten(),
            None => None,
        }
    };

    if let Some(player) = slot.source.as_any_mut().downcast_mut::<StreamerSource>() {
        let got = player.poll();
        if got.error.is_some() {
            return (Fetched::Zones(got), None);
        }
        let mut entries = Vec::with_capacity(got.now_playing.len());
        for t in &got.now_playing {
            entries.push(LiveEntry {
                play: t.play.clone(),
                quality: t.quality.clone(),
                progress: t.position_ms.map_or(Progress::Unknown, |ms| Progress::Reported { ms }),
                paused: t.paused,
                chain_id: chain(Some(t.device.machine_id.clone())).await,
            });
        }
        return (Fetched::Zones(got), Some(reading(source_label(kind), entries)));
    }
    if matches!(kind, "jellyfin" | "emby") {
        let Some(jf) = slot.source.as_any_mut().downcast_mut::<MediaBrowserSource>() else {
            return (Fetched::Nothing, None);
        };
        let label = jf.flavour().label();
        let got = jf.fetch_sessions().await.map_err(|e| e.to_string());
        let Ok(sessions) = &got else { return (Fetched::MediaBrowser(got), None) };
        let mut entries = Vec::with_capacity(sessions.now_playing.len());
        for t in &sessions.now_playing {
            entries.push(LiveEntry {
                play: t.play.clone(),
                quality: t.quality.clone(),
                progress: Progress::Reported { ms: t.position_ms },
                paused: t.paused,
                chain_id: chain(t.player.as_ref().map(|p| p.machine_id.clone())).await,
            });
        }
        return (Fetched::MediaBrowser(got), Some(reading(label, entries)));
    }
    if kind == "navidrome" {
        let Some(nd) = slot.source.as_any_mut().downcast_mut::<NavidromeSource>() else {
            return (Fetched::Nothing, None);
        };
        // Only this source's own account counts — a shared Navidrome reports
        // every user's playback, same as Plex.
        let account = nd.username_owned();
        return match nd.fetch_now_playing().await.map_err(|e| e.to_string()) {
            Ok(all) => {
                let entries = all
                    .into_iter()
                    .filter(|e| {
                        e.username
                            .as_deref()
                            .map(|u| u.eq_ignore_ascii_case(&account))
                            .unwrap_or(true)
                    })
                    .map(|e| LiveEntry {
                        play: e.play,
                        quality: None,
                        // Subsonic's `getNowPlaying` answers `minutesAgo`, not
                        // a playhead, and says nothing about a pause.
                        progress: Progress::Unknown,
                        paused: false,
                        chain_id: None,
                    })
                    .collect();
                (Fetched::Navidrome(Ok(())), Some(reading("Navidrome", entries)))
            }
            Err(e) => (Fetched::Navidrome(Err(e)), None),
        };
    }
    if kind == "roon" {
        let Some(roon) = slot.source.as_any_mut().downcast_mut::<RoonSource>() else {
            return (Fetched::Nothing, None);
        };
        let got = roon.fetch_zones().await.map_err(|e| e.to_string());
        let Ok(zones) = &got else { return (Fetched::Roon(got), None) };
        let mut entries = Vec::with_capacity(zones.now_playing.len());
        for t in &zones.now_playing {
            entries.push(LiveEntry {
                play: t.play.clone(),
                quality: None,
                // Roon's `seek_position` is whole seconds; that is all there is.
                progress: Progress::Reported { ms: t.position * 1000 },
                paused: t.paused,
                // Roon's endpoint is the device — the only rung of the ladder a
                // Roon listen ever reaches.
                chain_id: chain(t.output.as_ref().map(|o| o.machine_id.clone())).await,
            });
        }
        return (Fetched::Roon(got), Some(reading("Roon", entries)));
    }

    let Some(plex) = slot.source.as_any_mut().downcast_mut::<PlexSource>() else {
        return (Fetched::Nothing, None);
    };
    let got = plex.fetch_sessions_extended(None).await.map_err(|e| e.to_string());
    // A live read that failed inside an otherwise good poll is no reading:
    // "Plex answered 401" must not clear the deck as though it said "stopped".
    let Ok(result) =
        got.as_ref().map_err(|_| ()).and_then(
            |r| {
                if r.live_error.is_none() {
                    Ok(r)
                } else {
                    Err(())
                }
            },
        )
    else {
        return (Fetched::Plex(got), None);
    };
    let mut entries = Vec::with_capacity(result.now_playing.len());
    for t in &result.now_playing {
        // Milliseconds, as Plex sends them: the hold rule compares reports a
        // few hundred milliseconds apart.
        let progress = Progress::Reported { ms: t.view_offset.unwrap_or(0) };
        entries.push(LiveEntry {
            play: t.to_play("np"),
            quality: t.audio_quality.clone(),
            progress,
            paused: t.paused,
            chain_id: chain(t.player.as_ref().map(|p| p.machine_id.clone())).await,
        });
    }
    (Fetched::Plex(got), Some(reading("Plex", entries)))
}

/// Where a listen from a watched player is filed.
struct ZoneFiling {
    device_id: Option<i64>,
    chain_id: Option<i64>,
    variant_id: Option<i64>,
    context: Option<String>,
    /// The rung of the ladder that decided, as ingest names them.
    rung: &'static str,
    preset: Option<(String, i64)>,
}

/// The chain ladder for a player: its output by name, then a rule for the
/// player or the service, then the device's own default. A rule may name the
/// player as it is called in the house, by its model, or by its software.
async fn zone_filing(db: &Database, user_id: i64, t: &ZoneTrack, label: &str) -> ZoneFiling {
    let d = &t.device;
    let device_id = db
        .upsert_device(
            user_id,
            &d.machine_id,
            d.name.as_deref(),
            d.platform.as_deref(),
            d.product.as_deref(),
        )
        .await
        .or_warn("zone_filing: upsert_device");
    let mut f = ZoneFiling {
        device_id,
        chain_id: None,
        variant_id: None,
        context: None,
        rung: "none",
        preset: None,
    };
    if let Some(name) = d.name.as_deref() {
        db.record_output(user_id, name, None).await.or_warn("zone_filing: record_output");
        let bound = db.resolve_binding(user_id, name).await.or_warn("zone_filing: resolve_binding");
        if let Some((chain, variant)) = bound.flatten() {
            (f.chain_id, f.variant_id, f.rung) = (Some(chain), variant, "output_binding");
        }
    }
    for name in [d.name.as_deref(), d.product.as_deref(), Some(label)].into_iter().flatten() {
        let ruled = db
            .rules_for(user_id, Some(name), t.service, None)
            .await
            .or_warn("zone_filing: rules_for")
            .unwrap_or_default();
        if f.chain_id.is_none() && ruled.chain.is_some() {
            (f.chain_id, f.rung) = (ruled.chain, "source_rule");
        }
        f.preset = f.preset.or(ruled.preset);
    }
    if let (None, Some(dev)) = (f.chain_id, device_id) {
        f.chain_id = db
            .get_device_default_chain(user_id, dev)
            .await
            .or_warn("zone_filing: get_device_default_chain")
            .flatten();
        if f.chain_id.is_some() {
            f.rung = "device_default";
        }
    }
    if let Some(chain) = f.chain_id {
        f.context = db
            .get_chain(user_id, chain)
            .await
            .or_warn("zone_filing: get_chain")
            .flatten()
            .map(|c| c.listening_context.as_str().to_string());
    }
    f
}

/// Tell a user's own sinks about the tracks that just started on their deck.
///
/// Only on a change of track: Last.fm's and ListenBrainz's now-playing is a
/// one-shot that expires on its own, so re-sending every poll is noise aimed
/// at someone else's servers. `always_enrich` keeps each source's habit —
/// Plex and Navidrome look every new track up, Jellyfin, Emby and Roon only
/// one that came with no recording MBID.
async fn forward_new_tracks(
    db: &Arc<Database>,
    mb_client: &Arc<MusicBrainzClient>,
    lb_url: &str,
    user_id: i64,
    plays: Vec<Play>,
    always_enrich: bool,
) {
    if plays.is_empty() {
        return;
    }
    let user_sinks = sinks::sinks_for_user(db, user_id, lb_url)
        .await
        .or_warn("forward_new_tracks: sinks_for_user")
        .unwrap_or_default();
    for mut play in plays {
        if always_enrich || play.mbid_recording.is_none() {
            let album = play.album.clone();
            enrich_play(mb_client, &mut play, album.as_deref()).await;
        }
        sinks::submit_now_playing(&user_sinks, &play).await;
    }
}

/// Default per-source cadence, by kind. This is what the deck's latency is
/// mostly made of, so it's set by how expensive one poll actually is rather
/// than by a single number for everything.
///
/// Plex and Jellyfin answer with one small "what is playing right now"
/// response, which is cheap enough to ask for every tick — and asking every 30s
/// meant up to half a minute of silence after pressing play. Navidrome's poll
/// also walks its history endpoint and writes a row back, so it stays slow; a
/// user who wants it snappier can raise it per source in the UI.
fn default_interval_secs(kind: &str) -> i64 {
    match kind {
        "plex" | "jellyfin" | "emby" | "roon" => 5,
        // Reading these is a look at what their own task already knows.
        k if crate::sources::is_player(k) => 5,
        _ => 30,
    }
}

/// How often the MusicBrainz backfills and the artwork chain get a turn.
/// Deliberately decoupled from the tick: the tick is fast so the deck is fast,
/// and tripling the rate of rate-limited lookups is exactly what that must not
/// cost.
const BACKFILL_INTERVAL_SECS: i64 = 60;

/// Whether the operator has switched the lyrics backfill off.
///
/// `lyrics.backfill-disabled`; asked each pass, so a change saved in Settings
/// takes effect on the next one.
pub(crate) fn lyrics_backfill_disabled() -> bool {
    LYRICS_BACKFILL_DISABLED.load(std::sync::atomic::Ordering::Relaxed)
}

static LYRICS_BACKFILL_DISABLED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

pub(crate) fn set_lyrics_backfill_disabled(off: bool) {
    LYRICS_BACKFILL_DISABLED.store(off, std::sync::atomic::Ordering::Relaxed);
}

/// The backfill passes, in the order [`ScrobbleEngine::run_backfills`]
/// numbers them, so a log line can say which one it means.
const BACKFILL_PASS_NAMES: [&str; 11] = [
    "language",
    "release year",
    "recording MBID",
    "genre",
    "ISRC",
    "lyrics",
    "artwork",
    "credit",
    "classification",
    "release dates and labels",
    "artist image",
];

/// How often one slow pass may say so at WARN. Between those it says it at
/// DEBUG: a slow upstream would otherwise fill the log once a minute.
const SLOW_PASS_WARN_SECS: i64 = 3600;

/// What a lyrics pass did. A summary at DEBUG every pass, and a WARN for the
/// one thing an operator would want to know without turning DEBUG on: LRCLIB
/// could not be reached at all.
fn log_lyrics_pass(p: &crate::enrich::LyricsPass) {
    if p.unreachable > 0 {
        warn!(
            "🎤 LRCLIB could not be reached for {} of {} lookups this pass",
            p.unreachable, p.asked
        );
    }
    debug!(
        "🎤 lyrics pass: {} not yet asked, {} answered without a language; {} considered, {} already answered, {} asked, {} languages set{}",
        p.waiting,
        p.settled,
        p.considered,
        p.answered,
        p.asked,
        p.languages,
        if p.rate_limited { ", stopped by a rate limit" } else { "" },
    );
}

/// Where the next backfill round begins, given how many passes this one
/// finished.
///
/// Pure and separate for the reason `resume_point` and `consume_sessions` are:
/// it decides whether a pass ever runs at all, and a rule like that must be
/// testable without an engine. A wrong modulo here does not fail — it starves
/// one pass forever, silently, and the symptom is artwork that never resolves.
///
/// `ran` counts *finished* passes. A pass the round's deadline cut off is not
/// one: it leads the next round, with the whole budget to itself. Counting it
/// let a pass that always ran second, behind a slow one, be cut off every time
/// it came round and never finish — which is how the lyrics pass could go
/// quiet for hours with nothing in the log (#150).
fn advance_backfill_cursor(cursor: usize, ran: usize, passes: usize) -> usize {
    if passes == 0 {
        return 0;
    }
    (cursor + ran) % passes
}

/// How often the per-user scrobble thresholds are re-read from preferences.
///
/// On a clock of its own for the same reason the backfills are: the tick is 5s
/// because that is what makes the deck feel live, and a setting two numbers wide
/// that changes about once in the life of an install has no business being read
/// twelve times a minute per user. The visible cost is that moving the slider
/// takes effect on the next minute rather than the next second, which is well
/// inside the length of the track it would apply to.
///
/// It is applied to the *running* source rather than rebuilding it — see
/// `MusicSource::set_scrobble_threshold` for why that matters.
const THRESHOLD_REFRESH_SECS: i64 = 60;

/// `user_sources.kind` → the label the now-playing registry stores. They differ
/// because the registry's label is user-visible and predates the kind column.
fn source_label(kind: &str) -> &'static str {
    match kind {
        "plex" => "Plex",
        "navidrome" => "Navidrome",
        "jellyfin" => "Jellyfin",
        "emby" => "Emby",
        "roon" => "Roon",
        "mpd" => "MPD",
        "lyrion" => "Lyrion",
        "music_assistant" => "Music Assistant",
        "upnp" => "UPnP",
        _ => "unknown",
    }
}

fn now_secs() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64
}

impl ScrobbleEngine {
    pub fn new(
        db: Arc<Database>,
        mb_client: Arc<MusicBrainzClient>,
        now_playing: NowPlayingRegistry,
        listenbrainz_url: String,
    ) -> Self {
        Self {
            sources: Vec::new(),
            db,
            mb_client,
            poll_interval: Duration::from_secs(5),
            next_backfill_at: 0,
            backfill_cursor: 0,
            slow_pass_warned_at: [0; BACKFILL_PASS_NAMES.len()],
            // Zero so the first tick reads them, rather than every source
            // running a minute on the default before the owner's setting lands.
            next_threshold_refresh_at: 0,
            now_playing,
            listenbrainz_url,
            artwork_providers: vec![Box::new(crate::metadata::deezer::DeezerProvider::new())],
            lyrics: None,
            wake: Arc::new(tokio::sync::Notify::new()),
            upnp_callback: None,
        }
    }

    /// The address renderers send their events to. Without one they are asked.
    pub fn with_upnp_callback(mut self, url: Option<String>) -> Self {
        self.upnp_callback = url;
        self
    }

    /// Hand the engine a lyrics client. Separate from `new` because the cache
    /// database may fail to open and that must not stop the engine — the
    /// language tier is the only thing lost, and `None` simply skips it.
    pub fn with_lyrics(mut self, lyrics: Arc<crate::lyrics::LyricsClient>) -> Self {
        self.lyrics = Some(lyrics);
        self
    }

    /// Push each user's scrobble threshold down into their running sources.
    ///
    /// Pushed rather than pulled because the decision lives inside the source's
    /// state machine — `SessionTracker::observe` and Plex's equivalent are what
    /// know whether this pass has already been banked, and they answer in the
    /// same breath as deciding whether it should be. Handing them the number is
    /// the only way to change the rule without moving that logic out.
    ///
    /// A source whose owner has never touched the setting is told the default
    /// explicitly, so turning the setting *back* to standard applies as
    /// immediately as setting it did.
    /// Write off the ingest tracks whose grace period has run out.
    ///
    /// The threshold decides, and it is the **listener's own** — the same
    /// number their sources use, so "what counts as played" has one answer
    /// across the application rather than one per code path.
    ///
    /// A track that got past it is *not* a skip even though nothing banked it:
    /// that is a client which reports now-playing and never scrobbles, and
    /// filing its whole history as skips would be a fact about the client
    /// rather than about the listening.
    async fn resolve_pending_skips(&self) {
        let due = self.now_playing.take_due_skips(now_secs(), SKIP_GRACE_SECS);
        if due.is_empty() {
            return;
        }
        let thresholds = self
            .db
            .scrobble_thresholds()
            .await
            .or_warn("resolve_pending_skips: scrobble_thresholds")
            .unwrap_or_default();
        for (user_id, pending) in due {
            let threshold = thresholds.get(&user_id).copied().unwrap_or_default();
            if threshold.reached(pending.bound_secs, pending.duration) {
                continue;
            }
            bank_skip(
                &self.db,
                user_id,
                &pending.play,
                // `listened_secs` is `None` when the client never reported a
                // playhead. The decision above still used the wall-clock bound,
                // because a bound is enough to answer "did this get far enough
                // to count"; storing it as `listened_ms` would state arithmetic
                // as a measurement, which is what `Progress` exists to prevent.
                pending.listened_secs,
                None,
                None,
                None,
                "ingest",
                0,
            )
            .await;
        }
    }

    async fn apply_scrobble_thresholds(&mut self) {
        let configured = match self.db.scrobble_thresholds().await {
            Ok(map) => map,
            Err(e) => {
                // Leave every source on whatever it already holds. A failed read
                // must not quietly reset everybody to the default mid-track.
                error!("Failed to read scrobble thresholds: {}", e);
                return;
            }
        };
        for active in &mut self.sources {
            let threshold = configured.get(&active.user_id).copied().unwrap_or_default();
            active.source.set_scrobble_threshold(threshold);
        }
    }

    /// Bring the live source registry in line with `user_sources`.
    ///
    /// Runs at the top of every tick, so a user's save applies within a tick
    /// instead of at the next restart, and a server that was unreachable when we
    /// first tried gets picked up when it comes back. One code path for startup
    /// and for later edits.
    async fn reconcile_sources(&mut self) {
        let mut added = false;
        let configured = match self.db.list_enabled_sources().await {
            Ok(v) => v,
            Err(e) => {
                error!("Failed to read user sources: {}", e);
                return;
            }
        };

        // Drop anything that was disabled, deleted, or reconfigured. A stale
        // token must stop polling immediately, not linger until the next edit.
        let live: Vec<(i64, i64)> = configured.iter().map(|c| (c.id, c.updated_at)).collect();
        self.sources.retain(|active| {
            let still_current =
                live.iter().any(|(id, stamp)| *id == active.row_id && *stamp == active.stamp);
            if !still_current {
                self.now_playing.stop_source(
                    active.user_id,
                    source_label(&active.kind),
                    active.row_id,
                    live::now_ms(),
                );
                info!(
                    "⚙️ Source {} for user {} stopped (changed or disabled)",
                    active.kind, active.user_id
                );
            }
            still_current
        });

        for cfg in configured {
            if self.sources.iter().any(|a| a.row_id == cfg.id) {
                continue;
            }
            if !cfg.is_usable() {
                continue;
            }

            match self.build_source(&cfg).await {
                Ok(source) => {
                    // A player's task has only begun; it reports for itself.
                    if crate::sources::is_player(&cfg.kind) {
                        info!("👀 Watching {} for user {} ({})", cfg.kind, cfg.user_id, cfg.url);
                    } else {
                        info!("✅ {} connected for user {} ({})", cfg.kind, cfg.user_id, cfg.url);
                    }
                    let _ = self.db.record_source_poll(cfg.id, None).await;
                    let interval = cfg
                        .poll_interval_secs
                        .filter(|s| *s > 0)
                        .unwrap_or_else(|| default_interval_secs(&cfg.kind));
                    self.sources.push(ActiveSource {
                        row_id: cfg.id,
                        user_id: cfg.user_id,
                        kind: cfg.kind.clone(),
                        stamp: cfg.updated_at,
                        source,
                        // Stagger the first poll so several sources coming up at
                        // once don't all fire on the same tick.
                        next_poll_at: now_secs() + (self.sources.len() as i64 % interval.max(1)),
                        poll_interval: interval,
                        error_logged: false,
                    });
                    added = true;
                }
                Err(e) => {
                    // Not added, so the next tick retries. Record it so the
                    // Settings screen can show why nothing is arriving.
                    let msg = e.to_string();
                    error!(
                        "❌ {} unreachable for user {} ({}): {}",
                        cfg.kind, cfg.user_id, cfg.url, msg
                    );
                    let _ = self.db.record_source_poll(cfg.id, Some(&msg)).await;
                }
            }
        }

        // A source built between refreshes would otherwise run on the default
        // for up to a minute — which is a whole track, and exactly the track
        // somebody who just changed the setting is testing it with.
        if added {
            self.apply_scrobble_thresholds().await;
        }
    }

    /// Construct and connect one source from its stored config.
    ///
    /// For Plex this is where per-user isolation is enforced: the source is
    /// pinned to the Plex account the user's own token belongs to, so other
    /// people's sessions on the same server are filtered out rather than
    /// attributed by guesswork.
    async fn build_source(
        &self,
        cfg: &crate::db::UserSource,
    ) -> Result<Box<dyn MusicSource>, Box<dyn std::error::Error>> {
        // A member's row saved before `sources::egress` existed is held to it
        // here; the client's resolver covers hostnames, this covers literals.
        let egress = cfg.egress();
        match cfg.kind.as_str() {
            // Sockets of their own, checked where they are opened.
            "roon" | "mpd" => {}
            _ => egress.check_url(&cfg.url)?,
        }
        match cfg.kind.as_str() {
            "plex" => {
                let token = cfg.credential("token").ok_or("no Plex token stored")?;
                let account = cfg
                    .remote_account
                    .clone()
                    .ok_or("Plex account not resolved — reconnect the source")?;

                let filters = PlexFilters {
                    // The allow-list *is* the isolation. Empty would mean
                    // "everyone on the server", which is what we're moving away from.
                    users_allow: vec![account.to_lowercase()],
                    // Resolved from the name by `initialize`; the history
                    // endpoint identifies a listener by id and never by name.
                    accounts_allow: Vec::new(),
                    users_block: Vec::new(),
                    libraries_allow: cfg.option_list("libraries_allow"),
                    libraries_block: cfg.option_list("libraries_block"),
                    devices_allow: cfg.option_list("devices_allow"),
                    devices_block: cfg.option_list("devices_block"),
                    music_videos: cfg.option_bool("music_videos"),
                };
                let mut plex = PlexSource::with_filters(cfg.url.clone(), token, filters, egress);
                plex.initialize().await?;
                Ok(Box::new(plex))
            }
            "navidrome" => {
                let username = cfg.credential("username").ok_or("no Navidrome username stored")?;
                let password = cfg.credential("password").ok_or("no Navidrome password stored")?;
                let mut nd = NavidromeSource::new(cfg.url.clone(), username, password, egress);
                nd.initialize().await?;
                // Navidrome keeps its own play history, so without a high-water
                // mark a restart would re-walk all of it. Dedup would absorb the
                // duplicates, but only after thousands of pointless inserts.
                if let Some(ts) = cfg.last_polled_at {
                    nd.resume_from(ts.max(0) as u64);
                }
                Ok(Box::new(nd))
            }
            // One protocol with a prefix on it — see `sources::mediabrowser`.
            // The account filter is the whole of the isolation for both: a
            // shared server must not leak one housemate's listens onto another.
            kind @ ("jellyfin" | "emby") => {
                let emby = kind == "emby";
                let label = if emby { "Emby" } else { "Jellyfin" };
                let key = cfg
                    .credential("api_key")
                    .ok_or_else(|| format!("no {label} API key stored"))?;
                let account = cfg.remote_account.clone().ok_or_else(|| {
                    format!("{label} account not resolved — reconnect the source")
                })?;
                let mut mb = if emby {
                    MediaBrowserSource::emby(cfg.url.clone(), key, account, egress)
                } else {
                    MediaBrowserSource::jellyfin(cfg.url.clone(), key, account, egress)
                }
                .with_music_videos(cfg.option_bool("music_videos"));
                mb.initialize().await?;
                Ok(Box::new(mb))
            }
            "roon" => {
                // No URL to type — SOOD finds the Core — but a host may be set
                // when discovery is blocked across subnets, which is common
                // enough on a VLANed home network to be worth allowing.
                let host = if cfg.url.trim().is_empty() {
                    return Err("no Roon Core address — discovery is not wired yet".into());
                } else {
                    cfg.url.trim().trim_start_matches("http://").to_string()
                };
                let (host, port) = match host.rsplit_once(':') {
                    Some((h, p)) => (h.to_string(), p.parse::<u16>().ok()),
                    None => (host, None),
                };
                // Roon's own socket, not the egress client, so this is its
                // only check. 9330 is the Core's default port.
                egress.check_host_resolved(&host, port.unwrap_or(9330)).await?;
                let mut roon = crate::sources::RoonSource::new(
                    host,
                    port,
                    cfg.credential("pairing").as_deref(),
                    cfg.option_list("zones_allow"),
                    self.wake.clone(),
                )?;
                // A first run legitimately fails here: Roon will not talk to an
                // extension the user has not approved in Settings → Extensions.
                // The engine retries every tick, so approval is picked up
                // without anyone restarting anything.
                roon.initialize().await?;
                Ok(Box::new(roon))
            }
            // These start at once and connect by themselves: a player that is
            // switched off is ordinary, and must not hold up the tick.
            "mpd" => {
                let conf = mpd::Config {
                    address: cfg.url.clone(),
                    password: cfg.credential("password"),
                    partitions: cfg.option_names("players"),
                    egress,
                };
                let board = Board::new(cfg.id, self.wake.clone());
                Ok(Box::new(StreamerSource::start("mpd", board.clone(), mpd::watch(conf, board))))
            }
            "lyrion" => {
                let conf = lyrion::Config {
                    url: cfg.url.clone(),
                    login: cfg.credential("username").zip(cfg.credential("password")),
                    players: cfg.option_names("players"),
                    egress,
                };
                let board = Board::new(cfg.id, self.wake.clone());
                let watch = lyrion::watch(conf, board.clone());
                Ok(Box::new(StreamerSource::start("lyrion", board, watch)))
            }
            "music_assistant" => {
                let conf = music_assistant::Config {
                    url: cfg.url.clone(),
                    token: cfg.credential("token").ok_or("no Music Assistant token stored")?,
                    players: cfg.option_names("players"),
                    egress,
                };
                let board = Board::new(cfg.id, self.wake.clone());
                let watch = music_assistant::watch(conf, board.clone());
                Ok(Box::new(StreamerSource::start("music_assistant", board, watch)))
            }
            "upnp" => {
                let conf = upnp::Config {
                    url: cfg.url.clone(),
                    // Resolved on save, like the account of a media server.
                    udn: cfg.remote_account.clone(),
                    egress,
                    callback: self.upnp_callback.clone(),
                };
                let board = Board::new(cfg.id, self.wake.clone());
                let watch = upnp::watch(conf, board.clone());
                Ok(Box::new(StreamerSource::start("upnp", board, watch)))
            }
            other => Err(format!("unknown source kind: {other}").into()),
        }
    }

    /// Runs the poll loop until `shutdown` flips to `true`. A tick always runs
    /// to completion (never interrupted mid-write); shutdown is checked at the
    /// tick boundary, and the between-ticks sleep is interruptible so we stop
    /// promptly. Returning cleanly guarantees we exit at a consistent point.
    pub async fn run(&mut self, mut shutdown: tokio::sync::watch::Receiver<bool>) {
        use futures_util::future::FutureExt;
        use std::panic::AssertUnwindSafe;

        info!("🎵 Starting scrobble loop with prioritized MusicBrainz metadata enrichment...");
        crate::engine::health::set_interval(self.poll_interval);
        loop {
            if *shutdown.borrow() {
                break;
            }

            // Timed so Settings → Operations can say whether the engine is
            // keeping its own schedule. A tick longer than its interval is the
            // one number that would have made 2026-08-24 visible from inside
            // the running application rather than from 3 MB of log over SSH.
            let tick_at = Instant::now();
            crate::engine::health::tick_started();

            // Isolate each tick: a panic here would otherwise kill the engine
            // task while the HTTP server keeps running, silently stopping all
            // scrobbling. Catch it, log it, and carry on next tick.
            if let Err(p) = AssertUnwindSafe(self.run_tick()).catch_unwind().await {
                let msg = p
                    .downcast_ref::<&str>()
                    .map(|s| s.to_string())
                    .or_else(|| p.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "unknown panic".into());
                error!("💥 Scrobble tick panicked (recovered): {}", msg);
            }
            crate::engine::health::tick_finished(tick_at.elapsed());
            if tick_at.elapsed() > self.poll_interval {
                debug!(
                    "Tick took {:?} against a {:?} interval — sources and the deck are that late",
                    tick_at.elapsed(),
                    self.poll_interval
                );
            }

            // A completed tick reached a clean boundary — stop now if asked.
            if *shutdown.borrow() {
                break;
            }

            // The bell only ever shortens this wait. A source that rings it
            // still has its state read by the ordinary poll on the next tick,
            // so a dropped or spurious notify is a latency change and never a
            // correctness one.
            tokio::select! {
                _ = sleep(self.poll_interval) => {}
                _ = self.wake.notified() => {}
                _ = shutdown.changed() => {}
            }
        }
        info!("🛑 Scrobble engine stopped cleanly");
    }

    /// The rest of a Navidrome poll once its live reading reached the deck:
    /// forwarding a new track, then new scrobbles from its own history.
    #[allow(clippy::too_many_arguments)]
    async fn finish_navidrome(
        &mut self,
        i: usize,
        live: Result<(), String>,
        changed: Vec<Play>,
        db: &Arc<Database>,
        mb_client: &Arc<MusicBrainzClient>,
        lb_url: &str,
    ) {
        let (row_id, user_id) = (self.sources[i].row_id, self.sources[i].user_id);
        if let Err(e) = live {
            debug!("Navidrome now-playing failed for user {}: {}", user_id, e);
        }
        forward_new_tracks(db, mb_client, lb_url, user_id, changed, true).await;

        let Some(nd) = self.sources[i].source.as_any_mut().downcast_mut::<NavidromeSource>() else {
            return;
        };
        let from = nd.last_submission();
        match nd.fetch_scrobbles(from).await {
            Ok(plays) => {
                if self.sources[i].error_logged {
                    info!("✅ Navidrome recovered for user {}", user_id);
                    self.sources[i].error_logged = false;
                }
                let _ = db.record_source_poll(row_id, None).await;
                if !plays.is_empty() {
                    info!("📀 {} Navidrome listen(s) for user {}", plays.len(), user_id);
                }
                for (mut play, quality) in plays {
                    let dupe = match already_banked(db, user_id, &play, false).await {
                        Ok(d) => d,
                        Err(e) => {
                            warn!(
                                "Could not check for a duplicate ({}) — leaving it for the \
                                 next tick",
                                e
                            );
                            continue;
                        }
                    };
                    if dupe {
                        continue;
                    }
                    // A library MBID means enrichment is already done.
                    if play.mbid_recording.is_none() {
                        let album = play.album.clone();
                        enrich_play(mb_client, &mut play, album.as_deref()).await;
                    }
                    match db
                        .save_scrobble(
                            user_id,
                            &play,
                            quality.as_ref(),
                            None,
                            None,
                            None,
                            None,
                            Some("Navidrome"),
                            Some(row_id),
                            ListenDisposition::LIVE,
                        )
                        .await
                    {
                        Ok(true) => info!(
                            "📥 Queued for user {}: {} - {}",
                            user_id, play.artist, play.title
                        ),
                        Ok(false) => {}
                        Err(e) => error!("Database error: {}", e),
                    }
                }
            }
            Err(e) => {
                let msg = e.to_string();
                if !self.sources[i].error_logged {
                    error!("Navidrome fetch failed for user {}: {}", user_id, msg);
                    self.sources[i].error_logged = true;
                } else {
                    debug!("Navidrome still failing for user {}: {}", user_id, msg);
                }
                let _ = db.record_source_poll(row_id, Some(&msg)).await;
            }
        }
    }

    /// Poll one Jellyfin **or Emby** source — they are one protocol, so one
    /// poller. Session-shaped like Plex: neither records listens natively, so
    /// there is no history endpoint to backfill from and everything comes from
    /// what is playing now.
    ///
    /// The label is read off the source's own flavour rather than hardcoded, so
    /// the now-playing registry key and every log line name the server actually
    /// being polled — otherwise an Emby tick would clear a Jellyfin deck entry.
    #[allow(clippy::too_many_arguments)]
    async fn finish_media_browser(
        &mut self,
        i: usize,
        fetched: Result<MediaBrowserSessions, String>,
        changed: Vec<Play>,
        db: &Arc<Database>,
        mb_client: &Arc<MusicBrainzClient>,
        lb_url: &str,
    ) {
        let (row_id, user_id) = (self.sources[i].row_id, self.sources[i].user_id);
        let Some(jf) = self.sources[i].source.as_any_mut().downcast_mut::<MediaBrowserSource>()
        else {
            return;
        };
        let label = jf.flavour().label();

        let sessions = match fetched {
            Ok(s) => {
                if self.sources[i].error_logged {
                    info!("✅ {} recovered for user {}", label, user_id);
                    self.sources[i].error_logged = false;
                }
                let _ = db.record_source_poll(row_id, None).await;
                s
            }
            Err(msg) => {
                if !self.sources[i].error_logged {
                    error!("{} fetch failed for user {}: {}", label, user_id, msg);
                    self.sources[i].error_logged = true;
                } else {
                    debug!("{} still failing for user {}: {}", label, user_id, msg);
                }
                let _ = db.record_source_poll(row_id, Some(&msg)).await;
                return;
            }
        };
        forward_new_tracks(db, mb_client, lb_url, user_id, changed, false).await;

        for track in sessions.ready_to_scrobble {
            let mut play = track.play;
            let dupe = match already_banked(db, user_id, &play, false).await {
                Ok(d) => d,
                Err(e) => {
                    warn!("Could not check for a duplicate ({}) — leaving it for the next tick", e);
                    continue;
                }
            };
            if dupe {
                continue;
            }
            if play.mbid_recording.is_none() {
                let album = play.album.clone();
                enrich_play(mb_client, &mut play, album.as_deref()).await;
            }

            // Register the client and let it carry the chain — the same fix
            // Plex got in v0.22.0, and it was missing here for the same reason.
            // A Jellyfin listen has no token, so the ladder's first three rungs
            // can never match; with no device it fell through all four and
            // every Jellyfin listen was stored with no signal chain at all.
            let (device_id, chain_id) = match &track.player {
                Some(p) => match db
                    .upsert_device(
                        user_id,
                        &p.machine_id,
                        p.name.as_deref(),
                        p.platform.as_deref(),
                        p.product.as_deref(),
                    )
                    .await
                {
                    Ok(dev) => {
                        let chain = db
                            .get_device_default_chain(user_id, dev)
                            .await
                            .or_warn("poll_media_browser: get_device_default_chain")
                            .flatten();
                        (Some(dev), chain)
                    }
                    Err(e) => {
                        warn!("Could not record {} client as a device: {}", label, e);
                        (None, None)
                    }
                },
                None => (None, None),
            };

            let listening_context = match chain_id {
                Some(cid) => db
                    .get_chain(user_id, cid)
                    .await
                    .or_warn("poll_media_browser: get_chain")
                    .flatten()
                    .map(|c| c.listening_context.as_str().to_string()),
                None => None,
            };

            match db
                .save_scrobble(
                    user_id,
                    &play,
                    track.quality.as_ref(),
                    device_id,
                    chain_id,
                    None,
                    listening_context.as_deref(),
                    Some(label),
                    Some(row_id),
                    ListenDisposition::LIVE,
                )
                .await
            {
                Ok(true) => {
                    info!("📥 Queued for user {}: {} - {}", user_id, play.artist, play.title);
                    // A polled listen has no token or output; only the device
                    // default can place it. Recorded so the inbox can tell a
                    // play that found no chain from one older than the record.
                    let origin = crate::db::ListenOrigin {
                        token_id: None,
                        output: None,
                        chain_source: if chain_id.is_some() { "device_default" } else { "none" },
                    };
                    if let Err(e) = db
                        .set_listen_origin(user_id, &play.source_id, &play.source_name, &origin)
                        .await
                    {
                        debug!("Could not record where a listen came from: {}", e);
                    }
                }
                Ok(false) => {}
                Err(e) => error!("Database error: {}", e),
            }
        }

        // Tracks the listener moved on from before they ever counted. Same
        // session, so the same client and therefore the same chain.
        for track in sessions.skipped {
            let (device_id, chain_id) = match &track.player {
                Some(p) => match db
                    .upsert_device(
                        user_id,
                        &p.machine_id,
                        p.name.as_deref(),
                        p.platform.as_deref(),
                        p.product.as_deref(),
                    )
                    .await
                {
                    Ok(dev) => {
                        let chain = db
                            .get_device_default_chain(user_id, dev)
                            .await
                            .or_warn("poll_media_browser: get_device_default_chain")
                            .flatten();
                        (Some(dev), chain)
                    }
                    Err(_) => (None, None),
                },
                None => (None, None),
            };
            let listening_context = match chain_id {
                Some(cid) => db
                    .get_chain(user_id, cid)
                    .await
                    .or_warn("poll_media_browser: get_chain")
                    .flatten()
                    .map(|c| c.listening_context.as_str().to_string()),
                None => None,
            };
            bank_skip(
                db,
                user_id,
                &track.play,
                Some(track.position),
                device_id,
                chain_id,
                listening_context.as_deref(),
                label,
                row_id,
            )
            .await;
        }
    }

    /// Poll one Roon source.
    ///
    /// Session-shaped like Plex, Jellyfin and Emby — Roon's transport API has
    /// no history — but with two differences worth knowing:
    ///
    /// * **The pairing token can change under us.** Roon issues one when the
    ///   user approves the extension, and may reissue it. It is written back
    ///   only when it actually changed, so this is not a row rewrite every
    ///   tick.
    /// * **A Roon listen has no MBIDs at all**, so enrichment always runs. That
    ///   is the honest cost of the source, not something to work around.
    #[allow(clippy::too_many_arguments)]
    async fn finish_roon(
        &mut self,
        i: usize,
        fetched: Result<RoonZones, String>,
        changed: Vec<Play>,
        db: &Arc<Database>,
        mb_client: &Arc<MusicBrainzClient>,
        lb_url: &str,
    ) {
        let (row_id, user_id) = (self.sources[i].row_id, self.sources[i].user_id);
        let zones = match fetched {
            Ok(z) => {
                if self.sources[i].error_logged {
                    info!("✅ Roon recovered for user {}", user_id);
                    self.sources[i].error_logged = false;
                }
                let _ = db.record_source_poll(row_id, None).await;
                z
            }
            Err(msg) => {
                if !self.sources[i].error_logged {
                    error!("Roon fetch failed for user {}: {}", user_id, msg);
                    self.sources[i].error_logged = true;
                } else {
                    debug!("Roon still failing for user {}: {}", user_id, msg);
                }
                let _ = db.record_source_poll(row_id, Some(&msg)).await;
                return;
            }
        };

        // Only when Roon actually issued a new one — see `take_if_changed`.
        if let Some(state) = self.sources[i]
            .source
            .as_any_mut()
            .downcast_mut::<RoonSource>()
            .and_then(|r| r.take_pairing_state())
        {
            if let Err(e) = db.set_source_credential(row_id, "pairing", &state).await {
                warn!("Could not persist the Roon pairing token: {}", e);
            }
        }

        forward_new_tracks(db, mb_client, lb_url, user_id, changed, false).await;

        for track in zones.ready_to_scrobble {
            // A Core has several zones and the listen only says which endpoint
            // it went to, so the zone is what makes a log line locatable.
            let zone_id = track.zone_id;
            let mut play = track.play;
            let dupe = match already_banked(db, user_id, &play, false).await {
                Ok(d) => d,
                Err(e) => {
                    warn!("Could not check for a duplicate ({}) — leaving it for the next tick", e);
                    continue;
                }
            };
            if dupe {
                continue;
            }
            if play.mbid_recording.is_none() {
                let album = play.album.clone();
                enrich_play(mb_client, &mut play, album.as_deref()).await;
            }

            // The zone's output is the device, which is the only rung of the
            // chain ladder a Roon listen can reach — there is no token and no
            // signal path. Without it every Roon listen would land with no
            // chain, the bug Plex had before v0.22.0.
            let (device_id, chain_id) = match &track.output {
                Some(o) => match db
                    .upsert_device(user_id, &o.machine_id, o.name.as_deref(), None, Some("Roon"))
                    .await
                {
                    Ok(dev) => {
                        let chain = db
                            .get_device_default_chain(user_id, dev)
                            .await
                            .or_warn("poll_roon: get_device_default_chain")
                            .flatten();
                        (Some(dev), chain)
                    }
                    Err(e) => {
                        warn!("Could not record the Roon endpoint as a device: {}", e);
                        (None, None)
                    }
                },
                None => (None, None),
            };

            let listening_context = match chain_id {
                Some(cid) => db
                    .get_chain(user_id, cid)
                    .await
                    .or_warn("poll_roon: get_chain")
                    .flatten()
                    .map(|c| c.listening_context.as_str().to_string()),
                None => None,
            };

            match db
                .save_scrobble(
                    user_id,
                    &play,
                    // Roon reports no format, sample rate or bit depth — the
                    // signal path is a client feature and is not in the API.
                    // Better unset than asserted on no evidence.
                    None,
                    device_id,
                    chain_id,
                    None,
                    listening_context.as_deref(),
                    Some("Roon"),
                    Some(row_id),
                    ListenDisposition::LIVE,
                )
                .await
            {
                Ok(true) => {
                    info!(
                        "📥 Queued for user {} from Roon zone {}: {} - {}",
                        user_id, zone_id, play.artist, play.title
                    )
                }
                Ok(false) => {}
                Err(e) => error!("Database error: {}", e),
            }
        }

        // Zones the listener moved on from before the track ever counted.
        for track in zones.skipped {
            let (device_id, chain_id) = match &track.output {
                Some(o) => match db
                    .upsert_device(user_id, &o.machine_id, o.name.as_deref(), None, Some("Roon"))
                    .await
                {
                    Ok(dev) => {
                        let chain = db
                            .get_device_default_chain(user_id, dev)
                            .await
                            .or_warn("poll_roon: get_device_default_chain")
                            .flatten();
                        (Some(dev), chain)
                    }
                    Err(_) => (None, None),
                },
                None => (None, None),
            };
            let listening_context = match chain_id {
                Some(cid) => db
                    .get_chain(user_id, cid)
                    .await
                    .or_warn("poll_roon: get_chain")
                    .flatten()
                    .map(|c| c.listening_context.as_str().to_string()),
                None => None,
            };
            bank_skip(
                db,
                user_id,
                &track.play,
                Some(track.position),
                device_id,
                chain_id,
                listening_context.as_deref(),
                "Roon",
                row_id,
            )
            .await;
        }
    }

    /// The rest of a look at a watched player: the outcome, the new track's
    /// now-playing, and what the player's clock says is due.
    ///
    /// Unlike the other sources a copy of a play already stored is **not**
    /// dropped here. The same song cast from Plex to a renderer arrives twice,
    /// and the renderer is the one that knows the room and what reached it;
    /// `save_scrobble` files it once and fills the blanks of the first copy.
    async fn finish_zones(
        &mut self,
        i: usize,
        got: ZonesPoll,
        changed: Vec<Play>,
        db: &Arc<Database>,
        mb_client: &Arc<MusicBrainzClient>,
        lb_url: &str,
    ) {
        let (row_id, user_id) = (self.sources[i].row_id, self.sources[i].user_id);
        let label = source_label(&self.sources[i].kind);
        let _ = db.record_source_poll(row_id, got.error.as_deref()).await;
        match (&got.error, self.sources[i].error_logged) {
            // A player that is off is not this server's error.
            (Some(e), false) => warn!("🔌 {} for user {}: {}", label, user_id, e),
            (None, true) => info!("✅ {} is back for user {}", label, user_id),
            _ => {}
        }
        self.sources[i].error_logged = got.error.is_some();

        if let Some(url) = self.sources[i]
            .source
            .as_any_mut()
            .downcast_mut::<StreamerSource>()
            .and_then(StreamerSource::take_moved)
        {
            info!("📡 {} for user {} answers at a new address", label, user_id);
            db.set_source_url(row_id, &url).await.or_warn("finish_zones: set_source_url");
        }

        forward_new_tracks(db, mb_client, lb_url, user_id, changed, false).await;

        let radio = if got.ready.iter().any(|t| t.stream) {
            db.get_preferences(user_id)
                .await
                .or_warn("finish_zones: get_preferences")
                .is_some_and(|p| crate::radio::RadioSettings::from_prefs(&p).tag_radio)
        } else {
            false
        };
        for track in got.ready {
            if !self.bank_zone(track.clone(), user_id, row_id, label, radio, db, mb_client).await {
                // Nothing was written, so it is tried again at the next tick.
                if let Some(s) =
                    self.sources[i].source.as_any_mut().downcast_mut::<StreamerSource>()
                {
                    s.put_back(track);
                }
            }
        }
        for track in got.skipped {
            let f = zone_filing(db, user_id, &track, label).await;
            bank_skip(
                db,
                user_id,
                &track.play,
                Some(track.heard_secs),
                f.device_id,
                f.chain_id,
                f.context.as_deref(),
                label,
                row_id,
            )
            .await;
        }
    }

    /// Store one counted listen. False when the database wouldn't take it.
    #[allow(clippy::too_many_arguments)]
    async fn bank_zone(
        &self,
        track: ZoneTrack,
        user_id: i64,
        row_id: i64,
        label: &'static str,
        radio: bool,
        db: &Arc<Database>,
        mb_client: &Arc<MusicBrainzClient>,
    ) -> bool {
        let mut play = track.play.clone();
        play.heard = crate::models::Heard {
            player: track.device.product.clone().or_else(|| Some(label.into())),
            service: track.service.map(Into::into),
            listened_ms: Some(track.heard_secs as i64 * 1000),
        };
        match db.exists(user_id, &play.source_id, &play.source_name).await {
            Ok(true) => return true,
            Ok(false) => {}
            Err(e) => {
                warn!("Could not check for a duplicate ({}) — trying again next tick", e);
                return false;
            }
        }
        if play.mbid_recording.is_none() {
            let album = play.album.clone();
            enrich_play(mb_client, &mut play, album.as_deref()).await;
        }
        let f = zone_filing(db, user_id, &track, label).await;
        let context = if radio && track.stream { Some("radio".to_string()) } else { f.context };
        let saved = db
            .save_scrobble(
                user_id,
                &play,
                track.quality.as_ref(),
                f.device_id,
                f.chain_id,
                f.variant_id,
                context.as_deref(),
                Some(label),
                Some(row_id),
                ListenDisposition::LIVE,
            )
            .await;
        match saved {
            Ok(true) => {
                info!(
                    "📥 Queued for user {} from {} \"{}\": {} - {}",
                    user_id,
                    label,
                    track.device.name.as_deref().unwrap_or("?"),
                    play.artist,
                    play.title
                );
                let origin = crate::db::ListenOrigin {
                    token_id: None,
                    output: track.device.name.as_deref(),
                    chain_source: f.rung,
                };
                let client = crate::models::ClientReport {
                    media_player: track.device.product.clone().or_else(|| Some(label.into())),
                    music_service_name: track.service.map(Into::into),
                    ..Default::default()
                };
                let playback = PlaybackReport {
                    listened_ms: Some(track.heard_secs as i64 * 1000),
                    ..Default::default()
                };
                db.set_listen_notes(
                    user_id,
                    &play.source_id,
                    &play.source_name,
                    &origin,
                    &playback,
                    Some(&client),
                )
                .await
                .or_warn("bank_zone: set_listen_notes");
                if track.quality.is_none() {
                    let declared = db
                        .format_to_declare(user_id, play.timestamp as i64, f.preset.as_ref())
                        .await
                        .or_warn("bank_zone: format_to_declare")
                        .flatten();
                    if let Some(d) = declared {
                        db.declare_format(user_id, &play.source_id, &play.source_name, &d)
                            .await
                            .or_warn("bank_zone: declare_format");
                    }
                }
                true
            }
            Ok(false) => {
                // Stored already, from where it was cast.
                db.fill_where_blanks(user_id, &play, f.device_id, f.chain_id, f.variant_id)
                    .await
                    .or_warn("bank_zone: fill_where_blanks");
                true
            }
            Err(e) => {
                error!("Database error: {}", e);
                false
            }
        }
    }

    pub async fn run_tick(&mut self) {
        self.reconcile_sources().await;

        let db = self.db.clone();
        let mb_client = self.mb_client.clone();
        let lb_url = self.listenbrainz_url.clone();
        let now_playing = self.now_playing.clone();
        let now = now_secs();

        let mut due = Vec::new();
        for i in 0..self.sources.len() {
            // A push-shaped source that has been told something changed is
            // polled now; everything else waits for its interval. `take_wakeup`
            // consumes the flag, so one notification cannot poll forever.
            let rung = self.sources[i].source.take_wakeup();
            if self.sources[i].next_poll_at > now && !rung {
                continue;
            }
            self.sources[i].next_poll_at = now + self.sources[i].poll_interval;
            due.push(i);
        }

        // Every due source is asked at once, and each answer goes on the deck
        // the moment it lands (#60). Asked one after another, a stop on one
        // server waited for every server asked before it — a history walk, a
        // timeout — and the reading was stamped with the time it was written
        // rather than the time it was true.
        let mut fetched: Vec<(usize, Fetched, Vec<Play>)> = Vec::with_capacity(due.len());
        {
            let reads: Vec<_> = self
                .sources
                .iter_mut()
                .enumerate()
                .filter(|(i, _)| due.contains(i))
                .map(|(i, slot)| {
                    let db = db.clone();
                    async move {
                        let (f, reading) = read_source(slot, &db).await;
                        (i, f, reading)
                    }
                })
                .collect();
            live::each_as_it_lands(reads, |(i, f, reading)| {
                let changed = reading.map(|r| live::apply(&now_playing, r)).unwrap_or_default();
                fetched.push((i, f, changed));
            })
            .await;
        }
        // The slow half — forwarding, banking, history — in the old order.
        fetched.sort_by_key(|(i, ..)| *i);
        for (i, f, changed) in fetched {
            match f {
                Fetched::Plex(r) => self.finish_plex(i, r, changed, &db, &mb_client, &lb_url).await,
                Fetched::MediaBrowser(r) => {
                    self.finish_media_browser(i, r, changed, &db, &mb_client, &lb_url).await
                }
                Fetched::Navidrome(r) => {
                    self.finish_navidrome(i, r, changed, &db, &mb_client, &lb_url).await
                }
                Fetched::Roon(r) => self.finish_roon(i, r, changed, &db, &mb_client, &lb_url).await,
                Fetched::Zones(z) => {
                    self.finish_zones(i, z, changed, &db, &mb_client, &lb_url).await
                }
                Fetched::Nothing => {}
            }
        }

        // Deliberately not gated on "is anything playing". Now that a track is
        // reported for its whole length rather than only its first half, that
        // gate would hold every pending scrobble until the music stopped.
        // Forwarding a listen while the same track is still on the deck is what
        // every scrobble client does, and `delivered_sinks` stops a retry from
        // sending it twice.
        self.flush_pending().await;

        // Tracks that left a pushing client's deck with nothing banked for
        // them. Polled sources report their own skips directly from the session
        // state machine; this is only for clients that submit.
        self.resolve_pending_skips().await;

        // Likewise on its own clock — see THRESHOLD_REFRESH_SECS.
        if now >= self.next_threshold_refresh_at {
            self.next_threshold_refresh_at = now_secs() + THRESHOLD_REFRESH_SECS;
            self.apply_scrobble_thresholds().await;
        }

        // On their own clock, not the tick's. The tick is short so the deck is
        // live; these are rate-limited lookups whose budgets were sized for a
        // slow tick, and letting them ride it would just aim more traffic at
        // MusicBrainz for no gain.
        if now >= self.next_backfill_at {
            self.next_backfill_at = now_secs() + BACKFILL_INTERVAL_SECS;
            self.run_backfills().await;
        }
    }

    /// Everything a Plex poll does after its live reading reached the deck:
    /// the poll outcome, forwarding a new track, and banking.
    #[allow(clippy::too_many_arguments)]
    async fn finish_plex(
        &mut self,
        i: usize,
        fetched: Result<SessionResult, String>,
        changed: Vec<Play>,
        db: &Arc<Database>,
        mb_client: &Arc<MusicBrainzClient>,
        lb_url: &str,
    ) {
        let (row_id, user_id) = (self.sources[i].row_id, self.sources[i].user_id);
        let session_result = match fetched {
            Ok(r) => {
                // A poll can come back `Ok` and still have failed at one
                // half — the live read and the history walk fail
                // independently, and each reports rather than cancelling
                // the other. Treated exactly like a whole-poll failure from
                // here down, because to the operator it is one: the deck
                // goes dark either way, and `last_error` is what Operations
                // reads. Before this, a 401 on the live read was recorded
                // as a clean poll.
                match r.trouble() {
                    None => {
                        if self.sources[i].error_logged {
                            info!("✅ Plex recovered for user {}", user_id);
                            self.sources[i].error_logged = false;
                        }
                        let _ = db.record_source_poll(row_id, None).await;
                    }
                    Some(msg) => {
                        if !self.sources[i].error_logged {
                            error!("Plex trouble for user {}: {}", user_id, msg);
                            self.sources[i].error_logged = true;
                        } else {
                            debug!("Plex still troubled for user {}: {}", user_id, msg);
                        }
                        let _ = db.record_source_poll(row_id, Some(&msg)).await;
                    }
                }
                r
            }
            Err(msg) => {
                // Logged once per outage, then quietly, so a server that is
                // off overnight doesn't produce hundreds of identical lines.
                if !self.sources[i].error_logged {
                    error!("Error fetching Plex for user {}: {}", user_id, msg);
                    self.sources[i].error_logged = true;
                } else {
                    debug!("Plex still failing for user {}: {}", user_id, msg);
                }
                let _ = db.record_source_poll(row_id, Some(&msg)).await;
                return;
            }
        };

        // The deck already has this reading (`live::apply`); what is left is
        // telling the user's sinks about a new track.
        forward_new_tracks(db, mb_client, lb_url, user_id, changed, true).await;

        if session_result.ready_to_scrobble.is_empty() {
            return;
        }
        info!(
            "📀 Processing {} ready-to-scrobble track(s) for user {}",
            session_result.ready_to_scrobble.len(),
            user_id
        );

        // The fetch's borrow ended with the read; this one is for hydration
        // and Plex's own MusicBrainz ids.
        let Some(plex) = self.sources[i].source.as_any_mut().downcast_mut::<PlexSource>() else {
            return;
        };
        let current_time = now_secs() as u64;
        for mut plex_track in session_result.ready_to_scrobble {
            let mut play = plex_track.to_play(&format!("scrobble-{}", current_time));

            // A history row needs a library lookup for its duration and
            // quality, but most rows of a catch-up walk are already stored
            // under their own `plex-hist-` key. Ask that first, so only a
            // row that might be new costs a request to Plex — then hydrate
            // and dedup in full, since the fuzzy window reads the duration.
            if plex_track.history_key.is_some() {
                match db.exists(user_id, &play.source_id, &play.source_name).await {
                    Ok(true) => {
                        debug!("Skipping already-scrobbled: {} - {}", play.artist, play.title);
                        continue;
                    }
                    Ok(false) => {}
                    Err(e) => {
                        warn!(
                            "Could not check for a duplicate ({}) — leaving it for the next tick",
                            e
                        );
                        continue;
                    }
                }
                plex.hydrate_from_library(&mut plex_track).await;
                play = plex_track.to_play(&format!("scrobble-{}", current_time));
            }

            // Dedup before enrichment, so a duplicate doesn't cost a
            // MusicBrainz call.
            let already_exists = match already_banked(db, user_id, &play, false).await {
                Ok(d) => d,
                Err(e) => {
                    warn!("Could not check for a duplicate ({}) — leaving it for the next tick", e);
                    continue;
                }
            };
            if already_exists {
                debug!("Skipping already-scrobbled: {} - {}", play.artist, play.title);
                continue;
            }

            // Plex's own MusicBrainz match, off the user's server: before
            // enrichment, so a release id it already knows is one lookup
            // not made.
            plex.musicbrainz_ids(&plex_track).await.apply(&mut play);
            enrich_play(mb_client, &mut play, plex_track.album.as_deref()).await;

            let quality_ref = plex_track.audio_quality.as_ref();
            let quality_log = quality_ref
                .and_then(|q| q.quality_score)
                .map(|s| format!("{:.0}", s))
                .unwrap_or_else(|| "n/a".into());

            // Register the player and let it carry the chain. A Plex listen
            // has no token, so the ladder's first three rungs can never
            // match; without a device it fell through all four and every
            // Plex listen was stored with no signal chain at all. Binding a
            // chain to "Plexamp on fedora" in the UI now attributes every
            // listen from it, with nothing to configure per listen.
            let (device_id, chain_id) = match &plex_track.player {
                Some(p) => {
                    match db
                        .upsert_device(
                            user_id,
                            &p.machine_id,
                            p.name.as_deref(),
                            p.platform.as_deref(),
                            p.product.as_deref(),
                        )
                        .await
                    {
                        Ok(dev) => {
                            let chain = db
                                .get_device_default_chain(user_id, dev)
                                .await
                                .or_warn("run_tick: get_device_default_chain")
                                .flatten();
                            (Some(dev), chain)
                        }
                        Err(e) => {
                            warn!("Could not record Plex player as a device: {}", e);
                            (None, None)
                        }
                    }
                }
                // History rows have no player — nothing is playing by then.
                None => (None, None),
            };

            let listening_context = match chain_id {
                Some(cid) => db
                    .get_chain(user_id, cid)
                    .await
                    .or_warn("run_tick: get_chain")
                    .flatten()
                    .map(|c| c.listening_context.as_str().to_string()),
                None => None,
            };

            match db
                .save_scrobble(
                    user_id,
                    &play,
                    quality_ref,
                    device_id,
                    chain_id,
                    None,
                    listening_context.as_deref(),
                    Some("Plex"),
                    Some(row_id),
                    ListenDisposition::LIVE,
                )
                .await
            {
                Ok(true) => info!(
                    "📥 Queued for user {}: {} - {} [quality: {}]",
                    user_id, play.artist, play.title, quality_log
                ),
                Ok(false) => {}
                Err(e) => error!("Database error: {}", e),
            }
        }

        // Tracks the listener moved on from before they ever counted.
        // Plex keeps its own copy of the session state machine, so this
        // mirrors the Jellyfin and Roon loops rather than sharing one.
        for plex_track in session_result.skipped {
            let listened_secs = plex_track.view_offset.unwrap_or(0) / 1000;
            // The suffix carries the time, or skipping the same track
            // twice would produce one `plex-<rk>-skip` both times and
            // `exists` would drop the second permanently — the constant
            // `source_id` bug Jellyfin repeats had before v0.30.0.
            let play = plex_track.to_play(&format!("skip-{}", now_secs()));
            let (device_id, chain_id) = match &plex_track.player {
                Some(p) => match db
                    .upsert_device(
                        user_id,
                        &p.machine_id,
                        p.name.as_deref(),
                        p.platform.as_deref(),
                        p.product.as_deref(),
                    )
                    .await
                {
                    Ok(dev) => {
                        let chain = db
                            .get_device_default_chain(user_id, dev)
                            .await
                            .or_warn("run_tick: get_device_default_chain")
                            .flatten();
                        (Some(dev), chain)
                    }
                    Err(_) => (None, None),
                },
                None => (None, None),
            };
            let listening_context = match chain_id {
                Some(cid) => db
                    .get_chain(user_id, cid)
                    .await
                    .or_warn("run_tick: get_chain")
                    .flatten()
                    .map(|c| c.listening_context.as_str().to_string()),
                None => None,
            };
            bank_skip(
                db,
                user_id,
                &play,
                Some(listened_secs),
                device_id,
                chain_id,
                listening_context.as_deref(),
                "Plex",
                row_id,
            )
            .await;
        }
    }

    /// One round of the incremental metadata backfills, bounded.
    ///
    /// **Bounded, and rotated.** The bound is [`Self::backfill_budget`] and the
    /// reason for it is written there. The rotation is the half that is easy to
    /// leave out and wrong to: with a fixed order and a budget, the passes at
    /// the front eat it and the ones at the back — artwork and artist
    /// portraits, which are also the two whose absence is most visible — would
    /// never run again on any instance with a real backlog. Starting each round
    /// where the last one stopped means every pass gets its turn.
    ///
    /// That does relax "recording MBIDs first, because everything below keys
    /// off what it produces". It is the right trade: that ordering is about the
    /// long run, and these run every minute forever, so what matters is that
    /// each pass gets time at all — which is precisely what a fixed order under
    /// a budget takes away.
    ///
    /// The breaker does the rest. When MusicBrainz is unreachable its passes
    /// now fail instantly instead of sleeping a second per lookup, so they stop
    /// consuming the budget and the passes that do not need it — artwork via
    /// Deezer, portraits from the user's own library — keep running through the
    /// outage. Before, they were the first thing to be starved by it.
    async fn run_backfills(&mut self) {
        // **Not on a replica** (#177): every lookup there is refused, so a
        // pass can only scan and write "not found", taking the one write lock
        // from the imports a replica exists to receive.
        if crate::replica::is_replica() {
            return;
        }
        // **Not while an import writes** (#177): the backfills run forever and
        // can wait; an import competing with them for SQLite's one writer
        // fell from ~1,800 listens/s to ~15/s on the bench.
        if self.db.import_writing().await {
            debug!("⏸️ backfills paused while an import writes");
            return;
        }
        let deadline = Instant::now() + self.backfill_budget();

        // Named so a skipped round can say what it skipped. The order is the
        // one they were written in; `backfill_cursor` decides where it starts.
        const PASSES: usize = BACKFILL_PASS_NAMES.len();
        let mut ran = 0usize;

        for step in 0..PASSES {
            if Instant::now() >= deadline {
                break;
            }
            let which = (self.backfill_cursor + step) % PASSES;

            // **Around each pass, not only between them.** A deadline checked
            // between passes bounds how many *start*, not how long one takes —
            // and one pass is eight lookups, each of which can sit for the
            // client's own timeout. Measured against an upstream answering in
            // three seconds: a round meant to stop at ten ran to 28.6, all of
            // it inside a single pass. This is the same correction
            // `flush_pending` already applies around `enrich_play`, for the
            // same reason.
            //
            // Cancelling here is safe: every pass writes one row at a time, so
            // being dropped at an await point loses at most the item in flight
            // and never half of one. It comes back round next time.
            let left = deadline.saturating_duration_since(Instant::now());
            let pass = async {
                match which {
                    // Incrementally classify listen languages (script instantly, a
                    // few MusicBrainz lookups per pass to respect the rate limit).
                    0 => {
                        crate::enrich::backfill_languages(&self.db, &self.mb_client, 50, 8).await;
                    }

                    // Same deal for release years (feeds the by-decade breakdown) —
                    // cache hits are free, so the budget only bounds real API calls.
                    1 => {
                        crate::enrich::backfill_release_years(&self.db, &self.mb_client, 50, 8)
                            .await;
                    }

                    // A recording MBID is otherwise only ever written by
                    // `flush_pending`, which sees `status = 'pending'` listens alone
                    // — so an imported listen never got one, and the ISRC and
                    // work-language passes were structurally excluded from most of a
                    // mostly-imported history. Given its own budget rather than
                    // sharing, because it is the pass that unblocks the others.
                    2 => {
                        crate::enrich::backfill_recording_mbids(&self.db, &self.mb_client, 25, 8)
                            .await;
                    }

                    // Genres come off the same `fetch_metadata` call the two above
                    // use, so on an already-enriched history this resolves entirely
                    // out of the cache and spends none of its budget.
                    3 => {
                        crate::enrich::backfill_genres(&self.db, &self.mb_client, 50, 8).await;
                    }

                    // And ISRCs, off that same call. It is the only identifier a
                    // playlist push can hand a streaming service instead of a name,
                    // so it is worth having before somebody needs it rather than
                    // fetching a hundred of them while they wait.
                    4 => {
                        crate::enrich::backfill_isrc(&self.db, &self.mb_client, 50, 8).await;
                    }

                    // Lyrics, for the language a transliterated title cannot give.
                    // A small budget: this is one request per *track* rather than
                    // per listen, and LRCLIB is a free service that asks callers to
                    // be considerate — the docs' words, and it has no API key to
                    // ration with, so the rationing is ours to do.
                    5 => {
                        // `TAPEDECK_DISABLE_LYRICS_BACKFILL=1` stops this pass
                        // without stopping the reader, the cache or the
                        // shortcodes — lyrics already held stay readable and
                        // only the fetching goes quiet. It exists because this
                        // is the pass that took an instance down, and an
                        // operator meeting that again should not have to
                        // choose between a wedged deck and a downgrade.
                        //
                        // Read per pass rather than cached at construction, so
                        // it takes effect on the next tick rather than at the
                        // next restart — the point is to stop a live incident.
                        if lyrics_backfill_disabled() {
                            debug!(
                                "🎤 lyrics backfill disabled by TAPEDECK_DISABLE_LYRICS_BACKFILL"
                            );
                        } else if let Some(lyrics) = self.lyrics.clone() {
                            match crate::enrich::backfill_lyrics(&self.db, &lyrics, 8).await {
                                Ok(pass) => log_lyrics_pass(&pass),
                                // Never "nothing to do": that reading hid #147
                                // for a release, and this pass for longer (#150).
                                Err(e) => {
                                    warn!("🎤 lyrics backfill could not read its queue: {e}")
                                }
                            }
                        }
                    }

                    6 => {
                        crate::enrich::backfill_artwork(
                            &self.db,
                            &self.mb_client,
                            &self.artwork_providers,
                            50,
                            8,
                        )
                        .await;
                    }

                    // Who MusicBrainz credits on each recording — the full credit
                    // the search behind `enrich_play` keeps only the first artist
                    // of — applied to every listen that knows its recording.
                    7 => {
                        crate::enrich::backfill_credits(&self.db, &self.mb_client, 25, 8).await;
                    }

                    // What kind of listen each listen is — classical, score,
                    // ambient, seasonal. Most of a pass is copying decisions
                    // already made onto further listens of the same recording,
                    // which costs nothing; the budget bounds only API requests,
                    // and the mirror (when configured) answers without one.
                    8 => {
                        crate::classify::backfill::backfill(&self.db, &self.mb_client, 200, 8)
                            .await;
                    }

                    // When each release's album came out and which labels put it
                    // out (#220, #224). One request a release, once.
                    9 => {
                        crate::enrich::backfill_releases(&self.db, &self.mb_client, 50, 8).await;
                    }

                    _ => self.backfill_artist_images().await,
                }
            };
            // **This bounds the tick, not the database.** Dropping the future
            // cancels the await; it does not cancel a statement SQLite has
            // already started, and the connection stays checked out until that
            // finishes. So a pass blocked on a genuinely slow query is not
            // stopped here — it is *abandoned*, and the next tick starts
            // another one beside it. Five of those and the pool is gone.
            //
            // That is not theoretical: v0.102.0 added this guard, and a
            // quadratic query in the lyrics pass turned it into a two-day
            // outage — one instance every 76 seconds, each holding a
            // connection for six minutes, five concurrent against a pool of
            // five. The timeout was right and the query was not.
            //
            // The rule: this is a backstop for a pass that is slow *between*
            // awaits, never a licence to leave a slow query in one. If a pass
            // is timing out here, fix the pass.
            // Which Operations heartbeat this pass beats. Portraits and
            // classification are left out: neither is one of the three cards.
            let beat = match which {
                0..=4 | 7 | 9 => Some(crate::heartbeat::Worker::MusicBrainz),
                5 => Some(crate::heartbeat::Worker::Lyrics),
                6 => Some(crate::heartbeat::Worker::Artwork),
                _ => None,
            };
            let started = Instant::now();
            let finished = tokio::time::timeout(left, pass).await;
            if let Some(w) = beat {
                crate::heartbeat::tick(w, started.elapsed());
            }
            if finished.is_err() {
                let name = BACKFILL_PASS_NAMES[which];
                let secs = self.backfill_budget().as_secs();
                if step == 0 {
                    // It had the round to itself and still did not finish, so
                    // it is the pass that is slow, not the ones before it.
                    // Step past it so it cannot hold every round, and say so.
                    ran += 1;
                    let now = now_secs();
                    if now - self.slow_pass_warned_at[which] >= SLOW_PASS_WARN_SECS {
                        self.slow_pass_warned_at[which] = now;
                        warn!(
                            "⏱️ The {name} backfill did not finish within a whole {secs}s round \
                             on its own — its upstream or its query is slow"
                        );
                    } else {
                        debug!("The {name} backfill did not finish within a whole {secs}s round");
                    }
                } else {
                    debug!(
                        "The {name} backfill was cut off by the {secs}s round — it leads the \
                         next one"
                    );
                }
                break;
            }
            ran += 1;
        }

        self.backfill_cursor = advance_backfill_cursor(self.backfill_cursor, ran, PASSES);

        // Feedback a ListenBrainz client or the deck gave before the recording
        // could be named (#153). Bounded inside: 25 rows, each hourly at most.
        match self.db.reconcile_feedback().await {
            Ok(loved) => {
                for (uid, entity) in loved {
                    let Ok(Some(e)) = self.db.get_entity(entity).await else { continue };
                    // A love not mirrored now is not mirrored later either, so
                    // say so rather than sending it to no sinks in silence.
                    let Some(sinks) =
                        crate::sinks::sinks_for_user(&self.db, uid, &self.listenbrainz_url)
                            .await
                            .or_warn("feedback reconcile: sinks_for_user")
                    else {
                        continue;
                    };
                    crate::sinks::submit_love(
                        &sinks,
                        &e.artist_name,
                        &e.name,
                        e.mbid.as_deref(),
                        true,
                    )
                    .await;
                }
            }
            Err(e) => warn!("💬 could not reconcile recording feedback: {e}"),
        }
        // A chain picked for the deck's track, once its listen lands (#153).
        if let Err(e) = self.db.apply_deck_retags().await {
            warn!("🔗 could not apply a deck re-tag: {e}");
        }

        if ran < PASSES {
            debug!(
                "Backfills used their {}s budget after {} of {} passes — the rest run next round",
                self.backfill_budget().as_secs(),
                ran,
                PASSES
            );
        }
    }

    /// Fill in artist portraits: from the users' own libraries, else Deezer.
    ///
    /// A separate pass because portraits used to arrive only as a side effect
    /// of the artwork chain — Deezer hands one back alongside a cover — so an
    /// artist whose covers were already resolved never got a picture at all.
    /// That is why a well-played artist could sit on a lettered tile forever.
    ///
    /// Deliberately small per pass. **A miss is remembered (#106)**: when
    /// neither the library nor Deezer has a picture, the artist waits
    /// `ARTWORK_MISS_RETRY_SECS` before being looked for again (the answer
    /// changes when they add the artist to their library). It used to stay
    /// NULL, and since the pass takes the most-played artists without a
    /// picture, the same five were searched every pass and nobody below them
    /// ever was. A Deezer *failure* waits an hour instead: not an answer.
    ///
    /// Off entirely when artwork lookups are (`metadata::lookups_enabled`):
    /// both halves are a request to someone.
    async fn backfill_artist_images(&mut self) {
        const PER_PASS: i64 = 5;
        const FAILURE_RETRY_SECS: i64 = 3_600;

        if !crate::metadata::lookups_enabled(&self.db).await {
            return;
        }
        let users = match self.db.list_users().await {
            Ok(u) => u,
            Err(e) => {
                warn!("Artist-portrait backfill could not list users: {}", e);
                return;
            }
        };
        let deezer = crate::metadata::deezer::DeezerProvider::new();
        for user in users {
            let now = chrono::Utc::now().timestamp();
            let names = match self.db.artists_without_images(user.id, PER_PASS, now).await {
                Ok(n) if !n.is_empty() => n,
                Ok(_) => continue,
                Err(e) => {
                    warn!("Artist-portrait backfill query failed: {}", e);
                    continue;
                }
            };
            debug!("🖼️ Looking for {} portrait(s)", names.len());
            for name in names {
                let Ok(Some(id)) = self.db.artist_row_id(&name).await else { continue };
                // The stored value is a path to our own proxy rather than the
                // library URL: the browser cannot reach a LAN server, and the
                // credentials that could must not leave the backend.
                if self.artist_is_in_a_library(user.id, &name).await {
                    let path = format!("/api/v1/artists/img/{id}");
                    if self.db.set_artist_image(id, Some(&path)).await.is_ok() {
                        debug!("🖼️ Portrait for {} from the library", name);
                    }
                    continue;
                }
                let retry = match deezer.artist_pictures(&name).await {
                    Ok(pics) => match pics.into_iter().next() {
                        Some(url) => {
                            if self.db.set_artist_image(id, Some(&url)).await.is_ok() {
                                debug!("🖼️ Portrait for {} from Deezer", name);
                            }
                            continue;
                        }
                        None => crate::enrich::ARTWORK_MISS_RETRY_SECS,
                    },
                    Err(e) => {
                        debug!("🖼️ Deezer could not be asked about {}: {}", name, e);
                        FAILURE_RETRY_SECS
                    }
                };
                let _ = self.db.set_artist_image_retry(id, now + retry).await;
            }
        }
    }

    /// Is this artist in any of the user's connected libraries?
    async fn artist_is_in_a_library(&self, user_id: i64, name: &str) -> bool {
        let Ok(sources) = self.db.list_sources_for_user(user_id).await else { return false };
        for source in sources.iter().filter(|s| s.enabled) {
            let egress = source.egress();
            if egress.check_url(&source.url).is_err() {
                continue;
            }
            match source.kind.as_str() {
                "plex" => {
                    let Some(token) = source.credential("token") else { continue };
                    let plex = PlexSource::with_filters(
                        source.url.clone(),
                        token,
                        PlexFilters::default(),
                        egress,
                    );
                    if matches!(plex.find_artist(name).await, Ok(Some(_))) {
                        return true;
                    }
                }
                "jellyfin" => {
                    let Some(key) = source.credential("api_key") else { continue };
                    let jf = MediaBrowserSource::jellyfin(
                        source.url.clone(),
                        key,
                        String::new(),
                        egress,
                    );
                    if matches!(jf.find_artist(name).await, Ok(Some(_))) {
                        return true;
                    }
                }
                _ => {}
            }
        }
        false
    }

    /// Forward everything still `pending`, **bounded against the tick**.
    ///
    /// This is awaited inline at the tail of `run_tick`, so however long it
    /// takes is how late every source poll and every deck update is. That was
    /// only theoretical until 2026-08-24, when one unreachable upstream turned
    /// a 5-second tick into 45–92 minutes and the deck went dark for a day.
    ///
    /// So it now stops at [`Self::flush_budget`] and leaves the rest
    /// `pending` for the next tick. Nothing is lost by stopping early: that is
    /// the queue's normal state, and `delivered_sinks` already means a retry
    /// cannot double-send a listen a partial flush did deliver. Being late is
    /// recoverable; being stopped is not.
    async fn flush_pending(&mut self) {
        // Nothing a replica holds is its to deliver. Gated here rather than
        // only at `sinks_for_user` because the "everyone took it" test below is
        // vacuously true over an empty sink list, so an empty list alone would
        // mark every listen `synced` having sent it nowhere.
        if crate::replica::is_replica() {
            return;
        }
        let deadline = Instant::now() + self.flush_budget();
        let pending = match self.db.get_pending_scrobbles().await {
            Ok(p) => p,
            Err(e) => {
                error!("Failed to fetch pending scrobbles: {}", e);
                return;
            }
        };
        if pending.is_empty() {
            return;
        }
        info!("🔄 Processing {} pending scrobble(s)", pending.len());

        // Group by user so each user's listens forward to *their* connected
        // services — and only those. No server-wide fallback: a user who has
        // connected nothing keeps their listens local.
        let mut by_user: HashMap<i64, Vec<crate::db::PendingScrobble>> = HashMap::new();
        for ps in pending {
            by_user.entry(ps.user_id).or_default().push(ps);
        }

        let mut ran_out = 0usize;
        for (uid, items) in by_user {
            if Instant::now() >= deadline {
                ran_out += items.len();
                continue;
            }
            // Rebuilt each flush (fresh reqwest client) — fine at self-host
            // volume; cache per user if throughput ever matters.
            //
            // A failed read here is **not** an empty connection list, and the
            // difference is the whole reason this returns a `Result`: `enabled`
            // would come back empty, the all-delivered test below would be
            // vacuously true, and the listen would be marked `synced` having
            // been sent nowhere — permanently, and logged as a success. Skip
            // the user; the row stays `pending` and next tick tries again.
            let targets = match sinks::sinks_for_user(&self.db, uid, &self.listenbrainz_url).await {
                Ok(t) => t,
                Err(e) => {
                    error!(
                        "Could not read connections for user {} ({}) — leaving {} listen(s) \
                         pending rather than marking them sent",
                        uid,
                        e,
                        items.len()
                    );
                    continue;
                }
            };
            let enabled: Vec<String> = targets.iter().map(|s| s.name().to_string()).collect();

            for mut ps in items {
                if Instant::now() >= deadline {
                    ran_out += 1;
                    continue;
                }
                if ps.play.mbid_recording.is_none() {
                    let album_hint = ps.play.album.clone();
                    // **Bounded, because enrichment is opportunistic and the
                    // sink call after it is not.**
                    //
                    // The deadline above limits how many listens are *started*,
                    // not how long one takes — and a rate-limited MusicBrainz
                    // lookup with a 30s client timeout is easily the longest
                    // thing in this loop. Measured against a dead sink: a tick
                    // that should have been bounded at 10s ran to 41, and all
                    // of the excess was one lookup.
                    //
                    // It is also the exact compounding that made 2026-08-24
                    // worse than it had to be: MusicBrainz and ListenBrainz are
                    // both MetaBrainz, both were unreachable, and every pending
                    // listen paid for each of them in turn.
                    //
                    // Giving up costs nothing — the listen forwards perfectly
                    // well without an MBID, and `backfill_recording_mbids`
                    // exists to fill it in later, off the tick.
                    let enriched = tokio::time::timeout(
                        ENRICH_BUDGET.min(deadline.saturating_duration_since(Instant::now())),
                        enrich_play(&self.mb_client, &mut ps.play, album_hint.as_deref()),
                    )
                    .await;
                    if enriched.is_err() {
                        debug!(
                            "Enrichment for {} - {} outran the flush budget — forwarding \
                             unenriched and leaving it to the backfill",
                            ps.play.artist, ps.play.title
                        );
                    }
                    // Persist the resolved MBIDs so language/analytics can use them.
                    if ps.play.mbid_recording.is_some() {
                        if let Err(e) = self.db.update_scrobble_enrichment(ps.id, &ps.play).await {
                            error!("Failed to persist enrichment for scrobble {}: {}", ps.id, e);
                        }
                    }
                }

                // Only send to sinks that haven't already accepted this listen, so
                // a retry after a partial failure can't double-scrobble.
                for sink in targets.iter() {
                    let name = sink.name().to_string();
                    if ps.delivered.contains(&name) || ps.refused.contains(&name) {
                        continue;
                    }
                    // Through the breaker, so a service already known to be
                    // down costs nothing rather than a full retry budget per
                    // listen — the 978-listens-×-66s arithmetic that took the
                    // engine out. A skipped sink returns `Err`, which is right:
                    // nothing was delivered, so the row stays pending.
                    match sinks::guarded(&name, sink.scrobble_listen(&ps.play, &ps.forward)).await {
                        Ok(_) => {
                            ps.delivered.push(name.clone());
                            if let Err(e) = self.db.mark_sink_delivered(ps.id, &name).await {
                                error!("Failed to record delivery to {}: {}", name, e);
                            }
                        }
                        // Declined for good (Last.fm's ignored scrobble): settled
                        // as refused, with the reason, and never sent again.
                        // The daily limit is not for good: it stays pending (#85).
                        Err(e) => match e.downcast_ref::<sinks::Ignored>() {
                            Some(ig) if ig.permanent => {
                                warn!(
                                    "🚫 {} declined {} - {}: {}",
                                    name, ps.play.artist, ps.play.title, ig.reason
                                );
                                ps.refused.push(name.clone());
                                if let Err(e) =
                                    self.db.mark_sink_refused(ps.id, &name, &ig.reason).await
                                {
                                    error!("Failed to record refusal by {}: {}", name, e);
                                }
                            }
                            _ => debug!("Did not send to {}: {}", name, e),
                        },
                    }
                }

                // Fully synced once every target sink has accepted it (trivially
                // true when there are no sinks — store-locally-only mode).
                if enabled.iter().all(|n| ps.delivered.contains(n) || ps.refused.contains(n)) {
                    if let Err(e) = self.db.mark_scrobble_synced(ps.id).await {
                        error!("Failed to mark synced: {}", e);
                    } else {
                        info!("✅ Synced: {} - {}", ps.play.artist, ps.play.title);
                    }
                }
            }
        }

        if ran_out > 0 {
            crate::engine::health::deferred(ran_out);
            info!(
                "⏳ Flush hit its {}s budget — {} listen(s) still pending, picked up next tick",
                self.flush_budget().as_secs(),
                ran_out
            );
        }
    }

    /// How long the flush may hold the tick.
    ///
    /// Twice the poll interval: long enough that a healthy flush is never cut
    /// short (a successful submission is one request), short enough that a sick
    /// one delays the deck by seconds rather than by hours. Floored so a very
    /// fast tick cannot starve forwarding entirely.
    fn flush_budget(&self) -> Duration {
        (self.poll_interval * 2).max(Duration::from_secs(10))
    }

    /// How long a round of metadata backfills may hold the tick.
    ///
    /// **This is the 2026-08-24 rule arriving where it was missed.** That
    /// release bounded `flush_pending` because a dead sink was stopping the
    /// engine, and left the eight passes immediately above it awaited inline
    /// with no bound at all. On 2026-08-27 that cost the same outage a second
    /// time: Plex polling fell from 1,440 reads an hour to 45 — a tick every
    /// four minutes instead of every five seconds — with Plex itself perfectly
    /// healthy the whole time.
    ///
    /// The floor of the *healthy* case is the surprise, and it is why no fixed
    /// number works: the passes budget about 89 lookups between them, and the
    /// MusicBrainz rate limiter sleeps a second per lookup **whether or not it
    /// succeeds**. So a round with real work takes ninety seconds when nothing
    /// is wrong. The tick is five. There was never a version of this that fit.
    ///
    /// Same shape as [`Self::flush_budget`] and the same reasoning, so the
    /// whole tick is bounded at roughly four times its own interval however
    /// badly a third party is behaving. Deliberately **not** generous: these
    /// are a background trickle, and the latency that matters is at *track
    /// start*, which is exactly what a long round delays. A real backlog is
    /// not this loop's job — Settings → Maintenance has a button that walks it
    /// off the tick, which is where the throughput belongs.
    fn backfill_budget(&self) -> Duration {
        (self.poll_interval * 2).max(Duration::from_secs(10))
    }
}

#[cfg(test)]
mod backfill_rotation_tests {
    use super::advance_backfill_cursor;

    /// **Every pass gets its turn, however few fit in a round.**
    ///
    /// The bound on the backfill round is what stops a slow upstream holding
    /// the tick, and rotation is what stops that bound turning into a
    /// permanent starvation: with a fixed order, the passes at the front eat
    /// the budget and artwork and artist portraits — the two whose absence is
    /// most visible on screen — would never run again on any instance with a
    /// real backlog.
    ///
    /// Asserted as *coverage over rounds* rather than on the arithmetic,
    /// because that is the property; an off-by-one in the modulo is a pass that
    /// silently never runs, not an error anybody sees.
    #[test]
    fn a_starved_round_still_reaches_every_pass_eventually() {
        const PASSES: usize = 8;
        for fits in 1..=PASSES {
            let mut cursor = 0usize;
            let mut seen = [false; PASSES];
            // Enough rounds that a fair rotation must have covered everything.
            for _ in 0..PASSES {
                for step in 0..fits {
                    seen[(cursor + step) % PASSES] = true;
                }
                cursor = advance_backfill_cursor(cursor, fits, PASSES);
            }
            assert!(
                seen.iter().all(|s| *s),
                "with only {fits} of {PASSES} passes per round, some pass never ran: {seen:?}"
            );
        }
    }

    /// A round that ran nothing must not advance past anything. Otherwise a
    /// spell of the tick being busy would skip passes that were never even
    /// attempted — losing work precisely when the instance is least healthy.
    #[test]
    fn a_round_that_ran_nothing_does_not_skip_a_pass() {
        assert_eq!(advance_backfill_cursor(3, 0, 8), 3);
    }

    /// A full round comes back to where it started, so the fixed order is what
    /// a healthy instance actually sees — rotation is a response to starvation,
    /// not a reshuffle for its own sake.
    #[test]
    fn a_complete_round_leaves_the_order_alone() {
        assert_eq!(advance_backfill_cursor(0, 8, 8), 0);
        assert_eq!(advance_backfill_cursor(5, 8, 8), 5);
    }
}
