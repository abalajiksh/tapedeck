//! MPD, the Music Player Daemon.
//!
//! One connection per partition, held open. MPD's `idle` answers when
//! something changes and not before, so there is no polling: a change is read
//! at once and a quiet player costs nothing.
//!
//! MPD keeps no history. What it plays while Tapedeck is off is only caught by
//! a client on MPD's own machine, such as `tapedeck-mpd`. One of the two is
//! enough; where both run, copies of one play merge.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};

use crate::models::{AudioQuality, Play};
use crate::radio::icy;
use crate::sources::egress::{host_port, Egress};
use crate::sources::zones::{
    codec_name, finish_quality, service_name, Board, ZoneDevice, ZoneReading,
};

pub const DEFAULT_PORT: u16 = 6600;
const TIMEOUT: Duration = Duration::from_secs(8);
/// `idle` waits for as long as nothing happens. Asked again this often, so a
/// connection that died without a word is noticed.
const IDLE_MAX: Duration = Duration::from_secs(60);
/// Longer than any answer to the commands used here.
const MAX_LINES: usize = 4096;
const MAX_LINE: u64 = 64 * 1024;

#[derive(Debug, Clone)]
pub struct Config {
    /// `host[:port]`, or the path of a socket.
    pub address: String,
    pub password: Option<String>,
    /// Empty means the default one.
    pub partitions: Vec<String>,
    pub egress: Egress,
}

trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

struct Conn {
    io: BufReader<Box<dyn Io>>,
}

type Pairs = Vec<(String, String)>;
type Failure = Box<dyn std::error::Error + Send + Sync>;

impl Conn {
    async fn open(cfg: &Config) -> Result<Self, Failure> {
        let io: Box<dyn Io> = match cfg.address.strip_prefix('/') {
            #[cfg(unix)]
            Some(_) if cfg.egress == Egress::Open => {
                Box::new(tokio::net::UnixStream::connect(&cfg.address).await?)
            }
            Some(_) => return Err("A socket path can't be used here".into()),
            None => {
                let (host, port) = host_port(&cfg.address, DEFAULT_PORT);
                let s = cfg.egress.connect(&host, port, TIMEOUT).await?;
                let _ = s.set_nodelay(true);
                Box::new(s)
            }
        };
        let mut c = Conn { io: BufReader::new(io) };
        let hello = tokio::time::timeout(TIMEOUT, c.line()).await??;
        if !hello.starts_with("OK MPD") {
            return Err("That isn't an MPD server".into());
        }
        if let Some(p) = cfg.password.as_deref().filter(|p| !p.is_empty()) {
            c.command(&format!("password {}", quoted(p))).await?;
        }
        Ok(c)
    }

    async fn line(&mut self) -> Result<String, Failure> {
        use tokio::io::AsyncReadExt;
        let mut buf = Vec::new();
        (&mut self.io).take(MAX_LINE).read_until(b'\n', &mut buf).await?;
        if buf.pop() != Some(b'\n') {
            return Err("MPD closed the connection".into());
        }
        Ok(String::from_utf8_lossy(&buf).into_owned())
    }

    async fn answer(&mut self) -> Result<Pairs, Failure> {
        let mut out = Vec::new();
        loop {
            let line = self.line().await?;
            if line == "OK" {
                return Ok(out);
            }
            if let Some(e) = line.strip_prefix("ACK ") {
                // `[3@0] {password} incorrect password`
                let said = e.split_once("} ").map_or(e, |(_, m)| m);
                return Err(format!("MPD answered: {said}").into());
            }
            if let Some((k, v)) = line.split_once(": ") {
                out.push((k.to_string(), v.to_string()));
            }
            if out.len() > MAX_LINES {
                return Err("MPD's answer is too long".into());
            }
        }
    }

    async fn command(&mut self, cmd: &str) -> Result<Pairs, Failure> {
        tokio::time::timeout(TIMEOUT, async {
            self.io.get_mut().write_all(format!("{cmd}\n").as_bytes()).await?;
            self.answer().await
        })
        .await
        .map_err(|_| Failure::from("MPD didn't answer in time"))?
    }

    /// Wait for a change, for at most [`IDLE_MAX`].
    async fn idle(&mut self) -> Result<(), Failure> {
        self.io.get_mut().write_all(b"idle player mixer output options\n").await?;
        // `line` isn't cancel-safe, but the first byte tells whether it began.
        match tokio::time::timeout(IDLE_MAX, self.io.fill_buf()).await {
            Ok(_) => {}
            Err(_) => self.io.get_mut().write_all(b"noidle\n").await?,
        }
        tokio::time::timeout(TIMEOUT, self.answer()).await??;
        Ok(())
    }

    async fn read(&mut self, base: &str, zone: &str) -> Result<Option<ZoneReading>, Failure> {
        let status = self.command("status").await?;
        let song = self.command("currentsong").await?;
        let outputs = self.command("outputs").await?;
        Ok(reading(base, zone, &status, &song, &outputs))
    }
}

/// An argument in MPD's quoting. A line break would end the command and start
/// another, so there is none.
fn quoted(s: &str) -> String {
    let s: String = s.chars().filter(|c| !c.is_control()).collect();
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// The partitions MPD has, checking the address and the password on the way.
pub async fn partitions(cfg: &Config) -> Result<Vec<String>, String> {
    let mut c = Conn::open(cfg).await.map_err(|e| e.to_string())?;
    c.command("status").await.map_err(|e| e.to_string())?;
    // Older than 0.22 there are none, and that is an error to it.
    let list = c.command("listpartitions").await.unwrap_or_default();
    Ok(list.into_iter().filter(|(k, _)| k == "partition").map(|(_, v)| v).collect())
}

/// The background task: one connection per partition, for ever.
pub async fn watch(cfg: Config, board: Arc<Board>) {
    let zones: Vec<String> =
        if cfg.partitions.is_empty() { vec!["default".into()] } else { cfg.partitions.clone() };
    let latest: Arc<Mutex<HashMap<String, ZoneReading>>> = Default::default();
    let runs = zones.into_iter().map(|zone| {
        let (cfg, board, latest) = (cfg.clone(), board.clone(), latest.clone());
        async move {
            let mut wait = 1;
            loop {
                let e = follow(&cfg, &zone, &board, &latest, &mut wait).await;
                board.set_events(false);
                board.fail(e);
                tokio::time::sleep(Duration::from_secs(wait)).await;
                wait = (wait * 2).min(60);
            }
        }
    });
    futures_util::future::join_all(runs).await;
}

/// Follow one partition until the connection fails; returns why it did.
async fn follow(
    cfg: &Config,
    zone: &str,
    board: &Board,
    latest: &Mutex<HashMap<String, ZoneReading>>,
    wait: &mut u64,
) -> Failure {
    let run = async {
        let mut c = Conn::open(cfg).await?;
        if zone != "default" {
            c.command(&format!("partition {}", quoted(zone))).await?;
        }
        let base = host_port(&cfg.address, DEFAULT_PORT).0;
        loop {
            let now = c.read(&base, zone).await?;
            *wait = 1;
            let all = {
                let mut l = latest.lock().unwrap_or_else(|p| p.into_inner());
                match now {
                    Some(r) => l.insert(zone.to_string(), r),
                    None => l.remove(zone),
                };
                l.values().cloned().collect()
            };
            board.set_events(true);
            board.report(all);
            c.idle().await?;
        }
    };
    let ended: Result<std::convert::Infallible, Failure> = run.await;
    match ended {
        Err(e) => e,
    }
}

fn get<'a>(p: &'a Pairs, key: &str) -> Option<&'a str> {
    p.iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| v.trim())
        .filter(|v| !v.is_empty())
}

fn all(p: &Pairs, key: &str) -> Option<Vec<String>> {
    let v: Vec<String> = p
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .collect();
    (!v.is_empty()).then_some(v)
}

/// `44100:16:2`, `44100:f:2`, `dsd64:2`: rate, sample size and channels.
/// Any field may be `*`.
fn audio_spec(s: &str) -> Option<(Option<i32>, Option<i16>, Option<i16>)> {
    let mut f = s.split(':');
    let first = f.next()?.trim().to_lowercase();
    if let Some(n) = first.strip_prefix("dsd") {
        let rate = n.parse::<i32>().ok()?.checked_mul(44_100)?;
        return Some((Some(rate), Some(1), f.next().and_then(|c| c.parse().ok())));
    }
    let bits = f.next()?.trim().to_lowercase();
    let channels = f.next().and_then(|c| c.trim().parse().ok());
    if bits == "dsd" {
        // Its byte rate: eight one-bit samples each.
        return Some((first.parse::<i32>().ok()?.checked_mul(8), Some(1), channels));
    }
    let bits = if bits == "f" { Some(32) } else { bits.parse().ok() };
    Some((first.parse().ok(), bits, channels))
}

/// The codec a file or stream address gives away. `.m4a` holds AAC or ALAC,
/// and only AAC decodes to floating point.
fn codec_of(file: &str, float: bool) -> (Option<&'static str>, Option<String>) {
    let path = file.split(['?', '#']).next().unwrap_or(file);
    let name = path.rsplit('/').next().unwrap_or(path);
    let ext = match name.rsplit_once('.') {
        Some((_, e)) if e.len() <= 5 => e.to_lowercase(),
        // Stations often end in `-mp3` instead.
        _ if file.contains("://") => {
            name.rsplit(['-', '_']).next().unwrap_or_default().to_lowercase()
        }
        _ => return (None, None),
    };
    let codec = match ext.as_str() {
        "m4a" | "mp4" if !float => Some("alac"),
        e => codec_name(e),
    };
    (codec, codec.map(|_| ext))
}

/// What MPD says it is playing, from its three answers.
fn reading(
    base: &str,
    zone: &str,
    status: &Pairs,
    song: &Pairs,
    outputs: &Pairs,
) -> Option<ZoneReading> {
    let playing = match get(status, "state")? {
        "play" => true,
        "pause" => false,
        _ => return None,
    };
    let file = get(song, "file")?;
    let secs = |v: &str| v.parse::<f64>().ok().filter(|v| v.is_finite() && *v > 0.0);
    let duration = get(status, "duration")
        .or_else(|| get(song, "duration"))
        .and_then(secs)
        .map(|d| d.round() as u64)
        .filter(|d| *d > 0);
    let remote = file.contains("://");
    let stream = remote && duration.is_none();

    let station = get(song, "Name");
    let sent = get(song, "Title");
    // Without an artist, whoever else the tags name for it.
    let artists =
        all(song, "Artist").or_else(|| all(song, "Performer")).or_else(|| all(song, "AlbumArtist"));
    let named = match (&artists, sent) {
        (Some(a), Some(t)) => Some((a[0].clone(), t.to_string())),
        (None, Some(t)) if remote => match icy::classify(t, &[station.unwrap_or_default()]) {
            icy::Line::Track { artist, title } => Some((artist, title)),
            _ if !stream => Some(("Unknown".into(), t.to_string())),
            _ => None,
        },
        // An untagged file: shown by its name, never filed under nobody.
        (_, t) if !stream => {
            let name = file.rsplit('/').next().unwrap_or(file);
            let name = name.rsplit_once('.').map_or(name, |(n, _)| n);
            let artist = artists.as_ref().map_or("Unknown", |a| a[0].as_str());
            Some((artist.to_string(), t.unwrap_or(name).to_string()))
        }
        _ => None,
    };
    let play = named.map(|(artist, title)| {
        let mut p = Play::new(title, artist, 0, String::new(), "mpd".into());
        p.album = get(song, "Album").map(Into::into);
        p.album_artist = get(song, "AlbumArtist").map(Into::into);
        p.artists = artists.clone().filter(|a| a.len() > 1);
        p.duration = duration;
        p.track_number = get(song, "Track")
            .and_then(|t| t.split('/').next())
            .and_then(|t| t.trim().parse().ok());
        // MPD's TRACKID is the recording; the track on the release is apart.
        p.mbid_recording = get(song, "MUSICBRAINZ_TRACKID").map(Into::into);
        p.mbid_release = get(song, "MUSICBRAINZ_ALBUMID").map(Into::into);
        p.mbid_release_track = get(song, "MUSICBRAINZ_RELEASETRACKID").map(Into::into);
        p.mbid_release_group = get(song, "MUSICBRAINZ_RELEASEGROUPID").map(Into::into);
        p.mbid_work = get(song, "MUSICBRAINZ_WORKID").map(Into::into);
        p.mbid_artist = all(song, "MUSICBRAINZ_ARTISTID");
        p.mbid_album_artist = all(song, "MUSICBRAINZ_ALBUMARTISTID");
        p
    });

    // `Format` is the file's own, `audio` what the decoder makes of it.
    let spec = get(song, "Format").or_else(|| get(status, "audio"));
    let float = get(status, "audio").is_some_and(|a| a.contains(":f:"));
    let (rate, bits, channels) = spec.and_then(audio_spec).unwrap_or_default();
    let (codec, container) = codec_of(file, float);
    let codec = codec.or_else(|| {
        // Nothing in the name, but a DSD stream says what it is.
        get(status, "audio").filter(|a| a.starts_with("dsd")).map(|_| "dsd")
    });
    let quality = finish_quality(AudioQuality {
        codec: codec.map(Into::into),
        container,
        bitrate: get(status, "bitrate").and_then(|b| b.parse().ok()).filter(|b| *b > 0),
        sample_rate: rate,
        bit_depth: bits,
        channels,
        ..Default::default()
    });

    Some(ZoneReading {
        zone: zone.to_string(),
        // The queue id tells one copy of a song from the next one; the file
        // alone does not.
        item: format!("{}#{}", file, get(status, "songid").unwrap_or_default()),
        play,
        quality,
        position_ms: get(status, "elapsed")
            .and_then(|v| v.parse::<f64>().ok())
            .filter(|v| v.is_finite() && *v >= 0.0)
            .map(|v| (v * 1000.0) as u64),
        playhead_hidden: false,
        playing,
        stream,
        service: if remote { service_name(file) } else { None },
        device: device(base, zone, outputs),
    })
}

/// The output that is switched on. With several, the first: they carry the
/// same signal, and a listen has one chain.
fn device(base: &str, zone: &str, outputs: &Pairs) -> ZoneDevice {
    let mut on = None;
    let mut name = None;
    let mut plugin = None;
    for (k, v) in outputs {
        match k.as_str() {
            "outputid" => (name, plugin) = (None, None),
            "outputname" => name = Some(v.clone()),
            "plugin" => plugin = Some(v.clone()),
            "outputenabled" if v == "1" && on.is_none() => {
                on = Some((name.clone(), plugin.clone()))
            }
            _ => {}
        }
    }
    let (name, plugin) = on.unwrap_or_default();
    let part = if zone == "default" { String::new() } else { format!("-{zone}") };
    ZoneDevice {
        machine_id: format!("mpd-{base}{part}-{}", name.as_deref().unwrap_or("output")),
        name: name.or_else(|| Some("MPD".into())),
        platform: plugin,
        product: Some("MPD".into()),
    }
}

/// The parsers on raw bytes, for the fuzzer.
#[cfg(fuzzing)]
pub fn fuzz(text: &str) {
    let pairs: Pairs = text
        .lines()
        .filter_map(|l| l.split_once(": "))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    let _ = reading("h", "default", &pairs, &pairs, &pairs);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One of MPD's answers out of a captured session.
    fn answers(text: &str) -> Vec<Pairs> {
        text.split("\nOK\n")
            .map(|a| {
                a.lines()
                    .filter_map(|l| l.split_once(": "))
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect()
            })
            .collect()
    }

    #[test]
    fn a_real_flac_from_mpd() {
        let a = answers(include_str!("../fixtures/mpd/flac.txt"));
        let r = reading("box", "default", &a[0], &a[1], &a[2]).unwrap();
        let p = r.play.as_ref().unwrap();
        assert_eq!((p.title.as_str(), p.artist.as_str()), ("FLAC 16/44.1", "The Test Signals"));
        assert_eq!(p.album.as_deref(), Some("Codec Matrix"));
        assert_eq!((p.duration, p.track_number), (Some(45), Some(1)));
        assert_eq!((r.position_ms, r.playing, r.stream), (Some(4014), true, false));
        let q = r.quality.unwrap();
        assert_eq!(q.codec.as_deref(), Some("flac"));
        assert_eq!((q.sample_rate, q.bit_depth, q.channels), (Some(44_100), Some(16), Some(2)));
        assert_eq!((q.is_lossless, q.bitrate), (Some(true), Some(240)));
        assert_eq!(r.device.name.as_deref(), Some("Lab DAC"), "the output that is on");
    }

    #[test]
    fn a_real_station_names_its_song_in_the_title() {
        let a = answers(include_str!("../fixtures/mpd/radio.txt"));
        let r = reading("box", "default", &a[0], &a[1], &Vec::new()).unwrap();
        assert!(r.stream);
        let p = r.play.unwrap();
        assert_eq!(p.artist, "Thomas Lemmer & Andreas Bach");
        assert_eq!(p.title, "Deep Ocean");
        assert_eq!(p.duration, None);
        let q = r.quality.unwrap();
        assert_eq!((q.codec.as_deref(), q.bit_depth), (Some("mp3"), None));
        assert_eq!(q.is_lossless, Some(false));
    }

    #[test]
    fn every_way_mpd_writes_a_format() {
        assert_eq!(audio_spec("192000:24:2"), Some((Some(192_000), Some(24), Some(2))));
        assert_eq!(audio_spec("44100:f:2"), Some((Some(44_100), Some(32), Some(2))));
        assert_eq!(audio_spec("dsd64:2"), Some((Some(2_822_400), Some(1), Some(2))));
        assert_eq!(audio_spec("dsd512:2"), Some((Some(22_579_200), Some(1), Some(2))));
        // Before 0.20 it was the byte rate.
        assert_eq!(audio_spec("352800:dsd:2"), Some((Some(2_822_400), Some(1), Some(2))));
        assert_eq!(audio_spec("*:*:2"), Some((None, None, Some(2))));
        assert_eq!(audio_spec("nonsense"), None);
        assert_eq!(audio_spec("dsd999999999:2"), None);
    }

    #[test]
    fn m4a_is_alac_unless_it_decodes_to_floats() {
        assert_eq!(codec_of("a/b.m4a", true).0, Some("aac"));
        assert_eq!(codec_of("a/b.m4a", false).0, Some("alac"));
        assert_eq!(codec_of("https://ice/groovesalad-128-mp3", false).0, Some("mp3"));
        assert_eq!(codec_of("a/No Extension", false).0, None);
        assert_eq!(codec_of("a/b.dsf", false), (Some("dsd"), Some("dsf".into())));
    }

    #[test]
    fn dsd_is_dsd_and_an_untagged_file_has_no_artist() {
        let status = answers(
            "state: play\nsongid: 4\nelapsed: 7.0\nbitrate: 5644\nduration: 358.4\naudio: dsd64:2",
        );
        let song = answers("file: x/04 Song.dsf\nduration: 358.4");
        let r = reading("box", "attic", &status[0], &song[0], &Vec::new()).unwrap();
        let q = r.quality.unwrap();
        assert_eq!((q.format_type.as_deref(), q.dsd_multiplier), (Some("dsd"), Some(64)));
        let p = r.play.unwrap();
        assert_eq!((p.title.as_str(), p.artist.as_str()), ("04 Song", "Unknown"));
        assert_eq!(r.device.machine_id, "mpd-box-attic-output");
        assert!(
            reading("b", "default", &answers("state: stop")[0], &song[0], &Vec::new()).is_none()
        );
    }

    #[test]
    fn an_argument_cannot_become_a_second_command() {
        assert_eq!(quoted("a\"b\\c\nkill"), "\"a\\\"b\\\\ckill\"");
    }

    /// The whole source against a server that speaks the protocol: it logs in,
    /// waits in `idle`, and reads again when something changes.
    #[tokio::test]
    async fn it_waits_in_idle_and_reads_on_a_change() {
        use crate::sources::zones::StreamerSource;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = l.local_addr().unwrap().to_string();
        let change = Arc::new(tokio::sync::Notify::new());
        let seen: Arc<Mutex<Vec<String>>> = Default::default();
        let (log, ding) = (seen.clone(), change.clone());
        tokio::spawn(async move {
            let (s, _) = l.accept().await.unwrap();
            let (r, mut w) = s.into_split();
            let mut lines = tokio::io::BufReader::new(r).lines();
            w.write_all(b"OK MPD 0.24.0\n").await.unwrap();
            let mut title = "One";
            while let Ok(Some(cmd)) = lines.next_line().await {
                log.lock().unwrap().push(cmd.clone());
                let said = match cmd.split(' ').next().unwrap() {
                    "status" => format!(
                        "state: play\nsongid: {}\nelapsed: 1.0\nduration: 45\n",
                        title.len()
                    ),
                    "currentsong" => format!("file: {title}.flac\nArtist: A\nTitle: {title}\n"),
                    "idle" => {
                        ding.notified().await;
                        title = "Other";
                        "changed: player\n".into()
                    }
                    _ => String::new(),
                };
                w.write_all(format!("{said}OK\n").as_bytes()).await.unwrap();
            }
        });
        let bell = Arc::new(tokio::sync::Notify::new());
        let board = Board::new(-1, bell.clone());
        let cfg = Config {
            address,
            password: Some("pw".into()),
            partitions: vec![],
            egress: Egress::Open,
        };
        let mut s = StreamerSource::start("mpd", board.clone(), watch(cfg, board));
        let wait = Duration::from_secs(5);
        tokio::time::timeout(wait, bell.notified()).await.unwrap();
        assert_eq!(s.poll().now_playing[0].play.title, "One");
        change.notify_one();
        tokio::time::timeout(wait, bell.notified()).await.unwrap();
        assert_eq!(s.poll().now_playing[0].play.title, "Other");
        let seen = seen.lock().unwrap();
        assert_eq!(seen[0], "password \"pw\"");
        assert!(seen.iter().filter(|c| c.starts_with("status")).count() == 2, "{seen:?}");
    }
}
