//! Google Takeout's "YouTube and YouTube Music": `watch-history`, as HTML
//! (what Takeout hands out unless told otherwise) or JSON.
//!
//! Checked against two real accounts, 33,000 entries, of which 1,221 were
//! music:
//!
//! * **YouTube and YouTube Music share one file.** An entry is music when its
//!   heading or address says YouTube Music, or its channel is one of the
//!   "… - Topic" channels YouTube makes for artists. Music *videos* are a
//!   guess from the title and channel, offered but not ticked; everything else
//!   (cycling, lectures) is left out.
//! * **It says when something was started and never how much was played.** What
//!   can be known is that the next thing was started seconds later, so an
//!   entry followed within half a minute is a skip.
//! * **The HTML writes local times** ("Apr 9, 2026, 6:26:11 PM CEST"), in the
//!   account's language. English and German are read; for the rest Takeout
//!   can export JSON, whose times are UTC.
//! * **`music library songs.csv`** names the album and every artist of the
//!   songs in the library, by video.

use super::{split_pair, table, File, Found, Group, Heard};
use chrono::{NaiveDate, NaiveDateTime, NaiveTime, TimeZone};
use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

pub const MUSIC_SOURCE: &str = "youtube_music";
pub const VIDEO_SOURCE: &str = "youtube";

/// The floor every import uses for a play whose track length is unknown.
const SKIP_WITHIN_SECS: i64 = 30;

/// Files worth unpacking: an archive also holds the account's own videos.
pub fn wants(path: &str) -> bool {
    let l = path.to_ascii_lowercase();
    // A whole Takeout also has the mail and the map. The product's name stays
    // "YouTube" in every language.
    if l.starts_with("takeout/") && !l.contains("youtube") {
        return false;
    }
    // The folder and file names follow the account's language ("Wiedergabe-
    // verlauf.html"), so the kind decides, and the content after it.
    l.ends_with(".html") || l.ends_with(".json") || l.contains("songs") && l.ends_with(".csv")
}

/// One line of the history, before anybody decides what it is.
struct Entry {
    music_app: bool,
    ad: bool,
    video: Option<String>,
    title: String,
    channel: Option<String>,
    at: Option<i64>,
}

fn is_html(text: &str) -> bool {
    text.contains("outer-cell") && text.contains("youtube.com/")
}
fn is_json(text: &str) -> bool {
    text.trim_start().starts_with('[') && text.contains("\"titleUrl\"") && text.contains("\"time\"")
}

pub fn read(files: &[File], zone: Option<chrono_tz::Tz>) -> Option<Found> {
    let mut entries = Vec::new();
    let mut any = false;
    for f in files {
        // The search history has the same shape, and no watch addresses.
        if is_html(&f.text) {
            any = true;
            entries.extend(html_entries(&f.text, zone));
        } else if is_json(&f.text) {
            any = true;
            entries.extend(json_entries(&f.text));
        }
    }
    if !any {
        return None;
    }
    let library = Library::learn(files);
    let mut found = Found { format: "google_takeout", ..Default::default() };
    sort_out(entries, &library, &mut found);
    found.groups = vec![
        Group { id: "music", label: "YouTube Music", included: true },
        Group { id: "videos", label: "Videos that look like music", included: false },
    ];
    found.groups.retain(|g| g.id == "music" || found.plays.iter().any(|p| p.group == g.id));
    found.notes.push(
        "Google records when something was started, not how much of it played. Something else \
         started within 30 seconds is filed as a skip; everything else counts."
            .into(),
    );
    Some(found)
}

#[derive(Default)]
struct Library {
    songs: HashMap<String, (String, Option<String>, Vec<String>)>,
}

impl Library {
    fn learn(files: &[File]) -> Library {
        let mut lib = Library::default();
        for f in files {
            if !super::has_columns(&f.text, &["video id", "song title", "artist name 1"]) {
                continue;
            }
            for row in table(&f.text) {
                let (Some(id), Some(title)) = (row.get(&["video id"]), row.get(&["song title"]))
                else {
                    continue;
                };
                let artists: Vec<String> = (1..=8)
                    .filter_map(|n| row.get(&[format!("artist name {n}").as_str()]))
                    .map(str::to_string)
                    .collect();
                lib.songs.insert(
                    id.to_string(),
                    (title.to_string(), row.get(&["album title"]).map(str::to_string), artists),
                );
            }
        }
        lib
    }
}

fn sort_out(mut entries: Vec<Entry>, library: &Library, found: &mut Found) {
    entries.retain(|e| {
        let why = if e.ad {
            "adverts"
        } else if e.video.is_none() {
            "posts, polls and searches"
        } else if e.at.is_none() {
            "rows with a time that could not be read"
        } else {
            return true;
        };
        found.leave_out(why);
        false
    });
    if let Some(n) = found.left_out.get("rows with a time that could not be read") {
        found.notes.push(format!(
            "{n} entries have a time this can't read. Ask Takeout for the history as JSON \
             instead of HTML: its times are the same in every language."
        ));
    }
    entries.sort_by_key(|e| e.at);
    let mut seen = HashSet::new();
    let starts: Vec<i64> = entries.iter().filter_map(|e| e.at).collect();
    for (i, e) in entries.into_iter().enumerate() {
        let (Some(at), Some(id)) = (e.at, e.video) else { continue };
        let topic = e.channel.as_deref().and_then(topic_artist);
        let group = if e.music_app || topic.is_some() {
            "music"
        } else if library.songs.contains_key(&id)
            || looks_like_music(&e.title, e.channel.as_deref())
        {
            "videos"
        } else {
            found.leave_out("other videos");
            continue;
        };
        let untitled = e.title.is_empty() || e.title.contains("youtube.com/watch");
        let known = library.songs.get(&id);
        if untitled && known.is_none() {
            found.leave_out("videos that are gone");
            continue;
        }
        let key = format!("youtube-{id}-{at}");
        if !seen.insert(key.clone()) {
            found.leave_out("the same play listed twice");
            continue;
        }
        let (title, album, artist, artists) = match known {
            Some((t, album, artists)) if !artists.is_empty() => {
                (t.clone(), album.clone(), artists.first().cloned(), artists.clone())
            }
            _ => {
                let n = name(&e.title, topic, e.channel.as_deref());
                // A topic channel is one artist, "Earth, Wind & Fire" included.
                let one = topic.and(n.artist.clone()).into_iter().collect();
                (n.title, n.album, n.artist, one)
            }
        };
        let music = group == "music";
        found.plays.push(Heard {
            group: group.into(),
            title,
            artist,
            artists,
            album,
            at,
            // The next *different* moment: two devices can log one second.
            skipped: starts[i + 1..]
                .iter()
                .find(|s| **s > at)
                .is_some_and(|next| next - at < SKIP_WITHIN_SECS),
            key,
            source: if music { MUSIC_SOURCE } else { VIDEO_SOURCE }.into(),
            client: if music { "YouTube Music" } else { "YouTube" }.into(),
            link: Some(format!(
                "https://{}.youtube.com/watch?v={id}",
                if music { "music" } else { "www" }
            )),
            ..Default::default()
        });
    }
}

/// "Adele - Topic" is Adele. "Release - Topic" is nobody: YouTube files a
/// song there when it does not know who made it.
fn topic_artist(channel: &str) -> Option<&str> {
    channel.strip_suffix(" - Topic").map(str::trim)
}

#[derive(Debug, PartialEq)]
struct Named {
    artist: Option<String>,
    title: String,
    album: Option<String>,
}

/// Who and what, from a video's title and channel.
fn name(title: &str, topic: Option<&str>, channel: Option<&str>) -> Named {
    let bare = |artist: Option<String>, title: String| Named { artist, title, album: None };
    if let Some(artist) = topic {
        let artist = (artist != "Release" && !artist.is_empty()).then(|| artist.to_string());
        return bare(artist, title.trim().to_string());
    }
    let clean = clean_title(title);
    let channel = channel.map(channel_artist).filter(|c| !c.is_empty());
    // A film song's upload: "Puli - Yaendi Yaendi Video | Vijay, Shruti Haasan
    // | DSP" is the film, the song, its actors and its composer, in whatever
    // order the label likes. The film is not the artist and nothing says which
    // of the rest is, so nobody is named.
    if let Some((first, _)) = clean.split_once(" | ") {
        static VIDEO: OnceLock<Regex> = OnceLock::new();
        let tail = VIDEO.get_or_init(|| {
            Regex::new(r"(?i)\s+(?:full\s+|lyrical\s+|hd\s+)*(?:video|audio)(?:\s+song)?$").unwrap()
        });
        let (album, song) = match split_pair(first) {
            Some((film, song)) => (Some(film.to_string()), song),
            None => (None, first.trim()),
        };
        return Named { artist: None, title: tail.replace(song, "").into_owned(), album };
    }
    if let Some((left, right)) = split_pair(&clean) {
        // "In The End - Linkin Park", on Linkin Park's channel.
        let key = crate::matcher::key;
        let turned = channel.as_deref().is_some_and(|c| key(c) == key(right));
        let (artist, title) = if turned { (right, left) } else { (left, right) };
        return bare(Some(artist.to_string()), title.to_string());
    }
    bare(channel, clean)
}

/// The artist a channel is: "LanaDelReyVEVO" runs its words together.
fn channel_artist(channel: &str) -> String {
    static CAMEL: OnceLock<Regex> = OnceLock::new();
    let c = channel.trim();
    let name = c.strip_suffix("VEVO").filter(|b| !b.is_empty()).unwrap_or(c).trim();
    if name.len() < c.len() && !name.contains(' ') {
        let camel = CAMEL.get_or_init(|| Regex::new(r"(\p{Ll})(\p{Lu})").unwrap());
        return camel.replace_all(name, "$1 $2").into_owned();
    }
    name.strip_suffix(" Official").unwrap_or(name).to_string()
}

fn dressing() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        let what = r"(?:official\s+)?(?:(?:music|lyric|lyrics|lyrical|hd|4k|full|audio)\s+)*(?:video|audio|visuali[sz]er|lyrics?|m/?v)(?:\s+(?:hd|4k|song))?|official|4k|(?:vid[ée]o\s?)?clip\s+officiel";
        Regex::new(&format!(r"(?i)\s*(?:[(\[]\s*(?:{what})\s*[)\]]|\s[|]\s*(?:{what})\s*$)"))
            .expect("title dressing")
    })
}

/// A video's title without "(Official Music Video)" and its like.
fn clean_title(title: &str) -> String {
    let t = dressing().replace_all(title.trim(), "");
    let t = t.trim();
    if t.is_empty() { title.trim() } else { t }.to_string()
}

fn looks_like_music(title: &str, channel: Option<&str>) -> bool {
    channel.is_some_and(|c| c.trim().ends_with("VEVO")) || dressing().is_match(title)
}

/// The video a watch address names. Shorts and posts have others.
fn video_id(url: &str) -> Option<String> {
    let (_, rest) = url.split_once("youtube.com/watch?")?;
    let id =
        rest.split('&').find_map(|p| p.strip_prefix("v=").or_else(|| p.strip_prefix("amp;v=")))?;
    let ok = (6..=20).contains(&id.len())
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    ok.then(|| id.to_string())
}

// ── HTML ──

fn html_entries(text: &str, zone: Option<chrono_tz::Tz>) -> Vec<Entry> {
    text.split("<div class=\"outer-cell").skip(1).map(|cell| html_entry(cell, zone)).collect()
}

fn html_entry(cell: &str, zone: Option<chrono_tz::Tz>) -> Entry {
    let between = |s: &str, a: &str, b: &str| -> Option<String> {
        let from = s.find(a)? + a.len();
        let to = s[from..].find(b)? + from;
        Some(s[from..to].to_string())
    };
    let heading = between(cell, "mdl-typography--title\">", "<").unwrap_or_default();
    let body = between(cell, "mdl-typography--body-1\">", "</div>").unwrap_or_default();
    // The links in order: what was watched, then whose it is.
    let mut links = body.split("<a href=\"").skip(1).filter_map(|a| {
        let (url, rest) = a.split_once("\">")?;
        Some((url, unescape(rest.split_once("</a>")?.0)))
    });
    let (url, title) = links.next().map(|(u, t)| (u.to_string(), t)).unwrap_or_default();
    let channel = links.next().map(|(_, t)| t);
    let when = body.rsplit("<br>").map(str::trim).find(|p| !p.is_empty()).unwrap_or("");
    let caption = cell.split_once("mdl-typography--caption\">").map(|(_, c)| c).unwrap_or("");
    Entry {
        music_app: heading == "YouTube Music" || url.contains("//music.youtube.com/"),
        // Not translated with the page: it is the product's name.
        ad: caption.contains("Google Ads"),
        video: video_id(&url),
        title,
        channel,
        at: local_time(&unescape(when), zone),
    }
}

/// The five entities HTML must escape, the two Takeout adds, and numbers.
fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        // Counted in characters, so a short name in front of an accent can't
        // be cut in the middle of it.
        let end = rest.char_indices().take(10).find(|(_, c)| *c == ';').map(|(i, _)| i);
        let c = end.and_then(|end| match &rest[1..end] {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some(' '),
            "emsp" => Some(' '),
            n => {
                let n = n.strip_prefix('#')?;
                let code = match n.strip_prefix(['x', 'X']) {
                    Some(h) => u32::from_str_radix(h, 16).ok()?,
                    None => n.parse().ok()?,
                };
                char::from_u32(code)
            }
        });
        match (c, end) {
            (Some(c), Some(end)) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            _ => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// "Apr 9, 2026, 6:26:11 PM CEST" or "09.04.2026, 18:26:11 MESZ".
fn local_time(s: &str, zone: Option<chrono_tz::Tz>) -> Option<i64> {
    let s = s.replace(['\u{202f}', '\u{a0}'], " ");
    let (stamp, abbr) = s.trim().rsplit_once(' ')?;
    let local = NaiveDateTime::parse_from_str(stamp, "%b %d, %Y, %I:%M:%S %p")
        .or_else(|_| NaiveDateTime::parse_from_str(stamp, "%d %b %Y, %H:%M:%S"))
        .ok()
        .or_else(|| {
            let (d, t) = stamp.split_once(", ")?;
            Some(
                NaiveDate::parse_from_str(d, "%d.%m.%Y")
                    .ok()?
                    .and_time(NaiveTime::parse_from_str(t, "%H:%M:%S").ok()?),
            )
        })?;
    if let Some(offset) = offset_secs(abbr) {
        return Some(local.and_utc().timestamp() - offset);
    }
    // An abbreviation nobody here knows: the zone the person gave, if any.
    zone.and_then(|z| z.from_local_datetime(&local).earliest()).map(|t| t.timestamp())
}

fn offset_secs(abbr: &str) -> Option<i64> {
    let hours = match abbr {
        "UTC" | "GMT" | "WET" | "Z" => 0.0,
        "CET" | "MEZ" | "BST" | "WEST" => 1.0,
        "CEST" | "MESZ" | "EET" | "SAST" => 2.0,
        "EEST" | "MSK" => 3.0,
        "IST" => 5.5,
        "SGT" | "HKT" | "AWST" => 8.0,
        "JST" | "KST" => 9.0,
        "AEST" => 10.0,
        "AEDT" => 11.0,
        "NZST" => 12.0,
        "NZDT" => 13.0,
        "EDT" => -4.0,
        "EST" | "CDT" => -5.0,
        "CST" | "MDT" => -6.0,
        "MST" | "PDT" => -7.0,
        "PST" => -8.0,
        other => {
            let rest = other.strip_prefix("GMT").or_else(|| other.strip_prefix("UTC"))?;
            let sign = if rest.starts_with(['-', '−']) { -1.0 } else { 1.0 };
            let digits = rest.trim_start_matches(['+', '-', '−']);
            let (h, m) = digits.split_once(':').unwrap_or((digits, "0"));
            let hours = h.parse::<f64>().ok()? + m.parse::<f64>().ok()? / 60.0;
            (0.0..=14.0).contains(&hours).then_some(sign * hours)?
        }
    };
    Some((hours * 3600.0) as i64)
}

// ── JSON ──

fn json_entries(text: &str) -> Vec<Entry> {
    let Ok(serde_json::Value::Array(rows)) = serde_json::from_str(text) else { return Vec::new() };
    let titles: Vec<&str> = rows
        .iter()
        .filter(|r| r["titleUrl"].as_str().and_then(video_id).is_some())
        .filter_map(|r| r["title"].as_str())
        .collect();
    let (before, after) = around(&titles);
    rows.iter()
        .map(|r| {
            let url = r["titleUrl"].as_str().unwrap_or("");
            let title = r["title"].as_str().unwrap_or("");
            let title = title.strip_prefix(&before).unwrap_or(title);
            let title = title.strip_suffix(&after).unwrap_or(title);
            Entry {
                music_app: r["header"].as_str() == Some("YouTube Music")
                    || url.contains("//music.youtube.com/"),
                ad: r["details"].as_array().is_some_and(|d| {
                    d.iter().any(|x| x["name"].as_str().is_some_and(|n| n.contains("Google Ads")))
                }),
                video: video_id(url),
                title: title.trim().to_string(),
                channel: r["subtitles"][0]["name"].as_str().map(str::to_string),
                at: r["time"]
                    .as_str()
                    .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
                    .map(|t| t.timestamp()),
            }
        })
        .collect()
}

/// What the JSON wraps every title in: "Watched X", "X angesehen", in the
/// account's language. What all of them share is the wrapping; with too few
/// to compare, the languages known.
fn around(titles: &[&str]) -> (String, String) {
    const KNOWN: [(&str, &str); 6] = [
        ("Watched ", ""),
        ("Angesehen: ", ""),
        ("", " angesehen"),
        ("Vous avez regardé ", ""),
        ("Has visto ", ""),
        ("Hai guardato ", ""),
    ];
    if let Some((a, b)) = KNOWN.iter().find(|(a, b)| {
        !titles.is_empty() && titles.iter().all(|t| t.starts_with(a) && t.ends_with(b))
    }) {
        return (a.to_string(), b.to_string());
    }
    if titles.len() < 20 {
        return Default::default();
    }
    let mut start = titles[0];
    let mut end = titles[0];
    for t in titles {
        let n: usize = start
            .chars()
            .zip(t.chars())
            .take_while(|(a, b)| a == b)
            .map(|(c, _)| c.len_utf8())
            .sum();
        start = &start[..n];
        let n: usize = end
            .chars()
            .rev()
            .zip(t.chars().rev())
            .take_while(|(a, b)| a == b)
            .map(|(c, _)| c.len_utf8())
            .sum();
        end = &end[end.len() - n..];
    }
    // Whole words only: half a shared word belongs to the titles.
    let start = start.rfind(' ').map(|i| &start[..=i]).unwrap_or("");
    let end = end.find(' ').map(|i| &end[i..]).unwrap_or("");
    (start.to_string(), end.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cell(app: &str, url: &str, title: &str, channel: &str, when: &str, extra: &str) -> String {
        format!(
            "<div class=\"outer-cell mdl-cell\"><div class=\"mdl-grid\"><div class=\"header-cell\"><p class=\"mdl-typography--title\">{app}<br></p></div><div class=\"content-cell mdl-cell--6-col mdl-typography--body-1\">Watched\u{a0}<a href=\"{url}\">{title}</a><br><a href=\"https://www.youtube.com/channel/UCx\">{channel}</a><br>{when}<br></div><div class=\"content-cell mdl-typography--body-1 mdl-typography--text-right\"></div><div class=\"content-cell mdl-typography--caption\"><b>Products:</b><br>&emsp;YouTube<br>{extra}</div></div></div>"
        )
    }
    fn html(cells: &[String]) -> File {
        File { name: "watch-history.html".into(), text: format!("<html>{}", cells.concat()) }
    }
    const YT: &str = "https://www.youtube.com/watch?v=";
    const YTM: &str = "https://music.youtube.com/watch?v=";

    #[test]
    fn music_is_told_from_videos_and_adverts() {
        let f = html(&[
            cell(
                "YouTube Music",
                &format!("{YTM}aaaaaaaaaaa"),
                "Hello &amp; Goodbye",
                "Adele - Topic",
                "Apr 9, 2026, 6:26:11\u{202f}PM CEST",
                "",
            ),
            cell(
                "YouTube",
                &format!("{YT}bbbbbbbbbbb"),
                "Mooche",
                "Release - Topic",
                "Apr 9, 2026, 5:26:11\u{202f}PM CEST",
                "",
            ),
            cell(
                "YouTube",
                &format!("{YT}ccccccccccc"),
                "Dua Lipa - Houdini (Official Music Video)",
                "Dua Lipa",
                "Apr 9, 2026, 4:26:11\u{202f}PM CEST",
                "",
            ),
            cell(
                "YouTube",
                &format!("{YT}ddddddddddd"),
                "This Bike Is Bonkers",
                "Global Cycling Network",
                "Apr 9, 2026, 3:26:11\u{202f}PM CEST",
                "",
            ),
            cell(
                "YouTube",
                &format!("{YT}eeeeeeeeeee"),
                "Buy this",
                "A Shop",
                "Apr 9, 2026, 2:26:11\u{202f}PM CEST",
                "<b>Details:</b><br>&emsp;From Google Ads<br>",
            ),
        ]);
        let found = read(&[f], None).unwrap();
        let by = |g: &str| found.plays.iter().filter(|p| p.group == g).collect::<Vec<_>>();
        let music = by("music");
        assert_eq!(music.len(), 2);
        assert_eq!((music[0].title.as_str(), music[0].artist.as_deref()), ("Mooche", None));
        assert_eq!(music[1].title, "Hello & Goodbye");
        assert_eq!(music[1].artist.as_deref(), Some("Adele"));
        assert_eq!(music[1].at, 1775751971);
        let videos = by("videos");
        assert_eq!(videos[0].title, "Houdini");
        assert_eq!(videos[0].artist.as_deref(), Some("Dua Lipa"));
        assert_eq!(found.left_out.get("adverts"), Some(&1));
        assert_eq!(found.left_out.get("other videos"), Some(&1));
        assert_eq!(found.chosen(None).len(), 2, "videos wait to be ticked");
    }

    #[test]
    fn something_else_started_seconds_later_makes_it_a_skip() {
        let f = html(&[
            cell(
                "YouTube Music",
                &format!("{YTM}aaaaaaaaaaa"),
                "One",
                "A - Topic",
                "Apr 9, 2026, 6:26:00 PM CEST",
                "",
            ),
            cell(
                "YouTube",
                &format!("{YT}ddddddddddd"),
                "A bike",
                "Bikes",
                "Apr 9, 2026, 6:26:20 PM CEST",
                "",
            ),
            cell(
                "YouTube Music",
                &format!("{YTM}bbbbbbbbbbb"),
                "Two",
                "A - Topic",
                "Apr 9, 2026, 6:30:00 PM CEST",
                "",
            ),
        ]);
        let p = read(&[f], None).unwrap().plays;
        assert_eq!(p.iter().map(|p| p.skipped).collect::<Vec<_>>(), [true, false]);
    }

    #[test]
    fn the_library_file_names_the_album_and_everyone() {
        let f = html(&[cell(
            "YouTube Music",
            &format!("{YTM}ciwx8yJPX54"),
            "Alone, Pt. II",
            "Some Label",
            "Apr 9, 2026, 6:26:00 PM CEST",
            "",
        )]);
        let lib = File {
            name: "music library songs.csv".into(),
            text: "Video ID,Song Title,Album Title,Artist Name 1,Artist Name 2\nciwx8yJPX54,\"Alone, Pt. II\",World Of Walker,Ava Max,Alan Walker\n".into(),
        };
        let p = read(&[f, lib], None).unwrap().plays;
        assert_eq!(p[0].album.as_deref(), Some("World Of Walker"));
        assert_eq!(p[0].artists, ["Ava Max", "Alan Walker"]);
    }

    #[test]
    fn json_reads_the_same_in_any_language() {
        let row = |t: &str, id: &str| {
            format!(
                r#"{{"header":"YouTube Music","title":"{t}","titleUrl":"https://music.youtube.com/watch?v\u003d{id}","subtitles":[{{"name":"Adele - Topic"}}],"time":"2026-04-09T16:26:11.123Z"}}"#
            )
        };
        for (t, want) in [("Watched Hello", "Hello"), ("Hello angesehen", "Hello")] {
            let f = File { name: "x.json".into(), text: format!("[{}]", row(t, "aaaaaaaaaaa")) };
            let p = read(&[f], None).unwrap().plays;
            assert_eq!((p[0].title.as_str(), p[0].at), (want, 1775751971));
        }
        let many: Vec<String> = (0..25)
            .map(|i| {
                row(
                    &format!("Obejrzano: {}ong {i}", ["S", "L"][i % 2]),
                    &format!("aaaaaaaaa{i:02}"),
                )
            })
            .collect();
        let f = File { name: "x.json".into(), text: format!("[{}]", many.join(",")) };
        let p = read(&[f], None).unwrap().plays;
        assert!(p.iter().all(|p| !p.title.contains("Obejrzano")), "{:?}", p[0].title);
    }

    #[test]
    fn times_are_read_in_english_and_german_or_the_zone_given() {
        assert_eq!(local_time("Apr 9, 2026, 6:26:11\u{202f}PM CEST", None), Some(1775751971));
        assert_eq!(local_time("09.04.2026, 18:26:11 MESZ", None), Some(1775751971));
        assert_eq!(local_time("Apr 9, 2026, 9:56:11 PM IST", None), Some(1775751971));
        assert_eq!(local_time("Apr 9, 2026, 9:56:11 PM GMT+5:30", None), Some(1775751971));
        assert_eq!(local_time("Apr 9, 2026, 6:26:11 PM XYZ", None), None);
        let berlin = Some(chrono_tz::Europe::Berlin);
        assert_eq!(local_time("Apr 9, 2026, 6:26:11 PM XYZ", berlin), Some(1775751971));
        assert_eq!(local_time("9 kwi 2026, 18:26:11 CEST", None), None);
    }

    #[test]
    fn titles_lose_their_dressing_and_nothing_else() {
        for (t, want) in [
            ("Hello (Official Video)", "Hello"),
            ("Hello [Official HD Audio]", "Hello"),
            ("Hello (Lyrics)", "Hello"),
            ("Vaathi Coming | Official Video", "Vaathi Coming"),
            ("Video Killed the Radio Star", "Video Killed the Radio Star"),
            ("Alone (Part 2)", "Alone (Part 2)"),
            ("(Official Video)", "(Official Video)"),
        ] {
            assert_eq!(clean_title(t), want);
        }
        let named = |t: &str, channel: &str| {
            let n = name(t, None, Some(channel));
            (n.artist.unwrap_or_default(), n.title, n.album.unwrap_or_default())
        };
        let is = |a: &str, t: &str, al: &str| (a.to_string(), t.to_string(), al.to_string());
        assert_eq!(named("Born To Die", "LanaDelReyVEVO"), is("Lana Del Rey", "Born To Die", ""));
        assert_eq!(
            named("Puli - Yaendi Yaendi Video | Vijay, Shruti Haasan | DSP", "SonyMusicSouthVEVO"),
            is("", "Yaendi Yaendi", "Puli"),
            "a film is not an artist"
        );
        assert_eq!(
            named("In The End - Linkin Park (Official Video)", "Linkin Park"),
            is("Linkin Park", "In The End", "")
        );
        assert_eq!(clean_title("La grenade (Clip officiel)"), "La grenade");
    }

    #[test]
    fn entities_are_undone_once() {
        assert_eq!(unescape("a &amp;lt; b &#39;c&#x27; &é; AT&T"), "a &lt; b 'c' &é; AT&T");
    }

    /// A real archive or history file: `TD_TAKEOUT=<path>`.
    #[test]
    #[ignore]
    fn a_real_takeout_reads_end_to_end() {
        let path = std::env::var("TD_TAKEOUT").expect("TD_TAKEOUT");
        let mut files = Vec::new();
        for p in path.split(':') {
            files.extend(crate::exports::open(p, &std::fs::read(p).unwrap()).unwrap());
        }
        let found = read(&files, None).unwrap();
        for g in &found.groups {
            let of: Vec<_> = found.plays.iter().filter(|p| p.group == g.id).collect();
            println!(
                "{}: {} plays, {} skips, {} without an artist, {} with an album",
                g.id,
                of.iter().filter(|p| !p.skipped).count(),
                of.iter().filter(|p| p.skipped).count(),
                of.iter().filter(|p| p.artist.is_none()).count(),
                of.iter().filter(|p| p.album.is_some()).count(),
            );
            for p in of.iter().step_by((of.len() / 25).max(1)) {
                println!("   {:?} | {}", p.artist, p.title);
            }
        }
        println!("left out: {:?}\n{:?}", found.left_out, found.notes);
        assert!(!found.plays.is_empty());
    }
}
