//! Sittings, kept up to date in the background (#102).
//!
//! `scrobbles.session_id` is a **cache** of a grouping that is fully derived
//! from three things: the listens' own times, the user's gap, and the hand edits
//! in `session_edges`. Nothing else decides it, so it can always be rebuilt and
//! a rebuild loses nothing. The rules themselves are in [`crate::sittings`];
//! this file keeps the cache in step with them without ever holding the
//! database for long.
//!
//! **What changed is recorded in the same write that changed it.** Triggers on
//! `scrobbles` (see `migrate.rs`, one for each backend) mark the hour of every
//! listen inserted, deleted, or moved in time, length, skip or device. A mark is
//! `(user_id, hour)` with a counter `seq` that every touch bumps, so a 30,000
//! listen import leaves one row per hour rather than one per listen, and a
//! writer can never forget to say it changed something.
//!
//! **One settler drains the marks**, newest hour first so the part of the
//! history people look at settles first:
//!
//! 1. Read the marks and their `seq`, then read a stretch of the timeline
//!    around the newest one — from the nearest boundary before it to the
//!    nearest after, where a boundary is one no earlier listen could bridge.
//!    No lock is held for any of the reading.
//! 2. Group it in Rust ([`crate::sittings::group`]).
//! 3. One short write transaction: move only the listens whose sitting
//!    changed, recompute only the sittings touched, and delete each mark **only
//!    if its `seq` is still the one read**. A listen that changed while this
//!    ran bumped the counter, so its mark survives and the next pass sees the
//!    new state. That compare-and-delete is the whole concurrency argument, on
//!    both backends.
//!
//! Each transaction carries at most about [`SETTLE_BATCH`] moved listens, or
//! as many stretches of history where none did, and the background loop leaves the lock free for [`SETTLE_PAUSE`] between them:
//! the shape #87 settled on for `rebuild_sessions`, which this replaces.

use super::*;
use crate::sittings::{self, Listen, Mark, Sitting};

/// Bump to regroup every history at the next start, when the rules in
/// [`crate::sittings`] change. Recorded per user in `session_grouping`.
///
/// 1 — v0.138.0: derived sittings (#102).
pub const GROUPING_VERSION: i64 = 1;

/// About how many listens one settle transaction moves before committing, and
/// how many stretches it settles when few of them move.
pub const SETTLE_BATCH: usize = 200;
/// How long the background settler leaves the write lock free between
/// transactions. SQLite's busy handler sleeps at most 100 ms between tries, so
/// anyone waiting gets a turn. The figure #87 measured for the rebuild.
pub const SETTLE_PAUSE: Duration = Duration::from_millis(120);
/// The pause between batches while a bulk import is writing (#177).
const SETTLE_PAUSE_DURING_IMPORT: Duration = Duration::from_secs(2);
/// How long the settler waits for a burst of writes to finish before it runs.
const SETTLE_DEBOUNCE: Duration = Duration::from_millis(800);
/// …but never longer than this, so a steady stream still settles.
const SETTLE_DEBOUNCE_MAX: Duration = Duration::from_secs(5);
/// The safety net when nothing nudged: a read of an almost always empty table.
const SETTLE_TICK: Duration = Duration::from_secs(2);
/// How many marks one pass reads. A full regroup of a large history has tens of
/// thousands; a pass only needs enough to fill a batch.
const MARKS_PER_PASS: i64 = 4000;
/// How far either side of a marked hour the first read reaches. Doubled until
/// it finds real boundaries.
const FIRST_REACH_SECS: i64 = 6 * 3600;

/// What the settler holds between calls: the nudge, and the lock that keeps two
/// settles of one database from interleaving their writes (the background loop
/// and an edit settling its own stretch inline).
#[derive(Default)]
pub struct SettleState {
    wake: tokio::sync::Notify,
    lock: tokio::sync::Mutex<()>,
}

/// What one call to [`Database::settle_sessions`] did.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Settled {
    /// Marked hours cleared.
    pub hours: usize,
    /// Listens whose sitting changed.
    pub moved: usize,
    /// Whether marks remain for this user.
    pub more: bool,
}

/// One planned stretch of timeline.
///
/// The stretches of one pass **tile**: each older one is clipped at the left
/// edge of the newer one, which is a real boundary, so no listen is planned
/// twice. Two stretches for neighbouring hours would otherwise both hold the
/// sitting that crosses the hour line.
struct Plan {
    /// Timestamps the stretch covers, `[left, right)`. Infinite at the ends of a
    /// history.
    left: i64,
    right: i64,
    groups: Vec<PlannedGroup>,
}

/// Whether the stretches together cover `[a, b)`.
fn covered(plans: &[Plan], a: i64, b: i64) -> bool {
    let mut spans: Vec<(i64, i64)> = plans.iter().map(|p| (p.left, p.right)).collect();
    spans.sort_unstable();
    let mut reach: Option<(i64, i64)> = None;
    for (l, r) in spans {
        reach = match reach {
            Some((cl, cr)) if l <= cr => Some((cl, cr.max(r))),
            Some((cl, cr)) if cl <= a && b <= cr => return true,
            _ => Some((l, r)),
        };
    }
    reach.is_some_and(|(cl, cr)| cl <= a && b <= cr)
}

/// The start and end of an hour mark, saturating at the ends of time.
fn hour_span(hour: i64) -> (i64, i64) {
    (hour.saturating_mul(3600), hour.saturating_add(1).saturating_mul(3600))
}

struct PlannedGroup {
    identity: Option<i64>,
    absorbs: Vec<i64>,
    /// The group's first listen, for a new sitting's row.
    started_at: i64,
    device_id: Option<i64>,
    chain_id: Option<i64>,
    context: Option<String>,
    /// Listens to point at this group, with the sitting each is in now.
    moving: Vec<(i64, Option<i64>)>,
}

impl PlannedGroup {
    fn changed(&self) -> bool {
        self.identity.is_none() || !self.moving.is_empty() || !self.absorbs.is_empty()
    }
}

type WindowRow =
    (i64, i64, Option<i64>, Option<i64>, Option<i64>, Option<String>, Option<i64>, Option<String>);

impl Database {
    /// The nudge the settler waits on. Anything that writes listens may call
    /// [`Self::nudge_sessions`]; the triggers make it a matter of speed, not of
    /// correctness — the settler also looks on its own every two seconds.
    pub fn nudge_sessions(&self) {
        self.settle.wake.notify_one();
    }

    /// The gap this user's sittings are grouped by, in seconds.
    ///
    /// The `session_gap_secs` preference, or the default. Not clamped here:
    /// the API keeps it between [`sittings::MIN_GAP_SECS`] and
    /// [`sittings::MAX_GAP_SECS`], and tests reach outside that on purpose.
    pub async fn session_gap(&self, user_id: i64) -> Result<i64, sqlx::Error> {
        let prefs = self.get_preferences(user_id).await?;
        Ok(prefs
            .get("session_gap_secs")
            .and_then(|v| v.as_i64())
            .filter(|g| *g > 0)
            .unwrap_or(sittings::DEFAULT_GAP_SECS))
    }

    /// Mark the hours of these timestamps as needing a settle. For changes the
    /// triggers cannot see: hand edits and the gap.
    pub async fn mark_session_hours(
        &self,
        user_id: i64,
        timestamps: &[i64],
    ) -> Result<(), sqlx::Error> {
        let mut hours: Vec<i64> = timestamps.iter().map(|t| t.div_euclid(3600)).collect();
        hours.sort_unstable();
        hours.dedup();
        for h in hours {
            Self::mark_hour_on(&self.pool, user_id, h).await?;
        }
        self.nudge_sessions();
        Ok(())
    }

    async fn mark_hour_on<'e, E>(conn: E, user_id: i64, hour: i64) -> Result<(), sqlx::Error>
    where
        E: sqlx::Executor<'e, Database = Db>,
    {
        sqlx::query(&crate::sql!(
            "INSERT INTO session_dirty (user_id, hour, seq) VALUES (?, ?, 1)
             ON CONFLICT (user_id, hour) DO UPDATE SET seq = session_dirty.seq + 1"
        ))
        .bind(user_id)
        .bind(hour)
        .execute(conn)
        .await?;
        Ok(())
    }

    /// Mark a whole history for regrouping: after a change of gap, at the first
    /// start on a new grouping version, or when asked to.
    ///
    /// Two statements and no transaction: each marks a set of hours, and the
    /// settler is happy to start on the first set before the second lands.
    /// Also tidies what a regroup would not reach: sittings with no listens
    /// left, and marks on listens that no longer exist.
    pub async fn mark_all_sessions(&self, user_id: i64) -> Result<(), sqlx::Error> {
        sqlx::query(&crate::sql!(
            "INSERT INTO session_dirty (user_id, hour, seq)
             SELECT DISTINCT user_id, timestamp / 3600, 1 FROM scrobbles
              WHERE user_id = ? AND skipped = FALSE
             ON CONFLICT (user_id, hour) DO UPDATE SET seq = session_dirty.seq + 1"
        ))
        .bind(user_id)
        .execute(&self.pool)
        .await?;
        // A skip filed in a sitting before v0.71.0 still holds it open.
        sqlx::query(&crate::sql!(
            "INSERT INTO session_dirty (user_id, hour, seq)
             SELECT DISTINCT user_id, timestamp / 3600, 1 FROM scrobbles
              WHERE user_id = ? AND skipped = TRUE AND session_id IS NOT NULL
             ON CONFLICT (user_id, hour) DO UPDATE SET seq = session_dirty.seq + 1"
        ))
        .bind(user_id)
        .execute(&self.pool)
        .await?;
        sqlx::query(&crate::sql!(
            "DELETE FROM sessions WHERE user_id = ?
                AND NOT EXISTS (SELECT 1 FROM scrobbles WHERE scrobbles.session_id = sessions.id)"
        ))
        .bind(user_id)
        .execute(&self.pool)
        .await?;
        sqlx::query(&crate::sql!(
            "DELETE FROM session_edges WHERE user_id = ?
                AND NOT EXISTS (SELECT 1 FROM scrobbles WHERE scrobbles.id = session_edges.scrobble_id)"
        ))
        .bind(user_id)
        .execute(&self.pool)
        .await?;
        self.nudge_sessions();
        Ok(())
    }

    /// At startup: regroup every history not yet grouped by the current rules.
    ///
    /// The first start of v0.138.0 does this for everyone, which is also what
    /// links the listens polled sources were never giving a sitting (10,221 Plex
    /// listens on the household instance). It only marks; the settler does the
    /// work in the background after the server is already answering.
    pub async fn adopt_session_grouping(&self) -> Result<usize, sqlx::Error> {
        let stale: Vec<(i64,)> = sqlx::query_as(&crate::sql!(
            "SELECT u.id FROM users u
               LEFT JOIN session_grouping g ON g.user_id = u.id
              WHERE g.version IS NULL OR g.version < ?"
        ))
        .bind(GROUPING_VERSION)
        .fetch_all(&self.pool)
        .await?;
        for (uid,) in &stale {
            self.mark_all_sessions(*uid).await?;
            sqlx::query(&crate::sql!(
                "INSERT INTO session_grouping (user_id, version, updated_at) VALUES (?, ?, ?)
                 ON CONFLICT (user_id) DO UPDATE SET version = excluded.version,
                                                    updated_at = excluded.updated_at"
            ))
            .bind(uid)
            .bind(GROUPING_VERSION)
            .bind(Self::now_secs())
            .execute(&self.pool)
            .await?;
        }
        Ok(stale.len())
    }

    /// Users with marks waiting.
    pub async fn users_with_unsettled_sessions(&self) -> Result<Vec<i64>, sqlx::Error> {
        sqlx::query_scalar(&crate::sql!(
            "SELECT DISTINCT user_id FROM session_dirty ORDER BY user_id"
        ))
        .fetch_all(&self.pool)
        .await
    }

    /// How many marked hours this user has waiting. Zero means every listen is
    /// in its sitting.
    pub async fn unsettled_session_hours(&self, user_id: i64) -> Result<i64, sqlx::Error> {
        sqlx::query_scalar(&crate::sql!("SELECT COUNT(*) FROM session_dirty WHERE user_id = ?"))
            .bind(user_id)
            .fetch_one(&self.pool)
            .await
    }

    /// Settle until nothing is marked: for tests and `rebuild_sessions`. The
    /// background loop takes one batch at a time instead, and an edit settles
    /// only its own hours (`settle_session_hours`).
    #[cfg(test)]
    pub async fn settle_sessions_now(&self, user_id: i64) -> Result<Settled, sqlx::Error> {
        let mut total = Settled::default();
        loop {
            let s = self.settle_sessions(user_id, SETTLE_BATCH, None).await?;
            total.hours += s.hours;
            total.moved += s.moved;
            if !s.more || (s.hours == 0 && s.moved == 0) {
                total.more = s.more;
                return Ok(total);
            }
        }
    }

    /// Settle the hours these timestamps fall in, and nothing else. What an edit
    /// calls before answering, so its result is already true when the page
    /// reloads — without waiting on a regroup of the whole history that might
    /// be running at the same time.
    pub async fn settle_session_hours(
        &self,
        user_id: i64,
        timestamps: &[i64],
    ) -> Result<Settled, sqlx::Error> {
        let hours: Vec<i64> = timestamps.iter().map(|t| t.div_euclid(3600)).collect();
        let mut total = Settled::default();
        // Two rounds: a write can mark the hours of listens it moved out of a
        // sitting that reached past the stretch, and those belong to this edit.
        for _ in 0..4 {
            let s = self.settle_sessions(user_id, usize::MAX, Some(&hours)).await?;
            total.hours += s.hours;
            total.moved += s.moved;
            total.more = s.more;
            if s.hours == 0 {
                break;
            }
        }
        Ok(total)
    }

    /// One settle pass for one user: plan stretches from the newest mark back
    /// until about `budget` listens would move, then write them in one
    /// transaction. `only` restricts it to those hours.
    pub async fn settle_sessions(
        &self,
        user_id: i64,
        budget: usize,
        only: Option<&[i64]>,
    ) -> Result<Settled, sqlx::Error> {
        let _guard = self.settle.lock.lock().await;
        let gap = self.session_gap(user_id).await?;

        // Marks first, listens after: a change landing between the two reads
        // bumps a counter already read, so its mark outlives this pass.
        let marks: Vec<(i64, i64)> = sqlx::query_as(&crate::sql!(
            "SELECT hour, seq FROM session_dirty WHERE user_id = ? ORDER BY hour DESC LIMIT ?"
        ))
        .bind(user_id)
        .bind(MARKS_PER_PASS)
        .fetch_all(&self.pool)
        .await?;
        if marks.is_empty() {
            return Ok(Settled::default());
        }

        let bounds: Option<(Option<i64>, Option<i64>)> = sqlx::query_as(&crate::sql!(
            "SELECT MIN(timestamp), MAX(timestamp) FROM scrobbles WHERE user_id = ? AND skipped = FALSE"
        ))
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await?;
        let bounds = match bounds {
            Some((Some(a), Some(b))) => Some((a, b)),
            _ => None,
        };

        let mut plans: Vec<Plan> = Vec::new();
        let mut moving = 0usize;
        let mut done = Settled::default();

        for &(hour, _) in &marks {
            if only.is_some_and(|o| !o.contains(&hour)) {
                continue;
            }
            let (a, b) = hour_span(hour);
            if covered(&plans, a, b) {
                continue;
            }
            // Marks are newest first, so the last stretch planned has the
            // smallest left edge: clip at it.
            let clip = plans.last().map(|p| p.left);
            let plan = self.plan_stretch(user_id, hour, gap, bounds, clip).await?;
            moving += plan.groups.iter().map(|g| g.moving.len()).sum::<usize>();
            let everything = plan.left == i64::MIN && plan.right == i64::MAX;
            plans.push(plan);
            // A stretch costs its reads and writes even when nothing in it
            // moves. Unless it counts too, a regroup that changes nothing is one
            // transaction over every mark read: seconds of write lock on a large
            // history, and a delete beside it answered "database is locked".
            if moving.max(plans.len()) >= budget || everything {
                break;
            }
        }
        if !plans.is_empty() {
            let w = self.write_plans(user_id, plans, &marks).await?;
            done.hours += w.0;
            done.moved += w.1;
        }
        done.more = self.unsettled_session_hours(user_id).await? > 0;
        Ok(done)
    }

    /// Read the stretch of timeline around a marked hour and group it.
    async fn plan_stretch(
        &self,
        user_id: i64,
        hour: i64,
        gap: i64,
        bounds: Option<(i64, i64)>,
        clip: Option<i64>,
    ) -> Result<Plan, sqlx::Error> {
        let Some((first_ts, last_ts)) = bounds else {
            // No listens at all: every mark is settled by clearing what is left.
            return Ok(Plan { left: i64::MIN, right: i64::MAX, groups: Vec::new() });
        };

        let (a, b) = hour_span(hour);
        let mut reach = FIRST_REACH_SECS.max(gap + sittings::DURATION_CAP_SECS + 3600);
        loop {
            // At its widest it reads everything: a listen stored with a time no
            // calendar holds is then still inside it, and this loop ends.
            let (lo, hi) = if reach == i64::MAX {
                (i64::MIN, i64::MAX)
            } else {
                (a.saturating_sub(reach), b.saturating_add(reach))
            };
            let covers_start = lo <= first_ts;
            let covers_end = hi >= last_ts;
            let rows = self.read_window(user_id, lo, hi).await?;
            let listens: Vec<Listen> = rows
                .iter()
                .map(|r| Listen {
                    id: r.0,
                    ts: r.1,
                    duration: r.2,
                    device_id: r.3,
                    session_id: r.6,
                    mark: r.7.as_deref().and_then(Mark::parse),
                })
                .collect();
            let opening = sittings::opens(&listens, gap);
            let n = listens.len();
            // A boundary is a timestamp, so one shared with the listen before it
            // (a cut or a device change in the same second) cannot be one.
            let edge =
                |i: usize| opening[i].is_some() && (i == 0 || listens[i - 1].ts < listens[i].ts);

            // The last real boundary at or before the hour.
            let left = (0..n)
                .rev()
                .find(|&i| {
                    listens[i].ts <= a
                        && edge(i)
                        && sittings::certain(&listens, &opening, i, lo, covers_start, gap)
                })
                .or_else(|| {
                    (covers_start && listens.first().is_none_or(|l| l.ts > a)).then_some(0)
                });
            let Some(i_l) = left else {
                reach = reach.saturating_mul(2);
                continue;
            };
            // The first boundary after it. Everything from the left boundary on
            // is far enough inside the window to be certain.
            let right = (i_l + 1..n).find(|&i| listens[i].ts >= b && edge(i));
            let i_r = match right {
                Some(i) => i,
                None if covers_end => n,
                None => {
                    reach = reach.saturating_mul(2);
                    continue;
                }
            };
            // Stop where the newer stretch of this pass begins: its left edge is
            // a real boundary, and what lies beyond it is planned already.
            let (i_r, clipped) = match clip {
                Some(c) if i_r == n || listens[i_r].ts > c => {
                    ((i_l..n).find(|&i| listens[i].ts >= c).unwrap_or(n), true)
                }
                _ => (i_r, false),
            };

            let left_ts =
                if (i_l == 0 && covers_start) || n == 0 { i64::MIN } else { listens[i_l].ts };
            let right_ts = match clip {
                Some(c) if clipped => c,
                _ if i_r == n => i64::MAX,
                _ => listens[i_r].ts,
            };
            if n == 0 || i_l >= i_r {
                return Ok(Plan {
                    left: left_ts,
                    right: right_ts.max(left_ts),
                    groups: Vec::new(),
                });
            }

            let stretch = &listens[i_l..i_r];
            let mut opening = opening[i_l..i_r].to_vec();
            opening[0] = Some(sittings::Opening::First);
            let sittings_here = self.sittings_of(user_id, stretch).await?;
            let groups = sittings::group(stretch, &opening, &sittings_here)
                .into_iter()
                .map(|g| {
                    let first = g.listens[0];
                    let row = &rows[i_l + first];
                    PlannedGroup {
                        identity: g.identity,
                        absorbs: g.absorbs,
                        started_at: row.1,
                        device_id: row.3,
                        chain_id: row.4,
                        context: row.5.clone(),
                        moving: g
                            .listens
                            .iter()
                            .map(|&i| &stretch[i])
                            .filter(|l| g.identity.is_none() || l.session_id != g.identity)
                            .map(|l| (l.id, l.session_id))
                            .collect(),
                    }
                })
                .collect();
            return Ok(Plan { left: left_ts, right: right_ts, groups });
        }
    }

    async fn read_window(
        &self,
        user_id: i64,
        lo: i64,
        hi: i64,
    ) -> Result<Vec<WindowRow>, sqlx::Error> {
        sqlx::query_as(&crate::sql!(
            "SELECT s.id, s.timestamp, s.duration, s.device_id, s.chain_id, s.listening_context,
                    s.session_id, e.kind
               FROM scrobbles s
               LEFT JOIN session_edges e ON e.scrobble_id = s.id AND e.user_id = s.user_id
              WHERE s.user_id = ? AND s.skipped = FALSE AND s.timestamp >= ? AND s.timestamp <= ?
              ORDER BY s.timestamp, s.id"
        ))
        .bind(user_id)
        .bind(lo)
        .bind(hi)
        .fetch_all(&self.pool)
        .await
    }

    /// What grouping needs to know about each sitting a listen in the stretch is
    /// in: its earliest listen anywhere, and whether the user has kept it.
    async fn sittings_of(
        &self,
        user_id: i64,
        stretch: &[Listen],
    ) -> Result<HashMap<i64, Sitting>, sqlx::Error> {
        let mut ids: Vec<i64> = stretch.iter().filter_map(|l| l.session_id).collect();
        ids.sort_unstable();
        ids.dedup();
        let mut out = HashMap::with_capacity(ids.len());
        for id in ids {
            let meta: Option<(Option<String>, Option<String>, bool)> =
                sqlx::query_as(&crate::sql!(
                    "SELECT s.title, s.notes,
                        EXISTS (SELECT 1 FROM spools p WHERE p.session_uuid = s.uuid)
                   FROM sessions s WHERE s.id = ? AND s.user_id = ?"
                ))
                .bind(id)
                .bind(user_id)
                .fetch_optional(&self.pool)
                .await?;
            let Some((title, notes, handed_over)) = meta else { continue };
            let first: Option<(i64, i64)> = sqlx::query_as(&crate::sql!(
                "SELECT timestamp, id FROM scrobbles
                  WHERE session_id = ? AND skipped = FALSE
                  ORDER BY timestamp, id LIMIT 1"
            ))
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
            let Some(first) = first else { continue };
            let filled = |s: &Option<String>| s.as_deref().is_some_and(|t| !t.trim().is_empty());
            out.insert(
                id,
                Sitting { id, first, kept: filled(&title) || filled(&notes) || handed_over },
            );
        }
        Ok(out)
    }

    /// Write planned stretches in one transaction. Returns (marks cleared,
    /// listens moved).
    async fn write_plans(
        &self,
        user_id: i64,
        plans: Vec<Plan>,
        marks: &[(i64, i64)],
    ) -> Result<(usize, usize), sqlx::Error> {
        let mut tx = crate::db::begin_write(&self.pool).await?;
        // Two Tapedecks on one Postgres database settle one user at a time.
        // SQLite has one writer already.
        #[cfg(feature = "postgres")]
        sqlx::query(&crate::sql!("SELECT pg_advisory_xact_lock(102, CAST(? AS INTEGER))"))
            .bind(user_id)
            .execute(&mut *tx)
            .await?;

        let now = Self::now_secs();
        let mut touched: HashSet<i64> = HashSet::new();
        // The touched sittings this write certainly changed: created, renamed
        // into, absorbing or absorbed, gaining or losing a listen. The rest of
        // `touched` is recomputed in case a delete emptied it, and keeps its
        // `updated_at` unless an aggregate moved — or a regroup that changes
        // nothing would make every sitting's statistics stale.
        let mut changed: HashSet<i64> = HashSet::new();
        let (mut cleared, mut moved) = (0usize, 0usize);

        for plan in &plans {
            for g in plan.groups.iter().filter(|g| g.changed()) {
                let sid = match g.identity {
                    Some(sid) => {
                        sqlx::query(&crate::sql!(
                            "UPDATE sessions SET device_id = ?, chain_id = ?, listening_context = ?
                              WHERE id = ? AND user_id = ?"
                        ))
                        .bind(g.device_id)
                        .bind(g.chain_id)
                        .bind(g.context.as_deref().unwrap_or("unknown"))
                        .bind(sid)
                        .bind(user_id)
                        .execute(&mut *tx)
                        .await?;
                        sid
                    }
                    None => {
                        sqlx::query_scalar(&crate::sql!(
                        "INSERT INTO sessions (user_id, device_id, chain_id, started_at, ended_at,
                                track_count, total_duration, listening_context, uuid, updated_at)
                             VALUES (?, ?, ?, ?, ?, 0, 0, ?, ?, ?) RETURNING id"
                    ))
                        .bind(user_id)
                        .bind(g.device_id)
                        .bind(g.chain_id)
                        .bind(g.started_at)
                        .bind(g.started_at)
                        .bind(g.context.as_deref().unwrap_or("unknown"))
                        .bind(new_uuid())
                        .bind(now)
                        .fetch_one(&mut *tx)
                        .await?
                    }
                };
                touched.insert(sid);
                changed.insert(sid);
                // A sitting that lost to the elder hands over its name and notes
                // where the survivor has none — what a merge by hand did.
                for a in &g.absorbs {
                    sqlx::query(&crate::sql!(
                        "UPDATE sessions SET
                            title = COALESCE(title, (SELECT title FROM sessions WHERE id = ? AND user_id = ?)),
                            notes = COALESCE(notes, (SELECT notes FROM sessions WHERE id = ? AND user_id = ?))
                          WHERE id = ? AND user_id = ?"
                    ))
                    .bind(a)
                    .bind(user_id)
                    .bind(a)
                    .bind(user_id)
                    .bind(sid)
                    .bind(user_id)
                    .execute(&mut *tx)
                    .await?;
                    touched.insert(*a);
                    changed.insert(*a);
                }
                for chunk in g.moving.chunks(SESSION_LINK_CHUNK) {
                    touched.extend(chunk.iter().filter_map(|(_, from)| *from));
                    changed.extend(chunk.iter().filter_map(|(_, from)| *from));
                    let placeholders = vec!["?"; chunk.len()].join(",");
                    // `+user_id`: see `rebuild_sessions`' history in #87 — without
                    // it SQLite answers the ownership check from the time index
                    // and reads the whole history per statement.
                    let sql = format!(
                        "UPDATE scrobbles SET session_id = ? WHERE +user_id = ? AND id IN ({placeholders})"
                    );
                    let stmt = crate::sql!(&sql);
                    let mut q = sqlx::query(&stmt).bind(sid).bind(user_id);
                    for (id, _) in chunk {
                        q = q.bind(id);
                    }
                    q.execute(&mut *tx).await?;
                    moved += chunk.len();
                }
            }

            // A sitting whose span overlaps the stretch is recomputed even when
            // no listen in it moved: a delete takes its listen away without
            // leaving anything here that names it, and recomputing an emptied
            // sitting deletes it.
            let spanning: Vec<i64> = sqlx::query_scalar(&crate::sql!(
                "SELECT id FROM sessions
                  WHERE user_id = ? AND started_at < ? AND COALESCE(ended_at, started_at) >= ?"
            ))
            .bind(user_id)
            .bind(plan.right)
            .bind(plan.left)
            .fetch_all(&mut *tx)
            .await?;
            touched.extend(spanning);

            // Skips are never in a sitting.
            let skipped_in: Vec<i64> = sqlx::query_scalar(&crate::sql!(
                "SELECT DISTINCT session_id FROM scrobbles
                  WHERE user_id = ? AND skipped = TRUE AND session_id IS NOT NULL
                    AND timestamp >= ? AND timestamp < ?"
            ))
            .bind(user_id)
            .bind(plan.left)
            .bind(plan.right)
            .fetch_all(&mut *tx)
            .await?;
            if !skipped_in.is_empty() {
                touched.extend(skipped_in.iter().copied());
                changed.extend(skipped_in);
                sqlx::query(&crate::sql!(
                    "UPDATE scrobbles SET session_id = NULL
                      WHERE user_id = ? AND skipped = TRUE AND session_id IS NOT NULL
                        AND timestamp >= ? AND timestamp < ?"
                ))
                .bind(user_id)
                .bind(plan.left)
                .bind(plan.right)
                .execute(&mut *tx)
                .await?;
            }
        }

        // A sitting touched here that still has a listen outside every stretch
        // written reached across a boundary that is real now. Mark that
        // listen's hour, so the next pass gives it a sitting of its own.
        //
        // By the listen's own time, not by its hour: a sitting that crosses an
        // hour line lies wholly inside one stretch while neither hour is wholly
        // inside it, and judging by hours had the two hours re-marking each
        // other for ever.
        let mut remark: HashSet<i64> = HashSet::new();
        for sid in &touched {
            let times: Vec<i64> = sqlx::query_scalar(&crate::sql!(
                "SELECT timestamp FROM scrobbles WHERE session_id = ? AND skipped = FALSE"
            ))
            .bind(sid)
            .fetch_all(&mut *tx)
            .await?;
            for ts in times {
                if !plans.iter().any(|p| p.left <= ts && ts < p.right) {
                    remark.insert(ts.div_euclid(3600));
                }
            }
        }
        for h in remark {
            Self::mark_hour_on(&mut *tx, user_id, h).await?;
        }

        if plans.iter().any(|p| p.left == i64::MIN && p.right == i64::MAX && p.groups.is_empty()) {
            // No listens left at all.
            sqlx::query(&crate::sql!(
                "DELETE FROM sessions WHERE user_id = ?
                    AND NOT EXISTS (SELECT 1 FROM scrobbles WHERE scrobbles.session_id = sessions.id)"
            ))
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        }

        for sid in &touched {
            Self::recompute_session_on(&mut tx, *sid, changed.contains(sid)).await?;
        }

        // Compare-and-delete: a mark whose counter moved since it was read
        // stays, and the next pass looks again.
        for (hour, seq) in marks {
            let (a, b) = hour_span(*hour);
            if covered(&plans, a, b) {
                let res = sqlx::query(&crate::sql!(
                    "DELETE FROM session_dirty WHERE user_id = ? AND hour = ? AND seq = ?"
                ))
                .bind(user_id)
                .bind(hour)
                .bind(seq)
                .execute(&mut *tx)
                .await?;
                cleared += res.rows_affected() as usize;
            }
        }
        tx.commit().await?;
        Ok((cleared, moved))
    }

    // ── Hand edits ───────────────────────────────────────────────────────────

    /// Fold sessions into one.
    ///
    /// A **join** mark on every listen after the first, from the earliest
    /// sitting's first listen to the latest one's last: "these are one sitting"
    /// whatever the gap, now or after it changes. Anything in between is folded
    /// in too — a sitting is contiguous. The elder rule keeps the **earliest**
    /// session's id and uuid, and the others hand over a name and notes where
    /// the survivor has none.
    ///
    /// Ownership is checked for every id before anything is written, so a
    /// request naming someone else's session changes nothing.
    pub async fn merge_sessions(
        &self,
        user_id: i64,
        ids: &[i64],
    ) -> Result<Option<i64>, sqlx::Error> {
        let mut wanted: Vec<i64> = ids.to_vec();
        wanted.sort_unstable();
        wanted.dedup();
        if wanted.len() < 2 {
            return Ok(None);
        }
        let placeholders = vec!["?"; wanted.len()].join(",");
        let sql = format!(
            "SELECT id FROM sessions WHERE user_id = ? AND id IN ({placeholders}) ORDER BY started_at ASC, id ASC"
        );
        let stmt = crate::sql!(&sql);
        let mut q = sqlx::query_as::<_, (i64,)>(&stmt).bind(user_id);
        for id in &wanted {
            q = q.bind(id);
        }
        let owned = q.fetch_all(&self.pool).await?;
        if owned.len() != wanted.len() {
            return Ok(None);
        }
        let target = owned[0].0;

        let sql = format!(
            "SELECT MIN(timestamp), MAX(timestamp) FROM scrobbles
              WHERE user_id = ? AND skipped = FALSE AND session_id IN ({placeholders})"
        );
        let stmt = crate::sql!(&sql);
        let mut q = sqlx::query_as::<_, (Option<i64>, Option<i64>)>(&stmt).bind(user_id);
        for id in &wanted {
            q = q.bind(id);
        }
        let (Some(from), Some(to)) = q.fetch_one(&self.pool).await? else {
            return Ok(None);
        };

        let listens: Vec<(i64, i64)> = sqlx::query_as(&crate::sql!(
            "SELECT id, timestamp FROM scrobbles
              WHERE user_id = ? AND skipped = FALSE AND timestamp >= ? AND timestamp <= ?
              ORDER BY timestamp, id"
        ))
        .bind(user_id)
        .bind(from)
        .bind(to)
        .fetch_all(&self.pool)
        .await?;

        let mut tx = crate::db::begin_write(&self.pool).await?;
        for (id, _) in listens.iter().skip(1) {
            Self::set_edge_on(&mut tx, user_id, *id, Some(Mark::Join)).await?;
        }
        // The first listen must not keep a join of its own from an older merge
        // reaching further back — that would fold the sitting before it in too.
        // A cut there is fine and stays.
        if let Some((first, _)) = listens.first() {
            sqlx::query(&crate::sql!(
                "DELETE FROM session_edges WHERE user_id = ? AND scrobble_id = ? AND kind = 'join'"
            ))
            .bind(user_id)
            .bind(first)
            .execute(&mut *tx)
            .await?;
        }
        for (_, ts) in &listens {
            Self::mark_hour_on(&mut *tx, user_id, ts.div_euclid(3600)).await?;
        }
        tx.commit().await?;

        let stamps: Vec<i64> = listens.iter().map(|l| l.1).collect();
        self.settle_session_hours(user_id, &stamps).await?;
        Ok(Some(target))
    }

    /// Cut a session in two at `at_scrobble_id`, which opens the new one.
    ///
    /// A **cut** mark on that listen: it opens a sitting whatever the gap, now
    /// or later. The opening half keeps the id, the uuid, the name and the notes
    /// (the elder rule); the new half starts unnamed. Splitting at the first
    /// listen is a no-op — there is already a boundary there.
    pub async fn split_session(
        &self,
        user_id: i64,
        session_id: i64,
        at_scrobble_id: i64,
    ) -> Result<Option<i64>, sqlx::Error> {
        let listens = self.session_scrobbles(user_id, session_id).await?;
        let Some(pos) = listens.iter().position(|s| s.id == at_scrobble_id) else {
            return Ok(None);
        };
        if pos == 0 {
            return Ok(None);
        }
        let mut tx = crate::db::begin_write(&self.pool).await?;
        Self::set_edge_on(&mut tx, user_id, at_scrobble_id, Some(Mark::Cut)).await?;
        tx.commit().await?;
        let stamps: Vec<i64> = listens.iter().map(|l| l.timestamp).collect();
        self.mark_session_hours(user_id, &stamps).await?;
        self.settle_session_hours(user_id, &stamps).await?;

        let new_id: Option<i64> = sqlx::query_scalar(&crate::sql!(
            "SELECT session_id FROM scrobbles WHERE id = ? AND user_id = ?"
        ))
        .bind(at_scrobble_id)
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await?
        .flatten();
        Ok(new_id.filter(|n| *n != session_id))
    }

    async fn set_edge_on(
        tx: &mut sqlx::Transaction<'static, Db>,
        user_id: i64,
        scrobble_id: i64,
        mark: Option<Mark>,
    ) -> Result<(), sqlx::Error> {
        match mark {
            Some(m) => {
                sqlx::query(&crate::sql!(
                    "INSERT INTO session_edges (scrobble_id, user_id, kind, created_at) VALUES (?, ?, ?, ?)
                     ON CONFLICT (scrobble_id) DO UPDATE SET kind = excluded.kind,
                                                            created_at = excluded.created_at"
                ))
                .bind(scrobble_id)
                .bind(user_id)
                .bind(m.as_str())
                .bind(Self::now_secs())
                .execute(&mut **tx)
                .await?;
            }
            None => {
                sqlx::query(&crate::sql!(
                    "DELETE FROM session_edges WHERE scrobble_id = ? AND user_id = ?"
                ))
                .bind(scrobble_id)
                .bind(user_id)
                .execute(&mut **tx)
                .await?;
            }
        }
        Ok(())
    }

    /// Regroup a whole history by `gap_seconds`, now, and make that the user's
    /// gap. Returns (sittings, listens in them).
    ///
    /// **No longer destructive.** Hand edits are marks on edges and names stay
    /// on the sitting that opens with the same listen, so nothing the user did
    /// is lost. The background settler makes this unnecessary in normal use; it
    /// remains for tests; `POST /api/v1/sessions/rebuild` only marks.
    #[cfg(test)]
    pub async fn rebuild_sessions(
        &self,
        user_id: i64,
        gap_seconds: i64,
    ) -> Result<(u64, u64), sqlx::Error> {
        self.merge_preferences(user_id, &serde_json::json!({ "session_gap_secs": gap_seconds }))
            .await?;
        self.mark_all_sessions(user_id).await?;
        self.settle_sessions_now(user_id).await?;
        let sessions: i64 = sqlx::query_scalar(&crate::sql!(
            "SELECT COUNT(*) FROM sessions WHERE user_id = ? AND track_count > 0"
        ))
        .bind(user_id)
        .fetch_one(&self.pool)
        .await?;
        let linked = self.linked_listens(user_id).await?;
        info!("🧵 Regrouped {} listens into {} sittings for user {}", linked, sessions, user_id);
        Ok((sessions as u64, linked as u64))
    }

    /// Listens that are in a sitting.
    pub async fn linked_listens(&self, user_id: i64) -> Result<i64, sqlx::Error> {
        sqlx::query_scalar(&crate::sql!(
            "SELECT COUNT(*) FROM scrobbles WHERE user_id = ? AND skipped = FALSE AND session_id IS NOT NULL"
        ))
        .bind(user_id)
        .fetch_one(&self.pool)
        .await
    }

    /// Everything the gap preview reads: every listen in play order with its
    /// mark, title and artist.
    pub async fn session_preview_rows(
        &self,
        user_id: i64,
    ) -> Result<Vec<(Listen, String, String)>, sqlx::Error> {
        type PreviewRow =
            (i64, i64, Option<i64>, Option<i64>, Option<i64>, Option<String>, String, String);
        let rows: Vec<PreviewRow> =
            sqlx::query_as(&crate::sql!(
                "SELECT s.id, s.timestamp, s.duration, s.device_id, s.session_id, e.kind, s.title, s.artist
                   FROM scrobbles s
                   LEFT JOIN session_edges e ON e.scrobble_id = s.id AND e.user_id = s.user_id
                  WHERE s.user_id = ? AND s.skipped = FALSE
                  ORDER BY s.timestamp, s.id"
            ))
            .bind(user_id)
            .fetch_all(&self.pool)
            .await?;
        Ok(rows
            .into_iter()
            .map(|r| {
                (
                    Listen {
                        id: r.0,
                        ts: r.1,
                        duration: r.2,
                        device_id: r.3,
                        session_id: r.4,
                        mark: r.5.as_deref().and_then(Mark::parse),
                    },
                    r.6,
                    r.7,
                )
            })
            .collect())
    }

    /// Titles of the user's named sittings, by id. For the preview's "named
    /// sittings this would touch".
    pub async fn named_session_titles(
        &self,
        user_id: i64,
    ) -> Result<HashMap<i64, String>, sqlx::Error> {
        let rows: Vec<(i64, String)> = sqlx::query_as(&crate::sql!(
            "SELECT id, title FROM sessions WHERE user_id = ? AND title IS NOT NULL AND title <> ''"
        ))
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().collect())
    }
}

/// Run the settler until `shutdown` turns true.
///
/// Wakes on a nudge (after a short quiet period, so a burst settles once), or
/// every [`SETTLE_TICK`] on its own. Users take turns one batch at a time, so
/// one person's full regroup never holds up another's live listen.
pub fn spawn_settler(
    db: Arc<Database>,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        info!("🧵 Session settler running");
        loop {
            tokio::select! {
                _ = db.settle.wake.notified() => {
                    let until = tokio::time::Instant::now() + SETTLE_DEBOUNCE_MAX;
                    loop {
                        tokio::select! {
                            _ = db.settle.wake.notified() => {
                                if tokio::time::Instant::now() >= until { break; }
                            }
                            _ = tokio::time::sleep(SETTLE_DEBOUNCE) => break,
                            _ = shutdown.changed() => return,
                        }
                    }
                }
                _ = tokio::time::sleep(SETTLE_TICK) => {}
                _ = shutdown.changed() => return,
            }
            if *shutdown.borrow() {
                return;
            }
            let mut users = match db.users_with_unsettled_sessions().await {
                Ok(u) => u,
                Err(e) => {
                    warn!("🧵 Could not read the sessions waiting to settle: {e}");
                    continue;
                }
            };
            let mut moved_total = 0usize;
            while !users.is_empty() {
                let mut still = Vec::new();
                for uid in users {
                    if *shutdown.borrow() {
                        return;
                    }
                    match db.settle_sessions(uid, SETTLE_BATCH, None).await {
                        Ok(s) => {
                            moved_total += s.moved;
                            if s.more && (s.hours > 0 || s.moved > 0) {
                                still.push(uid);
                            }
                        }
                        Err(e) => warn!("🧵 Settling sessions for user {uid} failed: {e}"),
                    }
                }
                users = still;
                if !users.is_empty() {
                    // While an import writes, settle in slower steps rather
                    // than stopping (#177): live listens still find their
                    // sittings, and the import gets the write lock between.
                    let pause = if crate::engine::bulk::recent() {
                        SETTLE_PAUSE_DURING_IMPORT
                    } else {
                        SETTLE_PAUSE
                    };
                    tokio::time::sleep(pause).await;
                }
            }
            if moved_total > 0 {
                debug!("🧵 Settled {moved_total} listens into their sittings");
            }
        }
    })
}
