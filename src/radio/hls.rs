//! Track names in an HLS stream.
//!
//! HLS has no ICY titles. A station that names its songs does it in one of
//! three places: `EXT-X-DATERANGE` attributes in the playlist, the title of an
//! `EXTINF`, or ID3 tags inside the segments themselves (seen on RTL, where an
//! `ID3` frame with `TIT2` and `TPE1` sits in the transport stream). All three
//! are read here; the audio is thrown away.

use std::collections::VecDeque;

/// Tags larger than this are cover art, which nothing here wants.
const MAX_TAG: usize = 256 * 1024;

/// What a stream said about the song.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Named {
    pub artist: Option<String>,
    pub title: Option<String>,
    pub album: Option<String>,
}

impl Named {
    fn some(self) -> Option<Self> {
        (self.artist.is_some() || self.title.is_some()).then_some(self)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    pub uri: String,
    pub named: Option<Named>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Playlist {
    /// The first segment's number.
    pub sequence: u64,
    pub target_secs: u64,
    pub segments: Vec<Segment>,
    pub ended: bool,
}

fn text(s: &str) -> Option<String> {
    let s = s.trim();
    (!s.is_empty()).then(|| s.to_string())
}

/// `KEY=value,KEY="quoted, value"`.
fn attributes(line: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut rest = line;
    while let Some((key, after)) = rest.split_once('=') {
        let (value, next) = match after.strip_prefix('"') {
            Some(q) => match q.split_once('"') {
                Some((v, n)) => (v, n),
                None => (q, ""),
            },
            None => after.split_once(',').map_or((after, ""), |(v, n)| (v, n)),
        };
        out.push((key.trim().to_ascii_uppercase(), value.trim().to_string()));
        rest = next.trim_start_matches(',');
    }
    out
}

/// The variant to read: the cheapest, since the audio is thrown away and every
/// variant carries the same names.
pub fn cheapest_variant(playlist: &str) -> Option<String> {
    let mut best: Option<(u64, String)> = None;
    let mut bandwidth = None;
    for line in playlist.lines().map(str::trim) {
        if let Some(a) = line.strip_prefix("#EXT-X-STREAM-INF:") {
            let found = attributes(a).into_iter().find(|(k, _)| k == "BANDWIDTH");
            bandwidth = Some(found.and_then(|(_, v)| v.parse().ok()).unwrap_or(u64::MAX));
        } else if !line.is_empty() && !line.starts_with('#') {
            if let Some(b) = bandwidth.take() {
                if best.as_ref().is_none_or(|(least, _)| b < *least) {
                    best = Some((b, line.to_string()));
                }
            }
        }
    }
    best.map(|(_, uri)| uri)
}

/// Names in a date range: `X-TITLE`, `X-ARTIST` and the like, as stations
/// spell them, whatever stands before the word.
fn from_daterange(line: &str) -> Option<Named> {
    let mut n = Named::default();
    for (k, v) in attributes(line) {
        let Some(k) = k.strip_prefix("X-") else { continue };
        let slot = match k.rsplit(['-', '_']).next().unwrap_or(k) {
            "TITLE" | "SONG" | "TRACK" => &mut n.title,
            "ARTIST" | "PERFORMER" => &mut n.artist,
            "ALBUM" => &mut n.album,
            _ => continue,
        };
        if slot.is_none() {
            *slot = text(&v);
        }
    }
    n.some()
}

/// An `EXTINF` title: attributes (`title="…",artist="…"`) or a plain
/// `Artist - Title`, left whole in `title` for the ICY rules to split.
fn from_extinf(info: &str) -> Option<Named> {
    let (_, t) = info.split_once(',')?;
    let t = t.trim();
    if t.is_empty() || t.eq_ignore_ascii_case("no desc") || t.eq_ignore_ascii_case("live") {
        return None;
    }
    if t.contains("=\"") {
        let a = attributes(t);
        let get = |k: &str| a.iter().find(|(n, _)| n == k).and_then(|(_, v)| text(v));
        return Named { artist: get("ARTIST"), title: get("TITLE"), album: get("ALBUM") }.some();
    }
    Named { title: text(t), ..Named::default() }.some()
}

pub fn parse(playlist: &str) -> Playlist {
    let mut out = Playlist::default();
    let mut named: Option<Named> = None;
    for line in playlist.lines().map(str::trim) {
        if let Some(v) = line.strip_prefix("#EXT-X-MEDIA-SEQUENCE:") {
            out.sequence = v.trim().parse().unwrap_or(0);
        } else if let Some(v) = line.strip_prefix("#EXT-X-TARGETDURATION:") {
            out.target_secs = v.trim().parse::<f64>().unwrap_or(0.0) as u64;
        } else if let Some(v) = line.strip_prefix("#EXT-X-DATERANGE:") {
            named = from_daterange(v).or(named);
        } else if let Some(v) = line.strip_prefix("#EXTINF:") {
            named = from_extinf(v).or(named);
        } else if line.starts_with("#EXT-X-ENDLIST") {
            out.ended = true;
        } else if !line.is_empty() && !line.starts_with('#') {
            out.segments.push(Segment { uri: line.to_string(), named: named.take() });
        }
    }
    out
}

/// Which segments are new since the last look. The first look takes only the
/// newest one, which is what is on now.
#[derive(Debug, Default)]
pub struct Follower {
    next: Option<u64>,
}

impl Follower {
    pub fn fresh(&mut self, p: &Playlist) -> VecDeque<Segment> {
        let end = p.sequence.saturating_add(p.segments.len() as u64);
        let from = match self.next {
            // A server that restarted counts from the beginning again.
            Some(n) if n <= end && end - n <= p.segments.len() as u64 => n,
            _ => end.saturating_sub(1).max(p.sequence),
        };
        self.next = Some(end);
        p.segments.iter().skip((from - p.sequence) as usize).cloned().collect()
    }
}

fn synchsafe(b: &[u8]) -> usize {
    b.iter().fold(0, |n, b| (n << 7) | usize::from(b & 0x7f))
}

fn decode(encoding: u8, b: &[u8]) -> Option<String> {
    let s = match encoding {
        0 => b.iter().map(|b| char::from(*b)).collect(),
        1 | 2 => {
            let (little, b) = match b {
                [0xff, 0xfe, r @ ..] => (true, r),
                [0xfe, 0xff, r @ ..] => (false, r),
                _ => (false, b),
            };
            let units: Vec<u16> = b
                .chunks_exact(2)
                .map(|c| {
                    let c = [c[0], c[1]];
                    if little {
                        u16::from_le_bytes(c)
                    } else {
                        u16::from_be_bytes(c)
                    }
                })
                .collect();
            String::from_utf16_lossy(&units)
        }
        _ => String::from_utf8_lossy(b).into_owned(),
    };
    text(s.split('\0').next().unwrap_or_default())
}

/// The names in one ID3v2.3 or v2.4 tag starting at `b`.
fn id3(b: &[u8]) -> Option<Named> {
    let head = b.get(..10)?;
    if !head.starts_with(b"ID3")
        || !matches!(head[3], 3 | 4)
        || head[6..].iter().any(|x| x & 0x80 != 0)
    {
        return None;
    }
    let size = synchsafe(&head[6..10]);
    if size > MAX_TAG {
        return None;
    }
    let mut rest = &b[10..b.len().min(10 + size)];
    let mut n = Named::default();
    while let Some(h) = rest.get(..10) {
        let id = &h[..4];
        if !id.iter().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()) {
            break;
        }
        let len = if head[3] == 4 {
            synchsafe(&h[4..8])
        } else {
            u32::from_be_bytes([h[4], h[5], h[6], h[7]]) as usize
        };
        let Some(body) = rest.get(10..10usize.saturating_add(len)) else { break };
        let slot = match id {
            b"TIT2" => Some(&mut n.title),
            b"TPE1" => Some(&mut n.artist),
            b"TALB" => Some(&mut n.album),
            _ => None,
        };
        if let (Some(slot), Some((enc, t))) = (slot, body.split_first()) {
            *slot = decode(*enc, t);
        }
        rest = &rest[10 + len..];
    }
    n.some()
}

/// The payloads of a transport stream's packets by stream, so a tag that runs
/// over a packet's end is whole again.
fn unpacketed(b: &[u8]) -> Option<Vec<Vec<u8>>> {
    const PACKET: usize = 188;
    let start = (0..PACKET.min(b.len())).find(|i| {
        (0..4).all(|k| b.get(i + k * PACKET).is_none_or(|x| *x == 0x47)) && b.len() >= i + PACKET
    })?;
    let mut streams: Vec<(u16, Vec<u8>)> = Vec::new();
    for p in b[start..].chunks_exact(PACKET) {
        if p[0] != 0x47 || p[3] & 0x10 == 0 {
            continue;
        }
        let pid = (u16::from(p[1] & 0x1f) << 8) | u16::from(p[2]);
        let skip = if p[3] & 0x20 != 0 { 5 + usize::from(p[4]) } else { 4 };
        let Some(payload) = p.get(skip..) else { continue };
        match streams.iter().position(|(id, _)| *id == pid) {
            Some(i) => streams[i].1.extend_from_slice(payload),
            None if streams.len() < 32 => streams.push((pid, payload.to_vec())),
            None => {}
        }
    }
    (!streams.is_empty()).then(|| streams.into_iter().map(|(_, v)| v).collect())
}

fn last_tag(b: &[u8]) -> Option<Named> {
    // `memchr`'s SIMD search: a segment is a few hundred kilobytes of audio
    // with, at most, one tag in it.
    memchr::memmem::rfind_iter(b, b"ID3").find_map(|at| id3(&b[at..]))
}

/// The last song a segment names, wherever in it the tag is.
pub fn names_in(segment: &[u8]) -> Option<Named> {
    match unpacketed(segment) {
        Some(streams) => streams.iter().find_map(|s| last_tag(s)),
        None => last_tag(segment),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tag(version: u8, frames: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
        let mut body = Vec::new();
        for (id, t) in frames {
            body.extend_from_slice(*id);
            body.extend([0, 0, 0, t.len() as u8, 0, 0]);
            body.extend_from_slice(t);
        }
        let mut out = b"ID3".to_vec();
        out.extend([version, 0, 0, 0, 0, (body.len() >> 7) as u8, (body.len() & 0x7f) as u8]);
        out.extend(body);
        out
    }

    /// Transport packets of one stream, the payload cut wherever they end.
    fn packets(pid: u8, payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        for c in payload.chunks(184) {
            out.extend([0x47, 0, pid]);
            if c.len() == 184 {
                out.push(0x10);
            } else {
                let fill = 183 - c.len();
                out.extend([0x30, fill as u8]);
                out.extend(vec![0xff; fill]);
            }
            out.extend_from_slice(c);
        }
        out
    }

    /// The frames RTL sent on 2026-12-22, in a stream of its own.
    #[test]
    fn a_tag_split_over_two_packets_is_read() {
        let t = tag(
            4,
            &[(b"TIT2", "\u{3}L'Léco and You\0".as_bytes()), (b"TPE1", b"\x03Pauline Jacot\0")],
        );
        let mut pes = vec![0u8; 150];
        pes.extend(t);
        let mut seg = packets(1, &[7u8; 900]);
        seg.extend(packets(2, &pes));
        let n = names_in(&seg).unwrap();
        assert_eq!(n.artist.as_deref(), Some("Pauline Jacot"));
        assert_eq!(n.title.as_deref(), Some("L'Léco and You"));
    }

    #[test]
    fn a_tag_before_plain_aac_and_every_encoding() {
        let utf16 = [&[1u8, 0xff, 0xfe][..], &[0x42, 0, 0xf6, 0, 0x73, 0]].concat();
        let mut seg = tag(3, &[(b"TIT2", &utf16), (b"TPE1", b"\x00Caf\xe9")]);
        seg.extend([0xff, 0xf1, 0x50, 0x80]);
        let n = names_in(&seg).unwrap();
        assert_eq!((n.title.as_deref(), n.artist.as_deref()), (Some("Bös"), Some("Café")));
        assert_eq!(names_in(&tag(4, &[(b"PRIV", b"com.apple")])), None);
        assert_eq!(names_in(b"ID3\x04\x00\x00\x7f\x7f\x7f\x7f"), None);
    }

    #[test]
    fn the_playlist_can_name_the_song_too() {
        let p = parse(
            "#EXTM3U\n#EXT-X-TARGETDURATION:6\n#EXT-X-MEDIA-SEQUENCE:10\n\
             #EXT-X-DATERANGE:ID=\"a\",X-COM-X-ARTIST=\"Low, live\",X-COM-X-TITLE=\"Words\"\n\
             #EXTINF:6.4, no desc\na.ts\n#EXTINF:6,title=\"T\",artist=\"A\"\nb.ts\n#EXTINF:6,A - T\nc.ts\n",
        );
        assert_eq!((p.sequence, p.target_secs, p.segments.len()), (10, 6, 3));
        let n = p.segments[0].named.clone().unwrap();
        assert_eq!(n.artist.as_deref(), Some("Low, live"));
        assert_eq!(p.segments[1].named.as_ref().unwrap().artist.as_deref(), Some("A"));
        assert_eq!(p.segments[2].named.as_ref().unwrap().title.as_deref(), Some("A - T"));
    }

    #[test]
    fn only_new_segments_are_fetched() {
        let list = |seq: u64| Playlist {
            sequence: seq,
            segments: (0..3).map(|i| Segment { uri: (seq + i).to_string(), named: None }).collect(),
            ..Playlist::default()
        };
        let uris = |v: VecDeque<Segment>| v.into_iter().map(|s| s.uri).collect::<Vec<_>>();
        let mut f = Follower::default();
        assert_eq!(uris(f.fresh(&list(10))), ["12"]);
        assert!(f.fresh(&list(10)).is_empty());
        assert_eq!(uris(f.fresh(&list(12))), ["13", "14"]);
        assert_eq!(uris(f.fresh(&list(90))), ["92"]);
        assert_eq!(uris(f.fresh(&list(0))), ["2"]);
    }

    #[test]
    fn the_cheapest_variant_is_the_one_read() {
        let m = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=280000,CODECS=\"a,b\"\nhi.m3u8\n\
                 #EXT-X-STREAM-INF:PROGRAM-ID=0,BANDWIDTH=107000\nlo.m3u8\n";
        assert_eq!(cheapest_variant(m).as_deref(), Some("lo.m3u8"));
        assert_eq!(cheapest_variant("#EXTM3U\n#EXTINF:6,\na.ts\n"), None);
    }
}
