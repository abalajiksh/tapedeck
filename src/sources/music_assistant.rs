//! Music Assistant.
//!
//! One WebSocket: log in with a long-lived token, read every player and queue
//! once, then read them again whenever the server says one of them changed.
//! Events carry deltas of several shapes, so they are only used as a bell.
//!
//! A queue belongs to one player or to the leader of a group. The owner picks
//! players; the queue read for each is the one it is playing from, so grouped
//! rooms count once.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use crate::models::{AudioQuality, Play};
use crate::radio::icy;
use crate::sources::egress::Egress;
use crate::sources::zones::{
    codec_name, finish_quality, service_name, Board, PlayerChoice, ZoneDevice, ZoneReading,
};

const TIMEOUT: Duration = Duration::from_secs(10);
/// With nothing announced, look anyway this often: it is also how a dead
/// connection is found.
const RECHECK: Duration = Duration::from_secs(30);
/// Changes come in bursts; one read covers the burst.
const BURST: Duration = Duration::from_millis(250);
/// A queue can carry a few hundred kilobytes of artwork and provider data.
const MAX_MESSAGE: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct Config {
    pub url: String,
    pub token: String,
    pub players: Vec<String>,
    pub egress: Egress,
}

type Failure = Box<dyn std::error::Error + Send + Sync>;

struct Conn {
    ws: WebSocketStream<MaybeTlsStream<TcpStream>>,
    next: u64,
    /// An event arrived while an answer was being waited for.
    rung: bool,
}

/// Does this event change what is playing where?
fn matters(event: &str) -> bool {
    matches!(
        event,
        "player_updated" | "player_added" | "player_removed" | "queue_updated" | "queue_added"
    )
}

impl Conn {
    async fn open(cfg: &Config) -> Result<Self, Failure> {
        let mut url = reqwest::Url::parse(&cfg.url)?;
        let scheme = if url.scheme() == "https" { "wss" } else { "ws" };
        let host = url.host_str().ok_or("That doesn't look like a server URL")?.to_string();
        let port = url.port_or_known_default().unwrap_or(8095);
        // `set_scheme` won't cross from http to ws.
        let path = url.path().trim_end_matches('/').to_string();
        url.set_path(&format!("{path}/ws"));
        let target = format!("{scheme}{}", url.as_str().trim_start_matches(url.scheme()));

        let bare = host.trim_start_matches('[').trim_end_matches(']').to_string();
        let tcp = cfg.egress.connect(&bare, port, TIMEOUT).await?;
        let _ = tcp.set_nodelay(true);
        let mut limits = WebSocketConfig::default();
        limits.max_message_size = Some(MAX_MESSAGE);
        limits.max_frame_size = Some(MAX_MESSAGE);
        let (ws, _) = tokio::time::timeout(
            TIMEOUT,
            tokio_tungstenite::client_async_tls_with_config(target, tcp, Some(limits), None),
        )
        .await??;
        let mut c = Conn { ws, next: 0, rung: false };
        let hello = tokio::time::timeout(TIMEOUT, c.message()).await??;
        if hello.get("server_version").is_none() {
            return Err("That address doesn't answer like a Music Assistant server".into());
        }
        c.ask("auth", json!({ "token": cfg.token }))
            .await
            .map_err(|_| "Music Assistant refused the token")?;
        Ok(c)
    }

    async fn message(&mut self) -> Result<Value, Failure> {
        loop {
            match self.ws.next().await {
                Some(Ok(Message::Text(t))) => return Ok(serde_json::from_str(t.as_str())?),
                Some(Ok(Message::Close(_))) | None => {
                    return Err("Music Assistant closed the connection".into())
                }
                Some(Ok(_)) => {}
                Some(Err(e)) => return Err(e.into()),
            }
        }
    }

    async fn ask(&mut self, command: &str, args: Value) -> Result<Value, Failure> {
        self.next += 1;
        let id = self.next.to_string();
        let msg = json!({ "message_id": id, "command": command, "args": args });
        self.ws.send(Message::text(msg.to_string())).await?;
        tokio::time::timeout(TIMEOUT, async {
            let mut parts = Vec::new();
            loop {
                let mut m = self.message().await?;
                if let Some(e) = m.get("event").and_then(Value::as_str) {
                    self.rung |= matters(e);
                    continue;
                }
                if m.get("message_id").and_then(Value::as_str) != Some(&id) {
                    continue;
                }
                if m.get("error_code").is_some_and(|e| !e.is_null()) {
                    let why = m.get("details").and_then(Value::as_str).unwrap_or("an error");
                    return Err(format!("Music Assistant answered: {why}").into());
                }
                let result = m.get_mut("result").map(Value::take).unwrap_or_default();
                // A long list may come in several messages.
                if m.get("partial").and_then(Value::as_bool) == Some(true) {
                    parts.extend(result.as_array().cloned().unwrap_or_default());
                    continue;
                }
                if parts.is_empty() {
                    return Ok(result);
                }
                parts.extend(result.as_array().cloned().unwrap_or_default());
                return Ok(Value::Array(parts));
            }
        })
        .await
        .map_err(|_| Failure::from("Music Assistant didn't answer in time"))?
    }

    /// Wait for something to change, or for [`RECHECK`].
    async fn wait(&mut self) -> Result<(), Failure> {
        let until = tokio::time::Instant::now() + RECHECK;
        while !self.rung {
            match tokio::time::timeout_at(until, self.message()).await {
                Err(_) => return Ok(()),
                Ok(m) => self.rung |= m?.get("event").and_then(Value::as_str).is_some_and(matters),
            }
        }
        tokio::time::sleep(BURST).await;
        self.rung = false;
        Ok(())
    }
}

pub async fn players(cfg: &Config) -> Result<Vec<PlayerChoice>, String> {
    let run = async {
        let mut c = Conn::open(cfg).await?;
        c.ask("players/all", json!({})).await
    };
    let got: Result<Value, Failure> = run.await;
    Ok(choices(&got.map_err(|e| e.to_string())?))
}

fn choices(got: &Value) -> Vec<PlayerChoice> {
    got.as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| {
            let id = text(p, "player_id")?;
            Some(PlayerChoice {
                name: text(p, "display_name")
                    .or_else(|| text(p, "name"))
                    .unwrap_or_else(|| id.clone()),
                model: text(&p["device_info"], "model"),
                id,
            })
        })
        .collect()
}

pub async fn watch(cfg: Config, board: Arc<Board>) {
    let mut wait = 1;
    loop {
        let run = async {
            let mut c = Conn::open(&cfg).await?;
            loop {
                let players = c.ask("players/all", json!({})).await?;
                let queues = c.ask("player_queues/all", json!({})).await?;
                wait = 1;
                let now = crate::engine::live::now_ms() as f64 / 1000.0;
                board.set_events(true);
                board.report(readings(&cfg.players, &players, &queues, now));
                c.wait().await?;
            }
        };
        let ended: Result<std::convert::Infallible, Failure> = run.await;
        let Err(e) = ended;
        board.set_events(false);
        board.fail(e);
        tokio::time::sleep(Duration::from_secs(wait)).await;
        wait = (wait * 2).min(60);
    }
}

fn text(v: &Value, key: &str) -> Option<String> {
    v.get(key)?.as_str().map(str::trim).filter(|s| !s.is_empty()).map(Into::into)
}

fn int<T: TryFrom<i64>>(v: &Value, key: &str) -> Option<T> {
    v.get(key)?.as_i64().filter(|n| *n > 0).and_then(|n| T::try_from(n).ok())
}

/// Every id of one kind on a media item: `[["musicbrainz_artistid", "…"], …]`.
fn external(v: &Value, kind: &str) -> Option<String> {
    v.get("external_ids")?.as_array()?.iter().find_map(|pair| {
        (pair.get(0)?.as_str()? == kind).then(|| pair.get(1)?.as_str().map(Into::into)).flatten()
    })
}

fn readings(chosen: &[String], players: &Value, queues: &Value, now: f64) -> Vec<ZoneReading> {
    let mut out: BTreeMap<String, ZoneReading> = BTreeMap::new();
    let all = players.as_array().map(Vec::as_slice).unwrap_or_default();
    for p in all {
        let Some(id) = text(p, "player_id") else { continue };
        if !chosen.iter().any(|c| c.eq_ignore_ascii_case(&id)) {
            continue;
        }
        let queue =
            text(p, "active_group").or_else(|| text(p, "synced_to")).unwrap_or_else(|| id.clone());
        let found = queues
            .as_array()
            .into_iter()
            .flatten()
            .find(|q| text(q, "queue_id").as_deref() == Some(queue.as_str()));
        if let Some(r) = found.and_then(|q| reading(p, &id, q, now)) {
            out.entry(queue).or_insert(r);
        }
    }
    out.into_values().collect()
}

fn reading(player: &Value, id: &str, queue: &Value, now: f64) -> Option<ZoneReading> {
    let playing = match text(queue, "state")?.as_str() {
        "playing" => true,
        "paused" => false,
        _ => return None,
    };
    let item = queue.get("current_item").filter(|i| i.is_object())?;
    let details = item.get("streamdetails").unwrap_or(&Value::Null);
    let media = item.get("media_item").unwrap_or(&Value::Null);
    let kind = text(details, "media_type").or_else(|| text(media, "media_type"));
    // A podcast or an audiobook is not a song.
    if matches!(kind.as_deref(), Some("podcast_episode" | "audiobook" | "podcast")) {
        return None;
    }
    let duration = item
        .get("duration")
        .and_then(Value::as_f64)
        .filter(|d| d.is_finite() && *d >= 1.0)
        .map(|d| d.round() as u64);
    let stream = kind.as_deref() == Some("radio") || duration.is_none();

    let play = if stream { on_air(item, details) } else { track(item, media, duration) };

    let provider = text(details, "provider").unwrap_or_default();
    Some(ZoneReading {
        zone: text(queue, "queue_id")?,
        item: text(item, "queue_item_id").unwrap_or_default(),
        play,
        quality: quality(details, id),
        position_ms: position(queue, playing, now),
        playhead_hidden: false,
        playing,
        stream,
        service: service_name(&provider),
        device: ZoneDevice {
            machine_id: id.to_string(),
            name: text(player, "display_name").or_else(|| text(player, "name")),
            platform: text(&player["device_info"], "model"),
            product: Some("Music Assistant".into()),
        },
    })
}

/// The playhead is written when it was measured; add what has passed since.
fn position(queue: &Value, playing: bool, now: f64) -> Option<u64> {
    let at = queue.get("elapsed_time")?.as_f64().filter(|t| t.is_finite() && *t >= 0.0)?;
    let since = queue
        .get("elapsed_time_last_updated")
        .and_then(Value::as_f64)
        .filter(|_| playing)
        .map_or(0.0, |t| (now - t).clamp(0.0, 3600.0));
    Some(((at + since) * 1000.0) as u64)
}

fn on_air(item: &Value, details: &Value) -> Option<Play> {
    let meta = details.get("stream_metadata").unwrap_or(&Value::Null);
    let station = text(item, "name").unwrap_or_default();
    let (artist, title, album) = match (text(meta, "artist"), text(meta, "title")) {
        (Some(a), Some(t)) => (a, t, text(meta, "album")),
        (_, t) => {
            let line = text(details, "stream_title").or(t)?;
            match icy::classify(&line, &[&station]) {
                icy::Line::Track { artist, title } => (artist, title, None),
                _ => return None,
            }
        }
    };
    let mut p = Play::new(title, artist, 0, String::new(), "music_assistant".into());
    p.album = album;
    Some(p)
}

fn track(item: &Value, media: &Value, duration: Option<u64>) -> Option<Play> {
    let title = text(media, "name").or_else(|| text(item, "name"))?;
    let names = |v: &Value| -> Vec<String> {
        v.get("artists")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|a| text(a, "name"))
            .collect()
    };
    let ids = |v: &Value| -> Option<Vec<String>> {
        let list = v.get("artists")?.as_array()?;
        let got: Vec<String> =
            list.iter().filter_map(|a| external(a, "musicbrainz_artistid")).collect();
        // Half a credit would credit half the artists.
        (!got.is_empty() && got.len() == list.len()).then_some(got)
    };
    let artists = names(media);
    let artist = artists.first().cloned().unwrap_or_else(|| "Unknown".into());
    let album = media.get("album").unwrap_or(&Value::Null);
    let version = text(media, "version").map(|v| format!("{title} ({v})"));
    let mut p =
        Play::new(version.unwrap_or(title), artist, 0, String::new(), "music_assistant".into());
    p.album = text(album, "name");
    p.album_artist = names(album).into_iter().next();
    p.artists = (artists.len() > 1).then_some(artists);
    p.duration = duration;
    p.track_number = int(media, "track_number");
    p.mbid_recording = external(media, "musicbrainz_recordingid");
    p.mbid_release_track = external(media, "musicbrainz_trackid");
    p.mbid_artist = ids(media);
    p.mbid_release = external(album, "musicbrainz_albumid");
    p.mbid_release_group = external(album, "musicbrainz_releasegroupid");
    p.mbid_album_artist = ids(album);
    p.isrc = external(media, "isrc");
    Some(p)
}

/// What was read from the provider, and what was sent to this player when
/// that is something else.
fn quality(details: &Value, player: &str) -> Option<AudioQuality> {
    // `codec_type` is `?` until the server has looked inside the container.
    let codec = |f: &Value| {
        text(f, "codec_type")
            .as_deref()
            .and_then(codec_name)
            .or_else(|| codec_name(&text(f, "content_type")?))
    };
    let from = details.get("audio_format")?;
    let source = codec(from);
    let mut q = AudioQuality {
        codec: source.map(Into::into),
        container: text(from, "content_type").filter(|c| c != "?"),
        bitrate: int(from, "bit_rate"),
        sample_rate: int(from, "sample_rate"),
        bit_depth: int(from, "bit_depth"),
        channels: int(from, "channels"),
        ..Default::default()
    };
    let sent = details["audio_processing"]["outputs"].as_array().and_then(|o| {
        o.iter().find(|o| {
            o["player_ids"].as_array().is_some_and(|p| p.iter().any(|p| p.as_str() == Some(player)))
        })
    });
    if let Some(to) = sent.and_then(|o| o.get("output_format")) {
        let (rate, bits) = (int::<i32>(to, "sample_rate"), int::<i32>(to, "bit_depth"));
        let out = codec(to);
        if out != source || rate != q.sample_rate {
            q.delivery_codec = out.map(Into::into);
            q.delivery_sample_rate = rate;
            q.delivery_bit_depth = bits;
            q.delivery_bitrate = int(to, "bit_rate");
            q.is_transcoded = Some(out != source);
        }
    }
    finish_quality(q)
}

#[cfg(fuzzing)]
pub fn fuzz(v: &Value) {
    let _ = choices(v);
    let _ = readings(&["p".into()], &json!([{ "player_id": "p" }]), v, 1e9);
    let _ = reading(v, "p", v, 1e9);
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAYER: &str = "pl1beb670f8c73";

    fn json(text: &str) -> Value {
        serde_json::from_str(text).unwrap()
    }

    fn real(queues: &str) -> Vec<ZoneReading> {
        let players = json(include_str!("../fixtures/music_assistant/players.json"));
        readings(&[PLAYER.to_uppercase()], &players, &json(queues), 1_797_915_125.0)
    }

    #[test]
    fn a_real_queue_playing_a_flac() {
        let got = real(include_str!("../fixtures/music_assistant/queues.json"));
        assert_eq!(got.len(), 1);
        let r = &got[0];
        let p = r.play.as_ref().unwrap();
        assert_eq!((p.title.as_str(), p.artist.as_str()), ("FLAC 16/44.1", "The Test Signals"));
        assert_eq!((p.album.as_deref(), p.duration), (Some("Codec Matrix"), Some(45)));
        assert_eq!(p.album_artist.as_deref(), Some("The Test Signals"));
        assert_eq!((r.stream, r.service), (false, None));
        let q = r.quality.as_ref().unwrap();
        assert_eq!((q.codec.as_deref(), q.bit_depth), (Some("flac"), Some(16)));
        assert_eq!(q.delivery_codec, None, "sent as it was read");
        assert_eq!(r.device.name.as_deref(), Some("Lab Speaker"));
    }

    #[test]
    fn a_real_station() {
        let got = real(include_str!("../fixtures/music_assistant/queues-radio.json"));
        let r = &got[0];
        assert!(r.stream);
        let p = r.play.as_ref().unwrap();
        assert_eq!((p.artist.as_str(), p.title.as_str()), ("Liftoff", "Feathered Up"));
        let q = r.quality.as_ref().unwrap();
        assert_eq!((q.codec.as_deref(), q.bit_depth, q.bitrate), (Some("mp3"), None, Some(128)));
    }

    #[test]
    fn only_chosen_players_and_a_group_counts_once() {
        let players = json!([
            {"player_id": "a", "display_name": "Kitchen"},
            {"player_id": "b", "display_name": "Hall", "synced_to": "a"},
            {"player_id": "c", "display_name": "Neighbour"},
        ]);
        let q = |id: &str| {
            json!({"queue_id": id, "state": "playing", "elapsed_time": 10.0,
            "elapsed_time_last_updated": 100.0,
            "current_item": {"queue_item_id": "i", "duration": 200, "media_item": {"name": "T",
                "version": "Live", "artists": [{"name": "A", "external_ids": [["musicbrainz_artistid", "m"]]}, {"name": "B", "external_ids": []}],
                "external_ids": [["musicbrainz_recordingid", "r"], ["isrc", "X"]]}}})
        };
        let queues = json!([q("a"), q("b"), q("c")]);
        let got = readings(&["b".into(), "a".into()], &players, &queues, 103.0);
        assert_eq!(got.len(), 1);
        assert_eq!((got[0].zone.as_str(), got[0].position_ms), ("a", Some(13_000)));
        let p = got[0].play.as_ref().unwrap();
        assert_eq!((p.title.as_str(), p.mbid_recording.as_deref()), ("T (Live)", Some("r")));
        assert_eq!(p.mbid_artist, None, "one id for two artists names neither credit");
        assert_eq!(p.artists.as_ref().unwrap().len(), 2);
        assert!(readings(&[], &players, &queues, 0.0).is_empty(), "nothing chosen, nothing read");
    }

    /// The whole source against a server that speaks the protocol.
    #[tokio::test]
    async fn it_logs_in_and_reads_again_when_an_event_rings() {
        use crate::sources::zones::StreamerSource;
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        let ding = Arc::new(tokio::sync::Notify::new());
        let bell2 = ding.clone();
        tokio::spawn(async move {
            let (s, _) = l.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(s).await.unwrap();
            ws.send(Message::text(json!({"server_version": "2.11.1"}).to_string())).await.unwrap();
            let mut title = "One";
            loop {
                tokio::select! {
                    m = ws.next() => {
                        let Some(Ok(Message::Text(t))) = m else { return };
                        let m = json(t.as_str());
                        let result = match m["command"].as_str().unwrap() {
                            "auth" => { assert_eq!(m["args"]["token"], "tok"); json!({"authenticated": true}) }
                            "players/all" => json!([{"player_id": "p"}]),
                            _ => json!([{"queue_id": "p", "state": "playing", "elapsed_time": 1.0,
                                "current_item": {"queue_item_id": title, "duration": 100,
                                    "media_item": {"name": title, "artists": [{"name": "A"}]}}}]),
                        };
                        // An event in between must not be taken for the answer.
                        ws.send(Message::text(json!({"event": "queue_time_updated"}).to_string())).await.unwrap();
                        ws.send(Message::text(json!({"message_id": m["message_id"], "result": result}).to_string())).await.unwrap();
                    }
                    _ = bell2.notified() => {
                        title = "Two";
                        ws.send(Message::text(json!({"event": "queue_updated"}).to_string())).await.unwrap();
                    }
                }
            }
        });
        let bell = Arc::new(tokio::sync::Notify::new());
        let board = Board::new(-2, bell.clone());
        let cfg =
            Config { url, token: "tok".into(), players: vec!["p".into()], egress: Egress::Open };
        let mut s = StreamerSource::start("music_assistant", board.clone(), watch(cfg, board));
        let wait = Duration::from_secs(5);
        tokio::time::timeout(wait, bell.notified()).await.unwrap();
        assert_eq!(s.poll().now_playing[0].play.title, "One");
        ding.notify_one();
        tokio::time::timeout(wait, bell.notified()).await.unwrap();
        assert_eq!(s.poll().now_playing[0].play.title, "Two");
    }
}
