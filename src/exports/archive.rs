//! An import archive: a history somebody's own computer has already read, as a
//! `.tar.zst` of JSON lines.
//!
//! An Apple or Takeout copy can be tens of gigabytes, of which the listening
//! history is a few megabytes. A client that reads it where it lies sends only
//! that, and what it sends is what the parsers here would have made of it:
//!
//! ```text
//! manifest.json          first, always
//! plays/0001.jsonl       one play to a line, in the order they are imported
//! feedback.jsonl         ListenBrainz's loves, for `listens` only
//! ```
//!
//! One archive holds one [`Kind`] of line, and each kind is a type that already
//! existed: [`Heard`], `spotify::Entry`, `rockbox::LogEntry`, or a listen as
//! ListenBrainz and our own export write it. So a play has the same key
//! through this door as through `/import/file`, and is held once.
//!
//! This module is the format and nothing else. `server::import_archive` is the
//! endpoint, and inserts through the functions `/import/file` uses.

use super::{apple, takeout, Found, Group, Heard, GROUPS};
use crate::rockbox::LogEntry;
use crate::spotify;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::io::{BufRead, BufReader, Read};

/// What `format` says, so any other tar is refused by name.
pub const FORMAT: &str = "tapedeck-import";
/// The version read here. A client asks for nothing: it is told in the 400.
pub const VERSION: u32 = 1;
pub const MANIFEST: &str = "manifest.json";
pub const FEEDBACK: &str = "feedback.jsonl";

/// Unpacked, all files together. 70,000 listens of our own export, which is
/// the wordiest line there is, are 118 MB.
const MAX_UNPACKED: u64 = 1024 * 1024 * 1024;
/// Plays, Spotify and Rockbox archives are parsed whole before anything is
/// stored (the importers they feed take a whole history), so they get a
/// tighter bound than listens, which are stored as they are read. Half a
/// million plays is fifty a day for 27 years; a parsed play is a few hundred
/// bytes, so this holds what one archive can make the server keep to about
/// half a gigabyte.
const MAX_HELD_UNPACKED: u64 = 256 * 1024 * 1024;
const MAX_HELD_ROWS: usize = 500_000;
const MAX_MANIFEST: u64 = 1024 * 1024;
const MAX_FEEDBACK: u64 = 32 * 1024 * 1024;
const MAX_FILES: usize = 1000;
/// `ClientReport::RAW_LIMIT` is 10 KB of a listen; nothing else in one is long.
const MAX_LINE: u64 = 256 * 1024;
/// 32 MB of window. Every zstd level up to 19 needs 8 MB or less; without this
/// a frame could ask a 512 MB board for 128.
const WINDOW_LOG: u32 = 25;
/// A key longer than this was not made by any importer.
const MAX_KEY: usize = 512;

/// What one line of the archive is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// [`Heard`], from an Apple Music or Google Takeout copy.
    Plays,
    /// `spotify::Entry`.
    Spotify,
    /// `rockbox::LogEntry`, its times already UTC.
    Rockbox,
    /// A listen as ListenBrainz or Tapedeck exports it.
    Listens,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    pub format: String,
    pub version: u32,
    pub kind: Kind,
    /// Who packed it: "Starling 0.1.0 (Linux)". For the log line.
    #[serde(default)]
    pub client: Option<String>,
    /// For `plays`: `apple_music` or `google_takeout`. For `rockbox`: the
    /// player, as the log's `#CLIENT` names it.
    #[serde(default)]
    pub source: Option<String>,
    pub files: Vec<Listed>,
}

/// A file of the archive, in the order it is packed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Listed {
    pub path: String,
    pub bytes: u64,
    /// Lines that are not blank.
    pub rows: u64,
    pub sha256: String,
}

impl Manifest {
    /// Plays the archive says it holds.
    pub fn plays(&self) -> usize {
        let rows: u64 = self.files.iter().filter(|f| f.path != FEEDBACK).map(|f| f.rows).sum();
        usize::try_from(rows).unwrap_or(usize::MAX)
    }

    fn check(&self) -> Result<(), String> {
        if self.format != FORMAT {
            return Err(NOT_ONE.into());
        }
        if self.version != VERSION {
            return Err(format!(
                "That is version {} of the import archive, and this Tapedeck reads {VERSION}",
                self.version
            ));
        }
        if self.kind == Kind::Plays && found_format(self.source.as_deref()).is_none() {
            return Err(
                "source must be apple_music or google_takeout for an archive of plays".into()
            );
        }
        if self.files.len() > MAX_FILES {
            return Err(format!("An import archive holds at most {MAX_FILES} files"));
        }
        let mut seen = HashSet::new();
        let mut total = 0u64;
        for f in &self.files {
            let name = f.path.strip_prefix("plays/").and_then(|n| n.strip_suffix(".jsonl"));
            let plays = name.is_some_and(|n| {
                !n.is_empty() && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
            });
            let loves = self.kind == Kind::Listens && f.path == FEEDBACK;
            if !plays && !loves {
                return Err(format!("An import archive has no place for {:?}", f.path));
            }
            if !seen.insert(f.path.as_str()) {
                return Err(format!("The manifest names {} twice", f.path));
            }
            if loves && f.bytes > MAX_FEEDBACK {
                return Err(format!("{FEEDBACK} is over 32 MB"));
            }
            total = total.saturating_add(f.bytes);
        }
        if total > MAX_UNPACKED {
            return Err("That archive unpacks to more than 1 GB. Send it as several".into());
        }
        if self.kind != Kind::Listens && (total > MAX_HELD_UNPACKED || self.plays() > MAX_HELD_ROWS)
        {
            return Err(format!(
                "An archive of {:?} holds at most {MAX_HELD_ROWS} plays and 256 MB. Send it as several",
                self.kind
            ));
        }
        if self.plays() == 0 {
            return Err("That archive holds no plays".into());
        }
        Ok(())
    }
}

const NOT_ONE: &str = "That is not a Tapedeck import archive (.tar.zst)";

/// `Found::format`, which is one of ours and never the sender's text.
pub fn found_format(source: Option<&str>) -> Option<&'static str> {
    ["apple_music", "google_takeout"].into_iter().find(|f| Some(*f) == source)
}

/// Read an archive front to back, checking every file against the manifest:
/// its name, its length, its count of lines and its SHA-256. `each` is given
/// the lines in order, and stops the reading by returning an error.
///
/// Memory is one line and the zstd window, whatever the archive holds. A file
/// is only known to be whole once its last line has been handed over, so the
/// endpoint walks an archive once to check it and again to import it.
pub fn walk<E>(bytes: &[u8], mut each: E) -> Result<Manifest, String>
where
    E: FnMut(&Manifest, &Listed, &str) -> Result<(), String>,
{
    let mut zst = zstd::Decoder::new(bytes).map_err(|_| NOT_ONE.to_string())?;
    zst.window_log_max(WINDOW_LOG).map_err(|e| e.to_string())?;
    // Headers and padding are on top of what the manifest admits to.
    let headroom = MAX_MANIFEST + (MAX_FILES as u64 + 4) * 1024;
    let mut tar = tar::Archive::new(zst.take(MAX_UNPACKED + headroom));
    // `raw`: a GNU long name is otherwise read into memory whole, at whatever
    // length its header claims. No path here is long enough to need one.
    let mut entries = tar.entries().map_err(|_| NOT_ONE.to_string())?.raw(true);

    let first = entries.next().ok_or(NOT_ONE)?.map_err(|_| NOT_ONE.to_string())?;
    if first.path_bytes().as_ref() != MANIFEST.as_bytes() || first.size() > MAX_MANIFEST {
        return Err(NOT_ONE.into());
    }
    let manifest: Manifest =
        serde_json::from_reader(first).map_err(|e| format!("Unreadable manifest.json: {e}"))?;
    manifest.check()?;

    for f in &manifest.files {
        let broken = |e: std::io::Error| format!("Could not read {}: {e}", f.path);
        let entry = entries
            .next()
            .ok_or_else(|| format!("The archive ends before {}", f.path))?
            .map_err(broken)?;
        if entry.header().entry_type() != tar::EntryType::Regular
            || entry.path_bytes().as_ref() != f.path.as_bytes()
        {
            return Err(format!("The archive has something else where {} should be", f.path));
        }
        if entry.size() != f.bytes {
            return Err(format!("{} is not the length the manifest says", f.path));
        }
        let mut from = BufReader::new(entry);
        let (mut hash, mut line) = (Sha256::new(), Vec::new());
        let (mut rows, mut read) = (0u64, 0u64);
        loop {
            line.clear();
            let n = (&mut from).take(MAX_LINE).read_until(b'\n', &mut line).map_err(broken)?;
            if n == 0 {
                break;
            }
            if n as u64 == MAX_LINE && !line.ends_with(b"\n") {
                return Err(format!("{} has a line over 256 KB", f.path));
            }
            hash.update(&line);
            read += n as u64;
            let text = String::from_utf8_lossy(&line);
            let text = text.trim();
            if !text.is_empty() {
                rows += 1;
                each(&manifest, f, text)?;
            }
        }
        if read != f.bytes || !hex::encode(hash.finalize()).eq_ignore_ascii_case(&f.sha256) {
            return Err(format!("{} is damaged: its checksum doesn't match", f.path));
        }
        if rows != f.rows {
            return Err(format!("{} has {rows} lines and the manifest says {}", f.path, f.rows));
        }
    }
    if entries.next().is_some() {
        return Err("The archive holds files its manifest doesn't name".into());
    }
    Ok(manifest)
}

/// Nothing was played before 1970, or later than a day from now.
fn is_a_time(at: i64, now: i64) -> bool {
    at > 0 && at <= now + 86_400
}

/// A line of [`Kind::Plays`]; `None` when it is not a play.
pub fn heard(line: &str, now: i64) -> Option<Heard> {
    let h: Heard = serde_json::from_str(line).ok()?;
    let known = [apple::SOURCE, takeout::MUSIC_SOURCE, takeout::VIDEO_SOURCE];
    let named = |s: &str| !s.trim().is_empty();
    (known.contains(&h.source.as_str())
        && GROUPS.contains(&h.group.as_str())
        && named(&h.title)
        && h.artist.as_deref().is_none_or(named)
        && named(&h.key)
        && h.key.len() <= MAX_KEY
        && is_a_time(h.at, now))
    .then_some(h)
}

/// A line of [`Kind::Spotify`]. When it began and whether it counts are worked
/// out again from what the export itself said, so the key and the verdict are
/// this server's, whatever version of the rule the sender knew.
pub fn spotify_entry(line: &str, now: i64) -> Option<spotify::Entry> {
    let mut e: spotify::Entry = serde_json::from_str(line).ok()?;
    let id = !e.track_id.is_empty()
        && e.track_id.len() <= 64
        && e.track_id.chars().all(|c| c.is_ascii_alphanumeric());
    // A day is longer than any track; more would overflow the subtraction.
    if !id || e.title.trim().is_empty() || e.artist.trim().is_empty() || e.ms_played > 86_400_000 {
        return None;
    }
    if !is_a_time(e.ended_at, now) {
        return None;
    }
    e.timestamp = spotify::start_of_play(e.ended_at, e.ms_played);
    e.skipped = !spotify::counts_as_listen(e.ms_played, e.duration_ms);
    Some(e)
}

/// A line of [`Kind::Rockbox`].
pub fn log_entry(line: &str, now: i64) -> Option<LogEntry> {
    let e: LogEntry = serde_json::from_str(line).ok()?;
    let named = !e.title.trim().is_empty() && !e.artist.trim().is_empty();
    (named && is_a_time(e.timestamp, now)).then_some(e)
}

/// The plays of an archive as the parsers' own result. Whoever packed it chose
/// the groups, so everything in it is to be imported.
pub fn found(format: &'static str, plays: Vec<Heard>) -> Found {
    let groups = GROUPS.iter().map(|id| Group { id, label: id, included: true }).collect();
    Found { format, groups, plays, ..Default::default() }
}

/// Pack an archive the way a client does.
#[cfg(test)]
pub fn pack(kind: Kind, source: Option<&str>, files: &[(&str, String)]) -> Vec<u8> {
    let listed = files
        .iter()
        .map(|(path, text)| Listed {
            path: (*path).into(),
            bytes: text.len() as u64,
            rows: text.lines().filter(|l| !l.trim().is_empty()).count() as u64,
            sha256: hex::encode(Sha256::digest(text.as_bytes())),
        })
        .collect();
    let manifest = Manifest {
        format: FORMAT.into(),
        version: VERSION,
        kind,
        client: Some("tests".into()),
        source: source.map(str::to_string),
        files: listed,
    };
    let json = serde_json::to_string(&manifest).unwrap();
    let mut all = vec![(MANIFEST, json)];
    all.extend(files.iter().cloned());
    tests::tarred(&all)
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn tarred(files: &[(&str, String)]) -> Vec<u8> {
        let mut tar = tar::Builder::new(zstd::Encoder::new(Vec::new(), 3).unwrap());
        for (path, text) in files {
            let mut h = tar::Header::new_gnu();
            h.set_size(text.len() as u64);
            h.set_mode(0o600);
            h.set_entry_type(tar::EntryType::Regular);
            tar.append_data(&mut h, path, text.as_bytes()).unwrap();
        }
        tar.into_inner().unwrap().finish().unwrap()
    }

    fn lines(bytes: &[u8]) -> Result<Vec<String>, String> {
        let mut out = Vec::new();
        walk(bytes, |_, f, line| {
            out.push(format!("{} {line}", f.path));
            Ok(())
        })?;
        Ok(out)
    }

    fn manifest(edit: impl FnOnce(&mut serde_json::Value)) -> String {
        let mut m = serde_json::json!({
            "format": FORMAT, "version": VERSION, "kind": "listens",
            "files": [{"path": "plays/0001.jsonl", "bytes": 3, "rows": 1,
                       "sha256": hex::encode(Sha256::digest(b"{}\n"))}]
        });
        edit(&mut m);
        m.to_string()
    }

    fn with(edit: impl FnOnce(&mut serde_json::Value)) -> Result<Vec<String>, String> {
        lines(&tarred(&[(MANIFEST, manifest(edit)), ("plays/0001.jsonl", "{}\n".into())]))
    }

    #[test]
    fn lines_come_out_in_order_across_files_and_blank_ones_do_not() {
        let bytes = pack(
            Kind::Listens,
            None,
            &[
                ("plays/0001.jsonl", "{\"a\":1}\n\n{\"a\":2}\n".into()),
                ("plays/0002.jsonl", "{\"a\":3}".into()),
                (FEEDBACK, "{\"score\":1}\n".into()),
            ],
        );
        assert_eq!(
            lines(&bytes).unwrap(),
            [
                "plays/0001.jsonl {\"a\":1}",
                "plays/0001.jsonl {\"a\":2}",
                "plays/0002.jsonl {\"a\":3}",
                "feedback.jsonl {\"score\":1}",
            ]
        );
        assert_eq!(walk(&bytes, |_, _, _| Ok(())).unwrap().plays(), 3, "a love is not a play");
    }

    #[test]
    fn what_is_not_an_import_archive_is_refused_as_that() {
        assert!(with(|_| ()).is_ok(), "the archive the others break is sound");
        for bytes in [
            b"".to_vec(),
            b"PK\x03\x04 a zip".to_vec(),
            zstd::encode_all(&b"not a tar"[..], 3).unwrap(),
            tarred(&[("plays/0001.jsonl", "{}\n".into())]),
        ] {
            assert_eq!(lines(&bytes).unwrap_err(), NOT_ONE);
        }
        assert_eq!(with(|m| m["format"] = "tapedeck-archive".into()).unwrap_err(), NOT_ONE);
        assert!(with(|m| m["version"] = 2.into()).unwrap_err().contains("version 2"));
    }

    #[test]
    fn an_archive_that_is_not_what_its_manifest_says_is_refused() {
        let f = |key: &'static str, v: serde_json::Value| {
            with(move |m| m["files"][0][key] = v).unwrap_err()
        };
        assert!(f("sha256", "00".into()).contains("damaged"));
        assert!(f("rows", 2.into()).contains("lines"));
        assert!(f("bytes", 4.into()).contains("length"));
        for path in ["../plays/0001.jsonl", "plays/../x.jsonl", "/etc/passwd", "plays/.jsonl"] {
            assert!(f("path", path.into()).contains("no place"), "{path}");
        }
        assert!(f("bytes", (MAX_UNPACKED + 1).into()).contains("1 GB"));
        // A listens archive is stored as it is read; the others are held whole.
        let held = |kind: &'static str, key: &'static str, v: u64| {
            with(move |m| {
                m["kind"] = kind.into();
                m["files"][0][key] = v.into();
            })
            .unwrap_err()
        };
        let (bytes, rows) = (MAX_HELD_UNPACKED + 1, MAX_HELD_ROWS as u64 + 1);
        assert!(held("spotify", "bytes", bytes).contains("256 MB"));
        assert!(held("rockbox", "rows", rows).contains("500000 plays"));
        assert!(held("listens", "bytes", bytes).contains("length"));
        assert!(held("listens", "rows", rows).contains("lines"));

        let twice = with(|m| {
            let first = m["files"][0].clone();
            m["files"].as_array_mut().unwrap().push(first);
        });
        assert!(twice.unwrap_err().contains("twice"));
        assert!(with(|m| m["files"] = serde_json::json!([])).unwrap_err().contains("no plays"));

        let extra = tarred(&[
            (MANIFEST, manifest(|_| ())),
            ("plays/0001.jsonl", "{}\n".into()),
            ("plays/0002.jsonl", "{}\n".into()),
        ]);
        assert!(lines(&extra).unwrap_err().contains("doesn't name"));
        let short = tarred(&[(MANIFEST, manifest(|_| ()))]);
        assert!(lines(&short).unwrap_err().contains("ends before"));
    }

    #[test]
    fn plays_say_which_service_and_only_listens_carry_loves() {
        let plays = |source| pack(Kind::Plays, source, &[("plays/1.jsonl", "{}".into())]);
        assert!(lines(&plays(Some("apple_music"))).is_ok());
        assert!(lines(&plays(None)).unwrap_err().contains("source"));
        assert!(lines(&plays(Some("tidal"))).unwrap_err().contains("source"));
        let loves =
            pack(Kind::Spotify, None, &[("plays/1.jsonl", "{}".into()), (FEEDBACK, "{}".into())]);
        assert!(lines(&loves).unwrap_err().contains("no place"));
    }

    #[test]
    fn a_line_too_long_to_be_a_play_stops_the_reading() {
        let long = "x".repeat(MAX_LINE as usize + 1);
        let bytes = pack(Kind::Listens, None, &[("plays/1.jsonl", long)]);
        assert!(lines(&bytes).unwrap_err().contains("256 KB"));
    }

    const NOW: i64 = 1_790_000_000;

    #[test]
    fn a_play_must_be_one_of_ours_and_may_lack_an_artist() {
        let line = |edit: fn(&mut serde_json::Value)| {
            let mut v = serde_json::to_value(Heard {
                group: "plays".into(),
                title: "Flowers".into(),
                at: 1_751_203_356,
                key: "apple-1".into(),
                source: "apple_music".into(),
                client: "Apple Music (Windows)".into(),
                ..Default::default()
            })
            .unwrap();
            edit(&mut v);
            heard(&v.to_string(), NOW)
        };
        assert_eq!(line(|_| ()).unwrap().artist, None);
        assert!(line(|v| v["source"] = "plex".into()).is_none());
        assert!(line(|v| v["group"] = "podcasts".into()).is_none());
        assert!(line(|v| v["title"] = " ".into()).is_none());
        assert!(line(|v| v["artist"] = "".into()).is_none());
        assert!(line(|v| v["key"] = "".into()).is_none());
        assert!(line(|v| v["at"] = 0.into()).is_none());
        assert!(line(|v| v["at"] = (NOW + 90_000).into()).is_none());
        assert!(heard("[]", NOW).is_none());
    }

    #[test]
    fn a_spotify_play_is_judged_here_whatever_the_sender_made_of_it() {
        let line = r#"{"title":"T","artist":"A","timestamp":5,"track_id":"7ixCRBD0FZMRBeOBhTu2KD",
            "skipped":true,"ended_at":1713148240,"ms_played":191430,"duration_ms":194000}"#;
        let e = spotify_entry(line, NOW).unwrap();
        assert_eq!((e.timestamp, e.skipped), (1_713_148_049, false));
        for (from, to) in [
            ("7ixCRBD0FZMRBeOBhTu2KD", "spotify:track:7ix"),
            ("191430", "18446744073709551615"),
            ("1713148240", "-9223372036854775808"),
        ] {
            assert!(spotify_entry(&line.replace(from, to), NOW).is_none(), "{to}");
        }
    }
}
