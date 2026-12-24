//! Histories other services hand over on request: Apple's "Data and Privacy"
//! copy (#187) and Google Takeout (#190).
//!
//! Both are read whole and turned into the same [`Found`]: plays in groups a
//! person can tick, what was left out and why, and plays whose artist the
//! export never says. The parsers are pure; `server::exports` previews and
//! imports what they return.

pub mod apple;
pub mod archive;
pub mod takeout;

use crate::models::{AudioQuality, ClientReport, ImportProvenance, Play};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{Cursor, Read};

/// One play out of an export.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Heard {
    /// Which of [`Found::groups`] it belongs to.
    pub group: String,
    pub title: String,
    /// `None` when the export does not say: see `db::unnamed`.
    pub artist: Option<String>,
    /// Everyone credited, when the export lists them. Empty when `artist` is
    /// one string that may still hold several ("A feat. B").
    #[serde(default)]
    pub artists: Vec<String>,
    pub album: Option<String>,
    pub album_artist: Option<String>,
    /// Unix seconds at which it started.
    pub at: i64,
    pub ended_at: Option<i64>,
    /// The track's length.
    pub duration_secs: Option<i64>,
    /// How much of it played.
    pub heard_ms: Option<i64>,
    pub skipped: bool,
    /// Names this play and no other, whatever artist it ends up with.
    pub key: String,
    pub source: String,
    /// "Apple Music (Windows)".
    pub client: String,
    pub link: Option<String>,
    #[serde(default)]
    pub quality: Option<Delivered>,
}

/// The format Apple says it delivered, as the listen stores it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Delivered {
    pub codec: String,
    pub bit_depth: Option<i16>,
    pub sample_rate: Option<i32>,
    pub channels: Option<i16>,
    pub bitrate_kbps: Option<i32>,
    pub lossless: bool,
}

/// Plays a person can take or leave together.
#[derive(Debug, Clone, PartialEq)]
pub struct Group {
    pub id: &'static str,
    pub label: &'static str,
    /// Ticked unless they say otherwise.
    pub included: bool,
}

#[derive(Debug, Default)]
pub struct Found {
    /// `apple_music` or `google_takeout`.
    pub format: &'static str,
    pub groups: Vec<Group>,
    pub plays: Vec<Heard>,
    /// Why rows were not read as plays, with how many.
    pub left_out: BTreeMap<&'static str, usize>,
    /// Things worth knowing before importing.
    pub notes: Vec<String>,
}

impl Found {
    pub fn leave_out(&mut self, why: &'static str) {
        *self.left_out.entry(why).or_default() += 1;
    }
    /// The plays of the groups asked for, oldest first.
    pub fn chosen(&self, include: Option<&[String]>) -> Vec<&Heard> {
        let wanted = |g: &str| match include {
            Some(ids) => ids.iter().any(|i| i == g),
            None => self.groups.iter().any(|x| x.id == g && x.included),
        };
        let mut out: Vec<&Heard> = self.plays.iter().filter(|p| wanted(&p.group)).collect();
        out.sort_by_key(|p| p.at);
        out
    }
}

impl Heard {
    /// The listen, once somebody is known to have made it.
    pub fn listen(&self, artist: &str) -> (Play, ImportProvenance) {
        let (service, service_name) = match self.source.as_str() {
            apple::SOURCE => ("music.apple.com", "Apple Music"),
            takeout::MUSIC_SOURCE => ("music.youtube.com", "YouTube Music"),
            _ => ("youtube.com", "YouTube"),
        };
        let play = Play {
            source_id: self.key.clone(),
            source_name: self.source.clone(),
            title: self.title.clone(),
            artist: artist.to_string(),
            album: self.album.clone(),
            timestamp: self.at.max(0) as u64,
            duration: self.duration_secs.and_then(|d| u64::try_from(d).ok()).filter(|d| *d > 0),
            track_number: None,
            mbid_recording: None,
            mbid_release: None,
            mbid_artist: None,
            artists: (!self.artists.is_empty()).then(|| self.artists.clone()),
            mbid_release_group: None,
            mbid_release_track: None,
            mbid_work: None,
            mbid_album_artist: None,
            album_artist: self.album_artist.clone(),
            caa_id: None,
            caa_release_mbid: None,
            isrc: None,
            heard: Default::default(),
        };
        let provenance = ImportProvenance {
            submission_client: Some(self.client.clone()),
            ended_at: self.ended_at,
            listened_ms: self.heard_ms,
            client: ClientReport {
                music_service: Some(service.into()),
                music_service_name: Some(service_name.into()),
                origin_url: self
                    .link
                    .as_deref()
                    .and_then(ClientReport::http_link)
                    .map(str::to_string),
                ..Default::default()
            },
            quality: self.quality.as_ref().map(|q| AudioQuality {
                codec: Some(q.codec.clone()),
                bitrate: q.bitrate_kbps,
                sample_rate: q.sample_rate,
                bit_depth: q.bit_depth,
                channels: q.channels,
                is_lossless: Some(q.lossless),
                ..Default::default()
            }),
            ..Default::default()
        };
        (play, provenance)
    }
}

/// A file out of an upload: its leaf name and what is in it.
#[derive(Debug, Clone)]
pub struct File {
    pub name: String,
    pub text: String,
}

/// More text than this in one file, or in all of them, is not a history.
const MAX_TEXT: u64 = 256 * 1024 * 1024;

/// Every text file worth reading in an upload, zips opened, and the zips
/// inside those: Apple's copy is a zip of zips.
pub fn open(name: &str, bytes: &[u8]) -> Result<Vec<File>, String> {
    let mut out = Vec::new();
    let mut left = MAX_TEXT;
    open_into(name, bytes, 0, &mut left, &mut out)?;
    Ok(out)
}

fn open_into(
    name: &str,
    bytes: &[u8],
    depth: usize,
    left: &mut u64,
    out: &mut Vec<File>,
) -> Result<(), String> {
    let leaf = name.rsplit(['/', '\\']).next().unwrap_or(name).to_string();
    if !bytes.starts_with(b"PK\x03\x04") {
        out.push(File { name: leaf, text: String::from_utf8_lossy(bytes).into_owned() });
        return Ok(());
    }
    if depth > 2 {
        return Ok(());
    }
    let mut zip =
        zip::ZipArchive::new(Cursor::new(bytes)).map_err(|e| format!("Unreadable zip: {e}"))?;
    for i in 0..zip.len() {
        let Ok(entry) = zip.by_index(i) else { continue };
        let Ok(path) = entry.name().map(|n| n.into_owned()) else { continue };
        let inner = path.rsplit('/').next().unwrap_or(&path).to_string();
        if !entry.is_file() || path.starts_with("__MACOSX/") || inner.starts_with('.') {
            continue;
        }
        let nested = inner.to_ascii_lowercase().ends_with(".zip");
        if !nested && !apple::wants(&inner) && !takeout::wants(&path) {
            continue;
        }
        let mut body = Vec::new();
        entry
            .take(*left + 1)
            .read_to_end(&mut body)
            .map_err(|e| format!("Could not read {path}: {e}"))?;
        if body.len() as u64 > *left {
            return Err("That archive unpacks to more than 256 MB of history".into());
        }
        *left -= body.len() as u64;
        open_into(&inner, &body, depth + 1, left, out)?;
    }
    Ok(())
}

/// Every group either export can hold, for checking what was asked for.
pub const GROUPS: [&str; 4] = ["plays", "videos", "daily", "music"];

/// What the files are, if they are either.
pub fn read(files: &[File], zone: Option<chrono_tz::Tz>) -> Option<Found> {
    apple::read(files).or_else(|| takeout::read(files, zone))
}

/// Rows of a CSV by header, tolerant of a BOM, short rows and columns that
/// come and go between export vintages.
pub(crate) fn table(text: &str) -> Vec<Row> {
    let mut rd = csv::ReaderBuilder::new()
        .flexible(true)
        .from_reader(text.trim_start_matches('\u{feff}').as_bytes());
    let Ok(head) = rd.headers() else { return Vec::new() };
    let head: std::sync::Arc<Vec<String>> =
        std::sync::Arc::new(head.iter().map(|h| h.trim().to_ascii_lowercase()).collect());
    rd.records().flatten().map(|cells| Row { head: head.clone(), cells }).collect()
}

pub(crate) struct Row {
    head: std::sync::Arc<Vec<String>>,
    cells: csv::StringRecord,
}

impl Row {
    /// The first of these columns that holds something. "N/A" is Apple's
    /// empty.
    pub fn get(&self, names: &[&str]) -> Option<&str> {
        names.iter().find_map(|n| {
            let at = self.head.iter().position(|h| h == n)?;
            self.cells.get(at).map(str::trim).filter(|v| !v.is_empty() && *v != "N/A")
        })
    }
    pub fn int(&self, names: &[&str]) -> Option<i64> {
        // Every number in these files is a length or a place in a song, in
        // milliseconds. One past a thousand years is a damaged cell, and it
        // would overflow the first sum it met.
        const DAMAGED: f64 = 3.2e13;
        let n = self.get(names)?.parse::<f64>().ok()?;
        (n.abs() < DAMAGED).then_some(n as i64)
    }
}

/// Does this file's header line name these columns?
pub(crate) fn has_columns(text: &str, names: &[&str]) -> bool {
    let line = text.trim_start_matches('\u{feff}').lines().next().unwrap_or("");
    let line = line.to_ascii_lowercase();
    names.iter().all(|n| line.contains(n))
}

/// "Artist - Title", split at the first dash with spaces round it.
pub(crate) fn split_pair(text: &str) -> Option<(&str, &str)> {
    let (a, b) = text.split_once(" - ").or_else(|| text.split_once(" – "))?;
    let (a, b) = (a.trim(), b.trim());
    (!a.is_empty() && !b.is_empty()).then_some((a, b))
}

/// The length a play is judged against, on the rule every import uses.
pub(crate) fn is_skip(heard_ms: i64, duration_ms: Option<i64>) -> bool {
    !crate::spotify::counts_as_listen(
        heard_ms.max(0) as u64,
        duration_ms.and_then(|d| u64::try_from(d).ok()).filter(|d| *d > 0),
    )
}
