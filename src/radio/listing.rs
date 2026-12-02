//! Internet stations as other players share them: `.m3u` and `.pls` files,
//! and the stream addresses inside them.
//!
//! Two jobs. **Import and export**: a list of stations from VLC, foobar2000,
//! Sonora or a broadcaster's "listen" page becomes presets, and presets go
//! back out the same way. **Following a listing**: a station's address often
//! answers with one of these files rather than with audio, and the tuner has
//! to read the stream the file names instead of reading the file as one —
//! which is what it used to do, and why such a station reported that it
//! "carries no track names".
//!
//! An HLS playlist (`#EXT-X-…`) is an `.m3u8` too, but it lists segments of
//! one stream rather than streams, and carries no ICY titles at all. It is
//! recognised and refused rather than followed.
//
// The shape of these files was taken from Sonora's reader
// (sonorahq/sonora `crates/music/src/stations.rs`, 7e05cb61), which handles
// the two traps real lists set: a logo address with a comma in it inside
// `#EXTINF`'s quoted attributes, and a byte-order mark before `[playlist]`.

use reqwest::Url;
use sha2::{Digest, Sha256};

/// The most of a listing that is read, on import and when following one. Such
/// a file is a few lines; this is generous for a list of a few hundred.
pub const LISTING_LIMIT: usize = 256 * 1024;

/// How many listings may point at further listings before an address is
/// given up on.
pub const HOPS: usize = 3;

/// The longest stream address kept. Real ones are under 200 characters; a
/// token in the query string can make them longer, but not this long.
const MAX_URL: usize = 2048;

/// One station a list named.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StationDraft {
    pub name: String,
    pub stream_url: String,
    pub homepage: Option<String>,
    pub logo: Option<String>,
}

/// One station going out in a list.
pub struct ExportStation<'a> {
    pub name: &'a str,
    pub stream_url: &'a str,
    pub logo: Option<&'a str>,
}

/// The stations an `.m3u`, `.m3u8` or `.pls` file lists. An `#EXTINF` line
/// names the stream after it and may carry its logo as `tvg-logo`; a `.pls`
/// file names each `FileN` with its `TitleN`. A stream with no name is named
/// after its host. Anything that is not an `http(s)` address is left out.
pub fn read_list(text: &str) -> Vec<StationDraft> {
    let text = text.trim_start_matches('\u{feff}');
    if text.trim_start().to_ascii_lowercase().starts_with("[playlist]") {
        read_pls(text)
    } else {
        read_m3u(text)
    }
}

/// An HLS playlist rather than a list of streams.
pub fn is_hls(text: &str) -> bool {
    text.contains("#EXT-X-")
}

/// The first stream a listing names, with a relative entry resolved against
/// `base`, the address the listing came from.
pub fn first_stream(text: &str, base: &Url) -> Option<Url> {
    let text = text.trim_start_matches('\u{feff}');
    let entries: Vec<String> = if text.trim_start().to_ascii_lowercase().starts_with("[playlist]") {
        pls_entries(text).into_iter().map(|(_, address)| address).collect()
    } else {
        text.lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .map(str::to_owned)
            .collect()
    };
    entries
        .iter()
        .filter_map(|e| base.join(e).ok())
        .find(|u| matches!(u.scheme(), "http" | "https"))
}

/// Whether a response is a listing that names a stream rather than the audio
/// itself: by its media type, and — when that type is not audio, as a server
/// that labels everything `text/plain` or `application/octet-stream` does —
/// by the extension of its address. An `audio/*` type is believed, whatever
/// the address ends in.
pub fn names_a_listing(media_type: Option<&str>, path: &str) -> bool {
    const LISTING_TYPES: &[&str] = &[
        "audio/x-scpls",
        "audio/scpls",
        "application/pls+xml",
        "audio/x-mpegurl",
        "audio/mpegurl",
        "application/x-mpegurl",
        "application/vnd.apple.mpegurl",
    ];
    let media_type = media_type.map(|t| t.trim().to_ascii_lowercase());
    if let Some(t) = media_type.as_deref() {
        if LISTING_TYPES.contains(&t) {
            return true;
        }
        if t.starts_with("audio/") {
            return false;
        }
    }
    let path = path.to_ascii_lowercase();
    [".pls", ".m3u", ".m3u8"].iter().any(|ext| path.ends_with(ext))
}

/// A stream address as typed, checked and tidied: `http` or `https`, an
/// actual host, no fragment, at most [`MAX_URL`] characters.
pub fn clean_stream_url(raw: &str) -> Result<String, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("A stream address is needed".into());
    }
    if raw.len() > MAX_URL {
        return Err("That stream address is too long".into());
    }
    let mut url = Url::parse(raw).map_err(|_| "That is not a web address".to_string())?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("A stream address starts with http:// or https://".into());
    }
    if url.host_str().is_none_or(str::is_empty) {
        return Err("That address names no server".into());
    }
    url.set_fragment(None);
    Ok(url.to_string())
}

/// An optional homepage or logo address: kept only when it is `http(s)`.
pub fn clean_link(raw: Option<&str>) -> Option<String> {
    let raw = raw?.trim();
    if raw.is_empty() || raw.len() > MAX_URL {
        return None;
    }
    let url = Url::parse(raw).ok()?;
    matches!(url.scheme(), "http" | "https").then(|| url.to_string())
}

/// The id a web station is filed under, in presets, sessions and the air log:
/// `web-` and twelve hex digits of the stream address's hash. Derived from the
/// address so the same stream added twice is one preset, and short because it
/// is a key, not something anybody reads. The address itself is never the id:
/// it can carry a listener's token.
pub fn web_station_id(stream_url: &str) -> String {
    let digest = Sha256::digest(stream_url.trim().as_bytes());
    let hex: String = digest.iter().take(6).map(|b| format!("{b:02x}")).collect();
    format!("web-{hex}")
}

/// A name for a station that came without one: its stream's host.
pub fn name_from_url(stream_url: &str) -> String {
    Url::parse(stream_url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .unwrap_or_else(|| stream_url.to_owned())
}

/// An extended `.m3u` of `stations`, which other players read back. Names lose
/// line breaks, which would end the `#EXTINF` line early.
pub fn write_m3u(stations: &[ExportStation<'_>]) -> String {
    let mut out = String::from("#EXTM3U\n");
    for s in stations {
        let name = one_line(s.name);
        match s.logo.filter(|l| l.starts_with("http://") || l.starts_with("https://")) {
            Some(logo) => out.push_str(&format!(
                "#EXTINF:-1 tvg-logo=\"{}\",{name}\n",
                logo.replace('"', "%22")
            )),
            None => out.push_str(&format!("#EXTINF:-1,{name}\n")),
        }
        out.push_str(s.stream_url.trim());
        out.push('\n');
    }
    out
}

/// The same stations as a `.pls`.
pub fn write_pls(stations: &[ExportStation<'_>]) -> String {
    let mut out = String::from("[playlist]\n");
    for (i, s) in stations.iter().enumerate() {
        let n = i + 1;
        out.push_str(&format!("File{n}={}\n", s.stream_url.trim()));
        out.push_str(&format!("Title{n}={}\nLength{n}=-1\n", one_line(s.name)));
    }
    out.push_str(&format!("NumberOfEntries={}\nVersion=2\n", stations.len()));
    out
}

fn one_line(s: &str) -> String {
    s.replace(['\n', '\r'], " ")
}

fn read_m3u(text: &str) -> Vec<StationDraft> {
    let mut out = Vec::new();
    let mut pending: Option<(String, Option<String>)> = None;
    for line in text.lines().map(str::trim) {
        if let Some(info) = line.strip_prefix("#EXTINF:") {
            let (attributes, name) = split_info(info);
            pending = Some((name.trim().to_owned(), attribute(attributes, "tvg-logo")));
            continue;
        }
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (name, logo) = pending.take().unwrap_or_default();
        if let Some(d) = draft(name, line, logo) {
            out.push(d);
        }
    }
    out
}

fn read_pls(text: &str) -> Vec<StationDraft> {
    let titles: Vec<(String, String)> = text
        .lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_owned()))
        .filter(|(k, _)| k.starts_with("title"))
        .collect();
    pls_entries(text)
        .into_iter()
        .filter_map(|(n, address)| {
            let key = format!("title{n}");
            let name = titles.iter().find(|(k, _)| *k == key).map(|(_, v)| v.clone());
            draft(name.unwrap_or_default(), &address, None)
        })
        .collect()
}

/// `(N, address)` for every `FileN=` line, in the order they appear.
fn pls_entries(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|l| l.split_once('='))
        .filter_map(|(k, v)| {
            let k = k.trim().to_ascii_lowercase();
            let n = k.strip_prefix("file")?;
            (!n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
                .then(|| (n.to_owned(), v.trim().to_owned()))
        })
        .collect()
}

fn draft(name: String, address: &str, logo: Option<String>) -> Option<StationDraft> {
    let stream_url = clean_stream_url(address).ok()?;
    let name = match name.trim() {
        "" => name_from_url(&stream_url),
        n => n.chars().take(120).collect(),
    };
    Some(StationDraft { name, stream_url, homepage: None, logo: clean_link(logo.as_deref()) })
}

/// An `#EXTINF` line's attributes and name, split at the first comma outside
/// the quotes of an attribute, since a logo's address may hold a comma.
fn split_info(info: &str) -> (&str, &str) {
    let mut quoted = false;
    for (at, c) in info.char_indices() {
        match c {
            '"' => quoted = !quoted,
            ',' if !quoted => return (&info[..at], &info[at + 1..]),
            _ => {}
        }
    }
    (info, "")
}

/// The value of `key="value"` among an `#EXTINF` line's attributes.
fn attribute(attributes: &str, key: &str) -> Option<String> {
    let start = attributes.find(&format!("{key}=\""))? + key.len() + 2;
    let rest = &attributes[start..];
    let value = &rest[..rest.find('"')?];
    (!value.is_empty()).then(|| value.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shape VLC and most "listen" pages hand out, with the two traps:
    /// a comma inside the quoted logo address, and a line that is not a
    /// stream at all.
    #[test]
    fn an_extended_m3u_keeps_names_and_logos() {
        let list = "\u{feff}#EXTM3U\n\
            #EXTINF:-1 tvg-logo=\"https://img.example/logo,large.png\" group-title=\"Ambient\",SomaFM: Groove Salad\n\
            https://ice1.somafm.com/groovesalad-128-mp3\n\
            #EXTINF:-1,KEXP 90.3 FM\n\
            https://kexp.streamguys1.com/kexp160.aac\n\
            \n\
            # a comment\n\
            rtsp://not.a.web/stream\n\
            https://stream.example/no-name.mp3\n";
        let got = read_list(list);
        assert_eq!(got.len(), 3, "{got:?}");
        assert_eq!(got[0].name, "SomaFM: Groove Salad");
        assert_eq!(got[0].logo.as_deref(), Some("https://img.example/logo,large.png"));
        assert_eq!(got[0].stream_url, "https://ice1.somafm.com/groovesalad-128-mp3");
        assert_eq!(got[1].name, "KEXP 90.3 FM");
        assert_eq!(got[1].logo, None);
        assert_eq!(got[2].name, "stream.example", "a nameless stream is named after its host");
    }

    #[test]
    fn a_pls_pairs_each_file_with_its_title() {
        let list = "[playlist]\nNumberOfEntries=2\n\
            File1=http://radio.example:8000/live\nTitle1=Radio Example\nLength1=-1\n\
            File2=https://two.example/stream\n\
            Version=2\n";
        let got = read_list(list);
        assert_eq!(got.len(), 2);
        assert_eq!(
            (got[0].name.as_str(), got[0].stream_url.as_str()),
            ("Radio Example", "http://radio.example:8000/live")
        );
        assert_eq!(got[1].name, "two.example");
    }

    #[test]
    fn what_goes_out_comes_back() {
        let out = [
            ExportStation {
                name: "Groove\nSalad",
                stream_url: "https://ice1.somafm.com/groovesalad-128-mp3",
                logo: Some("https://img.example/a\"b.png"),
            },
            ExportStation { name: "KEXP", stream_url: "https://kexp.example/160", logo: None },
        ];
        for text in [write_m3u(&out), write_pls(&out)] {
            let back = read_list(&text);
            assert_eq!(back.len(), 2, "{text}");
            assert_eq!(back[0].name, "Groove Salad");
            assert_eq!(back[0].stream_url, "https://ice1.somafm.com/groovesalad-128-mp3");
            assert_eq!(back[1].name, "KEXP");
        }
        assert!(write_m3u(&out).contains("tvg-logo=\"https://img.example/a%22b.png\""));
    }

    #[test]
    fn a_listing_names_its_first_stream_relative_to_itself() {
        let base = Url::parse("https://broadcaster.example/listen/station.m3u").unwrap();
        let m3u = "#EXTM3U\n#EXTINF:-1,Station\nmp3/128\nhttps://backup.example/s\n";
        assert_eq!(
            first_stream(m3u, &base).unwrap().as_str(),
            "https://broadcaster.example/listen/mp3/128"
        );
        let pls = "[playlist]\nFile1=http://a.example:8000/;\nTitle1=A\n";
        assert_eq!(first_stream(pls, &base).unwrap().as_str(), "http://a.example:8000/;");
        assert!(first_stream("#EXTM3U\nrtmp://x/y\n", &base).is_none());
    }

    #[test]
    fn a_listing_is_told_from_audio_by_type_then_extension() {
        assert!(names_a_listing(Some("audio/x-scpls"), "/listen"));
        assert!(names_a_listing(Some("audio/x-mpegurl"), "/stream"));
        assert!(names_a_listing(Some("text/plain"), "/live.m3u"));
        assert!(names_a_listing(Some("application/octet-stream"), "/live.PLS"));
        assert!(names_a_listing(None, "/live.m3u8"));
        assert!(!names_a_listing(Some("audio/mpeg"), "/live.m3u"), "an audio type is believed");
        assert!(!names_a_listing(Some("audio/aacp"), "/stream"));
        assert!(!names_a_listing(None, "/stream"));
    }

    #[test]
    fn hls_is_recognised() {
        assert!(is_hls("#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:10\nseg1.aac\n"));
        assert!(!is_hls("#EXTM3U\n#EXTINF:-1,A\nhttps://a.example/s\n"));
    }

    #[test]
    fn a_stream_address_is_checked_and_tidied() {
        assert_eq!(
            clean_stream_url("  https://Ice1.SomaFM.com/groovesalad-128-mp3#x ").unwrap(),
            "https://ice1.somafm.com/groovesalad-128-mp3"
        );
        assert!(clean_stream_url("").is_err());
        assert!(clean_stream_url("ftp://a.example/s").is_err());
        assert!(clean_stream_url("not a url").is_err());
        assert!(clean_stream_url(&format!("https://a.example/{}", "x".repeat(3000))).is_err());
        assert_eq!(clean_link(Some("javascript:alert(1)")), None);
        assert_eq!(clean_link(Some(" ")), None);
    }

    #[test]
    fn a_web_station_id_is_short_stable_and_hides_the_address() {
        let a = web_station_id("https://a.example/s?token=secret");
        assert_eq!(a, web_station_id("https://a.example/s?token=secret"));
        assert_ne!(a, web_station_id("https://a.example/t"));
        assert!(a.starts_with("web-") && a.len() == 16, "{a}");
        assert!(!a.contains("secret"));
    }
}
