//! Lyrion Music Server, once Logitech Media Server.
//!
//! Its JSON-RPC answers one `status` per player, asked every few seconds while
//! something plays and less often while nothing does. Only the players the
//! owner picked are asked: a household server knows every room, and its API
//! has no idea who is listening in which.
//!
//! Players that are synchronised play one stream. They are read through their
//! master and count once.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

use crate::models::{AudioQuality, Play};
use crate::radio::icy;
use crate::sources::egress::Egress;
use crate::sources::zones::{
    codec_name, finish_quality, service_name, Board, PlayerChoice, ZoneDevice, ZoneReading,
};

const TIMEOUT: Duration = Duration::from_secs(8);
const PLAYING: u64 = 4;
const IDLE: u64 = 10;
const OFFLINE_MAX: u64 = 60;
/// Everything a listen can use, and no more: other letters send pictures and
/// ratings that are never read.
const TAGS: &str = "tags:aAdlIortTuxN";
const MAX_BODY: usize = 2 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct Config {
    pub url: String,
    pub login: Option<(String, String)>,
    /// Player ids (MAC addresses). Only these are read.
    pub players: Vec<String>,
    pub egress: Egress,
}

struct Client {
    http: reqwest::Client,
    cfg: Config,
}

impl Client {
    fn new(cfg: Config) -> Self {
        Client { http: cfg.egress.client(TIMEOUT), cfg }
    }

    async fn ask(&self, player: &str, args: Value) -> Result<Value, String> {
        let url = format!("{}/jsonrpc.js", self.cfg.url.trim_end_matches('/'));
        let mut req = self
            .http
            .post(url)
            .json(&json!({ "id": 1, "method": "slim.request", "params": [player, args] }));
        if let Some((user, pass)) = &self.cfg.login {
            req = req.basic_auth(user, Some(pass));
        }
        let res = req.send().await.map_err(|e| crate::sources::said(&e))?;
        match res.status().as_u16() {
            200 => {}
            401 | 403 => return Err("Lyrion refused the username or password".into()),
            s => return Err(format!("Lyrion answered {s}")),
        }
        let body = crate::sources::body_within(res, MAX_BODY).await?;
        let v: Value = serde_json::from_slice(&body)
            .map_err(|_| "That address doesn't answer like a Lyrion server".to_string())?;
        v.get("result").cloned().ok_or_else(|| "Lyrion sent an empty answer".into())
    }

    /// One reading per group that has a chosen player in it.
    async fn read(&self) -> Result<Vec<ZoneReading>, String> {
        let asks = self.cfg.players.iter().map(|p| self.status(p));
        let mut groups: BTreeMap<String, ZoneReading> = BTreeMap::new();
        for (player, got) in self.cfg.players.iter().zip(futures_util::future::join_all(asks).await)
        {
            let status = got?;
            let leader = text(&status, "sync_master").unwrap_or_else(|| player.clone());
            if let Some(r) = reading(&leader, player, &status) {
                groups.entry(leader).or_insert(r);
            }
        }
        Ok(groups.into_values().collect())
    }

    async fn status(&self, player: &str) -> Result<Value, String> {
        self.ask(player, json!(["status", "-", 1, TAGS])).await
    }
}

/// The server's players, for the picker.
pub async fn players(cfg: &Config) -> Result<Vec<PlayerChoice>, String> {
    let got = Client::new(cfg.clone()).ask("", json!(["players", "0", "200"])).await?;
    Ok(choices(&got))
}

fn choices(got: &Value) -> Vec<PlayerChoice> {
    got.get("players_loop")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|p| {
            let id = text(p, "playerid")?;
            Some(PlayerChoice {
                name: text(p, "name").unwrap_or_else(|| id.clone()),
                model: text(p, "modelname").or_else(|| text(p, "model")),
                id,
            })
        })
        .collect()
}

pub async fn watch(cfg: Config, board: Arc<Board>) {
    let client = Client::new(cfg);
    let mut wait = 1;
    loop {
        match client.read().await {
            Ok(all) => {
                wait = if all.iter().any(|r| r.playing) { PLAYING } else { IDLE };
                board.report(all);
            }
            Err(e) => {
                wait = (wait * 2).clamp(5, OFFLINE_MAX);
                board.fail(e);
            }
        }
        tokio::time::sleep(Duration::from_secs(wait)).await;
    }
}

/// Lyrion writes a number as `45` in one field and `"45"` in the next.
fn text(v: &Value, key: &str) -> Option<String> {
    let s = match v.get(key)? {
        Value::String(s) => s.trim().to_string(),
        Value::Number(n) => n.to_string(),
        _ => return None,
    };
    (!s.is_empty()).then_some(s)
}

fn number(v: &Value, key: &str) -> Option<f64> {
    text(v, key)?.parse::<f64>().ok().filter(|n| n.is_finite())
}

fn positive(v: &Value, key: &str) -> Option<f64> {
    number(v, key).filter(|n| *n > 0.0)
}

fn reading(zone: &str, player: &str, status: &Value) -> Option<ZoneReading> {
    let playing = match text(status, "mode")?.as_str() {
        "play" => true,
        "pause" => false,
        _ => return None,
    };
    if number(status, "power") == Some(0.0) {
        return None;
    }
    let entry = status.get("playlist_loop")?.get(0)?;
    // A streaming plugin's track names itself in `remoteMeta` first.
    let meta = status.get("remoteMeta").unwrap_or(&Value::Null);
    let find = |key: &str| text(entry, key).or_else(|| text(meta, key));

    let duration = positive(status, "duration")
        .or_else(|| positive(entry, "duration"))
        .map(|d| d.round() as u64)
        .filter(|d| *d > 0);
    let url = find("url").unwrap_or_default();
    let remote = number(entry, "remote").or_else(|| number(status, "remote")) == Some(1.0);
    let stream = remote && duration.is_none();

    // `artist` can be the composer; `trackartist` is who performs it.
    let artist = find("trackartist").or_else(|| find("artist"));
    let title = find("title").filter(|t| *t != url);
    let named = match (artist, title) {
        (Some(a), Some(t)) => Some((a, t)),
        (None, t) if stream => {
            let station = find("remote_title").unwrap_or_default();
            let line = text(status, "current_title").or(t).unwrap_or_default();
            match icy::classify(&line, &[&station]) {
                icy::Line::Track { artist, title } => Some((artist, title)),
                _ => None,
            }
        }
        (a, t) if !stream => {
            let file = url.rsplit('/').next().unwrap_or_default().to_string();
            let t = t.or((!file.is_empty()).then_some(file))?;
            Some((a.unwrap_or_else(|| "Unknown".into()), t))
        }
        _ => None,
    };
    let play = named.map(|(artist, title)| {
        let mut p = Play::new(title, artist, 0, String::new(), "lyrion".into());
        p.album = find("album");
        p.album_artist = find("albumartist");
        p.duration = duration;
        p.track_number = number(entry, "tracknum").map(|n| n as i32).filter(|n| *n > 0);
        p.mbid_recording = find("musicbrainz_id");
        p
    });

    let kind = find("type").unwrap_or_default().to_lowercase();
    let kind = kind.split(' ').next().unwrap_or_default();
    let quality = finish_quality(AudioQuality {
        codec: codec_name(kind).map(Into::into),
        container: codec_name(kind).map(|_| kind.to_string()),
        // "231kbps VBR"
        bitrate: find("bitrate")
            .and_then(|b| b.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok())
            .filter(|b| *b > 0),
        sample_rate: positive(entry, "samplerate").map(|n| n as i32),
        bit_depth: positive(entry, "samplesize").map(|n| n as i16),
        ..Default::default()
    });

    Some(ZoneReading {
        zone: zone.to_string(),
        item: format!("{url}#{}", text(status, "playlist_cur_index").unwrap_or_default()),
        play,
        quality,
        position_ms: number(status, "time").filter(|t| *t >= 0.0).map(|t| (t * 1000.0) as u64),
        // Told to play and still fetching.
        playhead_hidden: false,
        playing: playing && number(status, "waitingToPlay") != Some(1.0),
        stream,
        service: if remote { service_name(&url) } else { None },
        device: ZoneDevice {
            machine_id: player.to_string(),
            name: text(status, "player_name"),
            platform: None,
            product: Some("Lyrion".into()),
        },
    })
}

/// The parser on raw bytes, for the fuzzer.
#[cfg(fuzzing)]
pub fn fuzz(v: &Value) {
    let _ = reading("z", "z", v);
    let _ = choices(v);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(text: &str) -> Value {
        serde_json::from_str::<Value>(text).unwrap()["result"].clone()
    }

    #[test]
    fn a_real_player_playing_a_flac() {
        let v = fixture(include_str!("../fixtures/lyrion/status.json"));
        let r = reading("m", "m", &v).unwrap();
        let p = r.play.unwrap();
        assert_eq!((p.title.as_str(), p.artist.as_str()), ("FLAC 16/44.1", "The Test Signals"));
        assert_eq!((p.duration, p.track_number), (Some(45), Some(1)));
        assert_eq!(p.album_artist.as_deref(), Some("The Test Signals"));
        assert_eq!((r.position_ms, r.stream, r.playing), (Some(5907), false, true));
        let q = r.quality.unwrap();
        assert_eq!((q.codec.as_deref(), q.bit_depth), (Some("flac"), Some(16)));
        assert_eq!((q.sample_rate, q.bitrate), (Some(44_100), Some(231)));
        assert_eq!(r.device.name.as_deref(), Some("Lab Squeezebox"));
    }

    #[test]
    fn a_real_list_of_players() {
        let got = choices(&fixture(include_str!("../fixtures/lyrion/players.json")));
        assert_eq!(got.len(), 1);
        assert_eq!(
            (got[0].id.as_str(), got[0].name.as_str()),
            ("02:7d:00:02:46:01", "Lab Squeezebox")
        );
        assert_eq!(got[0].model.as_deref(), Some("SqueezeLite"));
    }

    fn status(over: Value, entry: Value) -> Value {
        let mut v = json!({"mode": "play", "power": 1, "time": 3, "playlist_loop": [entry]});
        for (k, x) in over.as_object().unwrap() {
            v[k] = x.clone();
        }
        v
    }

    #[test]
    fn the_performer_not_the_composer() {
        let v = status(
            json!({"duration": 300}),
            json!({"title": "Sonata", "artist": "Beethoven", "trackartist": "Yuja Wang", "url": "file:///a.dsf",
                   "type": "dsf", "samplerate": "2822400", "samplesize": "1", "bitrate": "0"}),
        );
        let r = reading("m", "m", &v).unwrap();
        assert_eq!(r.play.unwrap().artist, "Yuja Wang");
        let q = r.quality.unwrap();
        assert_eq!((q.dsd_multiplier, q.bitrate), (Some(64), None));
    }

    #[test]
    fn a_station_a_streaming_service_and_a_player_that_is_off() {
        let radio = status(
            json!({"remote": 1, "current_title": "Liftoff - Feathered Up"}),
            json!({"title": "http://s/x", "url": "http://s/x", "remote": 1, "duration": "0", "type": "MP3 Radio", "bitrate": "128kbps CBR"}),
        );
        let r = reading("m", "m", &radio).unwrap();
        assert!(r.stream);
        assert_eq!(r.play.unwrap().title, "Feathered Up");
        assert_eq!(r.quality.unwrap().codec.as_deref(), Some("mp3"));

        let qobuz = status(
            json!({"remote": 1, "duration": 200, "remoteMeta": {"artist": "A", "album": "B"}}),
            json!({"title": "T", "url": "qobuz://1.flac", "remote": 1, "type": "flc"}),
        );
        let r = reading("m", "m", &qobuz).unwrap();
        assert_eq!((r.stream, r.service), (false, Some("Qobuz")));
        assert_eq!(r.play.unwrap().album.as_deref(), Some("B"));

        let off = status(json!({"power": 0}), json!({"title": "T", "artist": "A"}));
        assert!(reading("m", "m", &off).is_none());
        assert!(reading("m", "m", &json!({"mode": "stop"})).is_none());
        assert!(reading("m", "m", &json!({"mode": "play"})).is_none(), "nothing loaded");
        let waiting = status(json!({"waitingToPlay": 1}), json!({"title": "T", "artist": "A"}));
        assert!(!reading("m", "m", &waiting).unwrap().playing);
    }

    /// Two synchronised rooms play one stream: one listen, not two.
    #[tokio::test]
    async fn synchronised_players_are_one_zone() {
        use axum::{routing::post, Json, Router};
        let app = Router::new().route(
            "/jsonrpc.js",
            post(|Json(req): Json<Value>| async move {
                let id = req["params"][0].as_str().unwrap().to_string();
                let mut s = status(
                    json!({"duration": 200, "player_name": id}),
                    json!({"title": "T", "artist": "A", "url": "file:///t.flac", "type": "flc"}),
                );
                if id != "c" {
                    s["sync_master"] = json!("a");
                    s["sync_slaves"] = json!("b");
                }
                Json(json!({ "result": s }))
            }),
        );
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        let c = Client::new(Config {
            url,
            login: None,
            players: vec!["b".into(), "a".into(), "c".into()],
            egress: Egress::Open,
        });
        let got = c.read().await.unwrap();
        let zones: Vec<_> = got.iter().map(|r| r.zone.as_str()).collect();
        assert_eq!(zones, ["a", "c"]);
        assert_eq!(got[0].device.machine_id, "b", "the chosen player, not its master");
    }
}
