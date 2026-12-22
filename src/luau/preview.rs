//! Trying a script on the whole history before it counts (#181). Nothing is
//! written; a script is only ever put in use from a preview that had no
//! failures.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use serde::Serialize;
use sha2::{Digest, Sha256};
use utoipa::ToSchema;

use super::engine::{Fault, Limits, Scores, Script, Verdict};
use super::world::World;
use crate::db::Database;

/// Enough to see what is wrong; the rest are counted.
const SHOWN: usize = 20;
/// A script failing on everything is not run over 80,000 listens to prove it.
const GIVE_UP: usize = 500;

/// Something the script failed on.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ScriptFailure {
    /// `prepare`, `listen`, `session`, `album` or `artist`.
    pub kind: &'static str,
    /// What it was, in words.
    pub item: String,
    pub error: String,
    /// The line of the script.
    pub line: Option<u32>,
}

/// A listen, with both scores.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ScriptSample {
    pub listen_id: i64,
    /// Unix seconds.
    pub at: i64,
    pub title: String,
    pub artist: String,
    pub standard: Option<f64>,
    pub score: Option<f64>,
    pub badge: Option<String>,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, ToSchema)]
pub struct ScriptPreviewResult {
    /// Listens it ran over, skips included.
    pub listens: usize,
    pub sessions: usize,
    pub albums: usize,
    pub artists: usize,
    /// Which of `listen`, `session`, `album` and `artist` it scores.
    pub scores: Vec<&'static str>,
    /// How many listens fall in each ten points, 0–9 to 90–100, by the
    /// standard score and by the script.
    pub standard: Vec<usize>,
    pub custom: Vec<usize>,
    /// Listens without a score, by each.
    pub standard_unscored: usize,
    pub custom_unscored: usize,
    /// The songs that moved furthest, one listen each.
    pub movers: Vec<ScriptSample>,
    /// The latest listens given a badge or a reason.
    pub sample: Vec<ScriptSample>,
    /// It reads `ctx.now`, so everything would be scored again each night.
    pub drifting: bool,
    pub prepare_ms: u64,
    pub took_ms: u64,
    /// Bytes held once it was done.
    pub memory: usize,
    pub failed: usize,
    /// The first of them. A script with any can't be put in use.
    pub failures: Vec<ScriptFailure>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PreviewState {
    /// Waiting for another script to finish.
    Queued,
    Running,
    /// Ran to the end without a failure: it may be put in use.
    Ready,
    /// It failed on something.
    Failed,
    /// It could not be run, through no fault of the script.
    Broken,
}

#[derive(Clone)]
pub struct Preview {
    pub id: String,
    pub source: String,
    pub version: String,
    pub state: PreviewState,
    pub total: Arc<AtomicUsize>,
    pub done: Arc<AtomicUsize>,
    pub result: Option<ScriptPreviewResult>,
    pub scores: Scores,
    stop: Arc<AtomicBool>,
}

/// The latest preview of each member. In memory: it costs a minute to make.
#[derive(Clone, Default)]
pub struct Previews(Arc<Mutex<HashMap<i64, Preview>>>);

pub fn version_of(source: &str) -> String {
    hex::encode(&Sha256::digest(source.as_bytes())[..8])
}

impl Previews {
    fn lock(&self) -> MutexGuard<'_, HashMap<i64, Preview>> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn get(&self, user_id: i64, id: &str) -> Option<Preview> {
        self.lock().get(&user_id).filter(|p| p.id == id).cloned()
    }

    pub fn forget(&self, user_id: i64) {
        if let Some(p) = self.lock().remove(&user_id) {
            p.stop.store(true, Ordering::Relaxed);
        }
    }

    /// Start one. The member's last one, if it is still going, is given up.
    pub fn start(&self, db: Arc<Database>, user_id: i64, source: String) -> Preview {
        self.forget(user_id);
        let id: String = {
            use rand::Rng;
            let mut rng = rand::rng();
            (0..16).map(|_| format!("{:02x}", rng.random::<u8>())).collect()
        };
        let p = Preview {
            id,
            version: version_of(&source),
            source,
            state: PreviewState::Queued,
            total: Default::default(),
            done: Default::default(),
            result: None,
            scores: Scores::default(),
            stop: Default::default(),
        };
        self.lock().insert(user_id, p.clone());
        let (this, job) = (self.clone(), p.clone());
        tokio::spawn(async move {
            let set = |f: &dyn Fn(&mut Preview)| {
                if let Some(p) = this.lock().get_mut(&user_id).filter(|p| p.id == job.id) {
                    f(p);
                }
            };
            let out = async {
                let _turn = super::TURN.acquire().await?;
                set(&|p| p.state = PreviewState::Running);
                let world = Arc::new(db.script_world(user_id, db.zone_of(user_id).await).await?);
                let job = job.clone();
                let run = move || try_out(&job, world, Limits::for_host());
                anyhow::Ok(tokio::task::spawn_blocking(run).await?)
            };
            match out.await {
                Ok((scores, r)) => set(&|p| {
                    let ok = r.failed == 0;
                    p.state = if ok { PreviewState::Ready } else { PreviewState::Failed };
                    p.scores = scores;
                    p.result = Some(r.clone());
                }),
                Err(e) => {
                    tracing::warn!("🎚️ Could not preview user {user_id}'s script: {e}");
                    set(&|p| p.state = PreviewState::Broken);
                }
            }
        });
        p
    }
}

fn try_out(job: &Preview, world: Arc<World>, limits: Limits) -> (Scores, ScriptPreviewResult) {
    let began = Instant::now();
    let mut r =
        ScriptPreviewResult { standard: vec![0; 10], custom: vec![0; 10], ..Default::default() };
    let note = |r: &mut ScriptPreviewResult, kind, item: String, f: Fault| {
        r.failed += 1;
        if r.failures.len() < SHOWN {
            r.failures.push(ScriptFailure { kind, item, error: f.error, line: f.line });
        }
    };
    let script = match Script::load(&job.source, world.clone(), limits) {
        Ok(s) => s,
        Err(f) => {
            note(&mut r, "prepare", "The script itself, or prepare()".into(), f);
            return (Scores::default(), r);
        }
    };
    let has = script.scores;
    r.prepare_ms = script.prepare_time.as_millis() as u64;
    let of = [
        (has.listen, "listen"),
        (has.session, "session"),
        (has.album, "album"),
        (has.artist, "artist"),
    ];
    r.scores = of.into_iter().filter_map(|(on, k)| on.then_some(k)).collect();
    let n = |on: bool, n: usize| if on { n } else { 0 };
    job.total.store(
        n(has.listen, world.listens.len())
            + n(has.session, world.sittings.len())
            + n(has.album, world.index.albums.len())
            + n(has.artist, world.index.artists.len()),
        Ordering::Relaxed,
    );
    let go_on = |r: &ScriptPreviewResult| {
        job.done.fetch_add(1, Ordering::Relaxed);
        r.failed < GIVE_UP && !job.stop.load(Ordering::Relaxed)
    };

    let mut effective: Vec<Option<f64>> = world.listens.iter().map(|l| l.standard).collect();
    if has.listen {
        let mut said: Vec<(usize, Verdict)> = Vec::new();
        for (i, l) in world.listens.iter().enumerate() {
            match script.listen(i) {
                Ok(v) => {
                    effective[i] = v.score;
                    if !l.skipped {
                        said.push((i, v));
                    }
                }
                Err(f) => note(&mut r, "listen", format!("“{}” by {}", l.title, l.artist), f),
            }
            r.listens += 1;
            if !go_on(&r) {
                return (has, r);
            }
        }
        let bin = |s: f64| ((s / 10.0) as usize).min(9);
        for (i, v) in &said {
            match world.listens[*i].standard {
                Some(s) => r.standard[bin(s)] += 1,
                None => r.standard_unscored += 1,
            }
            match v.score {
                Some(s) => r.custom[bin(s)] += 1,
                None => r.custom_unscored += 1,
            }
        }
        let show = |(i, v): &(usize, Verdict)| {
            let l = &world.listens[*i];
            ScriptSample {
                listen_id: l.id,
                at: l.at,
                title: l.title.clone(),
                artist: l.artist.clone(),
                standard: l.standard,
                score: v.score,
                badge: v.badge.clone(),
                reason: v.reason.clone(),
            }
        };
        let told = said.iter().rev().filter(|(_, v)| v.badge.is_some() || v.reason.is_some());
        r.sample = told.take(10).map(show).collect();
        let moved = |(i, v): &(usize, Verdict)| match (world.listens[*i].standard, v.score) {
            (Some(a), Some(b)) => (a - b).abs(),
            _ => 0.0,
        };
        let mut by: Vec<&(usize, Verdict)> = said.iter().filter(|x| moved(x) > 0.0).collect();
        by.sort_by(|a, b| moved(b).total_cmp(&moved(a)).then(b.0.cmp(&a.0)));
        let mut songs = HashSet::new();
        let one = by.into_iter().filter(|(i, _)| songs.insert(world.listens[*i].track_key()));
        r.movers = one.take(10).map(show).collect();
    }
    if has.session {
        for (i, s) in world.sittings.iter().enumerate() {
            if let Err(f) = script.session(i, &effective) {
                let name = s.title.clone().unwrap_or_else(|| format!("Sitting {}", s.id));
                note(&mut r, "session", name, f);
            }
            r.sessions += 1;
            if !go_on(&r) {
                return (has, r);
            }
        }
    }
    let first = |of: &[u32]| of.last().map(|i| &world.listens[*i as usize]);
    if has.album {
        for (key, of) in &world.index.albums {
            if let Err(f) = script.album(key, &effective) {
                let l = first(of);
                let name = l.and_then(|l| l.album.clone()).unwrap_or_default();
                note(&mut r, "album", name, f);
            }
            r.albums += 1;
            if !go_on(&r) {
                return (has, r);
            }
        }
    }
    if has.artist {
        for (key, of) in &world.index.artists {
            if let Err(f) = script.artist(key, &effective) {
                let l = first(of);
                let name =
                    l.and_then(|l| l.artists.iter().find(|a| super::world::artist_key(a) == *key));
                note(&mut r, "artist", name.cloned().unwrap_or_default(), f);
            }
            r.artists += 1;
            if !go_on(&r) {
                return (has, r);
            }
        }
    }
    r.drifting = script.drifting();
    r.memory = script.memory();
    r.took_ms = began.elapsed().as_millis() as u64;
    (has, r)
}
