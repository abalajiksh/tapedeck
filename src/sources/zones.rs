//! The play clock shared by the sources that watch a *player*: UPnP renderers,
//! MPD, Lyrion and Music Assistant.
//!
//! Plex and Jellyfin report sessions and are judged on the playhead. A player
//! on the network says much more often what it is doing, and its playhead can
//! be dragged anywhere, so these four are judged on **time actually spent
//! playing**: a track dragged to 80 % and stopped was not listened to.
//!
//! Each source runs one background task that talks its protocol and hands
//! [`Board::report`] everything the player says is loaded. The rules live in
//! [`Clock`], once, with time passed in so they can be tested without waiting:
//!
//! * a listen is due when the played time passes the owner's threshold;
//! * pausing, buffering and a lost connection stop the clock;
//! * a jump back to the start of a finished or counted track is a new pass;
//! * a track replaced before it counted is a skip, a stop is not;
//! * a radio song is counted when it was heard from its first bar to its last
//!   (`radio::heard_enough`), since a stream has no length to take a share of.
//!
//! The engine still polls: it reads the board on its tick, and the background
//! task rings the engine's bell so that a change reaches the deck at once.

use std::any::Any;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use serde::Serialize;
use tokio::sync::Notify;
use tokio::task::JoinHandle;

use crate::models::{AudioQuality, Play, ScrobbleThreshold};
use crate::sources::MusicSource;

/// How often the clock is advanced when nothing is reported.
const TICK: Duration = Duration::from_secs(3);
/// The most one step of the clock may add. The machine Tapedeck runs on can
/// sleep, and nobody listened to the hours it was asleep.
const MAX_STEP_MS: i64 = 30_000;
/// A player that stopped is remembered this long, so that the stop between two
/// tracks some players report doesn't hide a skip.
const STOP_KEEP_MS: i64 = 15_000;
/// And one we lost contact with this long, so that a network blip doesn't
/// start the track over.
const LOST_KEEP_MS: i64 = 120_000;
/// How far back the playhead must jump to be a restart rather than a nudge.
const REWIND_MS: u64 = 20_000;
/// A change of address and a change of title arrive this close together when
/// they are one change reported in two halves.
const SETTLE_MS: i64 = 15_000;
/// Out of touch for longer than this, a player with a hidden playhead may have
/// begun its track at any time. More than the slowest any source asks.
const IN_TOUCH_MS: i64 = 90_000;
/// Listens kept for the engine; a bound, not a budget.
const MAX_QUEUED: usize = 256;

/// The player a listen came out of, in `devices` terms.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ZoneDevice {
    /// Stable: a UDN, a MAC address, a player id. Never a name people edit.
    pub machine_id: String,
    pub name: Option<String>,
    pub platform: Option<String>,
    pub product: Option<String>,
}

/// What one player says it is doing now.
#[derive(Debug, Clone)]
pub struct ZoneReading {
    /// The player, unique within its source.
    pub zone: String,
    /// What is loaded: an address or a queue entry. With the title, this is
    /// what tells one track from the next.
    pub item: String,
    /// `None` for something with no title of its own: a station between songs.
    pub play: Option<Play>,
    pub quality: Option<AudioQuality>,
    /// `None` when the player doesn't say.
    pub position_ms: Option<u64>,
    /// It has a playhead that can't be trusted, so `position_ms` was left out
    /// on purpose. A track found already playing may then be nearly over.
    pub playhead_hidden: bool,
    pub playing: bool,
    /// Endless: a radio station.
    pub stream: bool,
    /// The streaming service behind it, when that is known.
    pub service: Option<&'static str>,
    pub device: ZoneDevice,
}

/// A track on a player, as the engine sees it.
#[derive(Debug, Clone)]
pub struct ZoneTrack {
    pub play: Play,
    pub quality: Option<AudioQuality>,
    pub position_ms: Option<u64>,
    pub paused: bool,
    pub heard_secs: u64,
    pub stream: bool,
    pub service: Option<&'static str>,
    pub device: ZoneDevice,
}

/// A player the owner can pick, from a source's test.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
#[schema(as = SourcePlayer)]
pub struct PlayerChoice {
    /// What `players` in the source's settings holds.
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

/// What the engine takes from the board each time it looks.
#[derive(Debug, Default)]
pub struct ZonesPoll {
    pub now_playing: Vec<ZoneTrack>,
    /// Counted since the last look; each is handed over once.
    pub ready: Vec<ZoneTrack>,
    pub skipped: Vec<ZoneTrack>,
    /// Why the player can't be read at the moment.
    pub error: Option<String>,
}

/// The state of one player between readings.
struct Zone {
    now: ZoneReading,
    /// Unix seconds.
    started_at: i64,
    /// Played for certain, up to the last reading.
    heard_ms: i64,
    /// Played since, as far as the clock knows.
    pending_ms: i64,
    /// Where the playhead was at the last reading.
    last_pos: Option<u64>,
    /// It has been seen to advance, so a playhead standing still means
    /// buffering rather than a player that never reports one.
    moves: bool,
    /// We were watching when it began.
    saw_start: bool,
    /// The first song since the player was idle or out of reach, on one that
    /// hides its playhead. The sound may have been moved there partway through,
    /// so `started_at` can be late. See `db::found_under_way`.
    joined: bool,
    banked: bool,
    /// The title before this one, for a change reported in two halves.
    before: Option<String>,
    ticked_at: i64,
    stopped_at: Option<i64>,
    lost_at: Option<i64>,
}

fn fold(s: &str) -> String {
    s.trim().to_lowercase()
}

fn known(s: &str) -> bool {
    let s = s.trim();
    !s.is_empty() && !s.eq_ignore_ascii_case("unknown") && !s.eq_ignore_ascii_case("unknown artist")
}

fn title(r: &ZoneReading) -> Option<String> {
    r.play.as_ref().map(|p| fold(&p.title))
}

impl Zone {
    fn new(now: ZoneReading, at: i64, saw_start: bool, credit_ms: i64) -> Self {
        let pos = now.position_ms.unwrap_or(0);
        // The playhead of a stream counts from when it was tuned in, not from
        // the start of the song.
        let back = if now.stream { 0 } else { pos as i64 };
        Zone {
            started_at: (at - back) / 1000,
            heard_ms: credit_ms,
            pending_ms: 0,
            last_pos: now.position_ms,
            moves: false,
            saw_start,
            joined: false,
            banked: false,
            before: None,
            ticked_at: at,
            stopped_at: None,
            lost_at: None,
            now,
        }
    }

    fn heard(&self) -> i64 {
        self.heard_ms + self.pending_ms
    }

    fn duration(&self) -> Option<u64> {
        self.now.play.as_ref().and_then(|p| p.duration).filter(|d| *d > 0)
    }

    /// Where the playhead should be by now.
    fn position(&self) -> Option<u64> {
        let at = self.last_pos? + self.pending_ms.max(0) as u64;
        Some(self.duration().map_or(at, |d| at.min(d * 1000)))
    }

    fn running(&self) -> bool {
        self.now.playing && self.stopped_at.is_none() && self.lost_at.is_none()
    }

    fn tick(&mut self, at: i64) {
        let step = (at - self.ticked_at).clamp(0, MAX_STEP_MS);
        self.ticked_at = at;
        if self.running() {
            self.pending_ms += step;
        }
    }

    /// Settle the time since the last reading against the playhead: one that
    /// barely moved means the player was buffering or paused in between.
    fn settle(&mut self, pos: Option<u64>) {
        let mut played = self.pending_ms;
        if let (Some(from), Some(to)) = (self.last_pos, pos) {
            if to > from {
                self.moves = true;
            }
            if to >= from && self.moves && ((to - from) as i64) < played / 2 {
                played = (to - from) as i64;
            }
        }
        self.heard_ms += played;
        self.pending_ms = 0;
        self.last_pos = pos;
    }

    /// How long a track on repeat has been in its next pass, for a player whose
    /// playhead never moves: only its length says that it began again.
    fn ran_over(&self) -> Option<i64> {
        let length = self.duration()? as i64 * 1000;
        let slack = (length / 20).max(5_000);
        (self.banked && !self.moves && !self.now.stream && self.heard_ms > length + slack)
            .then(|| self.heard_ms - length)
    }

    /// Enough is known to file it: a listen needs a title and an artist.
    fn nameable(&self) -> bool {
        self.now.play.as_ref().is_some_and(|p| known(&p.title) && known(&p.artist))
    }

    fn track(&self, tag: &str) -> Option<ZoneTrack> {
        let mut play = self.now.play.clone()?;
        play.timestamp = self.started_at.max(0) as u64;
        let tag = if self.joined && tag == "scrobble" { "joined" } else { tag };
        play.source_id =
            format!("{}-{}-{tag}-{}", play.source_name, self.now.zone, self.started_at);
        Some(ZoneTrack {
            play,
            quality: self.now.quality.clone(),
            position_ms: if self.now.stream { None } else { self.position() },
            paused: !self.now.playing,
            heard_secs: (self.heard() / 1000).max(0) as u64,
            stream: self.now.stream,
            service: self.now.service,
            device: self.now.device.clone(),
        })
    }
}

/// How a new reading of a player relates to what it was playing.
#[derive(Debug, PartialEq)]
enum Change {
    Same,
    /// The same track, named better than before.
    Named,
    /// The same track from the top.
    Again,
    New,
}

fn change(zone: &Zone, next: &ZoneReading) -> Change {
    let was = &zone.now;
    let same_title = title(was) == title(next);
    let back = match (zone.position(), next.position_ms) {
        (Some(from), Some(to)) => from.saturating_sub(to),
        _ => 0,
    };
    if was.item == next.item {
        if !same_title {
            // Half of a change already seen: the address moved first and the
            // old title was still on it.
            let halfway =
                zone.heard() < SETTLE_MS && zone.before.is_some() && { title(was) == zone.before };
            return if (halfway && !was.stream) || was.play.is_none() && !next.stream {
                Change::Named
            } else {
                Change::New
            };
        }
        if next.stream || next.play.is_none() {
            let artist = |r: &ZoneReading| r.play.as_ref().map(|p| fold(&p.artist));
            return if artist(was) == artist(next) { Change::Same } else { Change::New };
        }
        let near_end = match (zone.duration(), zone.position()) {
            (Some(d), Some(p)) => p >= d * 800,
            _ => false,
        };
        let to = next.position_ms.unwrap_or(0);
        let restarted = (back >= REWIND_MS && to < REWIND_MS && (zone.banked || near_end))
            || (near_end && back > 0 && to < zone.position().unwrap_or(0) / 4);
        return if restarted { Change::Again } else { Change::Named };
    }
    // Another address for the same title with the playhead carrying on: the
    // other half of a two-part change, or a server that signs its addresses.
    let carried_on = next.position_ms.is_some() && back < 3_000 && !next.stream;
    if same_title && next.play.is_some() && carried_on {
        return Change::Named;
    }
    Change::New
}

/// Every player of one source, and what they have played.
#[derive(Default)]
pub struct Clock {
    zones: HashMap<String, Zone>,
    threshold: ScrobbleThreshold,
    ready: Vec<ZoneTrack>,
    skipped: Vec<ZoneTrack>,
    /// When a report last said a player had nothing on, or the first report.
    /// A track first seen after that began after it.
    idle_at: HashMap<String, i64>,
    reported_at: Option<i64>,
}

impl Clock {
    /// Move time on: count what is playing, and forget what is long gone.
    pub fn tick(&mut self, at: i64) {
        for z in self.zones.values_mut() {
            z.tick(at);
        }
        self.bank();
        self.zones.retain(|_, z| {
            z.stopped_at.is_none_or(|s| at - s < STOP_KEEP_MS)
                && z.lost_at.is_none_or(|s| at - s < LOST_KEEP_MS)
        });
    }

    /// Everything loaded on the source's players now. A player left out has
    /// stopped. Returns whether anything the deck shows has changed.
    pub fn report(&mut self, readings: Vec<ZoneReading>, at: i64) -> bool {
        self.tick(at);
        let mut changed = false;
        let gone: Vec<String> = self
            .zones
            .iter()
            .filter(|(id, _)| !readings.iter().any(|r| r.zone == **id))
            .map(|(id, _)| id.clone())
            .collect();
        for id in gone {
            if let Some(z) = self.zones.get_mut(&id) {
                if z.stopped_at.is_none() {
                    z.stopped_at = Some(at);
                    changed = true;
                }
            }
            self.idle_at.insert(id, at);
        }
        for r in readings {
            changed |= self.read(r, at);
        }
        self.reported_at = Some(at);
        self.bank();
        changed
    }

    fn read(&mut self, next: ZoneReading, at: i64) -> bool {
        let id = next.zone.clone();
        let Some(z) = self.zones.get_mut(&id) else {
            // Not seen before. If the last report had this player idle, what
            // is on began after it, and that much of the playhead was played.
            let idle = self.idle_at.remove(&id).or(self.reported_at);
            let pos = next.position_ms.unwrap_or(0) as i64;
            let watched = if next.playhead_hidden {
                self.reported_at.is_some_and(|r| at - r <= IN_TOUCH_MS)
            } else {
                idle.is_some_and(|i| next.stream || pos <= at - i + 2_000)
            };
            let credit = match idle {
                Some(i) if next.playing && !next.stream => pos.min((at - i).max(0)),
                _ => 0,
            };
            let joined = next.playhead_hidden && !next.stream;
            self.zones.insert(id, Zone { joined, ..Zone::new(next, at, watched, credit) });
            return true;
        };
        let was_shown = z.stopped_at.is_none();
        let lost = z.lost_at.take().is_some();
        let resumed = z.stopped_at.take().is_some();
        match change(z, &next) {
            Change::Same | Change::Named => {
                let differs = z.now.playing != next.playing
                    || title(&z.now) != title(&next)
                    || z.now.play.as_ref().map(|p| (&p.artist, &p.album))
                        != next.play.as_ref().map(|p| (&p.artist, &p.album));
                z.settle(next.position_ms);
                let mut next = next;
                keep_names(&z.now, &mut next);
                z.now = next;
                if let Some(over) = z.ran_over() {
                    let mut again = Zone::new(z.now.clone(), at, true, over);
                    again.started_at = (at - over) / 1000;
                    *z = again;
                    return true;
                }
                differs || !was_shown
            }
            Change::Again => {
                // What it played of this pass before anyone looked.
                let credit = (next.position_ms.unwrap_or(0) as i64).min(z.pending_ms);
                z.settle(next.position_ms);
                *z = Zone::new(next, at, true, credit);
                true
            }
            Change::New => {
                // Replaced. A stop in between means it wasn't the song ending.
                let natural = !resumed && !lost;
                let heard = z.heard() / 1000;
                if !z.banked && z.nameable() {
                    if z.now.stream {
                        if crate::radio::heard_enough(
                            0,
                            heard,
                            z.saw_start,
                            natural,
                            &self.threshold,
                        ) {
                            self.ready.extend(z.track("scrobble"));
                        }
                    } else if heard >= 1
                        && z.duration().is_some()
                        // Found playing, it may simply have ended.
                        && (z.saw_start || !z.now.playhead_hidden)
                    {
                        self.skipped.extend(z.track("skip"));
                    }
                }
                let before = title(&z.now);
                // Part of the new track played since the last reading.
                let since = z.pending_ms;
                let pos = next.position_ms.unwrap_or(0) as i64;
                let credit = if next.playing && !next.stream { pos.min(since) } else { 0 };
                let joined = (resumed || lost) && next.playhead_hidden && !next.stream;
                let mut fresh = Zone { joined, ..Zone::new(next, at, true, credit) };
                fresh.before = before;
                *z = fresh;
                true
            }
        }
    }

    fn bank(&mut self) {
        for z in self.zones.values_mut() {
            if z.banked || !z.nameable() {
                continue;
            }
            let heard = (z.heard() / 1000).max(0) as u64;
            if self.threshold.reached(heard, z.duration()) {
                z.banked = true;
                self.ready.extend(z.track("scrobble"));
            }
        }
        for q in [&mut self.ready, &mut self.skipped] {
            if q.len() > MAX_QUEUED {
                q.drain(..q.len() - MAX_QUEUED);
            }
        }
    }

    /// The connection is gone: hold every clock until the player answers.
    pub fn lost(&mut self, at: i64) {
        self.tick(at);
        for z in self.zones.values_mut() {
            z.lost_at.get_or_insert(at);
        }
    }

    fn now_playing(&self) -> Vec<ZoneTrack> {
        let mut on: Vec<_> = self
            .zones
            .values()
            .filter(|z| z.stopped_at.is_none())
            .filter_map(|z| z.track("np"))
            .collect();
        // `HashMap` order would let two players swap places on every look.
        on.sort_by(|a, b| a.device.machine_id.cmp(&b.device.machine_id));
        on
    }
}

/// A later reading that says less must not undo what an earlier one said.
fn keep_names(old: &ZoneReading, new: &mut ZoneReading) {
    if title(old) != title(new) {
        return;
    }
    let (Some(o), Some(n)) = (&old.play, &mut new.play) else { return };
    if !known(&n.artist) {
        n.artist.clone_from(&o.artist);
        n.artists.clone_from(&o.artists);
    }
    if n.album.is_none() {
        n.album.clone_from(&o.album);
        n.album_artist.clone_from(&o.album_artist);
    }
    n.duration = n.duration.or(o.duration);
    if new.quality.is_none() {
        new.quality.clone_from(&old.quality);
    }
}

/// How a source is doing, for Settings. Runtime only, by `user_sources.id`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
pub struct SourceLive {
    /// `playing`, `idle`, `unreachable`, or `connecting` before the first
    /// answer.
    pub state: &'static str,
    /// `events` when the player tells Tapedeck about changes, `polling` when
    /// it is asked every few seconds.
    pub transport: &'static str,
}

fn statuses() -> MutexGuard<'static, HashMap<i64, SourceLive>> {
    static LIVE: OnceLock<Mutex<HashMap<i64, SourceLive>>> = OnceLock::new();
    LIVE.get_or_init(Default::default).lock().unwrap_or_else(|p| p.into_inner())
}

/// What the background task of source `id` last found, if it has one.
pub fn live_status(id: i64) -> Option<SourceLive> {
    statuses().get(&id).copied()
}

struct Shared {
    clock: Clock,
    error: Option<String>,
    /// A renderer's new address, for the engine to store.
    moved: Option<String>,
}

/// Where a source's background task puts what it learns, and the engine reads.
pub struct Board {
    source: i64,
    shared: Mutex<Shared>,
    /// Raised before the engine's bell is rung, or the tick could wake and
    /// find this source not yet due.
    dirty: AtomicBool,
    events: AtomicBool,
    wake: Arc<Notify>,
}

impl Board {
    pub fn new(source: i64, wake: Arc<Notify>) -> Arc<Self> {
        let board = Arc::new(Board {
            source,
            shared: Mutex::new(Shared { clock: Clock::default(), error: None, moved: None }),
            dirty: AtomicBool::new(false),
            events: AtomicBool::new(false),
            wake,
        });
        board.status("connecting");
        board
    }

    fn lock(&self) -> MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn status(&self, state: &'static str) {
        let transport = if self.events.load(Ordering::Relaxed) { "events" } else { "polling" };
        statuses().insert(self.source, SourceLive { state, transport });
    }

    fn ring(&self) {
        self.dirty.store(true, Ordering::SeqCst);
        self.wake.notify_one();
    }

    /// Whether the player announces its changes at the moment.
    pub fn set_events(&self, on: bool) {
        self.events.store(on, Ordering::Relaxed);
        if let Some(s) = live_status(self.source) {
            self.status(s.state);
        }
    }

    pub fn report(&self, readings: Vec<ZoneReading>) {
        let playing = readings.iter().any(|r| r.playing);
        let ring = {
            let mut s = self.lock();
            let back = s.error.take().is_some();
            let changed = s.clock.report(readings, now_ms());
            changed || back || !s.clock.ready.is_empty()
        };
        self.status(if playing { "playing" } else { "idle" });
        if ring {
            self.ring();
        }
    }

    /// The player can't be read. Its tracks wait where they are.
    pub fn fail(&self, why: impl ToString) {
        let new = {
            let mut s = self.lock();
            s.clock.lost(now_ms());
            s.error.replace(why.to_string()).is_none()
        };
        self.status("unreachable");
        if new {
            self.ring();
        }
    }

    pub fn set_moved(&self, url: String) {
        self.lock().moved = Some(url);
        self.ring();
    }

    fn tick(&self) {
        let due = {
            let mut s = self.lock();
            s.clock.tick(now_ms());
            !s.clock.ready.is_empty()
        };
        if due {
            self.ring();
        }
    }
}

fn now_ms() -> i64 {
    crate::engine::live::now_ms()
}

/// A source backed by a [`Board`]: the four player kinds are this one type,
/// told apart by the task that feeds them.
pub struct StreamerSource {
    kind: &'static str,
    board: Arc<Board>,
    tasks: Vec<JoinHandle<()>>,
}

impl StreamerSource {
    /// `watch` runs until the source is dropped.
    pub fn start<F>(kind: &'static str, board: Arc<Board>, watch: F) -> Self
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        let clock = board.clone();
        let ticker = tokio::spawn(async move {
            let mut every = tokio::time::interval(TICK);
            every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                every.tick().await;
                clock.tick();
            }
        });
        StreamerSource { kind, board, tasks: vec![tokio::spawn(watch), ticker] }
    }

    pub fn poll(&mut self) -> ZonesPoll {
        let mut s = self.board.lock();
        s.clock.tick(now_ms());
        ZonesPoll {
            now_playing: s.clock.now_playing(),
            ready: std::mem::take(&mut s.clock.ready),
            skipped: std::mem::take(&mut s.clock.skipped),
            error: s.error.clone(),
        }
    }

    /// Hand back a listen that could not be stored; the next look has it again.
    pub fn put_back(&mut self, track: ZoneTrack) {
        self.board.lock().clock.ready.push(track);
    }

    /// The renderer answers somewhere else now.
    pub fn take_moved(&mut self) -> Option<String> {
        self.board.lock().moved.take()
    }
}

impl Drop for StreamerSource {
    fn drop(&mut self) {
        for t in &self.tasks {
            t.abort();
        }
        statuses().remove(&self.board.source);
    }
}

#[async_trait]
impl MusicSource for StreamerSource {
    fn name(&self) -> &str {
        self.kind
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }

    async fn fetch_new_plays(
        &mut self,
        _last_checked: u64,
    ) -> Result<Vec<Play>, Box<dyn std::error::Error>> {
        Ok(Vec::new())
    }

    fn take_wakeup(&mut self) -> bool {
        self.board.dirty.swap(false, Ordering::SeqCst)
    }

    fn set_scrobble_threshold(&mut self, threshold: ScrobbleThreshold) {
        self.board.lock().clock.threshold = threshold;
    }
}

/// The streaming service an address or provider name belongs to, by the name
/// it goes by on screen. Libraries and plain files are none.
pub fn service_name(id: &str) -> Option<&'static str> {
    // Sonos names the service by number, whatever the address begins with.
    if id.starts_with("x-sonos") {
        let sid = id.split(['?', '&']).find_map(|q| q.strip_prefix("sid="))?;
        return Some(match sid {
            "2" => "Deezer",
            "9" | "12" => "Spotify",
            "31" => "Qobuz",
            "174" => "TIDAL",
            "201" => "Amazon Music",
            "204" => "Apple Music",
            "284" => "YouTube Music",
            _ => return None,
        });
    }
    let id = id.split([':', '-']).next().unwrap_or("").to_lowercase();
    Some(match id.as_str() {
        "tidal" | "wimp" => "TIDAL",
        "qobuz" => "Qobuz",
        "spotify" => "Spotify",
        "deezer" => "Deezer",
        "apple_music" => "Apple Music",
        "ytmusic" | "youtube_music" => "YouTube Music",
        "soundcloud" => "SoundCloud",
        "bandcamp" => "Bandcamp",
        _ => return None,
    })
}

/// The codec a file extension or a server's short type name stands for, in the
/// spelling the rest of Tapedeck uses.
pub fn codec_name(id: &str) -> Option<&'static str> {
    Some(match id.trim().trim_start_matches('.').to_lowercase().as_str() {
        "flac" | "flc" => "flac",
        "alac" | "alc" => "alac",
        "mp3" | "mpeg" | "mp2" => "mp3",
        "aac" | "m4a" | "mp4" | "adts" => "aac",
        "ogg" | "vorbis" | "oga" => "vorbis",
        "opus" | "ops" => "opus",
        "wav" | "wave" | "pcm" => "wav",
        "aiff" | "aif" => "aiff",
        "ape" => "ape",
        "wv" | "wavpack" => "wavpack",
        "wma" => "wma",
        // The files are containers; the classifier goes by what is in them.
        "dsf" | "dff" | "dsdiff" | "dsd" => "dsd",
        _ => return None,
    })
}

/// Fill in what a codec implies, and drop a sample size a lossy file doesn't
/// have: a decoder's output width says nothing about an MP3.
pub fn finish_quality(mut q: AudioQuality) -> Option<AudioQuality> {
    q.classify_codec();
    if q.is_lossless == Some(false) {
        q.bit_depth = None;
    }
    if q.format_type.as_deref() == Some("dsd") {
        q.bit_depth = Some(1);
    }
    if !q.has_data() {
        return None;
    }
    q.compute_score();
    Some(q)
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: i64 = 1_800_000_000_000;

    fn at(secs: i64) -> i64 {
        T0 + secs * 1000
    }

    fn song(item: &str, title: &str, pos: u64, playing: bool) -> ZoneReading {
        let mut play = Play::new(title.into(), "Artist".into(), 0, String::new(), "mpd".into());
        play.duration = Some(200);
        ZoneReading {
            zone: "z".into(),
            item: item.into(),
            play: Some(play),
            quality: None,
            position_ms: Some(pos * 1000),
            playhead_hidden: false,
            playing,
            stream: false,
            service: None,
            device: ZoneDevice { machine_id: "z".into(), ..Default::default() },
        }
    }

    fn radio(title: &str, pos: u64) -> ZoneReading {
        let mut r = song("http://station", title, pos, true);
        r.stream = true;
        match title {
            "" => r.play = None,
            _ => r.play.as_mut().unwrap().duration = None,
        }
        r
    }

    /// Report `r` every 5 s from `from` to `to`, the playhead moving with it.
    fn play(c: &mut Clock, item: &str, title: &str, from: i64, to: i64, pos: u64) {
        let mut s = from;
        while s <= to {
            c.report(vec![song(item, title, pos + (s - from) as u64, true)], at(s));
            s += 5;
        }
    }

    fn titles(v: &[ZoneTrack]) -> Vec<&str> {
        v.iter().map(|t| t.play.title.as_str()).collect()
    }

    #[test]
    fn half_a_track_played_counts_once_at_its_real_start() {
        let mut c = Clock::default();
        c.report(vec![], at(0));
        play(&mut c, "a", "A", 3, 98, 3);
        assert!(c.ready.is_empty(), "95 s of 200 heard plus 3 credited");
        play(&mut c, "a", "A", 103, 195, 103);
        assert_eq!(titles(&c.ready), ["A"]);
        assert_eq!(c.ready[0].play.timestamp as i64, T0 / 1000);
        c.report(vec![], at(200));
        c.tick(at(300));
        assert_eq!((c.ready.len(), c.skipped.len(), c.zones.len()), (1, 0, 0));
    }

    #[test]
    fn seeking_to_the_end_and_stopping_is_not_a_listen() {
        let mut c = Clock::default();
        play(&mut c, "a", "A", 0, 10, 0);
        play(&mut c, "a", "A", 15, 40, 160);
        c.report(vec![], at(45));
        c.tick(at(90));
        assert!(c.ready.is_empty());
        assert!(c.skipped.is_empty(), "a stop is not a skip");
    }

    #[test]
    fn a_pause_a_stall_and_a_lost_connection_stop_the_clock() {
        let mut c = Clock::default();
        play(&mut c, "a", "A", 0, 60, 0);
        c.report(vec![song("a", "A", 60, false)], at(62));
        c.tick(at(300));
        c.tick(at(900));
        assert!(c.ready.is_empty(), "paused for a quarter of an hour");
        c.report(vec![song("a", "A", 60, true)], at(905));
        // Buffering: playing, but the playhead stands still.
        c.report(vec![song("a", "A", 60, true)], at(925));
        c.report(vec![song("a", "A", 60, true)], at(945));
        assert!(c.zones["z"].heard() < 65_000, "{}", c.zones["z"].heard());
        c.lost(at(946));
        c.tick(at(1000));
        c.report(vec![song("a", "A", 62, true)], at(1010));
        assert!(c.zones["z"].heard() < 65_000);
        play(&mut c, "a", "A", 1010, 1060, 62);
        assert_eq!(titles(&c.ready), ["A"]);
    }

    #[test]
    fn a_player_without_a_playhead_is_timed_by_the_wall() {
        let mut c = Clock::default();
        let mut r = song("a", "A", 0, true);
        r.position_ms = None;
        c.report(vec![r.clone()], at(0));
        for s in 1..=11 {
            c.tick(at(s * 10));
        }
        assert_eq!(titles(&c.ready), ["A"]);
        // And one that always says zero, as some do.
        let mut c = Clock::default();
        for s in 0..=22 {
            c.report(vec![song("a", "A", 0, true)], at(s * 5));
        }
        assert_eq!(titles(&c.ready), ["A"]);
    }

    #[test]
    fn a_machine_that_slept_did_not_listen() {
        let mut c = Clock::default();
        c.report(vec![song("a", "A", 0, true)], at(0));
        c.tick(at(4000));
        assert!(c.ready.is_empty());
    }

    #[test]
    fn a_track_replaced_early_is_a_skip_and_a_counted_one_is_not() {
        let mut c = Clock::default();
        play(&mut c, "a", "A", 0, 20, 0);
        play(&mut c, "b", "B", 25, 140, 2);
        play(&mut c, "c", "C", 145, 150, 1);
        assert_eq!(titles(&c.skipped), ["A"]);
        assert!((20..=26).contains(&c.skipped[0].heard_secs), "{}", c.skipped[0].heard_secs);
        assert_eq!(titles(&c.ready), ["B"]);
        assert_eq!(c.ready[0].play.timestamp as i64, T0 / 1000 + 23);
    }

    #[test]
    fn a_stop_between_two_tracks_does_not_hide_the_skip() {
        let mut c = Clock::default();
        play(&mut c, "a", "A", 0, 20, 0);
        c.report(vec![], at(21));
        assert!(c.now_playing().is_empty());
        c.report(vec![song("b", "B", 0, true)], at(23));
        assert_eq!(titles(&c.skipped), ["A"]);
    }

    #[test]
    fn with_a_hidden_playhead_a_track_found_playing_is_not_a_skip() {
        let on = |c: &mut Clock, title: &str, from: i64, to: i64| {
            for s in (from..=to).step_by(5) {
                let mut r = song("in", title, 0, true);
                r.position_ms = None;
                r.playhead_hidden = true;
                c.report(vec![r], at(s));
            }
        };
        let mut c = Clock::default();
        on(&mut c, "Joined", 0, 20);
        on(&mut c, "Whole", 25, 220);
        on(&mut c, "Skipped", 225, 250);
        on(&mut c, "Next", 255, 260);
        assert_eq!(titles(&c.skipped), ["Skipped"]);
        assert_eq!(titles(&c.ready), ["Whole"]);
        assert_eq!(c.ready[0].play.timestamp as i64, T0 / 1000 + 25);
        // Out of reach for ten minutes: whatever is on now began unseen.
        c.lost(at(260));
        on(&mut c, "Unseen", 860, 880);
        on(&mut c, "After", 885, 890);
        assert_eq!(titles(&c.skipped), ["Skipped"]);
        // And a player that was idle a moment ago is seen from the start.
        c.report(vec![], at(895));
        c.tick(at(915));
        on(&mut c, "Fresh", 920, 940);
        on(&mut c, "Last", 945, 950);
        assert_eq!(titles(&c.skipped), ["Skipped", "Fresh"]);
        // The first song after a silence may have been moved there partway.
        c.report(vec![], at(955));
        c.tick(at(2_000));
        on(&mut c, "Moved", 2_005, 2_200);
        on(&mut c, "Following", 2_205, 2_400);
        let under_way: Vec<bool> =
            c.ready.iter().map(|t| crate::db::found_under_way(&t.play.source_id)).collect();
        assert_eq!(titles(&c.ready), ["Whole", "Moved", "Following"]);
        assert_eq!(under_way, [false, true, false]);
    }

    #[test]
    fn repeat_one_counts_every_pass() {
        let mut c = Clock::default();
        for pass in 0..3 {
            play(&mut c, "a", "A", pass * 200, pass * 200 + 195, 0);
        }
        assert_eq!(c.ready.len(), 3);
        let starts: Vec<_> = c.ready.iter().map(|t| t.play.timestamp as i64 - T0 / 1000).collect();
        assert_eq!(starts, [0, 200, 400]);
        let ids: std::collections::HashSet<_> = c.ready.iter().map(|t| &t.play.source_id).collect();
        assert_eq!(ids.len(), 3);
    }

    #[test]
    fn repeat_one_counts_every_pass_without_a_playhead_too() {
        let mut c = Clock::default();
        let mut r = song("a", "A", 0, true);
        r.position_ms = None;
        for s in 0..=62 {
            c.report(vec![r.clone()], at(s * 5));
        }
        assert_eq!(titles(&c.ready), ["A", "A"], "310 s of a 200 s track");
        assert_eq!(c.ready[1].play.timestamp as i64, T0 / 1000 + 200);
    }

    #[test]
    fn dragging_back_before_it_counted_is_the_same_listen() {
        let mut c = Clock::default();
        play(&mut c, "a", "A", 0, 60, 0);
        play(&mut c, "a", "A", 65, 110, 5);
        assert_eq!(c.ready.len(), 1);
        assert_eq!(c.ready[0].play.timestamp as i64, T0 / 1000);
        assert!(c.skipped.is_empty());
    }

    #[test]
    fn a_change_reported_in_two_halves_is_one_change() {
        // The address first, the title a moment later.
        let mut c = Clock::default();
        play(&mut c, "a", "A", 0, 195, 0);
        c.report(vec![song("b", "A", 0, true)], at(200));
        c.report(vec![song("b", "B", 4, true)], at(204));
        assert!(c.skipped.is_empty(), "{:?}", titles(&c.skipped));
        play(&mut c, "b", "B", 205, 320, 5);
        assert_eq!(titles(&c.ready), ["A", "B"]);
        assert_eq!(c.ready[1].play.timestamp as i64, T0 / 1000 + 200);
        // And the title first.
        let mut c = Clock::default();
        play(&mut c, "a", "A", 0, 195, 0);
        c.report(vec![song("a", "B", 0, true)], at(200));
        c.report(vec![song("b", "B", 4, true)], at(204));
        assert!(c.skipped.is_empty());
        assert_eq!(c.zones["z"].started_at, T0 / 1000 + 200);
    }

    #[test]
    fn a_name_that_arrives_late_is_used_and_never_lost() {
        let mut c = Clock::default();
        let mut bare = song("a", "A", 0, true);
        bare.play.as_mut().unwrap().artist = "Unknown".into();
        c.report(vec![bare.clone()], at(0));
        for s in 1..=24 {
            let mut r = bare.clone();
            r.position_ms = Some(s * 5000);
            c.report(vec![r], at(s as i64 * 5));
        }
        assert!(c.ready.is_empty(), "nothing is filed under nobody");
        c.report(vec![song("a", "A", 125, true)], at(125));
        assert_eq!(c.ready[0].play.artist, "Artist");
        bare.position_ms = Some(130_000);
        c.report(vec![bare], at(130));
        assert_eq!(c.now_playing()[0].play.artist, "Artist");
    }

    #[test]
    fn a_radio_song_heard_whole_counts_and_one_caught_halfway_does_not() {
        let mut c = Clock::default();
        let mut go = |title: &str, from: i64, to: i64| {
            let mut s = from;
            while s < to {
                c.report(vec![radio(title, s as u64)], at(s));
                s += 5;
            }
        };
        go("Caught", 0, 60);
        go("Whole", 60, 220);
        go("", 220, 260);
        go("Jingle", 260, 280);
        go("Next", 280, 290);
        assert_eq!(titles(&c.ready), ["Whole"]);
        assert_eq!(c.ready[0].play.timestamp as i64, T0 / 1000 + 60);
        assert!(c.skipped.is_empty(), "a radio song is not skipped by the station");
        assert_eq!(c.now_playing()[0].position_ms, None);
    }

    #[test]
    fn two_players_keep_their_own_time() {
        let mut c = Clock::default();
        for s in 0..=22 {
            let mut other = song("b", "B", 10, false);
            other.zone = "y".into();
            c.report(vec![song("a", "A", s * 5, true), other], at(s as i64 * 5));
        }
        assert_eq!(titles(&c.ready), ["A"]);
        assert_eq!(c.now_playing().len(), 2);
    }

    #[test]
    fn services_and_codecs_by_their_own_names() {
        assert_eq!(service_name("tidal://123.flc"), Some("TIDAL"));
        assert_eq!(service_name("spotify--xYz"), Some("Spotify"));
        assert_eq!(service_name("filesystem_local--a"), None);
        let q = |codec: &str, bits| {
            finish_quality(AudioQuality {
                codec: codec_name(codec).map(Into::into),
                bit_depth: Some(bits),
                sample_rate: Some(44_100),
                ..Default::default()
            })
            .unwrap()
        };
        assert_eq!((q("flc", 16).bit_depth, q("flc", 16).is_lossless), (Some(16), Some(true)));
        assert_eq!(q("mp3", 24).bit_depth, None);
        assert_eq!(q("dsf", 32).format_type.as_deref(), Some("dsd"));
    }
}
