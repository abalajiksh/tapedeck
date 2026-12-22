//! DIDL-Lite: what a renderer says about the track it was given.
//!
//! Written by the media server and passed through the renderer, so it can be
//! escaped once, twice or not at all, and every field may be missing.

use super::xml::{self, Node};
use crate::models::AudioQuality;
use crate::sources::zones::{codec_name, finish_quality};

/// Markup escaped more often than this is not markup.
const MAX_UNESCAPES: usize = 3;

#[derive(Debug, Clone, Default)]
pub struct Item {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub artists: Vec<String>,
    pub album: Option<String>,
    pub album_artist: Option<String>,
    pub track_number: Option<i32>,
    pub duration: Option<u64>,
    /// Films, clips of anything but music, audiobooks: not a listen.
    pub not_music: bool,
    /// A broadcast, by its own class.
    pub broadcast: bool,
    pub quality: Option<AudioQuality>,
}

fn said(s: &str) -> bool {
    let s = s.trim();
    !s.is_empty()
        && !["NOT_IMPLEMENTED", "null", "(null)", "none"].iter().any(|n| s.eq_ignore_ascii_case(n))
}

pub fn parse(text: &str) -> Option<Item> {
    let mut text = text.trim().to_string();
    for _ in 0..MAX_UNESCAPES {
        if text.starts_with('<') || !text.contains("lt;") {
            break;
        }
        text = xml::unescape(&text).trim().to_string();
    }
    if !said(&text) {
        return None;
    }
    let tree = xml::parse(&text);
    let item = tree.find("item").or_else(|| tree.find("DIDL-Lite")).unwrap_or(&tree);
    let text_of = |n: &str| item.value(n).filter(|t| said(t)).map(str::to_string);

    // Several artists come as several elements, some with a role. One without
    // a role performs; an album artist is not a performer.
    let mut artists: Vec<String> = Vec::new();
    let mut album_artist = None;
    for a in item.children.iter().filter(|c| c.name.eq_ignore_ascii_case("artist")) {
        let name = a.text.trim();
        if !said(name) {
            continue;
        }
        match a.attr("role").map(str::to_lowercase).as_deref() {
            Some("albumartist" | "album artist") => album_artist = Some(name.to_string()),
            Some("composer" | "conductor") => {}
            _ if !artists.iter().any(|x| x == name) => artists.push(name.to_string()),
            _ => {}
        }
    }
    let artist =
        artists.first().cloned().or_else(|| text_of("creator")).or_else(|| album_artist.clone());

    // The audio among pictures and subtitles.
    let audio = item.children.iter().filter(|c| c.name.eq_ignore_ascii_case("res")).find(|c| {
        let mime = c.attr("protocolInfo").and_then(|p| p.split(':').nth(2)).unwrap_or("");
        let mime = mime.to_lowercase();
        !mime.starts_with("image/") && !mime.starts_with("text/")
    });
    let class = text_of("class").unwrap_or_default().to_lowercase();
    let out = Item {
        not_music: class.contains("videoitem") && !class.contains("musicvideoclip")
            || class.contains("audiobook")
            || class.contains("imageitem"),
        title: text_of("title"),
        artist,
        artists,
        album: text_of("album"),
        album_artist: album_artist.or_else(|| text_of("albumArtist")),
        track_number: text_of("originalTrackNumber")
            .and_then(|n| n.parse().ok())
            .filter(|n| *n > 0),
        duration: audio.and_then(|r| r.attr("duration")).and_then(seconds),
        broadcast: class.contains("broadcast"),
        quality: audio.and_then(quality),
    };
    (out.title.is_some() || out.artist.is_some()).then_some(out)
}

/// `H+:MM:SS[.F]`; `None` for zero, which is how "unknown" is written.
pub fn seconds(t: &str) -> Option<u64> {
    let ms = millis(t)?;
    (ms > 0).then_some(((ms + 500) / 1000).max(1))
}

/// The same as a playhead, where zero is a real answer.
pub fn millis(t: &str) -> Option<u64> {
    let t = t.trim();
    if !t.contains(':') {
        return None;
    }
    let mut total = 0f64;
    for part in t.split(':') {
        // `.F0/F1` is allowed for a fraction; the whole seconds are enough.
        let part = part.split('/').next()?;
        let n: f64 = part.parse().ok().filter(|n: &f64| n.is_finite() && *n >= 0.0)?;
        total = total * 60.0 + n;
    }
    // Longer than any recording: an "unknown" written as the largest number.
    (total < 1_000_000.0).then_some((total * 1000.0) as u64)
}

fn quality(res: &Node) -> Option<AudioQuality> {
    let info = res.attr("protocolInfo").unwrap_or_default();
    let mut parts = info.splitn(4, ':').skip(2);
    let mime = parts.next().unwrap_or_default().to_lowercase();
    let profile = parts.next().unwrap_or_default().to_uppercase();
    // `audio/L16;rate=44100;channels=2`
    let mut fields = mime.split(';').map(str::trim);
    let kind = fields.next().unwrap_or_default();
    let param = |name: &str| {
        mime.split(';')
            .filter_map(|f| f.split_once('='))
            .find(|(k, _)| k.trim() == name)
            .and_then(|(_, v)| v.trim().parse::<i32>().ok())
    };
    let num = |name: &str| res.attr(name).and_then(|v| v.parse::<i64>().ok()).filter(|n| *n > 0);
    let mut sub = kind.rsplit('/').next().unwrap_or_default();
    sub = sub.strip_prefix("x-").unwrap_or(sub);

    let mut bits = num("bitsPerSample").and_then(|b| i16::try_from(b).ok());
    let mut codec = match sub {
        // Raw samples, named by their width.
        "l16" | "l20" | "l24" | "l32" | "lpcm" => {
            bits = bits.or(sub[1..].parse().ok());
            Some("pcm")
        }
        "ms-wma" => Some("wma"),
        "vnd.dlna.adts" => Some("aac"),
        s => codec_name(s),
    };
    if codec.is_none() && profile.contains("DLNA.ORG_PN=") {
        codec = [("LPCM", "pcm"), ("MP3", "mp3"), ("AAC", "aac"), ("WMA", "wma")]
            .iter()
            .find(|(p, _)| profile.contains(&format!("DLNA.ORG_PN={p}")))
            .map(|(_, c)| *c);
    }
    let rate = num("sampleFrequency")
        .or_else(|| param("rate").map(i64::from))
        .and_then(|n| i32::try_from(n).ok());
    let channels = num("nrAudioChannels")
        .or_else(|| param("channels").map(i64::from))
        .and_then(|n| i16::try_from(n).ok());
    let bitrate = kbps(res, codec);
    // One name for two formats; only the lossless one needs this many bits.
    if codec == Some("aac") && sub != "vnd.dlna.adts" && bitrate.is_some_and(|b| b > 512) {
        codec = Some("alac");
    }
    finish_quality(AudioQuality {
        codec: codec.map(Into::into),
        container: codec.map(|_| sub.to_string()),
        bitrate,
        sample_rate: rate,
        bit_depth: bits,
        channels,
        ..Default::default()
    })
}

/// The standard says `bitrate` is in *bytes* a second and half the servers
/// write bits. The file's size and length settle it where they are given.
fn kbps(res: &Node, codec: Option<&str>) -> Option<i32> {
    let num = |n: &str| res.attr(n).and_then(|v| v.parse::<u64>().ok()).filter(|n| *n > 0);
    let secs = res.attr("duration").and_then(millis).filter(|d| *d >= 1000);
    if let (Some(size), Some(ms)) = (num("size"), secs) {
        return i32::try_from(size.checked_mul(8)? / ms).ok().filter(|k| *k > 0);
    }
    let raw = num("bitrate")?;
    let as_bytes = raw.checked_mul(8)? / 1000;
    // More than the samples themselves would take, or than a lossy codec has.
    let most = match (num("sampleFrequency"), num("bitsPerSample"), num("nrAudioChannels")) {
        (Some(r), Some(b), Some(c)) => r.checked_mul(b)?.checked_mul(c)? * 5 / 4 / 1000,
        _ if matches!(codec, Some("mp3" | "aac" | "vorbis" | "opus" | "wma")) => 640,
        _ => u64::MAX,
    };
    i32::try_from(if as_bytes > most { raw / 1000 } else { as_bytes }).ok().filter(|k| *k > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const UMS: &str = include_str!("../../fixtures/upnp/didl-ums.xml");

    #[test]
    fn a_real_item_from_universal_media_server() {
        let escaped = UMS.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
        let twice = escaped.replace('&', "&amp;");
        for text in [UMS, &escaped, &twice] {
            let i = parse(text).unwrap();
            assert_eq!(i.title.as_deref(), Some("FLAC 24/96"));
            assert_eq!(i.artist.as_deref(), Some("The Test Signals"));
            assert_eq!(i.album.as_deref(), Some("Codec Matrix"));
            assert_eq!((i.track_number, i.duration), (Some(2), Some(45)));
            let q = i.quality.unwrap();
            assert_eq!(q.codec.as_deref(), Some("flac"));
            assert_eq!((q.sample_rate, q.bit_depth, q.channels), (Some(96_000), Some(24), Some(2)));
            assert_eq!(q.bitrate, Some(2407), "from the size, whatever unit the server used");
        }
    }

    fn didl(inner: &str) -> Item {
        parse(&format!("<DIDL-Lite><item>{inner}</item></DIDL-Lite>")).unwrap()
    }

    #[test]
    fn an_album_artist_is_not_a_performer() {
        let i = didl(
            "<dc:title>T</dc:title><upnp:artist role=\"AlbumArtist\">Various</upnp:artist>\
             <upnp:artist role='Composer'>C</upnp:artist><upnp:artist>One</upnp:artist><upnp:artist role=\"Performer\">Two</upnp:artist>",
        );
        assert_eq!(i.artists, ["One", "Two"]);
        assert_eq!(i.album_artist.as_deref(), Some("Various"));
        assert_eq!(didl("<title>T</title><creator>C</creator>").artist.as_deref(), Some("C"));
    }

    #[test]
    fn films_and_audiobooks_are_told_from_music() {
        let class =
            |c: &str| didl(&format!("<title>T</title><class>object.item.{c}</class>")).not_music;
        for c in ["videoItem.movie", "videoItem", "audioItem.audioBook", "imageItem.photo"] {
            assert!(class(c), "{c}");
        }
        for c in ["audioItem.musicTrack", "videoItem.musicVideoClip", "audioItem"] {
            assert!(!class(c), "{c}");
        }
    }

    fn res(attrs: &str) -> AudioQuality {
        didl(&format!("<title>T</title><res {attrs}>http://x/</res>")).quality.unwrap()
    }

    #[test]
    fn formats_from_mime_types_and_profiles() {
        let q = res("protocolInfo='http-get:*:audio/L16;rate=44100;channels=2:DLNA.ORG_PN=LPCM'");
        assert_eq!((q.codec.as_deref(), q.sample_rate), (Some("pcm"), Some(44_100)));
        assert_eq!((q.bit_depth, q.channels, q.is_lossless), (Some(16), Some(2), Some(true)));
        let q = res("protocolInfo='http-get:*:audio/x-dsf:*' sampleFrequency='2822400'");
        assert_eq!((q.format_type.as_deref(), q.dsd_multiplier), (Some("dsd"), Some(64)));
        let q = res("protocolInfo='http-get:*:audio/mpeg:DLNA.ORG_PN=MP3' bitrate='40000'");
        assert_eq!((q.codec.as_deref(), q.bitrate), (Some("mp3"), Some(320)), "bytes a second");
        let q = res("protocolInfo='http-get:*:audio/mpeg:*' bitrate='320000'");
        assert_eq!(q.bitrate, Some(320), "and bits");
        let q = res("protocolInfo='http-get:*:audio/mp4:*' size='40000000' duration='0:05:00.000'");
        assert_eq!(q.codec.as_deref(), Some("alac"));
        assert_eq!(
            res("protocolInfo='http-get:*:audio/mp4:*' bitrate='32000'").codec.as_deref(),
            Some("aac")
        );
    }

    #[test]
    fn times() {
        assert_eq!(seconds("0:03:45.500"), Some(226));
        assert_eq!(seconds("00:00:00"), None);
        assert_eq!(millis("0:00:05"), Some(5000));
        assert_eq!(millis("00:00:00"), Some(0));
        for bad in ["NOT_IMPLEMENTED", "", "2147483647", "99999999:00:00", "-1:00:00"] {
            assert_eq!(millis(bad), None, "{bad}");
        }
    }

    #[test]
    fn nothing_said_is_nothing() {
        for t in ["", "NOT_IMPLEMENTED", "&lt;", "<DIDL-Lite/>", "null", "<item><title/></item>"] {
            assert!(parse(t).is_none(), "{t}");
        }
    }
}
