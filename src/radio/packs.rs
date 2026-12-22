//! Station packs: broadcasters described in KDL rather than in Rust.
//!
//! A pack names a country's RadioDNS broadcasters, its stations, and where each
//! says what is on: an address that answers in JSON or XML (or streams
//! server-sent events), and paths into the answer for the artist and title.
//! The bundled packs are in `packs/`; `radio.packs-dir` adds the owner's own,
//! where a pack with a bundled one's id replaces it. `integrations/radio/README.md` is
//! the format, written for whoever adds a country.
//!
//! A pack station is matched to what somebody tunes by its stream addresses or
//! its RadioDNS id, so a preset saved from Radio Browser gains the station's own
//! track names with nothing to set up.

use std::path::Path;
use std::sync::{Arc, OnceLock, RwLock};

use kdl::{KdlDocument, KdlNode, KdlValue};
use regex::Regex;
use serde_json::Value;

use crate::sources::upnp::xml;

const BUNDLED: &[(&str, &str)] = &[
    ("at.kdl", include_str!("packs/at.kdl")),
    ("ch.kdl", include_str!("packs/ch.kdl")),
    ("de.kdl", include_str!("packs/de.kdl")),
    ("fr.kdl", include_str!("packs/fr.kdl")),
    ("gb.kdl", include_str!("packs/gb.kdl")),
    ("nl.kdl", include_str!("packs/nl.kdl")),
    ("no.kdl", include_str!("packs/no.kdl")),
    ("se.kdl", include_str!("packs/se.kdl")),
    ("us.kdl", include_str!("packs/us.kdl")),
];

/// The most often anybody's server is asked, in seconds.
const MIN_EVERY: u64 = 5;
const MAX_PACK: u64 = 1024 * 1024;

/// A broadcaster whose stations come from its own RadioDNS service list.
#[derive(Debug, Clone, PartialEq)]
pub struct Broadcaster {
    pub fqdn: String,
    pub name: String,
    pub region: String,
    pub country: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Json,
    Xml,
    Sse,
}

/// Where a station says what is on, and how to read it.
#[derive(Debug, Clone)]
pub struct NowFeed {
    pub format: Format,
    pub url: String,
    pub every: u64,
    artist: Vec<Selector>,
    title: Vec<Selector>,
    album: Vec<Selector>,
    artwork: Vec<Selector>,
    start: Vec<Selector>,
    end: Vec<Selector>,
    duration: Vec<Selector>,
    /// A list whose element on now is the root of the paths above, and where
    /// in an element its start and end are.
    on: Option<(Option<Selector>, Selector, Selector)>,
    /// Paths that must hold something, or what is on is not a song.
    needs: Vec<Selector>,
    zone: Option<chrono_tz::Tz>,
    /// One text holding both names, title first.
    title_first: bool,
}

#[derive(Debug, Clone)]
pub struct PackStation {
    pub id: String,
    pub name: String,
    pub country: String,
    pub region: String,
    pub genres: Vec<String>,
    pub homepage: Option<String>,
    pub logo: Option<String>,
    pub streams: Vec<String>,
    /// Fragments of an address that are this station at any bitrate.
    matches: Vec<String>,
    /// `<gcc>.<pi>` ids in the station list that are this station.
    pub radiodns: Vec<String>,
    pub now: Option<NowFeed>,
    /// Lines that are never music here.
    pub ignore: Vec<Regex>,
    /// `Title - Artist` in this station's stream titles.
    pub title_first: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Packs {
    pub broadcasters: Vec<Broadcaster>,
    pub stations: Vec<PackStation>,
}

/// What a feed said is on.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OnAir {
    pub artist: Option<String>,
    pub title: String,
    pub album: Option<String>,
    pub artwork: Option<String>,
    /// Unix seconds.
    pub start: Option<i64>,
    pub end: Option<i64>,
}

// ── Selectors ──────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq)]
enum Step {
    Key(String),
    Index(usize),
    /// The first element whose fields all have these values.
    Where(Vec<(Vec<String>, String)>),
}

/// `data[offset.now_playing=true].titles.primary`: keys by name, `[0]` by
/// place, `[key=value&key=value]` by content.
#[derive(Debug, Clone, PartialEq)]
pub struct Selector(Vec<Step>);

impl Selector {
    pub fn parse(s: &str) -> Result<Self, String> {
        let mut steps = Vec::new();
        let mut rest = s.trim();
        while !rest.is_empty() {
            if let Some(r) = rest.strip_prefix('[') {
                let (inside, after) =
                    r.split_once(']').ok_or_else(|| format!("`{s}`: a `[` is never closed"))?;
                steps.push(if let Ok(i) = inside.trim().parse() {
                    Step::Index(i)
                } else {
                    let tests: Option<Vec<_>> = inside
                        .split('&')
                        .map(|t| {
                            let (k, v) = t.split_once('=')?;
                            let path = k.trim().split('.').map(str::to_string).collect();
                            Some((path, v.trim().to_string()))
                        })
                        .collect();
                    Step::Where(tests.ok_or_else(|| {
                        format!("`{s}`: `[{inside}]` is neither a number nor key=value")
                    })?)
                });
                rest = after.strip_prefix('.').unwrap_or(after);
            } else {
                let end = rest.find(['.', '[']).unwrap_or(rest.len());
                if end == 0 {
                    return Err(format!("`{s}`: an empty step"));
                }
                steps.push(Step::Key(rest[..end].to_string()));
                rest = rest[end..].strip_prefix('.').unwrap_or(&rest[end..]);
            }
        }
        if steps.is_empty() {
            return Err("an empty path".into());
        }
        Ok(Selector(steps))
    }

    fn walk<'a>(&self, root: &'a Value) -> Option<&'a Value> {
        let mut v = root;
        for step in &self.0 {
            v = match step {
                Step::Key(k) => v.get(k)?,
                Step::Index(i) => match v {
                    Value::Array(a) => a.get(*i)?,
                    // One XML child is a value, two are a list.
                    other if *i == 0 && !other.is_null() => other,
                    _ => return None,
                },
                Step::Where(tests) => {
                    let one = std::slice::from_ref(v);
                    let list = v.as_array().map_or(one, Vec::as_slice);
                    list.iter().find(|item| {
                        tests.iter().all(|(path, want)| {
                            let at = path.iter().try_fold(*item, |v, k| v.get(k));
                            at.and_then(plain).is_some_and(|s| s == *want)
                        })
                    })?
                }
            };
        }
        Some(v)
    }
}

/// A leaf as text; an XML element with attributes keeps its text in `#text`.
fn plain(v: &Value) -> Option<String> {
    let s = match v {
        Value::String(s) => s.trim().to_string(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Object(o) => return o.get("#text").and_then(plain),
        _ => return None,
    };
    (!s.is_empty()).then_some(s)
}

fn first(paths: &[Selector], root: &Value) -> Option<String> {
    paths.iter().find_map(|p| p.walk(root).and_then(plain))
}

/// An XML document in the shape a JSON one has: children by name, repeated
/// ones as a list, attributes as `@name`.
fn xml_value(n: &xml::Node) -> Value {
    if n.children.is_empty() && n.attrs.is_empty() {
        return Value::String(n.text.trim().to_string());
    }
    let mut o = serde_json::Map::new();
    for (k, v) in &n.attrs {
        o.insert(format!("@{k}"), Value::String(v.clone()));
    }
    if !n.text.trim().is_empty() {
        o.insert("#text".into(), Value::String(n.text.trim().to_string()));
    }
    for c in &n.children {
        let v = xml_value(c);
        match o.get_mut(&c.name) {
            None => {
                o.insert(c.name.clone(), v);
            }
            Some(Value::Array(a)) => a.push(v),
            Some(was) => *was = Value::Array(vec![was.take(), v]),
        }
    }
    Value::Object(o)
}

/// A moment as broadcasters write it: seconds or milliseconds since 1970,
/// `/Date(1797918203000)/`, or ISO 8601, in `zone` when it names none.
fn moment(s: &str, zone: Option<chrono_tz::Tz>) -> Option<i64> {
    use chrono::TimeZone;
    let digits = s
        .strip_prefix("/Date(")
        .map(|r| r.split(|c: char| !c.is_ascii_digit()).next().unwrap_or_default())
        .unwrap_or(s);
    if let Ok(n) = digits.parse::<f64>() {
        let secs = if n > 100_000_000_000.0 { n / 1000.0 } else { n };
        return (secs > 1_000_000_000.0 && secs < 100_000_000_000.0).then_some(secs as i64);
    }
    if let Ok(t) = chrono::DateTime::parse_from_rfc3339(s) {
        return Some(t.timestamp());
    }
    let naive = ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%d %H:%M:%S%.f"]
        .iter()
        .find_map(|f| chrono::NaiveDateTime::parse_from_str(s, f).ok())?;
    match zone {
        Some(z) => z.from_local_datetime(&naive).earliest().map(|t| t.timestamp()),
        None => Some(naive.and_utc().timestamp()),
    }
}

fn seconds(s: &str) -> Option<i64> {
    if let Some(n) = crate::radiodns::spi::iso_duration(s) {
        return Some(i64::from(n));
    }
    if let Some((m, secs)) = s.split_once(':') {
        return Some(m.parse::<i64>().ok()?.checked_mul(60)? + secs.parse::<i64>().ok()?);
    }
    let n: f64 = s.parse().ok()?;
    // No song lasts three hours, so a larger number is milliseconds.
    Some(if n > 10_800.0 { n / 1000.0 } else { n } as i64).filter(|n| *n > 0)
}

impl NowFeed {
    /// What `body` says is on at `now`. `Ok(None)` is a station saying that
    /// nothing is, which is not the same as an answer nobody could read.
    pub fn read(&self, body: &str, now: i64) -> Result<Option<OnAir>, String> {
        let root = match self.format {
            Format::Json | Format::Sse => {
                serde_json::from_str(body).map_err(|e| format!("not JSON: {e}"))?
            }
            Format::Xml => xml_value(&xml::parse(body)),
        };
        let at = |p: &Selector, v| p.walk(v).and_then(plain).and_then(|s| moment(&s, self.zone));
        let root = match &self.on {
            None => &root,
            Some((list, start, end)) => {
                let list = match list {
                    Some(p) => p.walk(&root),
                    None => Some(&root),
                };
                let on = list.and_then(Value::as_array).and_then(|l| {
                    l.iter().rev().find(|v| {
                        at(start, v).is_some_and(|s| s <= now)
                            && at(end, v).is_some_and(|e| now < e)
                    })
                });
                match on {
                    Some(v) => v,
                    None => return Ok(None),
                }
            }
        };
        if self.needs.iter().any(|p| p.walk(root).and_then(plain).is_none()) {
            return Ok(None);
        }
        let Some(title) = first(&self.title, root) else { return Ok(None) };
        let mut on = OnAir {
            artist: first(&self.artist, root),
            title,
            album: first(&self.album, root),
            artwork: first(&self.artwork, root)
                .filter(|u| u.starts_with("https://") || u.starts_with("http://")),
            start: first(&self.start, root).and_then(|s| moment(&s, self.zone)),
            end: first(&self.end, root).and_then(|s| moment(&s, self.zone)),
        };
        if self.title_first && self.artist.is_empty() {
            on.title = swap(&on.title);
        }
        if on.end.is_none() {
            let length = first(&self.duration, root).and_then(|s| seconds(&s));
            on.end = on.start.zip(length).map(|(s, l)| s.saturating_add(l));
        }
        // A last song that is over, still in the answer between two others.
        if on.end.is_some_and(|e| e < now) || on.start.is_some_and(|s| s > now + 5) {
            return Ok(None);
        }
        Ok(Some(on))
    }
}

/// The next whole server-sent event in `buf`, taken out of it: its data.
pub fn next_event(buf: &mut Vec<u8>) -> Option<String> {
    loop {
        let end = |sep: &[u8]| memchr::memmem::find(buf, sep).map(|i| (i, sep.len()));
        let (at, len) = [end(b"\n\n"), end(b"\r\n\r\n")].into_iter().flatten().min()?;
        let event: Vec<u8> = buf.drain(..at + len).collect();
        let event = String::from_utf8_lossy(&event);
        let data: Vec<&str> = event
            .lines()
            .filter_map(|l| l.strip_prefix("data:"))
            .map(|d| d.strip_prefix(' ').unwrap_or(d))
            .collect();
        // A comment or a keep-alive has none.
        if !data.is_empty() {
            return Some(data.join("\n"));
        }
    }
}

/// `Title - Artist` as `Artist - Title`.
pub fn swap(line: &str) -> String {
    [" - ", " – ", " — ", " / "]
        .iter()
        .find_map(|sep| line.split_once(sep).map(|(t, a)| format!("{}{sep}{}", a.trim(), t.trim())))
        .unwrap_or_else(|| line.to_string())
}

// ── Reading a pack ─────────────────────────────────────────

fn arg(n: &KdlNode) -> Option<&str> {
    n.entries().iter().find(|e| e.name().is_none()).and_then(|e| e.value().as_string())
}

fn args(n: &KdlNode) -> impl Iterator<Item = &str> {
    n.entries().iter().filter(|e| e.name().is_none()).filter_map(|e| e.value().as_string())
}

fn prop<'a>(n: &'a KdlNode, name: &str) -> Option<&'a str> {
    n.get(name).and_then(KdlValue::as_string)
}

fn children(n: &KdlNode) -> &[KdlNode] {
    n.children().map_or(&[], |c| c.nodes())
}

fn web(url: &str) -> Result<String, String> {
    super::listing::clean_stream_url(url).map_err(|e| format!("`{url}`: {e}"))
}

fn feed(n: &KdlNode) -> Result<NowFeed, String> {
    let url = prop(n, "url").ok_or("`now` needs a url")?;
    if !url.starts_with("https://") && !url.starts_with("http://") {
        return Err(format!("`{url}` is not a web address"));
    }
    let mut f = NowFeed {
        format: match prop(n, "type").unwrap_or("json") {
            "json" => Format::Json,
            "xml" => Format::Xml,
            "sse" => Format::Sse,
            t => return Err(format!("`now` type `{t}` is not json, xml or sse")),
        },
        url: url.to_string(),
        every: n
            .get("every")
            .and_then(KdlValue::as_integer)
            .map_or(15, |v| v.clamp(MIN_EVERY as i128, 300) as u64),
        artist: Vec::new(),
        title: Vec::new(),
        album: Vec::new(),
        artwork: Vec::new(),
        start: Vec::new(),
        end: Vec::new(),
        duration: Vec::new(),
        on: None,
        needs: Vec::new(),
        zone: prop(n, "zone")
            .map(|z| z.parse().map_err(|_| format!("`{z}` is not a time zone")))
            .transpose()?,
        title_first: prop(n, "order") == Some("title-artist"),
    };
    for c in children(n) {
        let slot = match c.name().value() {
            "artist" => &mut f.artist,
            "title" => &mut f.title,
            "album" => &mut f.album,
            "artwork" => &mut f.artwork,
            "start" => &mut f.start,
            "end" => &mut f.end,
            "duration" => &mut f.duration,
            "needs" => &mut f.needs,
            "on" => {
                let part = |k: &str| Selector::parse(prop(c, k).unwrap_or(k));
                f.on =
                    Some((arg(c).map(Selector::parse).transpose()?, part("start")?, part("end")?));
                continue;
            }
            other => return Err(format!("`now` has no `{other}`")),
        };
        for path in args(c) {
            slot.push(Selector::parse(path)?);
        }
    }
    if f.title.is_empty() {
        return Err("`now` needs a title path".into());
    }
    Ok(f)
}

fn station(
    n: &KdlNode,
    pack: &str,
    country: &str,
    feeds: &[(String, NowFeed)],
) -> Result<PackStation, String> {
    let id = arg(n).ok_or("a station needs an id")?;
    let mut s = PackStation {
        id: format!("{pack}.{id}"),
        name: prop(n, "name").unwrap_or(id).to_string(),
        country: country.to_string(),
        region: prop(n, "region").unwrap_or_default().to_string(),
        genres: Vec::new(),
        homepage: None,
        logo: None,
        streams: Vec::new(),
        matches: Vec::new(),
        radiodns: Vec::new(),
        now: None,
        ignore: Vec::new(),
        title_first: prop(n, "order") == Some("title-artist"),
    };
    for c in children(n) {
        let what = c.name().value();
        match what {
            "stream" => {
                for u in args(c) {
                    s.streams.push(web(u)?);
                }
            }
            "match" => s.matches.extend(args(c).map(str::to_ascii_lowercase)),
            "genre" => s.genres.extend(args(c).map(str::to_string)),
            "radiodns" => s.radiodns.extend(args(c).map(str::to_ascii_lowercase)),
            "homepage" => s.homepage = arg(c).map(web).transpose()?,
            "logo" => s.logo = arg(c).map(web).transpose()?,
            "ignore" => {
                for r in args(c) {
                    s.ignore.push(rule(r)?);
                }
            }
            "now" => {
                let mut f = match arg(c) {
                    Some(name) => feeds
                        .iter()
                        .find(|(n, _)| n == name)
                        .map(|(_, f)| f.clone())
                        .ok_or_else(|| format!("no `now` is called `{name}`"))?,
                    None => feed(c)?,
                };
                // `{id}` and the like, from the station's own line.
                for e in c.entries() {
                    if let (Some(k), Some(v)) = (e.name(), e.value().as_string()) {
                        f.url = f.url.replace(&format!("{{{}}}", k.value()), v);
                    }
                }
                if f.url.contains('{') {
                    return Err(format!("`{}` has a part nothing fills", f.url));
                }
                s.now = Some(f);
            }
            _ => return Err(format!("a station has no `{what}`")),
        }
    }
    if s.streams.is_empty() && s.radiodns.is_empty() {
        return Err("a station needs a stream or a radiodns id".into());
    }
    Ok(s)
}

/// A rule for lines that are not music, whatever their case. The `regex` crate
/// runs in linear time, so a clumsy one costs nothing but itself.
pub fn rule(r: &str) -> Result<Regex, String> {
    regex::RegexBuilder::new(r)
        .case_insensitive(true)
        .size_limit(256 * 1024)
        .build()
        .map_err(|e| format!("`{r}` is not a pattern: {e}"))
}

/// One file. A station that is wrong is left out and said so; the rest of the
/// pack still loads.
pub fn parse(text: &str) -> Result<(String, Packs, Vec<String>), String> {
    let doc: KdlDocument = crate::config::layers::parse_kdl(text)?;
    let node = doc.get("pack").ok_or("no `pack` in it")?;
    let id = arg(node).ok_or("`pack` needs an id")?.to_ascii_lowercase();
    let country = prop(node, "country").unwrap_or(&id).to_ascii_uppercase();
    let mut out = Packs::default();
    let mut wrong = Vec::new();
    let mut feeds = Vec::new();
    for n in children(node).iter().filter(|n| n.name().value() == "now") {
        match (arg(n), feed(n)) {
            (Some(name), Ok(f)) => feeds.push((name.to_string(), f)),
            (None, _) => wrong.push("a shared `now` needs a name".into()),
            (_, Err(e)) => wrong.push(e),
        }
    }
    for n in children(node) {
        match n.name().value() {
            "now" => {}
            "radiodns" => match arg(n) {
                Some(fqdn) => out.broadcasters.push(Broadcaster {
                    fqdn: fqdn.to_string(),
                    name: prop(n, "name").unwrap_or(fqdn).to_string(),
                    region: prop(n, "region").unwrap_or_default().to_string(),
                    country: country.clone(),
                }),
                None => wrong.push("`radiodns` needs a broadcaster's address".into()),
            },
            "station" => match station(n, &id, &country, &feeds) {
                Ok(s) => out.stations.push(s),
                Err(e) => wrong.push(format!("station {}: {e}", arg(n).unwrap_or("?"))),
            },
            other => wrong.push(format!("a pack has no `{other}`")),
        }
    }
    Ok((id, out, wrong))
}

/// The bundled packs with the owner's laid over them, and what was wrong.
pub fn load(dir: Option<&Path>) -> (Packs, Vec<String>) {
    let mut packs: Vec<(String, Packs)> = Vec::new();
    let mut notices = Vec::new();
    let mut add = |name: &str, text: &str| match parse(text) {
        Ok((id, p, wrong)) => {
            notices.extend(wrong.into_iter().map(|w| format!("{name}: {w}")));
            packs.retain(|(other, _)| *other != id);
            packs.push((id, p));
        }
        Err(e) => notices.push(format!("{name}: {e}")),
    };
    for (name, text) in BUNDLED {
        add(name, text);
    }
    if let Some(dir) = dir {
        match std::fs::read_dir(dir) {
            Ok(entries) => {
                let mut files: Vec<_> = entries
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.extension().is_some_and(|x| x == "kdl"))
                    .collect();
                files.sort();
                for p in files {
                    let name = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
                    if std::fs::metadata(&p).map_or(0, |m| m.len()) > MAX_PACK {
                        add(&name, "");
                        continue;
                    }
                    match std::fs::read_to_string(&p) {
                        Ok(text) => add(&name, &text),
                        Err(e) => tracing::warn!("📻 Station pack {name}: {e}"),
                    }
                }
            }
            Err(e) => tracing::warn!("📻 Station packs in {}: {e}", dir.display()),
        }
    }
    let mut out = Packs::default();
    for (_, p) in packs {
        out.broadcasters.extend(p.broadcasters);
        out.stations.extend(p.stations);
    }
    (out, notices)
}

fn cell() -> &'static RwLock<Arc<Packs>> {
    static PACKS: OnceLock<RwLock<Arc<Packs>>> = OnceLock::new();
    PACKS.get_or_init(|| RwLock::new(Arc::new(load(None).0)))
}

/// The packs in use: the bundled ones until [`install`] adds the owner's.
pub fn all() -> Arc<Packs> {
    cell().read().map(|p| p.clone()).unwrap_or_default()
}

/// Read `dir` at startup.
pub fn install(dir: Option<&Path>) {
    let (packs, notices) = load(dir);
    for n in notices {
        tracing::warn!("📻 Station pack {n}");
    }
    if let Ok(mut p) = cell().write() {
        *p = Arc::new(packs);
    }
}

/// A stream address without what changes from one listener to the next.
fn bare(url: &str) -> String {
    let url = url.split(['?', '#']).next().unwrap_or(url).trim_end_matches('/');
    url.split_once("://").map_or(url, |(_, r)| r).to_ascii_lowercase()
}

impl Packs {
    /// The station at a stream address or under a station-list id.
    pub fn find(&self, station_id: &str, stream: Option<&str>) -> Option<&PackStation> {
        let stream = stream.map(bare);
        self.stations.iter().find(|s| {
            s.radiodns.iter().any(|r| r == station_id)
                || stream.as_ref().is_some_and(|u| {
                    s.streams.iter().any(|x| bare(x) == *u)
                        || s.matches.iter().any(|m| u.contains(m))
                })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn on(station: &str, body: &str, now: i64) -> Option<OnAir> {
        let packs = all();
        let s = packs.stations.iter().find(|s| s.id == station).expect(station);
        s.now.as_ref().unwrap().read(body, now).unwrap()
    }

    #[test]
    fn every_bundled_pack_is_whole() {
        let (packs, notices) = load(None);
        assert!(notices.is_empty(), "{notices:#?}");
        assert_eq!(packs.broadcasters.len(), 9);
        let mut ids: Vec<_> = packs.stations.iter().map(|s| &s.id).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), packs.stations.len());
        // Each station is found by its own stream, and not another's.
        for s in &packs.stations {
            for u in &s.streams {
                assert_eq!(packs.find("", Some(u)).unwrap().id, s.id, "{u}");
            }
        }
    }

    /// What each broadcaster answered on 2026-12-22, with what was on.
    #[test]
    fn real_answers_name_the_song_that_is_on() {
        let cases = [
            (
                "fr.fip",
                include_str!("fixtures/radiofrance.json"),
                1_797_918_500,
                "Galactic & Irma Thomas",
                "Where I belong",
            ),
            ("gb.6music", include_str!("fixtures/bbc.json"), 0, "Oasis", "Acquiesce"),
            (
                "us.somafm-groovesalad",
                include_str!("fixtures/somafm.json"),
                1_797_918_600,
                "Galimatias",
                "To The Moon And Beyond",
            ),
            (
                "us.kexp",
                include_str!("fixtures/kexp.json"),
                1_797_918_500,
                "Ven y Mira",
                "Catecrecis",
            ),
            (
                "ch.srf3",
                include_str!("fixtures/srgssr.json"),
                1_797_918_500,
                "HOLLY HUMBERSTONE",
                "TO LOVE SOMEBODY",
            ),
            (
                "no.p3",
                include_str!("fixtures/nrk.json"),
                1_797_918_600,
                "Justin Timberlake",
                "Mirrors",
            ),
            (
                "nl.radio2",
                include_str!("fixtures/npo.json"),
                1_797_918_300,
                "Lifehouse",
                "Hanging By A Moment",
            ),
        ];
        for (station, body, now, artist, title) in cases {
            let got = on(station, body, now).unwrap_or_else(|| panic!("{station}"));
            assert_eq!(
                (got.artist.as_deref(), got.title.as_str()),
                (Some(artist), title),
                "{station}"
            );
        }
        let nrk = on("no.p3", include_str!("fixtures/nrk.json"), 1_797_918_600).unwrap();
        assert_eq!((nrk.start, nrk.end), (Some(1_797_918_583), Some(1_797_918_859)));
    }

    #[test]
    fn a_song_that_is_over_is_not_on() {
        assert_eq!(on("fr.fip", include_str!("fixtures/radiofrance.json"), 1_797_918_700), None);
        assert_eq!(on("nl.radio2", include_str!("fixtures/npo.json"), 1_797_920_000), None);
        // Only the song before is named.
        assert_eq!(on("se.p3", include_str!("fixtures/sr.json"), 1_797_918_300), None);
    }

    #[test]
    fn a_programme_is_not_a_song() {
        let talk =
            r#"{"now":{"firstLine":"Les Matins","secondLine":"France Culture","startTime":1}}"#;
        assert_eq!(on("fr.culture", talk, 1_797_918_500), None);
    }

    #[test]
    fn orf_items_are_told_apart_by_their_times() {
        let body = include_str!("fixtures/orf.json");
        let v: Value = serde_json::from_str(body).unwrap();
        let item = &v[0]["items"][1];
        let start = item["start"].as_i64().unwrap() / 1000;
        let got = on("at.fm4", body, start + 10).unwrap();
        assert_eq!(got.title, item["title"].as_str().unwrap());
        assert_eq!(got.artist.as_deref(), item["interpreter"].as_str());
    }

    #[test]
    fn xml_and_one_line_texts_are_read_the_same_way() {
        let pack = r##"
            pack "xx" country="XX" {
                station "a" name="A" {
                    stream "https://example.org/a.mp3"
                    ignore "^promo"
                    now type="xml" url="https://example.org/{ch}.xml" ch="7" order="title-artist" {
                        title "RadioInfo.Table[0].Now" "RadioInfo.Table.Now.@text"
                    }
                }
                station "b" { stream "https://example.org/b.mp3"; now "nobody" }
            }"##;
        let (id, p, wrong) = parse(pack).unwrap();
        assert_eq!((id.as_str(), p.stations.len()), ("xx", 1));
        assert!(wrong[0].contains("station b"), "{wrong:?}");
        let f = p.stations[0].now.as_ref().unwrap();
        assert_eq!(f.url, "https://example.org/7.xml");
        let got = f.read("<RadioInfo><Table><Now>Hyperballad - Björk</Now></Table></RadioInfo>", 0);
        assert_eq!(got.unwrap().unwrap().title, "Björk - Hyperballad");
        assert!(p.stations[0].ignore[0].is_match("PROMO: tonight"));
    }

    #[test]
    fn events_are_taken_whole() {
        let mut buf = b": ping\n\nevent: x\ndata: {\"a\":\ndata: 1}\n\ndata: {".to_vec();
        assert_eq!(next_event(&mut buf).as_deref(), Some("{\"a\":\n1}"));
        assert_eq!(next_event(&mut buf), None);
        assert_eq!(buf, b"data: {");
    }

    #[test]
    fn a_path_that_makes_no_sense_is_refused() {
        for bad in ["", "a..b", "a[b", "a[b]"] {
            assert!(Selector::parse(bad).is_err(), "{bad}");
        }
        assert!(parse("station \"a\"").is_err());
    }

    #[test]
    fn moments_in_every_spelling() {
        let ams = Some(chrono_tz::Europe::Amsterdam);
        for s in [
            "1797918203",
            "1797918203000",
            "/Date(1797918203000+0100)/",
            "2026-12-22T06:43:23+01:00",
        ] {
            assert_eq!(moment(s, None), Some(1_797_918_203), "{s}");
        }
        assert_eq!(moment("2026-12-22T06:43:23", ams), Some(1_797_918_203));
        assert_eq!(moment("7", None), None);
        assert_eq!(
            (seconds("PT4M36S"), seconds("3:05"), seconds("150012")),
            (Some(276), Some(185), Some(150))
        );
    }
}
