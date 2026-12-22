//! Keeping the stored custom scores in step (#181).
//!
//! One worker for the instance. It goes over a member's history when their
//! script is new, over what has come in since when a listen lands, and over
//! everything again each night when the script reads `ctx.now`. Whatever it
//! scores carries the pass's tag, so a pass cut short by a restart carries on
//! where it stopped.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use chrono::Timelike;
use tracing::{info, warn};

use super::engine::{Fault, Limits, Script, Verdict};
use super::world::World;
use crate::db::scripts::{ListenScore, Scored, ScriptRow};
use crate::db::Database;

/// After this many failures in a row a script is paused.
pub const MAX_FAILURES: i64 = 20;
/// The hour, in the member's zone, from which the nightly pass may start.
const NIGHT_HOUR: u32 = 3;
const BATCH: usize = 500;
/// How often to look without being woken: for the nights, and for sittings
/// that settled.
const TICK: Duration = Duration::from_secs(300);
/// Listens come in bunches.
const SETTLE: Duration = Duration::from_secs(3);

static WAKE: tokio::sync::Notify = tokio::sync::Notify::const_new();

/// Something may want scoring.
pub fn wake() {
    WAKE.notify_one();
}

enum Out {
    Listens(Vec<ListenScore>),
    Others(Vec<Scored>),
}

#[derive(Debug, Default)]
struct Pass {
    finished: bool,
    drifting: bool,
    failures: i64,
    error: Option<String>,
    paused: bool,
    listens: u64,
    sessions: BTreeSet<i64>,
}

/// Was this scored by the pass `tag` names? A `!` marks a fallback.
fn by(scored: Option<&str>, tag: &str) -> bool {
    scored.is_some_and(|s| s.trim_end_matches('!') == tag)
}

fn say(what: String, f: &Fault) -> String {
    match f.line {
        Some(n) => format!("{what}: line {n}: {}", f.error),
        None => format!("{what}: {}", f.error),
    }
}

/// Everything not yet scored under the row's tag. Runs on a thread of its own.
fn pass(
    row: &ScriptRow,
    world: Arc<World>,
    limits: Limits,
    stop: &AtomicBool,
    send: &dyn Fn(Out) -> bool,
) -> Pass {
    let tag = row.tag();
    let mut p = Pass { failures: row.failures, ..Default::default() };
    let script = match Script::load(&row.source, world.clone(), limits) {
        Ok(s) => s,
        Err(f) => {
            p.failures += 1;
            p.error = Some(say("prepare".into(), &f));
            p.paused = p.failures >= MAX_FAILURES;
            return p;
        }
    };
    let fail = |p: &mut Pass, what: String, f: Fault| {
        p.failures += 1;
        p.error = Some(say(what, &f));
        p.paused = p.failures >= MAX_FAILURES;
        p.paused
    };
    let mut effective: Vec<Option<f64>> = world
        .listens
        .iter()
        .map(|l| if l.scored.is_some() { l.custom } else { l.standard })
        .collect();
    let mut touched: Vec<usize> = Vec::new();
    let mut batch = Vec::new();
    for (i, l) in world.listens.iter().enumerate() {
        let new = if script.scores.listen {
            !by(l.scored.as_deref(), &tag)
        } else {
            effective[i] = l.standard;
            l.id > row.seen || l.scored.is_some()
        };
        if !new {
            continue;
        }
        if stop.load(Ordering::Relaxed) {
            return p;
        }
        touched.push(i);
        if let Some(s) = l.session_id {
            p.sessions.insert(s);
        }
        if !script.scores.listen {
            continue;
        }
        let said = match script.listen(i) {
            Ok(v) => {
                p.failures = 0;
                effective[i] = v.score;
                ListenScore { id: l.id, verdict: Some(v), fallback: false }
            }
            Err(f) => {
                if fail(&mut p, format!("“{}” by {}", l.title, l.artist), f) {
                    return p;
                }
                // The same script managed it on an earlier night: that stands.
                if l.scored.as_deref().is_some_and(|s| s.starts_with(&row.version)) {
                    ListenScore { id: l.id, verdict: None, fallback: false }
                } else {
                    effective[i] = l.standard;
                    let v = Verdict { score: l.standard, ..Default::default() };
                    ListenScore { id: l.id, verdict: Some(v), fallback: true }
                }
            }
        };
        p.listens += 1;
        batch.push(said);
        if batch.len() >= BATCH && !send(Out::Listens(std::mem::take(&mut batch))) {
            return p;
        }
    }
    if !batch.is_empty() && !send(Out::Listens(batch)) {
        return p;
    }

    // What holds a listen that was just scored is scored again itself.
    let mut albums: BTreeSet<String> = BTreeSet::new();
    let mut artists: BTreeSet<String> = BTreeSet::new();
    for l in touched.iter().map(|i| &world.listens[*i]).filter(|l| !l.skipped) {
        albums.extend(l.album_key());
        artists.extend(l.artists.iter().map(|a| super::world::artist_key(a)));
    }
    let done = |kind: &str, key: &str| {
        world.scored.get(&(kind.to_string(), key.to_string())).filter(|(v, _)| *v == tag)
    };
    let mut out: Vec<Scored> = Vec::new();
    let mut keep = |p: &mut Pass,
                    kind: &'static str,
                    key: String,
                    item_updated: i64,
                    r: Result<Verdict, Fault>| {
        match r {
            Ok(verdict) => {
                p.failures = 0;
                out.push(Scored { kind, key, item_updated, verdict });
                out.len() < BATCH || send(Out::Others(std::mem::take(&mut out)))
            }
            Err(f) => !fail(p, format!("{kind} {key}"), f),
        }
    };
    if script.scores.session {
        for (i, s) in world.sittings.iter().enumerate() {
            let key = s.id.to_string();
            let same = done("session", &key).is_some_and(|(_, at)| *at == s.updated_at);
            if same && !p.sessions.contains(&s.id) {
                continue;
            }
            if stop.load(Ordering::Relaxed)
                || !keep(&mut p, "session", key, s.updated_at, script.session(i, &effective))
            {
                return p;
            }
        }
    }
    if script.scores.album {
        for key in world.index.albums.keys() {
            if done("album", key).is_some() && !albums.contains(key) {
                continue;
            }
            if stop.load(Ordering::Relaxed)
                || !keep(&mut p, "album", key.clone(), 0, script.album(key, &effective))
            {
                return p;
            }
        }
    }
    if script.scores.artist {
        for key in world.index.artists.keys() {
            if done("artist", key).is_some() && !artists.contains(key) {
                continue;
            }
            if stop.load(Ordering::Relaxed)
                || !keep(&mut p, "artist", key.clone(), 0, script.artist(key, &effective))
            {
                return p;
            }
        }
    }
    if !out.is_empty() && !send(Out::Others(out)) {
        return p;
    }
    p.drifting = script.drifting();
    p.finished = true;
    p
}

/// Bring one member's scores up to date. Returns how many listens were scored.
pub async fn run(
    db: &Arc<Database>,
    row: &ScriptRow,
    limits: Limits,
    stop: Arc<AtomicBool>,
) -> anyhow::Result<u64> {
    let _turn = super::TURN.acquire().await?;
    let uid = row.user_id;
    let tag = row.tag();
    let world = Arc::new(db.script_world(uid, db.zone_of(uid).await).await?);
    let seen = world.listens.iter().map(|l| l.id).max().unwrap_or(0);
    let (tx, mut rx) = tokio::sync::mpsc::channel::<Out>(4);
    let task = {
        let row = row.clone();
        tokio::task::spawn_blocking(move || {
            pass(&row, world, limits, &stop, &|o| tx.blocking_send(o).is_ok())
        })
    };
    while let Some(o) = rx.recv().await {
        match o {
            Out::Listens(v) => db.save_listen_scores(uid, &tag, &v).await?,
            Out::Others(v) => db.save_custom_scores(uid, &tag, &v).await?,
        }
    }
    let p = task.await?;
    if p.finished {
        db.prune_custom_scores(uid, &tag, row.scores()).await?;
    }
    let status = if p.paused { "paused" } else { "active" };
    let kept = db
        .end_script_pass(row, p.finished, seen, p.drifting, p.failures, p.error.as_deref(), status)
        .await?;
    if !kept && db.user_script(uid).await?.is_none() {
        // Removed while it ran: nothing it wrote may stay.
        db.clear_custom_scores(uid).await?;
        return Ok(0);
    }
    if p.paused {
        warn!("🎚️ User {uid}'s scoring script is paused: it failed {MAX_FAILURES} times in a row");
        db.clear_custom_scores(uid).await?;
    } else if !p.sessions.is_empty() {
        let ids: Vec<i64> = p.sessions.into_iter().collect();
        // One statement beats thousands once most of the history moved.
        db.refresh_session_scores(uid, (ids.len() < 200).then_some(&ids)).await?;
    }
    Ok(p.listens)
}

/// One look at every script.
pub async fn tick(
    db: &Arc<Database>,
    limits: Limits,
    stop: &Arc<AtomicBool>,
) -> anyhow::Result<()> {
    for mut row in db.user_scripts().await? {
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        let uid = row.user_id;
        if !super::policy().allows(row.allowed) {
            if row.done.is_some() || row.seen > 0 {
                info!("🎚️ User {uid} may no longer use a scoring script");
                db.clear_custom_scores(uid).await?;
            }
            continue;
        }
        if row.status != "active" {
            continue;
        }
        if row.drifting && row.done.is_some() {
            let now = chrono::Utc::now().with_timezone(&db.zone_of(uid).await);
            let day = now.format("%Y-%m-%d").to_string();
            // The day it was put in use counts as its first night.
            let last = row.run_on.clone().unwrap_or_else(|| {
                chrono::DateTime::from_timestamp(row.updated_at, 0)
                    .map(|t| t.with_timezone(&now.timezone()).format("%Y-%m-%d").to_string())
                    .unwrap_or_default()
            });
            if now.hour() >= NIGHT_HOUR && last < day {
                db.begin_script_night(uid, &day).await?;
                row.run += 1;
                row.run_on = Some(day);
            }
        }
        if !db.script_has_work(&row).await? {
            continue;
        }
        match run(db, &row, limits, stop.clone()).await {
            Ok(0) => {}
            Ok(n) => info!("🎚️ Scored {n} listens with user {uid}'s own script"),
            Err(e) => warn!("🎚️ Could not run user {uid}'s scoring script: {e}"),
        }
    }
    Ok(())
}

/// Not on a replica, which must stay a copy of what it was given (#177).
pub fn spawn(
    db: Arc<Database>,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        if crate::replica::is_replica() {
            return;
        }
        let stop = Arc::new(AtomicBool::new(false));
        let limits = Limits::for_host();
        let watch = {
            let (stop, mut shutdown) = (stop.clone(), shutdown.clone());
            tokio::spawn(async move {
                let _ = shutdown.wait_for(|s| *s).await;
                stop.store(true, Ordering::Relaxed);
            })
        };
        while !*shutdown.borrow() {
            if let Err(e) = tick(&db, limits, &stop).await {
                warn!("🎚️ Could not look at the scoring scripts: {e}");
            }
            tokio::select! {
                _ = tokio::time::sleep(TICK) => {}
                _ = WAKE.notified() => tokio::time::sleep(SETTLE).await,
                _ = shutdown.changed() => break,
            }
        }
        watch.abort();
    })
}
