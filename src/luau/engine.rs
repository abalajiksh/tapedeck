//! Running a scoring script: the sandbox, the limits and the data API.
//!
//! The script sees tables and functions made here and nothing else. There is
//! no `os`, `io`, `require`, `loadstring`, randomness or clock: the same data
//! always gives the same numbers.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use chrono::{Datelike, TimeZone, Timelike};
use mlua::{
    Function, Lua, LuaOptions, LuaSerdeExt, MetaMethod, SerializeOptions, StdLib, Table, UserData,
    UserDataMethods, Value, VmState,
};

use super::world::{artist_key, Listen, Sitting, Thing, World};
use crate::scoring::Medium;

/// The data API a script is written against.
pub const API_VERSION: i64 = 1;
/// The longest script that is taken, in bytes.
pub const MAX_SOURCE: usize = 256 * 1024;
const BADGE_MAX: usize = 24;
const REASON_MAX: usize = 200;
const CHUNK: &str = "scoring.luau";

/// How much a script may use.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub prepare_time: Duration,
    pub prepare_memory: usize,
    pub score_time: Duration,
    pub score_memory: usize,
}

impl Limits {
    /// `prepare()` gets an eighth of the machine's memory, at most 512 MB, and
    /// 30 seconds, or 60 on fewer than four cores. A call to `score_*()` gets
    /// 2 ms and 4 MB everywhere.
    pub fn for_host() -> Limits {
        let kb = std::fs::read_to_string("/proc/meminfo").ok().and_then(|s| {
            let line = s.lines().find(|l| l.starts_with("MemTotal:"))?;
            line.split_whitespace().nth(1)?.parse::<usize>().ok()
        });
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
        Limits {
            prepare_time: Duration::from_secs(if cores >= 4 { 30 } else { 60 }),
            prepare_memory: (kb.unwrap_or(4 << 20) / 8 * 1024).min(512 << 20),
            score_time: Duration::from_millis(2),
            score_memory: 4 << 20,
        }
    }
}

/// What a script said about something.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Verdict {
    /// `None`: not scored.
    pub score: Option<f64>,
    pub badge: Option<String>,
    pub reason: Option<String>,
}

/// What went wrong, and where in the script.
#[derive(Debug, Clone, PartialEq, serde::Serialize, utoipa::ToSchema)]
pub struct Fault {
    pub error: String,
    /// The line of the script.
    pub line: Option<u32>,
}

impl Fault {
    fn new(error: impl Into<String>) -> Fault {
        Fault { error: error.into(), line: None }
    }

    fn from_lua(e: &mlua::Error) -> Fault {
        static AT: OnceLock<regex::Regex> = OnceLock::new();
        let at = AT.get_or_init(|| regex::Regex::new(r"scoring\.luau:(\d+): ?").unwrap());
        // The message alone: the trace below it names this server's own code.
        let all = match e {
            mlua::Error::CallbackError { cause, traceback } => format!("{cause}\n{traceback}"),
            e => e.to_string(),
        };
        let line = at.captures(&all).and_then(|c| c[1].parse().ok());
        let first = all.lines().next().unwrap_or("").trim();
        let error = at.replace_all(first, "");
        let error = ["runtime error: ", "syntax error: "]
            .iter()
            .fold(&*error, |s, p| s.strip_prefix(p).unwrap_or(s));
        let error =
            if matches!(e, mlua::Error::MemoryError(_)) || error.contains("not enough memory") {
                "out of memory".to_string()
            } else {
                error.chars().take(300).collect()
            };
        Fault { error, line }
    }
}

/// CPU time of this thread. A busy machine must not make a good script fail,
/// so the limits are on work done rather than on the wall clock.
fn cpu_now() -> Duration {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: `t` is a valid timespec for the call to fill.
    unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut t) };
    Duration::new(t.tv_sec as u64, t.tv_nsec as u32)
}

/// The running call's time budget.
#[derive(Default)]
struct Meter {
    /// CPU time at which it is over, and the earliest wall time that can be.
    end: Cell<Option<(Duration, Instant)>>,
}

impl Meter {
    fn start(&self, budget: Duration) {
        self.end.set(Some((cpu_now() + budget, Instant::now() + budget)));
    }
    fn stop(&self) {
        self.end.set(None);
    }
    fn over(&self) -> bool {
        let Some((cpu, wall)) = self.end.get() else { return false };
        let now = Instant::now();
        if now < wall {
            return false;
        }
        match cpu.checked_sub(cpu_now()) {
            None | Some(Duration::ZERO) => true,
            Some(left) => {
                self.end.set(Some((cpu, now + left)));
                false
            }
        }
    }
}

/// What the functions a script calls need.
struct Shared {
    world: Arc<World>,
    /// `ctx.now` was read: its scores change as time passes.
    drifting: Cell<bool>,
    /// Chains, gear and loves handed out before; read-only, so shared.
    chains: RefCell<HashMap<(i64, Option<i64>), Table>>,
    has: Function,
}

/// Which of the four functions a script has.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Scores {
    pub listen: bool,
    pub session: bool,
    pub album: bool,
    pub artist: bool,
}

pub struct Script {
    lua: Lua,
    shared: Rc<Shared>,
    meter: Rc<Meter>,
    limits: Limits,
    module: Table,
    ctx: Value,
    prep: Value,
    pub scores: Scores,
    pub prepare_time: Duration,
}

/// The `-- tapedeck api N` line; 1 without one.
pub fn api_version(source: &str) -> i64 {
    static AT: OnceLock<regex::Regex> = OnceLock::new();
    AT.get_or_init(|| regex::Regex::new(r"(?mi)^\s*--\s*tapedeck\s+api\s+(\d{1,6})\s*$").unwrap())
        .captures(source)
        .and_then(|c| c[1].parse().ok())
        .unwrap_or(1)
}

impl Script {
    /// Compile a script and run its `prepare()`.
    pub fn load(source: &str, world: Arc<World>, limits: Limits) -> Result<Script, Fault> {
        let version = api_version(source);
        if version != API_VERSION {
            return Err(Fault::new(format!(
                "This server has data API {API_VERSION}, and the script asks for {version}"
            )));
        }
        let lua = |e: mlua::Error| Fault::from_lua(&e);
        let vm = Lua::new_with(
            StdLib::MATH | StdLib::STRING | StdLib::TABLE | StdLib::UTF8 | StdLib::BIT,
            LuaOptions::default(),
        )
        .map_err(lua)?;
        let g = vm.globals();
        for gone in ["require", "loadstring", "collectgarbage", "getfenv", "setfenv", "print"] {
            g.raw_remove(gone).map_err(lua)?;
        }
        let math: Table = g.get("math").map_err(lua)?;
        for gone in ["random", "randomseed"] {
            math.raw_remove(gone).map_err(lua)?;
        }
        let has = vm.create_function(chain_has).map_err(lua)?;
        vm.sandbox(true).map_err(lua)?;

        let meter = Rc::new(Meter::default());
        let m = meter.clone();
        vm.set_interrupt(move |_| {
            if m.over() {
                Err(mlua::Error::runtime("took too long"))
            } else {
                Ok(VmState::Continue)
            }
        });
        let shared =
            Rc::new(Shared { world, drifting: Cell::new(false), chains: Default::default(), has });
        let ctx = vm.create_userdata(Ctx(shared.clone())).map(Value::UserData).map_err(lua)?;

        vm.set_memory_limit(vm.used_memory() + limits.prepare_memory).map_err(lua)?;
        meter.start(limits.prepare_time);
        let began = Instant::now();
        let run = || -> mlua::Result<(Table, Value)> {
            let module: Value = vm.load(source).set_name(format!("={CHUNK}")).eval()?;
            let Value::Table(module) = module else {
                return Err(mlua::Error::runtime("the script must end with `return M`, a table"));
            };
            let prep = match module.get::<Value>("prepare")? {
                Value::Nil => Value::Nil,
                Value::Function(f) => f.call(&ctx)?,
                _ => return Err(mlua::Error::runtime("prepare must be a function")),
            };
            Ok((module, prep))
        };
        let out = run();
        meter.stop();
        let (module, prep) = out.map_err(lua)?;
        let has = |name: &str| -> Result<bool, Fault> {
            match module.get::<Value>(name).map_err(lua)? {
                Value::Nil => Ok(false),
                Value::Function(_) => Ok(true),
                _ => Err(Fault::new(format!("{name} must be a function"))),
            }
        };
        let scores = Scores {
            listen: has("score_listen")?,
            session: has("score_session")?,
            album: has("score_album")?,
            artist: has("score_artist")?,
        };
        if scores == Scores::default() {
            return Err(Fault::new(
                "The script scores nothing: give it score_listen, score_session, score_album or score_artist",
            ));
        }
        Ok(Script {
            lua: vm,
            shared,
            meter,
            limits,
            module,
            ctx,
            prep,
            scores,
            prepare_time: began.elapsed(),
        })
    }

    pub fn drifting(&self) -> bool {
        self.shared.drifting.get()
    }

    pub fn memory(&self) -> usize {
        self.lua.used_memory()
    }

    fn call(
        &self,
        name: &str,
        item: impl FnOnce(&Lua, &Rc<Shared>) -> mlua::Result<Table>,
    ) -> Result<Verdict, Fault> {
        let run = || -> mlua::Result<Value> {
            // Tapedeck's own work of putting the item together is not on the
            // script's clock, and neither is what earlier calls left behind.
            self.lua.set_memory_limit(0)?;
            let item = item(&self.lua, &self.shared)?;
            let f: Function = self.module.get(name)?;
            self.lua.set_memory_limit(self.lua.used_memory() + self.limits.score_memory)?;
            self.meter.start(self.limits.score_time);
            f.call((item, &self.prep, &self.ctx))
        };
        let out = run();
        self.meter.stop();
        let _ = self.lua.set_memory_limit(0);
        out.and_then(verdict).map_err(|e| Fault::from_lua(&e))
    }

    /// Score one listen, by its place in the history.
    pub fn listen(&self, i: usize) -> Result<Verdict, Fault> {
        self.call("score_listen", |lua, s| listen_table(lua, s, &s.world.listens[i]))
    }

    /// `effective` holds every listen's score as it now is, for the average.
    pub fn session(&self, i: usize, effective: &[Option<f64>]) -> Result<Verdict, Fault> {
        self.call("score_session", |lua, s| {
            let sitting = &s.world.sittings[i];
            let of = s.world.index.sittings.get(&sitting.id).cloned().unwrap_or_default();
            let t = sitting_table(lua, s, sitting)?;
            totals(lua, s, &t, of, effective)?;
            Ok(t)
        })
    }

    pub fn album(&self, key: &str, effective: &[Option<f64>]) -> Result<Verdict, Fault> {
        self.call("score_album", |lua, s| {
            let of = s.world.index.albums.get(key).cloned().unwrap_or_default();
            let t = lua.create_table()?;
            t.set("key", key)?;
            if let Some(l) = of.last().map(|i| &s.world.listens[*i as usize]) {
                t.set("title", l.album.as_deref())?;
                t.set("artist", l.filed_under())?;
                t.set("mbid", l.mbid_release_group.as_deref())?;
                t.set("year", l.year)?;
            }
            totals(lua, s, &t, of, effective)?;
            Ok(t)
        })
    }

    pub fn artist(&self, key: &str, effective: &[Option<f64>]) -> Result<Verdict, Fault> {
        self.call("score_artist", |lua, s| {
            let of = s.world.index.artists.get(key).cloned().unwrap_or_default();
            let t = lua.create_table()?;
            t.set("key", key)?;
            if let Some(l) = of.last().map(|i| &s.world.listens[*i as usize]) {
                t.set("name", l.artists.iter().find(|a| artist_key(a) == key).cloned())?;
            }
            totals(lua, s, &t, of, effective)?;
            Ok(t)
        })
    }
}

/// A number, nil, or `{ score, badge?, reason? }`.
fn verdict(v: Value) -> mlua::Result<Verdict> {
    let number = |v: Value| -> mlua::Result<Option<f64>> {
        let n = match v {
            Value::Nil => return Ok(None),
            Value::Integer(i) => i as f64,
            Value::Number(n) => n,
            v => {
                return Err(mlua::Error::runtime(format!(
                    "a score must be a number, not a {}",
                    v.type_name()
                )))
            }
        };
        if !n.is_finite() {
            return Err(mlua::Error::runtime("the score is not a number"));
        }
        Ok(Some(n.clamp(0.0, 100.0)))
    };
    let Value::Table(t) = v else {
        return Ok(Verdict { score: number(v)?, ..Verdict::default() });
    };
    let text = |k: &str, max: usize| -> mlua::Result<Option<String>> {
        match t.get::<Value>(k)? {
            Value::Nil => Ok(None),
            Value::String(s) => {
                let s: String = s.to_string_lossy().trim().chars().take(max).collect();
                Ok(Some(s).filter(|s| !s.is_empty()))
            }
            _ => Err(mlua::Error::runtime(format!("{k} must be text"))),
        }
    };
    Ok(Verdict {
        score: number(t.get("score")?)?,
        badge: text("badge", BADGE_MAX)?,
        reason: text("reason", REASON_MAX)?,
    })
}

// ── What a script is handed ────────────────────────────────────────────────

fn date_table(lua: &Lua, world: &World, at: i64) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    let Some(d) = world.zone().timestamp_opt(at, 0).single() else { return Ok(t) };
    t.set("year", d.year())?;
    t.set("month", d.month())?;
    t.set("day", d.day())?;
    t.set("hour", d.hour())?;
    t.set("minute", d.minute())?;
    // 1 is Monday.
    t.set("weekday", d.weekday().number_from_monday())?;
    t.set("yearday", d.ordinal())?;
    t.set("iso", d.format("%Y-%m-%d").to_string())?;
    Ok(t)
}

fn entity(lua: &Lua, key: String, fields: &[(&str, &str)]) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    t.set("key", key)?;
    for (k, v) in fields {
        t.set(*k, *v)?;
    }
    Ok(t)
}

fn listen_table(lua: &Lua, s: &Shared, l: &Listen) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    t.set("id", l.id)?;
    t.set("at", l.at)?;
    t.set("date", date_table(lua, &s.world, l.at)?)?;
    t.set("skipped", l.skipped)?;
    t.set("title", l.title.as_str())?;
    t.set("track", entity(lua, l.track_key(), &[("title", &l.title), ("artist", &l.artist)])?)?;
    t.set("artist", entity(lua, artist_key(&l.artist), &[("name", &l.artist)])?)?;
    let artists = lua.create_table()?;
    for a in &l.artists {
        artists.push(entity(lua, artist_key(a), &[("name", a)])?)?;
    }
    t.set("artists", artists)?;
    if let (Some(key), Some(album)) = (l.album_key(), &l.album) {
        t.set("album", entity(lua, key, &[("title", album), ("artist", l.filed_under())])?)?;
    }
    t.set("track_number", l.track_number)?;
    t.set("duration", l.duration)?;
    t.set("listened_ms", l.listened_ms)?;
    t.set("shuffle", l.shuffle)?;

    let q = &l.quality;
    t.set("medium", l.medium.as_str())?;
    t.set("format_type", q.format_type.as_deref())?;
    t.set("codec", q.codec.as_deref())?;
    t.set("bitrate", q.bitrate)?;
    t.set("sample_rate", q.sample_rate)?;
    t.set("bit_depth", q.bit_depth)?;
    t.set("channels", q.channels)?;
    t.set("container", q.container.as_deref())?;
    t.set("is_lossless", q.is_lossless)?;
    t.set("dsd_multiplier", q.dsd_multiplier)?;
    t.set("is_transcoded", q.is_transcoded)?;
    t.set("transcode_reason", q.transcode_reason.as_deref())?;
    t.set("delivery_codec", q.delivery_codec.as_deref())?;
    t.set("delivery_bitrate", q.delivery_bitrate)?;
    t.set("standard_score", l.standard)?;
    let standard = lua.create_table()?;
    let medium = Medium::parse(Some(&l.medium));
    let delivery = match medium {
        Medium::Digital | Medium::Video => crate::scoring::delivery(q),
        Medium::Cd | Medium::Sacd => Some(crate::scoring::TRANSPARENT),
        _ => None,
    };
    standard.set("delivery", delivery)?;
    standard.set("hires", crate::scoring::is_hires(q) || medium == Medium::Sacd)?;
    t.set("standard", standard)?;

    t.set("source", l.source.as_str())?;
    t.set("client", l.client.as_deref())?;
    t.set("service", l.service.as_deref())?;
    t.set("player", l.player.as_deref())?;
    t.set("context", l.context.as_deref())?;
    t.set("company", l.company.as_deref())?;
    if let Some(id) = l.chain_id {
        t.set("chain", chain_table(lua, s, id, l.variant_id)?)?;
    }
    t.set("genres", l.genres.clone())?;
    t.set("year", l.year)?;
    t.set("language", l.language.as_deref())?;
    t.set("isrc", l.isrc.as_deref())?;
    t.set("mbid_recording", l.mbid_recording.as_deref())?;
    t.set("mbid_release", l.mbid_release.as_deref())?;
    t.set("mbid_release_group", l.mbid_release_group.as_deref())?;
    t.set("mbid_work", l.mbid_work.as_deref())?;
    t.set("session_id", l.session_id)?;
    Ok(t)
}

fn chain_table(lua: &Lua, s: &Shared, id: i64, variant: Option<i64>) -> mlua::Result<Value> {
    let key = if s.world.chains.contains_key(&(id, variant)) { (id, variant) } else { (id, None) };
    if let Some(t) = s.chains.borrow().get(&key) {
        return Ok(Value::Table(t.clone()));
    }
    let Some(c) = s.world.chains.get(&key) else { return Ok(Value::Nil) };
    let t = lua.create_table()?;
    t.set("id", c.id)?;
    t.set("name", c.name.as_str())?;
    t.set("variant", c.variant.as_deref())?;
    t.set("context", c.context.as_str())?;
    let gear = lua.create_table()?;
    for id in &c.gear {
        if let Some(g) = s.world.gear.iter().find(|g| g.fields["id"].as_i64() == Some(*id)) {
            gear.push(thing(lua, g)?)?;
        }
    }
    gear.set_readonly(true);
    t.set("gear", gear)?;
    t.set("has", s.has.clone())?;
    t.set_readonly(true);
    s.chains.borrow_mut().insert(key, t.clone());
    Ok(Value::Table(t))
}

/// `chain:has(x)`: a piece of gear, a list of them (any will do), or an id.
fn chain_has(_: &Lua, (chain, what): (Table, Value)) -> mlua::Result<bool> {
    let gear: Table = chain.get("gear")?;
    let mut ids = Vec::new();
    for g in gear.sequence_values::<Table>() {
        ids.push(g?.get::<i64>("id")?);
    }
    let one = |v: &Value| -> mlua::Result<bool> {
        Ok(match v {
            Value::Integer(i) => ids.contains(i),
            Value::Number(n) => ids.contains(&(*n as i64)),
            Value::Table(t) => t.get::<Option<i64>>("id")?.is_some_and(|i| ids.contains(&i)),
            _ => false,
        })
    };
    if let Value::Table(t) = &what {
        if t.get::<Value>("id")?.is_nil() {
            for v in t.clone().sequence_values::<Value>() {
                if one(&v?)? {
                    return Ok(true);
                }
            }
            return Ok(false);
        }
    }
    one(&what)
}

fn sitting_table(lua: &Lua, s: &Shared, x: &Sitting) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    t.set("id", x.id)?;
    t.set("at", x.at)?;
    t.set("ended_at", x.end)?;
    t.set("date", date_table(lua, &s.world, x.at)?)?;
    t.set("title", x.title.as_deref())?;
    t.set("notes", x.notes.as_deref())?;
    t.set("duration", x.duration)?;
    t.set("context", x.context.as_deref())?;
    if let Some(id) = x.chain_id {
        t.set("chain", chain_table(lua, s, id, None)?)?;
    }
    Ok(t)
}

/// What a sitting, an album and an artist have in common: their listens.
fn totals(
    lua: &Lua,
    s: &Rc<Shared>,
    t: &Table,
    of: Vec<u32>,
    effective: &[Option<f64>],
) -> mlua::Result<()> {
    let ls = || of.iter().map(|i| &s.world.listens[*i as usize]);
    let mean = |v: Vec<f64>| (!v.is_empty()).then(|| v.iter().sum::<f64>() / v.len() as f64);
    t.set("plays", of.len())?;
    t.set("first_play", ls().next().map(|l| l.at))?;
    t.set("last_play", ls().next_back().map(|l| l.at))?;
    t.set("hours", ls().filter_map(|l| l.duration).sum::<i64>() as f64 / 3600.0)?;
    t.set("standard_score", mean(ls().filter_map(|l| l.standard).collect()))?;
    let scored = of.iter().filter_map(|i| effective.get(*i as usize).copied().flatten());
    t.set("average", mean(scored.collect()))?;
    let mut genres: HashMap<&str, usize> = HashMap::new();
    for g in ls().flat_map(|l| &l.genres) {
        *genres.entry(g).or_default() += 1;
    }
    let mut genres: Vec<_> = genres.into_iter().collect();
    genres.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    t.set("genres", genres.into_iter().map(|(g, _)| g).take(20).collect::<Vec<_>>())?;
    let shared = s.clone();
    let of = Rc::new(of);
    t.set("listens", lua.create_function(move |lua, ()| each(lua, shared.clone(), of.clone()))?)
}

/// An iterator over listens: one table at a time, so a long history streams.
fn each(lua: &Lua, s: Rc<Shared>, of: Rc<Vec<u32>>) -> mlua::Result<Function> {
    let at = Cell::new(0usize);
    lua.create_function(move |lua, ()| {
        let i = at.get();
        at.set(i + 1);
        of.get(i).map(|i| listen_table(lua, &s, &s.world.listens[*i as usize])).transpose()
    })
}

fn thing(lua: &Lua, x: &Thing) -> mlua::Result<Value> {
    let o = SerializeOptions::new()
        .set_array_metatable(false)
        .serialize_none_to_null(false)
        .serialize_unit_to_null(false);
    let v = lua.to_value_with(&x.fields, o)?;
    if let Value::Table(t) = &v {
        t.set_readonly(true);
    }
    Ok(v)
}

// ── ctx, ctx.now and ctx.before(x) ─────────────────────────────────────────

struct Ctx(Rc<Shared>);

impl UserData for Ctx {
    fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
        methods.add_meta_method(MetaMethod::Index, |lua, this, key: String| {
            let s = this.0.clone();
            match key.as_str() {
                "zone" => lua.create_string(s.world.zone().name()).map(Value::String),
                "now" => {
                    s.drifting.set(true);
                    let cut = s.world.listens.len() as u32;
                    lua.create_userdata(View { s, cut, at: i64::MAX }).map(Value::UserData)
                }
                "before" => lua
                    .create_function(move |lua, what: Value| {
                        let (cut, at) = before(&s.world, &what)?;
                        lua.create_userdata(View { s: s.clone(), cut, at })
                    })
                    .map(Value::Function),
                "date" => lua
                    .create_function(move |lua, at: f64| date_table(lua, &s.world, at as i64))
                    .map(Value::Function),
                k => Err(mlua::Error::runtime(format!(
                    "ctx has no {k}: it has now, before, date and zone"
                ))),
            }
        });
    }
}

/// How much of the history came before a listen, a sitting or a time.
fn before(world: &World, what: &Value) -> mlua::Result<(u32, i64)> {
    let help = || mlua::Error::runtime("ctx.before takes a listen, a sitting or a Unix time");
    let (at, id) = match what {
        Value::Integer(i) => (*i, None),
        Value::Number(n) => (*n as i64, None),
        Value::Table(t) => {
            let at = t.get::<Option<f64>>("at")?.ok_or_else(help)? as i64;
            // Only a listen shares its second with other listens.
            let listen = !t.get::<Value>("track")?.is_nil();
            (at, if listen { t.get::<Option<i64>>("id")? } else { None })
        }
        _ => return Err(help()),
    };
    let cut = match id {
        Some(id) => world.listens.partition_point(|l| (l.at, l.id) < (at, id)),
        None => world.listens.partition_point(|l| l.at < at),
    };
    Ok((cut as u32, at))
}

/// The history up to a point: every listen before `cut`, and everything else
/// that was there by `at`.
struct View {
    s: Rc<Shared>,
    cut: u32,
    at: i64,
}

#[derive(Clone, Copy)]
struct Look {
    cut: u32,
    at: i64,
}

const QUERIES: &str =
    "plays, listens, first_play, last_play, top, stats, skips, sessions, genres, \
                       loves, not_for_me, notes, gear, chains, shelf and crate";

impl UserData for View {
    fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
        methods.add_meta_method(MetaMethod::Index, |lua, this, key: String| {
            let s = this.s.clone();
            let look = Look { cut: this.cut, at: this.at };
            let f = match key.as_str() {
                "plays" => lua.create_function(move |_, q: Option<Table>| {
                    Ok(select(&s.world, look, &s.world.index.all, q.as_ref())?.len())
                }),
                "listens" => lua.create_function(move |lua, q: Option<Table>| {
                    let of = select(&s.world, look, &s.world.index.all, q.as_ref())?;
                    each(lua, s.clone(), Rc::new(limited(of, q.as_ref())?))
                }),
                "skips" => lua.create_function(move |_, q: Option<Table>| {
                    let w = &s.world;
                    let mut of = window(w, look, &w.index.skips, q.as_ref())?.to_vec();
                    if let Some(q) = &q {
                        let want = Want::read(q)?;
                        of.retain(|i| want.fits(&w.listens[*i as usize]));
                    }
                    Ok(of.len())
                }),
                "first_play" | "last_play" => {
                    let first = key == "first_play";
                    lua.create_function(move |_, what: Value| {
                        let w = &s.world;
                        let of = upto(list_of(w, &what)?, look.cut);
                        let i = if first { of.first() } else { of.last() };
                        Ok(i.map(|i| w.listens[*i as usize].at))
                    })
                }
                "top" => lua.create_function(move |lua, q: Option<Table>| top(lua, &s, look, q)),
                "stats" => lua.create_function(move |lua, q: Option<Table>| {
                    let w = &s.world;
                    let of = select(w, look, &w.index.all, q.as_ref())?;
                    let ls = || of.iter().map(|i| &w.listens[*i as usize]);
                    let count = |v: Vec<String>| {
                        v.into_iter().collect::<std::collections::HashSet<_>>().len()
                    };
                    let t = lua.create_table()?;
                    t.set("plays", of.len())?;
                    t.set("hours", ls().filter_map(|l| l.duration).sum::<i64>() as f64 / 3600.0)?;
                    t.set("tracks", count(ls().map(|l| l.track_key()).collect()))?;
                    t.set("albums", count(ls().filter_map(|l| l.album_key()).collect()))?;
                    t.set("artists", count(ls().map(|l| artist_key(&l.artist)).collect()))?;
                    Ok(t)
                }),
                "genres" => lua.create_function(move |lua, q: Option<Table>| {
                    let q = match q {
                        Some(q) => q,
                        None => lua.create_table()?,
                    };
                    // A copy: the script's own table is not ours to change.
                    let asked = lua.create_table()?;
                    for p in q.pairs::<Value, Value>() {
                        let (k, v) = p?;
                        asked.set(k, v)?;
                    }
                    asked.set("kind", "genre")?;
                    top(lua, &s, look, Some(asked))
                }),
                "sessions" => lua.create_function(move |lua, q: Option<Table>| {
                    let (since, until) = span(q.as_ref())?;
                    let xs = s.world.sittings.iter();
                    let xs = xs.filter(|x| x.at < look.at && x.at >= since && x.at < until);
                    let out = lua.create_table()?;
                    for x in limited(xs.collect(), q.as_ref())? {
                        out.push(sitting_table(lua, &s, x)?)?;
                    }
                    Ok(out)
                }),
                "chains" => lua.create_function(move |lua, q: Option<Table>| {
                    let mut ids: Vec<_> =
                        s.world.chains.iter().filter(|(k, _)| k.1.is_none()).collect();
                    ids.sort_by_key(|(k, _)| k.0);
                    let name = q.map(|q| q.get::<Option<String>>("name")).transpose()?.flatten();
                    let name = name.unwrap_or_default().to_lowercase();
                    let out = lua.create_table()?;
                    for (k, c) in ids {
                        if c.name.to_lowercase().contains(&name) {
                            out.push(chain_table(lua, &s, k.0, None)?)?;
                        }
                    }
                    Ok(out)
                }),
                "loves" | "not_for_me" | "notes" | "gear" | "shelf" | "crate" => lua
                    .create_function(move |lua, q: Option<Table>| {
                        let w = &s.world;
                        let of = match key.as_str() {
                            "loves" => &w.loves,
                            "not_for_me" => &w.not_for_me,
                            "notes" => &w.notes,
                            "gear" => &w.gear,
                            "shelf" => &w.shelf,
                            _ => &w.crate_,
                        };
                        things(lua, of, look, q.as_ref())
                    }),
                k => {
                    return Err(mlua::Error::runtime(format!(
                        "there is no {k} to ask for, only {QUERIES}"
                    )))
                }
            };
            f
        });
    }
}

/// `since` and `until`, in Unix seconds; `until` is not included.
fn span(q: Option<&Table>) -> mlua::Result<(i64, i64)> {
    let Some(q) = q else { return Ok((i64::MIN, i64::MAX)) };
    let of = |k: &str| q.get::<Option<f64>>(k);
    Ok((of("since")?.map_or(i64::MIN, |v| v as i64), of("until")?.map_or(i64::MAX, |v| v as i64)))
}

fn limited<T>(mut v: Vec<T>, q: Option<&Table>) -> mlua::Result<Vec<T>> {
    if let Some(n) = q.map(|q| q.get::<Option<f64>>("limit")).transpose()?.flatten() {
        // The latest ones, still oldest first.
        let n = n.max(0.0) as usize;
        if v.len() > n {
            v.drain(..v.len() - n);
        }
    }
    Ok(v)
}

fn upto(of: &[u32], cut: u32) -> &[u32] {
    &of[..of.partition_point(|i| *i < cut)]
}

fn window<'a>(w: &World, look: Look, of: &'a [u32], q: Option<&Table>) -> mlua::Result<&'a [u32]> {
    let (since, until) = span(q)?;
    let of = upto(of, look.cut);
    let at = |i: &u32| w.listens[*i as usize].at;
    let from = of.partition_point(|i| at(i) < since);
    let to = of.partition_point(|i| at(i) < until);
    Ok(&of[from.min(to)..to])
}

/// The key of a track, album or artist given as its table, or an artist's name.
fn key_of(v: &Value) -> mlua::Result<String> {
    match v {
        Value::Table(t) => t.get::<Option<String>>("key")?.ok_or_else(|| {
            mlua::Error::runtime("expected a track, album or artist, such as listen.track")
        }),
        Value::String(s) => {
            let s = s.to_string_lossy();
            // A key as handed out, or a name to look up.
            Ok(if s.matches('|').count() == 2 { s } else { artist_key(&s) })
        }
        _ => Err(mlua::Error::runtime("expected a track, album or artist, such as listen.track")),
    }
}

fn list_of<'a>(w: &'a World, what: &Value) -> mlua::Result<&'a [u32]> {
    let key = key_of(what)?;
    let x = &w.index;
    let of = match key.split('|').next() {
        Some("recording") => x.tracks.get(&key),
        Some("release") => x.albums.get(&key),
        _ => x.artists.get(&key),
    };
    Ok(of.map_or(&[], |v| v))
}

/// The things a query names, all of which must fit.
#[derive(Default)]
struct Want {
    track: Option<String>,
    album: Option<String>,
    artist: Option<String>,
    genre: Option<String>,
    medium: Option<String>,
    chain: Option<i64>,
}

impl Want {
    fn read(q: &Table) -> mlua::Result<Want> {
        let mut w = Want::default();
        for p in q.pairs::<String, Value>() {
            let (k, v) = p?;
            match k.as_str() {
                "track" => w.track = Some(key_of(&v)?),
                "album" => w.album = Some(key_of(&v)?),
                "artist" => w.artist = Some(key_of(&v)?),
                "genre" => w.genre = v.as_string().map(|s| s.to_string_lossy().to_lowercase()),
                "medium" => w.medium = v.as_string().map(|s| s.to_string_lossy()),
                "chain" => {
                    w.chain = match &v {
                        Value::Table(t) => t.get("id")?,
                        v => v.as_i64().or(v.as_f64().map(|n| n as i64)),
                    }
                }
                "since" | "until" | "limit" | "kind" => {}
                k => {
                    return Err(mlua::Error::runtime(format!(
                        "{k} is not something to ask by: use track, album, artist, genre, medium, chain, since or until"
                    )))
                }
            }
        }
        Ok(w)
    }

    fn fits(&self, l: &Listen) -> bool {
        self.track.as_ref().is_none_or(|k| *k == l.track_key())
            && self.album.as_ref().is_none_or(|k| Some(k) == l.album_key().as_ref())
            && self.artist.as_ref().is_none_or(|k| l.artists.iter().any(|a| artist_key(a) == *k))
            && self.genre.as_ref().is_none_or(|g| l.genres.iter().any(|x| x.to_lowercase() == *g))
            && self.medium.as_ref().is_none_or(|m| *m == l.medium)
            && self.chain.is_none_or(|c| l.chain_id == Some(c))
    }
}

/// The listens a query asks for, starting from the shortest list that can
/// hold them.
fn select(w: &World, look: Look, all: &[u32], q: Option<&Table>) -> mlua::Result<Vec<u32>> {
    let Some(q) = q else { return Ok(upto(all, look.cut).to_vec()) };
    let mut want = Want::read(q)?;
    let x = &w.index;
    let none: &[u32] = &[];
    let base: &[u32] = if let Some(k) = want.track.take() {
        x.tracks.get(&k).map_or(none, |v| v)
    } else if let Some(k) = want.album.take() {
        x.albums.get(&k).map_or(none, |v| v)
    } else if let Some(k) = want.artist.take() {
        x.artists.get(&k).map_or(none, |v| v)
    } else if let Some(g) = want.genre.take() {
        x.genres.get(&g).map_or(none, |v| v)
    } else {
        all
    };
    let mut of = window(w, look, base, Some(q))?.to_vec();
    let more = want.album.is_some()
        || want.artist.is_some()
        || want.genre.is_some()
        || want.medium.is_some()
        || want.chain.is_some();
    if more {
        of.retain(|i| want.fits(&w.listens[*i as usize]));
    }
    Ok(of)
}

/// `top{ kind, limit, since, until }`: the most played, as entities with `plays`.
fn top(lua: &Lua, s: &Shared, look: Look, q: Option<Table>) -> mlua::Result<Table> {
    let w = &s.world;
    let get = |k: &str| q.as_ref().map(|q| q.get::<Value>(k)).transpose();
    let kind = get("kind")?.and_then(|v| v.as_string().map(|s| s.to_string_lossy()));
    let kind = kind.unwrap_or_else(|| "artist".into());
    let limit = get("limit")?.and_then(|v| v.as_f64().or(v.as_i64().map(|n| n as f64)));
    let limit = limit.unwrap_or(50.0).clamp(0.0, 1000.0) as usize;
    let mut n: HashMap<String, (usize, u32)> = HashMap::new();
    for i in select(w, look, &w.index.all, q.as_ref())? {
        let l = &w.listens[i as usize];
        let mut keys: Vec<String> = match kind.as_str() {
            "track" => vec![l.track_key()],
            "album" => l.album_key().into_iter().collect(),
            "artist" => l.artists.iter().map(|a| artist_key(a)).collect(),
            "genre" => l.genres.iter().map(|g| g.to_lowercase()).collect(),
            k => {
                return Err(mlua::Error::runtime(format!(
                    "there is no top {k}: use artist, album, track or genre"
                )))
            }
        };
        keys.sort();
        keys.dedup();
        for k in keys {
            let e = n.entry(k).or_insert((0, i));
            e.0 += 1;
        }
    }
    let mut rows: Vec<_> = n.into_iter().collect();
    rows.sort_by(|a, b| b.1 .0.cmp(&a.1 .0).then(a.0.cmp(&b.0)));
    let out = lua.create_table()?;
    for (key, (plays, i)) in rows.into_iter().take(limit) {
        let l = &w.listens[i as usize];
        let t = match kind.as_str() {
            "track" => entity(lua, key, &[("title", &l.title), ("artist", &l.artist)])?,
            "album" => {
                let title = l.album.as_deref().unwrap_or("");
                entity(lua, key, &[("title", title), ("artist", l.filed_under())])?
            }
            "artist" => {
                let name = l.artists.iter().find(|a| artist_key(a) == key);
                let name = name.cloned().unwrap_or_default();
                entity(lua, key, &[("name", &name)])?
            }
            _ => {
                let t = lua.create_table()?;
                t.set("name", key)?;
                t
            }
        };
        t.set("plays", plays)?;
        out.push(t)?;
    }
    Ok(out)
}

/// Loves, notes, gear, shelf or crate entries whose fields fit. Text fits when
/// it is contained, capitals aside; anything else has to be equal.
fn things(lua: &Lua, of: &[Thing], look: Look, q: Option<&Table>) -> mlua::Result<Table> {
    let (since, until) = span(q)?;
    let mut want: Vec<(String, serde_json::Value)> = Vec::new();
    if let Some(q) = q {
        for p in q.pairs::<String, Value>() {
            let (k, v) = p?;
            if !matches!(k.as_str(), "since" | "until" | "limit") {
                let v: serde_json::Value = lua.from_value(v)?;
                want.push((k, v));
            }
        }
    }
    let fits = |x: &&Thing| {
        x.at < look.at
            && x.at >= since
            && x.at < until
            && want.iter().all(|(k, v)| match (&x.fields[k.as_str()], v) {
                (serde_json::Value::String(a), serde_json::Value::String(b)) => {
                    let (a, b) = (a.to_lowercase(), b.to_lowercase());
                    // "amplifier" finds the category Tapedeck calls "amp".
                    a.contains(&b) || (k == "category" && !a.is_empty() && b.contains(&a))
                }
                (serde_json::Value::Number(a), serde_json::Value::Number(b)) => {
                    a.as_f64() == b.as_f64()
                }
                (a, b) => a == b,
            })
    };
    let out = lua.create_table()?;
    for x in limited(of.iter().filter(fits).collect(), q)? {
        out.push(thing(lua, x)?)?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn l(id: i64, at: i64, artist: &str, title: &str) -> Listen {
        Listen {
            id,
            at,
            artist: artist.into(),
            title: title.into(),
            album: Some("Record".into()),
            medium: "digital".into(),
            source: "test".into(),
            standard: Some(90.0),
            duration: Some(1800),
            genres: vec!["dub".into()],
            session_id: Some(1),
            ..Default::default()
        }
    }

    fn world() -> Arc<World> {
        let mut w = World {
            zone: Some(chrono_tz::Europe::Berlin),
            listens: vec![
                l(3, 300, "Low Water", "One"),
                l(1, 100, "Low Water", "One"),
                l(2, 200, "Ilse Varga", "Two"),
                Listen { skipped: true, ..l(4, 400, "Low Water", "One") },
            ],
            sittings: vec![Sitting {
                id: 1,
                at: 100,
                end: 400,
                duration: 300,
                ..Default::default()
            }],
            loves: vec![Thing {
                at: 150,
                fields: json!({"kind": "recording", "key": super::super::world::track_key("low water", "ONE")}),
            }],
            gear: vec![
                Thing { at: 0, fields: json!({"id": 7, "name": "Tube Amp", "category": "amp"}) },
                Thing { at: 0, fields: json!({"id": 8, "name": "DAC", "category": "dac"}) },
            ],
            ..Default::default()
        };
        w.listens[0].chain_id = Some(5);
        w.chains.insert(
            (5, None),
            super::super::world::Chain {
                id: 5,
                name: "Desk".into(),
                gear: vec![7],
                ..Default::default()
            },
        );
        Arc::new(w.index())
    }

    fn limits() -> Limits {
        Limits {
            prepare_time: Duration::from_millis(200),
            prepare_memory: 32 << 20,
            // A debug build is slow; what stops a runaway is the same.
            score_time: Duration::from_millis(50),
            score_memory: 4 << 20,
        }
    }

    fn load(body: &str) -> Result<Script, Fault> {
        Script::load(&format!("--!strict\nlocal M = {{}}\n{body}\nreturn M"), world(), limits())
    }

    #[test]
    fn a_script_reads_the_history_up_to_the_listen() {
        let s = load(
            "function M.prepare(ctx)
               return { tube = ctx.now.gear{ category = 'amp', name = 'tube' }, loves = ctx.now.loves{ kind = 'recording' } }
             end
             function M.score_listen(l, prep, ctx)
               local s = l.standard_score
               if prep.loves[1].key == l.track.key then s += 5 end
               if l.chain and l.chain:has(prep.tube) then
                 return { score = s + 50, badge = 'Tube', reason = 'plays ' .. ctx.before(l).plays{ track = l.track } }
               end
               return s - ctx.before(l).plays()
             end",
        )
        .unwrap();
        assert!(s.drifting(), "prepare read ctx.now");
        assert_eq!(s.listen(0).unwrap().score, Some(95.0));
        assert_eq!(s.listen(1).unwrap().score, Some(89.0));
        let third = s.listen(2).unwrap();
        assert_eq!((third.score, third.badge.as_deref()), (Some(100.0), Some("Tube")), "clamped");
        assert_eq!(third.reason.as_deref(), Some("plays 1"));
    }

    #[test]
    fn every_query_answers() {
        let s = load(
            "function M.score_listen(l, _, ctx)
               local n = ctx.now
               assert(n.plays{ artist = l.artist } == 2)
               assert(n.plays{ artist = 'low water', since = 200 } == 1)
               assert(n.plays{ genre = 'Dub', until_ = nil } == 3)
               assert(n.skips{ track = l.track } == 1)
               assert(n.first_play(l.track) == 100 and n.last_play(l.track) == 300)
               assert(ctx.before(100).first_play(l.track) == nil)
               local c = 0
               for x in n.listens{ album = l.album } do c += x.at end
               assert(c == 400, c)
               for x in n.listens{ limit = 1 } do assert(x.at == 300) end
               assert(n.top{ kind = 'artist', limit = 1 }[1].name == 'Low Water')
               assert(n.genres()[1].plays == 3)
               local st = n.stats()
               assert(st.plays == 3 and st.tracks == 2 and st.hours == 1.5)
               assert(#n.sessions() == 1 and #ctx.before(50).sessions() == 0)
               assert(#n.chains{ name = 'desk' } == 1 and #n.shelf() == 0 and #n.crate() == 0 and #n.notes() == 0)
               assert(#ctx.before(120).loves() == 0 and #ctx.before(160).loves() == 1)
               assert(ctx.zone == 'Europe/Berlin' and l.date.hour == 1 and ctx.date(0).year == 1970)
               return nil
             end
             function M.score_session(x) return x.plays * 10 + x.average end
             function M.score_album(x) local n = 0 for _ in x.listens() do n += 1 end return n end
             function M.score_artist(x) return x.name == 'Ilse Varga' and x.hours * 2 or 7 end",
        )
        .unwrap();
        assert_eq!(s.listen(0).unwrap(), Verdict::default());
        let e = [Some(50.0), Some(70.0), None, None];
        assert_eq!(s.session(0, &e).unwrap().score, Some(90.0));
        let w = world();
        let albums: Vec<_> =
            w.index.albums.keys().map(|k| s.album(k, &e).unwrap().score.unwrap()).collect();
        assert_eq!(albums, [1.0, 2.0]);
        assert_eq!(s.artist(&artist_key("Ilse Varga"), &e).unwrap().score, Some(1.0));
    }

    #[test]
    fn nothing_outside_the_script_is_there() {
        for gone in [
            "os",
            "io",
            "require",
            "loadstring",
            "debug",
            "package",
            "getfenv",
            "setfenv",
            "math.random",
            "math.randomseed",
            "collectgarbage",
            "print",
            "newproxy and nil",
        ] {
            let s = load(&format!("function M.score_listen() return {gone} == nil and 1 or 0 end"));
            assert_eq!(s.unwrap().listen(0).unwrap().score, Some(1.0), "{gone}");
        }
        // What is shared can't be changed from inside.
        for bad in
            ["string.rep = nil", "math.huge = 1", "l.chain.gear[1] = nil", "l.chain.name = 'x'"]
        {
            let s = load(&format!("function M.score_listen(l) {bad} return 1 end")).unwrap();
            assert!(s.listen(2).unwrap_err().error.contains("readonly"), "{bad}");
        }
    }

    #[test]
    fn a_runaway_script_is_stopped() {
        let began = Instant::now();
        for body in [
            "while true do end",
            "while true do pcall(function() while true do end end) end",
            "return string.find(string.rep('a', 40), string.rep('a?', 40) .. string.rep('a', 40) .. 'b')",
        ] {
            let s = load(&format!("function M.score_listen()\n{body}\nend")).unwrap();
            let e = s.listen(0).unwrap_err();
            assert_eq!(e.error, "took too long", "{body}");
            assert_eq!(s.listen(0).unwrap_err().error, "took too long", "and the next is still timed");
        }
        assert!(began.elapsed() < Duration::from_secs(10), "{:?}", began.elapsed());
        assert_eq!(load("while true do end").err().unwrap().error, "took too long");
        for body in [
            "local t = {} while true do t[#t+1] = string.rep('x', 9999) .. #t end",
            "return #string.rep('x', 1e9)",
        ] {
            let s = load(&format!("function M.score_listen() {body} end")).unwrap();
            assert_eq!(s.listen(0).unwrap_err().error, "out of memory", "{body}");
            assert!(s.memory() < 64 << 20);
        }
    }

    #[test]
    fn errors_name_the_line_and_the_mistake() {
        let e = load("function M.score_listen(l)\n  return l.nothing.here\nend").unwrap();
        let e = e.listen(0).unwrap_err();
        assert_eq!(e.line, Some(4), "{e:?}");
        assert!(e.error.contains("nil"), "{e:?}");
        assert_eq!(load("function M.score_listen( = 3").err().unwrap().line, Some(3));
        for (body, says) in [
            ("", "scores nothing"),
            ("M.score_listen = 3", "must be a function"),
            ("function M.score_listen(l, _, ctx) return ctx.sometime end", "ctx has no sometime"),
            ("function M.score_listen(l, _, ctx) return ctx.now.karma() end", "no karma"),
            ("function M.score_listen(l, _, ctx) return ctx.now.plays{ mood = 1 } end", "mood"),
            ("function M.score_listen() return 'x' end", "must be a number"),
            ("function M.score_listen() return 0/0 end", "not a number"),
            (
                "function M.score_listen() return { score = 1, badge = {} } end",
                "badge must be text",
            ),
        ] {
            let e = match load(body) {
                Err(e) => e,
                Ok(s) => s.listen(0).unwrap_err(),
            };
            assert!(e.error.contains(says), "{body}: {e:?}");
        }
        let e = Script::load("-- tapedeck api 9\nreturn {}", world(), limits()).err().unwrap();
        assert!(e.error.contains("asks for 9"));
    }

    #[test]
    fn what_a_script_says_is_kept_to_size() {
        let s = load("function M.score_listen(l) return { score = l.at == 100 and -5 or 500, badge = string.rep('é', 99), reason = ' ' } end").unwrap();
        let v = s.listen(0).unwrap();
        assert_eq!(v.score, Some(0.0));
        assert_eq!(v.badge.unwrap().chars().count(), BADGE_MAX);
        assert_eq!(v.reason, None);
        assert_eq!(s.listen(1).unwrap().score, Some(100.0));
        assert!(!s.drifting());
    }

    /// How long a household's history takes: `cargo test --release
    /// a_large_history -- --ignored --nocapture`.
    #[test]
    #[ignore = "a measurement, not a check"]
    fn a_large_history() {
        let mut w = World::default();
        for n in 0..80_000i64 {
            let mut x = l(
                n,
                1_000_000_000 + n * 240,
                &format!("Artist {}", n % 1_900),
                &format!("Song {}", n % 21_000),
            );
            x.album = Some(format!("Album {}", n % 6_000));
            x.session_id = Some(n / 14);
            w.listens.push(x);
        }
        let began = Instant::now();
        let w = Arc::new(w.index());
        eprintln!("indexed in {:?}", began.elapsed());
        let ask = "function M.prepare(ctx) return ctx.now.top{ kind = 'artist' } end
            function M.score_listen(l, top, ctx)
              local n = ctx.before(l).plays{ track = l.track }
              return { score = l.standard_score - math.min(n, 10), reason = `heard {n} times, {top[1].name}` }
            end";
        for source in [
            crate::server::scoring::STARTER.to_string(),
            format!("local M = {{}}\n{ask}\nreturn M"),
        ] {
            let s = Script::load(&source, w.clone(), Limits::for_host()).unwrap();
            let (began, mut worst) = (Instant::now(), Duration::ZERO);
            for i in 0..w.listens.len() {
                let one = Instant::now();
                s.listen(i).unwrap();
                worst = worst.max(one.elapsed());
            }
            eprintln!(
                "prepare {:?}, all {:?}, worst {worst:?}, {} KB",
                s.prepare_time,
                began.elapsed(),
                s.memory() / 1024
            );
        }
    }
}
