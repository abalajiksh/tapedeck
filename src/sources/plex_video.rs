//! Music on Plex's video side (#161): concert films and music videos.
//!
//! A concert is scrobbled **like a vinyl side**: its named chapters are its
//! tracklist, and each chapter is judged on its own by the owner's scrobble
//! threshold, on the playhead within that chapter. A music video is one track.
//! Both are off unless the source's "Count music videos" switch is on.
//!
// What Plex really sends, from the household server (2026-12-17, captures in
// `src/fixtures/plex/`): an Other Videos item is `type="movie"`
// `subtype="clip"` with **no artist field at all**, so the artist comes from
// the `Artist - Title` name; a music video attached through the global music
// videos path is `type="clip"` `subtype="musicVideo"`, again with no artist,
// whose `guid` is the file URL — the artist is its folder. A session carries
// no chapters, and Plex keeps no history for a partly watched video, so the
// current song is the item's cached chapter list read against `viewOffset`.

/// Which kind of video a session is, when it is one Tapedeck can count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoKind {
    /// A film with chapters: a concert, or an album's video disc.
    Concert,
    /// One song.
    MusicVideo,
}

/// Read a session's `type` and `subtype`. A film in any video library is a
/// concert candidate; whether it is one is settled by its name and chapters.
pub fn video_kind(media_type: Option<&str>, subtype: Option<&str>) -> Option<VideoKind> {
    match (media_type, subtype) {
        (Some("clip"), Some("musicVideo")) => Some(VideoKind::MusicVideo),
        (Some("movie"), _) => Some(VideoKind::Concert),
        _ => None,
    }
}

/// A chapter as Plex lists it (`/library/metadata/<key>?includeChapters=1`).
#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlexChapter {
    pub tag: Option<String>,
    pub index: Option<u32>,
    pub start_time_offset: Option<u64>,
    pub end_time_offset: Option<u64>,
}

/// One song of a concert, cut from a chapter. Offsets in milliseconds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoChapter {
    pub index: u32,
    pub title: String,
    pub start_ms: u64,
    pub end_ms: u64,
}

/// `Artist - Title (Year) {edition-…}` → (artist, album). The year and any
/// `{…}` tag Plex's Movies naming uses are dropped from the album. `None`
/// when the name has no artist, because a guess would file the concert under
/// a stranger.
pub fn concert_title(title: &str) -> Option<(String, String)> {
    let mut plain = String::with_capacity(title.len());
    let mut depth = 0u32;
    for c in title.chars() {
        match c {
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            c if depth == 0 => plain.push(c),
            _ => {}
        }
    }
    let (artist, rest) = plain.trim().split_once(" - ")?;
    let mut album = rest.trim();
    // A trailing "(1986)", which is the film's year and not the record's name.
    if let Some(open) = album.rfind(" (") {
        let inner = &album[open + 2..];
        if inner.len() == 5
            && inner.ends_with(')')
            && inner[..4].chars().all(|c| c.is_ascii_digit())
        {
            album = album[..open].trim_end();
        }
    }
    let artist = artist.trim();
    (!artist.is_empty() && !album.is_empty()).then(|| (artist.to_string(), album.to_string()))
}

/// A chapter name that says nothing: missing, "Chapter 3", "00:04:12.000".
/// A bare number is a name — "1999", "22" and "7" are songs.
fn unnamed(tag: Option<&str>) -> bool {
    let Some(t) = tag.map(str::trim).filter(|t| !t.is_empty()) else { return true };
    let lower = t.to_lowercase();
    let numeric = |s: &str| s.chars().all(|c| c.is_ascii_digit() || c == ':' || c == '.');
    match lower.strip_prefix("chapter") {
        Some(rest) => numeric(rest.trim()),
        None => lower.contains(':') && numeric(&lower),
    }
}

/// "01 - Sonata No. 1: I. Lento" → "Sonata No. 1: I. Lento". Only a leading
/// track number followed by a separator goes, so "1999" stays a title.
fn strip_number(tag: &str) -> &str {
    let t = tag.trim();
    let digits = t.chars().take_while(|c| c.is_ascii_digit()).count();
    if digits == 0 || digits > 3 {
        return t;
    }
    let rest = t[digits..].trim_start();
    for sep in ["- ", ". ", "– "] {
        if let Some(r) = rest.strip_prefix(sep) {
            let r = r.trim();
            if !r.is_empty() {
                return r;
            }
        }
    }
    t
}

/// The tracklist a concert's chapters make, or why there isn't one. Every
/// chapter must be named: one unnamed chapter means the names can't be
/// trusted to line up with the songs, and nothing is counted rather than a
/// song filed under the wrong title.
//
// Queen's Wembley discs have 29 and 27 unnamed chapters; matching those to a
// MusicBrainz tracklist by order and length is the decided follow-up.
pub fn tracklist(chapters: &[PlexChapter]) -> Result<Vec<VideoChapter>, &'static str> {
    if chapters.is_empty() {
        return Err("it has no chapters");
    }
    let mut out = Vec::with_capacity(chapters.len());
    for (n, c) in chapters.iter().enumerate() {
        if unnamed(c.tag.as_deref()) {
            return Err("its chapters are not named");
        }
        let (Some(start), Some(end)) = (c.start_time_offset, c.end_time_offset) else {
            return Err("a chapter has no start or end");
        };
        if end <= start {
            return Err("a chapter ends before it starts");
        }
        out.push(VideoChapter {
            index: c.index.unwrap_or(n as u32 + 1),
            title: strip_number(c.tag.as_deref().unwrap_or_default()).to_string(),
            start_ms: start,
            end_ms: end,
        });
    }
    out.sort_by_key(|c| c.start_ms);
    Ok(out)
}

/// The chapter playing at `offset_ms`. Past the last chapter's end (a few
/// seconds of credits) still reads as the last song.
pub fn chapter_at(chapters: &[VideoChapter], offset_ms: u64) -> Option<&VideoChapter> {
    chapters
        .iter()
        .find(|c| offset_ms >= c.start_ms && offset_ms < c.end_ms)
        .or_else(|| chapters.last().filter(|c| offset_ms >= c.end_ms))
        .or_else(|| chapters.first().filter(|c| offset_ms < c.start_ms))
}

/// The folder a music video's file sits in, from its `file://` guid: the
/// global music videos path files each video under `<Artist>/`.
pub fn folder_artist(guid: &str) -> Option<String> {
    let path = guid.strip_prefix("file://")?;
    let mut parts = path.rsplit('/');
    let _file = parts.next()?;
    let folder = percent_decode(parts.next()?);
    let folder = folder.trim();
    (!folder.is_empty()).then(|| folder.to_string())
}

/// `%20` and friends, as UTF-8. A malformed escape is kept as written.
fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok();
            if let Some(b) = hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(b);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_is_read_as_a_concert_or_a_music_video() {
        assert_eq!(video_kind(Some("movie"), Some("clip")), Some(VideoKind::Concert));
        assert_eq!(video_kind(Some("clip"), Some("musicVideo")), Some(VideoKind::MusicVideo));
        assert_eq!(video_kind(Some("track"), None), None);
        assert_eq!(video_kind(Some("episode"), None), None);
        // A trailer or a behind-the-scenes extra is not a song.
        assert_eq!(video_kind(Some("clip"), Some("trailer")), None);
    }

    #[test]
    fn the_artist_and_album_come_from_the_name() {
        assert_eq!(
            concert_title("Blues Pills - Lady in Gold - Live in Paris (2016)"),
            Some(("Blues Pills".into(), "Lady in Gold - Live in Paris".into()))
        );
        assert_eq!(
            concert_title("Queen - Live at Wembley Stadium (1986) {edition-Disc 1}"),
            Some(("Queen".into(), "Live at Wembley Stadium".into()))
        );
        assert_eq!(
            concert_title("Igor Tchetuev - Schnittke - Complete Piano Sonatas"),
            Some(("Igor Tchetuev".into(), "Schnittke - Complete Piano Sonatas".into()))
        );
        // "(Live)" is part of a name, not a year.
        assert_eq!(
            concert_title("Band - Songs (Live)"),
            Some(("Band".into(), "Songs (Live)".into()))
        );
        assert_eq!(concert_title("The Dark Side of the Moon (2023)"), None);
        assert_eq!(concert_title("Holiday 2019.mkv"), None);
    }

    fn ch(tag: Option<&str>, i: u32, s: u64, e: u64) -> PlexChapter {
        PlexChapter {
            tag: tag.map(str::to_string),
            index: Some(i),
            start_time_offset: Some(s),
            end_time_offset: Some(e),
        }
    }

    #[test]
    fn named_chapters_are_a_tracklist_and_lose_their_numbers() {
        let t = tracklist(&[
            ch(Some("01 - Sonata No. 1: I. Lento"), 1, 0, 600_000),
            ch(Some("02. Sonata No. 1: II. Allegretto"), 2, 600_000, 900_000),
            ch(Some("1999"), 3, 900_000, 1_200_000),
        ])
        .unwrap();
        assert_eq!(t[0].title, "Sonata No. 1: I. Lento");
        assert_eq!(t[1].title, "Sonata No. 1: II. Allegretto");
        assert_eq!(t[2].title, "1999");
    }

    #[test]
    fn unnamed_chapters_count_nothing() {
        assert_eq!(
            tracklist(&[ch(Some("High Class Woman"), 1, 0, 10), ch(None, 2, 10, 20)]),
            Err("its chapters are not named")
        );
        assert!(tracklist(&[ch(Some("Chapter 1"), 1, 0, 10)]).is_err());
        assert!(tracklist(&[ch(Some("00:04:12.000"), 1, 0, 10)]).is_err());
        assert!(tracklist(&[ch(Some("Chapter"), 1, 0, 10)]).is_err());
        assert_eq!(tracklist(&[]), Err("it has no chapters"));
    }

    #[test]
    fn the_playhead_finds_its_chapter() {
        let t = tracklist(&[ch(Some("A"), 1, 0, 1000), ch(Some("B"), 2, 1000, 2000)]).unwrap();
        assert_eq!(chapter_at(&t, 0).unwrap().title, "A");
        assert_eq!(chapter_at(&t, 1000).unwrap().title, "B");
        assert_eq!(chapter_at(&t, 2500).unwrap().title, "B");
    }

    #[test]
    fn a_music_video_is_filed_under_its_folder() {
        assert_eq!(
            folder_artist("file:///media/usb4/Music/The%20Pineapple%20Thief/The%20Final%20Thing%20On%20My%20Mind-video.mkv"),
            Some("The Pineapple Thief".into())
        );
        assert_eq!(folder_artist("file:///M%C3%B6tley/x.mkv"), Some("Mötley".into()));
        assert_eq!(folder_artist("plex://track/5d07"), None);
        assert_eq!(folder_artist("file://x.mkv"), None);
    }
}
