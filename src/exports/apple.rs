//! Apple's "Apple Media Services information" copy, from privacy.apple.com.
//!
//! Files are told apart by their columns: names have changed between
//! vintages. Checked against a 2025 export:
//!
//! * **`Apple Music Play Activity.csv`** is one row per *event*. A play is its
//!   `PLAY_END`; the `PLAY_START` beside it is the same play again.
//! * **A paused play is several rows.** Each resumes at the position the last
//!   one stopped (`Start Position` = the previous `End Position`), so three
//!   rows of one song that count for nothing alone are one full listen.
//! * **The artist is missing.** That vintage has `Song Name` and `Album Name`
//!   and no artist column at all. The other files say "Artist - Title", which
//!   names most songs; the rest wait for a lookup or a person (`db::unnamed`).
//! * **`Container Name` is a playlist or a station**, never read as an album.
//! * Its IP address, location, Apple ID and device identifiers are never read.

use super::{has_columns, is_skip, split_pair, table, Delivered, File, Found, Group, Heard, Row};
use std::collections::{HashMap, HashSet};

pub const SOURCE: &str = "apple_music";

/// A paused song picked up again within this long is the same play.
const RESUME_WITHIN_SECS: i64 = 3600;
/// How far a resumed position may be from where it stopped.
const POSITION_SLACK_MS: i64 = 1500;

/// Files of the archive worth unpacking. The rest is invoices and devices.
pub fn wants(leaf: &str) -> bool {
    let l = leaf.to_ascii_lowercase();
    (l.ends_with(".csv") || l.ends_with(".json"))
        && (l.starts_with("apple music") || l.contains("play activity"))
}

fn is_activity(text: &str) -> bool {
    has_columns(text, &["event type", "event start timestamp", "play duration milliseconds"])
}
fn is_daily(text: &str) -> bool {
    has_columns(text, &["track description", "date played", "play count"])
}

pub fn read(files: &[File]) -> Option<Found> {
    let activity: Vec<&File> = files.iter().filter(|f| is_activity(&f.text)).collect();
    let daily: Vec<&File> = files.iter().filter(|f| is_daily(&f.text)).collect();
    if activity.is_empty() && daily.is_empty() {
        return None;
    }
    let names = Names::learn(files);
    let mut found = Found { format: "apple_music", ..Default::default() };
    for f in &activity {
        read_activity(&f.text, &names, &mut found);
    }
    let videos = found.plays.iter().any(|p| p.group == "videos");
    let first = found.plays.iter().map(|p| p.at).min();
    for f in &daily {
        read_daily(&f.text, first, &mut found);
    }
    if !activity.is_empty() {
        found.groups.push(Group { id: "plays", label: "Songs", included: true });
    }
    if videos {
        found.groups.push(Group { id: "videos", label: "Music videos", included: true });
    }
    if found.plays.iter().any(|p| p.group == "daily") {
        found.groups.push(Group {
            id: "daily",
            label: "Daily totals, known to the hour only",
            // Alone they are the history; beside the exact plays they are the
            // years before it, which somebody has to want.
            included: activity.is_empty(),
        });
        found.notes.push(
            "Daily totals give a day and an hour, not a time. Those listens are filed at the \
             start of that hour."
                .into(),
        );
    }
    let mut seen = HashSet::new();
    let before = found.plays.len();
    found.plays.retain(|p| seen.insert(p.key.clone()));
    if before > found.plays.len() {
        found.left_out.insert("the same play listed twice", before - found.plays.len());
    }
    Some(found)
}

/// Titles and albums whose artist another file of the export names.
#[derive(Default)]
struct Names {
    by_title: HashMap<String, HashSet<String>>,
    by_album: HashMap<String, HashSet<String>>,
    /// Library Tracks: (title, album) → artist, album artist.
    library: HashMap<(String, String), (String, Option<String>)>,
}

/// Lower case, without the " - Single" and " - EP" Apple appends.
fn fold(s: &str) -> String {
    let l = s.trim().to_lowercase();
    l.trim_end_matches(" - single").trim_end_matches(" - ep").trim().to_string()
}

impl Names {
    fn learn(files: &[File]) -> Names {
        let mut n = Names::default();
        for f in files {
            if is_activity(&f.text) {
                continue;
            }
            if f.text.trim_start().starts_with('[') {
                n.learn_library(&f.text);
                continue;
            }
            for row in table(&f.text) {
                for col in ["track description", "track name", "item description"] {
                    if col == "item description"
                        && !row
                            .get(&["favorite type"])
                            .is_some_and(|t| t.eq_ignore_ascii_case("song"))
                    {
                        continue;
                    }
                    if let Some((artist, title)) = row.get(&[col]).and_then(split_pair) {
                        n.by_title.entry(fold(title)).or_default().insert(artist.to_string());
                    }
                }
                if row.get(&["container type"]).is_some_and(|t| t.eq_ignore_ascii_case("album")) {
                    if let Some((artist, album)) =
                        row.get(&["container description"]).and_then(split_pair)
                    {
                        n.by_album.entry(fold(album)).or_default().insert(artist.to_string());
                    }
                }
            }
        }
        n
    }

    fn learn_library(&mut self, text: &str) {
        let Ok(serde_json::Value::Array(rows)) = serde_json::from_str(text) else { return };
        for r in rows {
            let s = |k: &str| r[k].as_str().map(str::trim).filter(|v| !v.is_empty());
            let (Some(title), Some(artist)) = (s("Title"), s("Artist")) else { continue };
            self.by_title.entry(fold(title)).or_default().insert(artist.to_string());
            if let Some(album) = s("Album") {
                self.library.insert(
                    (fold(title), fold(album)),
                    (artist.to_string(), s("Album Artist").map(str::to_string)),
                );
            }
        }
    }

    /// Who made it, when the export settles it. Two artists with a song of one
    /// name are a question, not an answer.
    fn artist(&self, title: &str, album: Option<&str>) -> (Option<String>, Option<String>) {
        if let Some(album) = album {
            if let Some((artist, by)) = self.library.get(&(fold(title), fold(album))) {
                return (Some(artist.clone()), by.clone());
            }
        }
        let only = |m: &HashMap<String, HashSet<String>>, k: &str| {
            m.get(k).filter(|s| s.len() == 1).and_then(|s| s.iter().next().cloned())
        };
        if let Some(artist) = only(&self.by_title, &fold(title)) {
            return (Some(artist), None);
        }
        let by_album = album.and_then(|a| only(&self.by_album, &fold(a)));
        (by_album.filter(|a| !various(a)), None)
    }
}

fn various(artist: &str) -> bool {
    artist.eq_ignore_ascii_case("various artists")
}

struct Piece {
    heard: Heard,
    start_ms: i64,
    from: i64,
    to: i64,
    length: Option<i64>,
}

fn read_activity(text: &str, names: &Names, found: &mut Found) {
    let mut pieces: Vec<Piece> = Vec::new();
    for row in table(text) {
        match row.get(&["event type"]) {
            Some("PLAY_END") => {}
            Some("PLAY_START") => continue,
            _ => {
                found.leave_out("events that are not plays");
                continue;
            }
        }
        match piece(&row, names) {
            Some(p) => pieces.push(p),
            None => found.leave_out("rows with no title or time"),
        }
    }
    pieces.sort_by_key(|p| p.start_ms);
    let mut whole: Vec<Piece> = Vec::new();
    for p in pieces {
        if let Some(last) = whole.last_mut() {
            let same = last.heard.title == p.heard.title && last.heard.album == p.heard.album;
            let resumes =
                p.from > POSITION_SLACK_MS && (p.from - last.to).abs() <= POSITION_SLACK_MS;
            let gap = p.heard.at - last.heard.ended_at.unwrap_or(last.heard.at);
            if same && resumes && gap <= RESUME_WITHIN_SECS {
                last.heard.heard_ms =
                    Some(last.heard.heard_ms.unwrap_or(0) + p.heard.heard_ms.unwrap_or(0));
                last.heard.ended_at = p.heard.ended_at;
                last.to = p.to;
                last.length = last.length.max(p.length);
                last.heard.quality = last.heard.quality.take().or(p.heard.quality);
                continue;
            }
        }
        whole.push(p);
    }
    for mut p in whole {
        p.heard.skipped = is_skip(p.heard.heard_ms.unwrap_or(0), p.length);
        p.heard.duration_secs = p.length.map(|ms| (ms + 500) / 1000);
        found.plays.push(p.heard);
    }
}

fn piece(row: &Row, names: &Names) -> Option<Piece> {
    let title = row.get(&["song name", "content name", "title"])?.to_string();
    let heard = row.int(&["play duration milliseconds"]).unwrap_or(0).max(0);
    let end = row.get(&["event end timestamp"]).and_then(time_ms);
    // Older exports leave the start blank on some rows.
    let start_ms =
        row.get(&["event start timestamp"]).and_then(time_ms).or_else(|| end.map(|e| e - heard))?;
    let album = row
        .get(&["album name"])
        .or_else(|| {
            let whole = row.get(&["container type"]) == Some("ALBUM");
            whole.then(|| row.get(&["container album name"])).flatten()
        })
        .map(str::to_string);
    let said = row.get(&["artist name"]).map(str::to_string);
    let album_artist = row
        .get(&["container artist name"])
        .filter(|a| row.get(&["container type"]) == Some("ALBUM") && !various(a))
        .map(str::to_string);
    let (artist, by) = match said {
        Some(a) => (Some(a), None),
        None => names.artist(&title, album.as_deref()),
    };
    let video = row.get(&["media type"]).is_some_and(|m| m.eq_ignore_ascii_case("VIDEO"));
    let from = row.int(&["start position in milliseconds"]).unwrap_or(0);
    let digest =
        md5::compute(format!("{title}\u{1}{}", row.get(&["album name"]).unwrap_or_default()));
    Some(Piece {
        start_ms,
        from,
        to: row.int(&["end position in milliseconds"]).unwrap_or(from + heard),
        length: row.int(&["media duration in milliseconds"]).filter(|d| *d > 0),
        heard: Heard {
            group: if video { "videos" } else { "plays" }.into(),
            artist: artist.or_else(|| album_artist.clone()),
            album_artist: by.or(album_artist),
            title,
            album,
            at: start_ms.div_euclid(1000),
            ended_at: end.map(|e| e.div_euclid(1000)),
            heard_ms: Some(heard),
            key: format!("apple-{start_ms}-{digest:x}"),
            source: SOURCE.into(),
            client: match row.get(&["device os name", "device type"]) {
                Some(os) => format!("Apple Music ({os})"),
                None => "Apple Music".into(),
            },
            quality: delivered(row),
            ..Default::default()
        },
    })
}

/// `Provided …`: what Apple streamed, not the setting it was asked for. Zero
/// is how it writes "does not apply" (a Dolby Atmos stream has no bit depth).
fn delivered(row: &Row) -> Option<Delivered> {
    let codec = row.get(&["provided codec"])?.to_ascii_lowercase();
    let some = |n: Option<i64>| n.filter(|v| *v > 0);
    Some(Delivered {
        lossless: codec == "alac",
        bit_depth: some(row.int(&["provided audio bit depth"])).and_then(|v| v.try_into().ok()),
        sample_rate: some(row.int(&["provided audio sample rate"])).and_then(|v| v.try_into().ok()),
        channels: match row.get(&["provided audio channel"]) {
            Some("mono") => Some(1),
            Some("stereo") => Some(2),
            Some(n) => n.parse().ok().filter(|n| (1..=32).contains(n)),
            None => None,
        },
        bitrate_kbps: some(row.int(&["provided bit rate"]))
            .and_then(|v| i32::try_from(v / 1000).ok())
            .filter(|v| *v > 0),
        codec,
    })
}

fn time_ms(s: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(s).ok().map(|t| t.timestamp_millis())
}

/// One row per song, day and device, with how many times. Days the exact
/// history covers are left to it: counting both would double them.
fn read_daily(text: &str, first_exact: Option<i64>, found: &mut Found) {
    let first_day = first_exact.map(|at| at.div_euclid(86_400));
    for row in table(text) {
        let date = row.get(&["date played"]).unwrap_or_default();
        let day = chrono::NaiveDate::parse_from_str(date, "%Y%m%d")
            .or_else(|_| chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d"));
        let pair = row.get(&["track description"]).and_then(split_pair);
        let (Ok(day), Some((artist, title))) = (day, pair) else {
            found.leave_out("rows with no title or time");
            continue;
        };
        // Hours are UTC, like the timestamps of the other file: "18", or the
        // several hours it was played in.
        let hour = row
            .get(&["hours"])
            .and_then(|h| h.split(|c: char| !c.is_ascii_digit()).find(|p| !p.is_empty()))
            .and_then(|h| h.parse::<u32>().ok())
            .filter(|h| *h < 24)
            .unwrap_or(12);
        let start = day.and_hms_opt(hour, 0, 0).map(|t| t.and_utc().timestamp()).unwrap_or(0);
        if first_day.is_some_and(|f| start.div_euclid(86_400) >= f) {
            found.leave_out("daily totals for days already listed play by play");
            continue;
        }
        let plays = row.int(&["play count"]).unwrap_or(0).clamp(0, 1000);
        let skips = row.int(&["skip count"]).unwrap_or(0).clamp(0, 1000);
        let each = row.int(&["play duration milliseconds"]).unwrap_or(0) / (plays + skips).max(1);
        let id = row.get(&["track identifier", "track reference"]).unwrap_or(title);
        let device = row.get(&["source type"]).unwrap_or("");
        let device_part = md5::compute(device);
        for i in 0..plays + skips {
            let at = start + i * (each / 1000).max(1);
            found.plays.push(Heard {
                group: "daily".into(),
                title: title.into(),
                artist: Some(artist.into()),
                at,
                heard_ms: Some(each),
                skipped: i >= plays || is_skip(each, None),
                key: format!("apple-day-{start}-{id}-{:.6}-{i}", format!("{device_part:x}")),
                source: SOURCE.into(),
                client: "Apple Music (daily totals)".into(),
                ..Default::default()
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str = "Event Type,Song Name,Album Name,Container Type,Container Name,\
Container Album Name,Media Type,Event Start Timestamp,Event End Timestamp,\
Play Duration Milliseconds,Media Duration In Milliseconds,Start Position In Milliseconds,\
End Position In Milliseconds,Provided Codec,Provided Audio Bit Depth,\
Provided Audio Sample Rate,Provided Audio Channel,Provided Bit Rate,Device OS Name,Client IP Address\n";

    fn file(name: &str, text: impl Into<String>) -> File {
        File { name: name.into(), text: text.into() }
    }
    fn activity(rows: &str) -> File {
        file("whatever.csv", format!("\u{feff}{HEAD}{rows}"))
    }
    fn plays(files: &[File]) -> Vec<Heard> {
        read(files).unwrap().plays
    }

    // Found by the `service_export` fuzz target: the numbers were taken as they
    // came, and two of them added up past what an integer holds.
    #[test]
    fn a_damaged_number_costs_the_cell_and_never_the_import() {
        let found = read(&[activity(
            "PLAY_END,Flowers,Endless Summer Vacation,,,,AUDIO,2025-06-29T13:22:36.321Z,2025-06-29T13:25:56.932Z,200611,200800,1E64854,200611,alac,24,44100,stereo,0,Windows,\n\
             PLAY_END,Flowers,Endless Summer Vacation,,,,AUDIO,2025-06-29T14:22:36.321Z,2025-06-29T14:25:56.932Z,1e300,-1e300,NaN,,alac,24,44100,stereo,0,Windows,\n",
        )])
        .unwrap();
        assert_eq!(found.plays.len(), 2);
        assert_eq!(found.plays[0].heard_ms, Some(200611));
        assert_eq!(found.plays[1].heard_ms, Some(0));
    }

    #[test]
    fn a_play_is_its_end_event_and_keeps_the_format_apple_delivered() {
        let f = activity(
            "PLAY_START,Flowers,Endless Summer Vacation,PLAYLIST,Pop Hits,,AUDIO,2025-06-29T13:22:36.321Z,,,200800,0,,,,,,,Windows,10.0.0.1\n\
             PLAY_END,Flowers,Endless Summer Vacation,PLAYLIST,Pop Hits,,AUDIO,2025-06-29T13:22:36.321Z,2025-06-29T13:25:56.932Z,200611,200800,0,200611,alac,24,44100,stereo,0,Windows,10.0.0.1\n\
             LYRIC_DISPLAY,Flowers,,,,,AUDIO,2025-06-29T13:22:40.000Z,,,,,,,,,,,Windows,10.0.0.1\n",
        );
        let found = read(&[f]).unwrap();
        assert_eq!(found.plays.len(), 1);
        let p = &found.plays[0];
        assert_eq!((p.at, p.ended_at), (1751203356, Some(1751203556)));
        assert_eq!(p.album.as_deref(), Some("Endless Summer Vacation"), "not the playlist");
        assert_eq!(p.duration_secs, Some(201));
        assert!(!p.skipped);
        assert_eq!(p.artist, None, "nothing in the export says who");
        let q = p.quality.as_ref().unwrap();
        assert_eq!(
            (q.lossless, q.bit_depth, q.sample_rate, q.channels),
            (true, Some(24), Some(44100), Some(2))
        );
        assert_eq!(q.bitrate_kbps, None, "a zero is not a bit rate");
        assert_eq!(found.left_out.get("events that are not plays"), Some(&1));
        let kept = serde_json::to_string(p).unwrap();
        assert!(!kept.contains("10.0.0.1"), "an address got through: {kept}");
    }

    /// From a real export: 2:45, a pause, 0:52, a pause, 0:21, all one song.
    #[test]
    fn a_play_paused_twice_is_one_listen() {
        let f = activity(
            "PLAY_END,Die With A Smile,DWAS - Single,,,,AUDIO,2025-06-28T18:02:46.234Z,2025-06-28T18:05:31.088Z,164854,251000,0,164854,,,,,,Android,\n\
             PLAY_END,Die With A Smile,DWAS - Single,,,,AUDIO,2025-06-28T18:05:46.266Z,2025-06-28T18:06:38.609Z,52343,251000,164854,217197,,,,,,Android,\n\
             PLAY_END,Die With A Smile,DWAS - Single,,,,AUDIO,2025-06-28T18:07:10.278Z,2025-06-28T18:07:31.006Z,20728,251000,217197,237925,,,,,,Android,\n",
        );
        let p = plays(&[f]);
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].heard_ms, Some(237_925));
        assert_eq!(p[0].ended_at, Some(1751134051));
        assert!(!p[0].skipped);
    }

    #[test]
    fn the_same_song_on_repeat_is_two_listens_and_a_moment_of_it_is_a_skip() {
        let f = activity(
            "PLAY_END,Espresso,E,,,,AUDIO,2025-06-29T13:00:00.000Z,2025-06-29T13:02:55.000Z,175000,175503,0,175000,,,,,,Windows,\n\
             PLAY_END,Espresso,E,,,,AUDIO,2025-06-29T13:02:55.100Z,2025-06-29T13:05:50.000Z,175000,175503,12,175012,,,,,,Windows,\n\
             PLAY_END,Espresso,E,,,,AUDIO,2025-06-29T13:06:00.000Z,2025-06-29T13:06:01.000Z,943,175503,0,943,,,,,,Windows,\n",
        );
        let p = plays(&[f]);
        assert_eq!(p.iter().map(|p| p.skipped).collect::<Vec<_>>(), [false, false, true]);
    }

    #[test]
    fn other_files_name_the_artist_unless_two_share_the_title() {
        let f = activity(
            "PLAY_END,Skyfall,Skyfall - Single,,,,AUDIO,2025-06-29T13:00:00.000Z,2025-06-29T13:04:46.000Z,286000,286000,0,286000,,,,,,Windows,\n\
             PLAY_END,Hello,,,,,AUDIO,2025-06-29T14:00:00.000Z,2025-06-29T14:04:46.000Z,286000,286000,0,286000,,,,,,Windows,\n\
             PLAY_END,Mini World,Mini World (Deluxe),,,,AUDIO,2025-06-29T15:00:00.000Z,2025-06-29T15:04:46.000Z,286000,286000,0,286000,,,,,,Windows,\n",
        );
        let recent = file(
            "recent.csv",
            "Track Name,Last Played Date\nAdele - Skyfall,1\nAdele - Hello,1\nLionel Richie - Hello,1\n",
        );
        let containers = file(
            "containers.csv",
            "Container Type,Container Description\nAlbum,Indila - Mini World (Deluxe)\n",
        );
        let p = plays(&[f, recent, containers]);
        let who: Vec<_> = p.iter().map(|p| p.artist.as_deref()).collect();
        assert_eq!(who, [Some("Adele"), None, Some("Indila")]);
    }

    #[test]
    fn a_library_file_names_the_artist_and_the_albums_own() {
        let f = activity(
            "PLAY_END,Tere Bina,Guru,,,,AUDIO,2025-06-29T13:00:00.000Z,2025-06-29T13:05:00.000Z,300000,300000,0,300000,,,,,,Windows,\n",
        );
        let lib = file(
            "Apple Music Library Tracks.json",
            r#"[{"Title":"Tere Bina","Artist":"Chinmayi","Album":"Guru","Album Artist":"A.R. Rahman"}]"#,
        );
        let p = plays(&[f, lib]);
        assert_eq!(p[0].artist.as_deref(), Some("Chinmayi"));
        assert_eq!(p[0].album_artist.as_deref(), Some("A.R. Rahman"));
    }

    const DAILY: &str = "Track Identifier,Date Played,Hours,Play Duration Milliseconds,Source Type,Play Count,Skip Count,Track Description\n\
        1,20230105,18,400000,IPHONE,2,0,Billie Eilish - BIRDS OF A FEATHER\n\
        2,20250629,18,210000,ANDROID,1,0,Adele - Skyfall\n";

    #[test]
    fn daily_totals_alone_are_the_history() {
        let found = read(&[file("d.csv", DAILY)]).unwrap();
        assert_eq!(found.plays.len(), 3);
        assert_eq!(found.plays[0].at, 1672941600, "18:00 UTC that day");
        assert_eq!(found.plays[0].artist.as_deref(), Some("Billie Eilish"));
        assert!(found.groups.iter().all(|g| g.id == "daily" && g.included));
    }

    #[test]
    fn daily_totals_beside_exact_plays_only_offer_the_time_before_them() {
        let f = activity(
            "PLAY_END,Skyfall,,,,,AUDIO,2025-06-29T18:00:00.000Z,2025-06-29T18:04:46.000Z,286000,286000,0,286000,,,,,,Windows,\n",
        );
        let found = read(&[f, file("d.csv", DAILY)]).unwrap();
        assert_eq!(found.chosen(None).len(), 1, "2023 is offered, not taken");
        let both = found.chosen(Some(&["plays".into(), "daily".into()]));
        assert_eq!(both.len(), 3, "and the day both cover is counted once");
    }

    #[test]
    fn anything_else_is_not_an_apple_export() {
        assert!(read(&[file("x.csv", "title,artist\nA,B\n")]).is_none());
        assert!(read(&[file("x.json", "[]")]).is_none());
    }

    /// A real archive: `TD_APPLE_EXPORT=<zip>`.
    #[test]
    #[ignore]
    fn a_real_export_reads_end_to_end() {
        let path = std::env::var("TD_APPLE_EXPORT").expect("TD_APPLE_EXPORT");
        let files = crate::exports::open("a.zip", &std::fs::read(path).unwrap()).unwrap();
        let found = read(&files).unwrap();
        for g in &found.groups {
            let of: Vec<_> = found.plays.iter().filter(|p| p.group == g.id).collect();
            println!(
                "{}: {} plays, {} skips, {} without an artist, {} with a format",
                g.id,
                of.iter().filter(|p| !p.skipped).count(),
                of.iter().filter(|p| p.skipped).count(),
                of.iter().filter(|p| p.artist.is_none()).count(),
                of.iter().filter(|p| p.quality.is_some()).count(),
            );
        }
        println!("left out: {:?}", found.left_out);
        assert!(!found.plays.is_empty());
    }
}
