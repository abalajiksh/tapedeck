//! UPnP / DLNA renderers.
//!
//! The *renderer* is watched, not the media server feeding it: only the
//! renderer knows whether anything is playing. One source is one renderer,
//! named by the address of its device description and remembered by its UDN,
//! so it is found again after its address changed.
//!
//! State always comes from asking (`GetTransportInfo`, `GetPositionInfo`).
//! Events, when the renderer can reach Tapedeck, only say when to ask.
//!
//! What one maker's devices get wrong is corrected in a module named after
//! them ([`wiim`]), picked by what the description says the device is, and
//! touches no other renderer. **No maker or model is named anywhere else.**

pub mod description;
pub mod didl;
pub mod discovery;
pub mod events;
pub mod wiim;
pub mod xml;

use std::sync::Arc;
use std::time::Duration;

use reqwest::Url;

use crate::models::Play;
use crate::radio::icy;
use crate::sources::egress::Egress;
use crate::sources::zones::{service_name, Board, ZoneDevice, ZoneReading};
use description::Renderer;

const TIMEOUT: Duration = Duration::from_secs(5);
/// Descriptions and answers are a few kilobytes.
const MAX_BODY: usize = 256 * 1024;

const PLAYING: u64 = 4;
/// While events arrive they carry the news; this only keeps the playhead true.
const PLAYING_EVENTS: u64 = 10;
const PAUSED: u64 = 12;
const STOPPED: u64 = 10;
const SLOWEST: u64 = 60;
/// Asks in a row that may fail before the renderer counts as gone: a busy one
/// drops a request now and then.
const PATIENCE: u32 = 2;

#[derive(Debug, Clone)]
pub struct Config {
    /// Where the device description is.
    pub url: String,
    pub udn: Option<String>,
    pub egress: Egress,
    /// Where renderers reach Tapedeck, for events.
    pub callback: Option<String>,
}

/// A client for one renderer. It follows no redirect: every address used is
/// either the one configured or on the same host.
pub(crate) fn client(egress: Egress) -> reqwest::Client {
    egress.client_without_redirects(TIMEOUT)
}

pub(crate) async fn get(http: &reqwest::Client, url: &str) -> Result<String, String> {
    let res = http.get(url).send().await.map_err(|e| crate::sources::said(&e))?;
    if !res.status().is_success() {
        return Err(format!("It answered {}", res.status().as_u16()));
    }
    let body = crate::sources::body_within(res, MAX_BODY).await?;
    Ok(String::from_utf8_lossy(&body).into_owned())
}

/// Read the renderer at a description URL, for a save, a test or a scan.
pub async fn describe(url: &str, egress: Egress) -> Result<Renderer, String> {
    let parsed = Url::parse(url).map_err(|_| "That doesn't look like a URL".to_string())?;
    egress.check_url(url).map_err(|e| e.to_string())?;
    let text = get(&client(egress), url).await?;
    description::parse(&text, &parsed)
        .ok_or_else(|| "That isn't the description of a UPnP renderer".into())
}

/// One answer of the `AVTransport` service.
async fn ask(http: &reqwest::Client, r: &Renderer, action: &str) -> Result<xml::Node, String> {
    let service = &r.service;
    let body = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
         <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" \
         s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\"><s:Body>\
         <u:{action} xmlns:u=\"{service}\"><InstanceID>0</InstanceID></u:{action}>\
         </s:Body></s:Envelope>"
    );
    let res = http
        .post(r.control.clone())
        .header("Content-Type", "text/xml; charset=\"utf-8\"")
        .header("SOAPACTION", format!("\"{service}#{action}\""))
        .body(body)
        .send()
        .await
        .map_err(|e| crate::sources::said(&e))?;
    let ok = res.status().is_success();
    let code = res.status().as_u16();
    let body = crate::sources::body_within(res, MAX_BODY).await?;
    if !ok {
        return Err(format!("The renderer answered {code}"));
    }
    let tree = xml::parse(&String::from_utf8_lossy(&body));
    match tree.find(&format!("{action}Response")) {
        Some(n) => Ok(n.clone()),
        None => Err("The renderer's answer can't be read".into()),
    }
}

async fn read(http: &reqwest::Client, r: &Renderer) -> Result<Option<ZoneReading>, String> {
    let transport = ask(http, r, "GetTransportInfo").await?;
    let state = transport.value("CurrentTransportState").unwrap_or_default().to_uppercase();
    if !matches!(state.as_str(), "PLAYING" | "PAUSED_PLAYBACK" | "TRANSITIONING") {
        return Ok(None);
    }
    let position = ask(http, r, "GetPositionInfo").await?;
    // Some name the track only here, and some fail to answer it at all.
    let media = if didl::parse(position.value("TrackMetaData").unwrap_or_default()).is_none() {
        ask(http, r, "GetMediaInfo").await.ok()
    } else {
        None
    };
    Ok(reading(r, &state, &position, media.as_ref()))
}

fn reading(
    r: &Renderer,
    state: &str,
    position: &xml::Node,
    media: Option<&xml::Node>,
) -> Option<ZoneReading> {
    let real = |v: &&str| !v.eq_ignore_ascii_case("NOT_IMPLEMENTED");
    let item = position
        .value("TrackMetaData")
        .and_then(didl::parse)
        .or_else(|| media?.value("CurrentURIMetaData").and_then(didl::parse))
        .unwrap_or_default();
    let uri = position
        .value("TrackURI")
        .filter(real)
        .or_else(|| media?.value("CurrentURI").filter(real))
        .unwrap_or_default();
    if uri.is_empty() && item.title.is_none() || item.not_music {
        return None;
    }
    // A speaker playing along with another one, which reports the track.
    if uri.starts_with("x-rincon:") {
        return None;
    }
    let duration = position
        .value("TrackDuration")
        .and_then(didl::seconds)
        .or(item.duration)
        .or_else(|| media?.value("MediaDuration").and_then(didl::seconds));
    let stream = duration.is_none() || item.broadcast;

    let play = names(&item, stream).map(|(artist, title)| {
        let mut p = Play::new(title, artist, 0, String::new(), "upnp".into());
        if !stream {
            p.album.clone_from(&item.album);
            p.album_artist.clone_from(&item.album_artist);
            p.artists = (item.artists.len() > 1).then(|| item.artists.clone());
            p.duration = duration;
            p.track_number = item.track_number;
        }
        p
    });
    let mut out = ZoneReading {
        zone: r.udn.clone(),
        item: uri.to_string(),
        play,
        quality: item.quality,
        position_ms: position
            .value("RelTime")
            .and_then(didl::millis)
            // An "unknown" can also be a time past the end.
            .filter(|p| duration.is_none_or(|d| *p <= (d + 5) * 1000)),
        playhead_hidden: false,
        playing: state == "PLAYING",
        stream,
        service: service_name(uri),
        device: ZoneDevice {
            machine_id: r.udn.clone(),
            name: Some(r.name.clone()),
            platform: r.manufacturer.clone(),
            product: r.model.clone(),
        },
    };
    if wiim::is_one(r) {
        if wiim::is_an_episode(&out) {
            return None;
        }
        wiim::correct(&mut out);
    }
    Some(out)
}

/// Artist and title. A station puts both in the title, and its own name
/// where the artist belongs.
fn names(item: &didl::Item, stream: bool) -> Option<(String, String)> {
    let title = item.title.clone()?;
    if stream {
        let station = [item.artist.as_deref(), item.album.as_deref()];
        let station: Vec<&str> = station.into_iter().flatten().collect();
        if let icy::Line::Track { artist, title } = icy::classify(&title, &station) {
            return Some((artist, title));
        }
        let artist = item.artist.clone()?;
        // The title alone names a song only when nothing says "station".
        return (!item.broadcast && !artist.eq_ignore_ascii_case(&title))
            .then_some((artist, title));
    }
    Some((item.artist.clone().unwrap_or_else(|| "Unknown".into()), title))
}

/// The background task: ask, sleep, and wake early for an event or when the
/// renderer announces itself.
pub async fn watch(cfg: Config, board: Arc<Board>) {
    let mut url = cfg.url.clone();
    let mut heard = discovery::listen();
    let mut wait = 1;
    loop {
        // Its description first: the control address is in it, and changes
        // with the renderer's port on every start of some of them.
        let found = match describe(&url, cfg.egress).await {
            Ok(r) if cfg.udn.as_ref().is_some_and(|u| *u != r.udn) => {
                Err("Another device answers at that address now".to_string())
            }
            other => other,
        };
        match found {
            Ok(r) => {
                wait = 1;
                let http =
                    if wiim::is_one(&r) { wiim::client(cfg.egress) } else { client(cfg.egress) };
                let sub = events::Subscription::new(&http, &r, cfg.callback.as_deref());
                let left = follow(&http, &r, &board, sub, &mut heard, &cfg).await;
                board.set_events(false);
                match left {
                    Left::Gone(e) => board.fail(e),
                    Left::Moved(to) => {
                        url.clone_from(&to);
                        board.set_moved(to);
                        continue;
                    }
                }
            }
            Err(e) => board.fail(e),
        }
        wait = (wait * 2).clamp(2, SLOWEST);
        // Off. It says so itself when it's back.
        let nap = tokio::time::sleep(Duration::from_secs(wait));
        if let Some(to) = moved_within(nap, &mut heard, cfg.udn.as_deref(), cfg.egress).await {
            if to != url {
                url.clone_from(&to);
                board.set_moved(to);
            }
            wait = 1;
        }
    }
}

enum Left {
    Gone(String),
    /// It announced itself, at this address.
    Moved(String),
}

/// Sleep until `nap` is over or this renderer announces itself.
async fn moved_within(
    nap: tokio::time::Sleep,
    heard: &mut discovery::Heard,
    udn: Option<&str>,
    egress: Egress,
) -> Option<String> {
    tokio::pin!(nap);
    loop {
        tokio::select! {
            _ = &mut nap => return None,
            a = heard.next() => {
                if udn == Some(a.udn.as_str()) && a.alive && egress.check_ip(a.from).is_ok() {
                    return Some(a.location);
                }
            }
        }
    }
}

async fn follow(
    http: &reqwest::Client,
    r: &Renderer,
    board: &Board,
    mut sub: events::Subscription,
    heard: &mut discovery::Heard,
    cfg: &Config,
) -> Left {
    let mut quiet = STOPPED;
    let mut failed = 0;
    // A renderer on two networks announces both addresses in turn, so another
    // one is only used once this one stops answering.
    let mut elsewhere = None;
    loop {
        sub.keep(http, r).await;
        board.set_events(sub.live());
        let wait = match read(http, r).await {
            Ok(now) => {
                failed = 0;
                let wait = match &now {
                    Some(z) if z.playing && sub.live() => PLAYING_EVENTS,
                    Some(z) if z.playing => PLAYING,
                    Some(_) => PAUSED,
                    None => quiet,
                };
                // Slower the longer it stays silent, and quick again after.
                quiet = if now.is_none() { (quiet * 3 / 2).min(SLOWEST) } else { STOPPED };
                board.report(now.into_iter().collect());
                wait
            }
            Err(e) => {
                failed += 1;
                if failed >= PATIENCE {
                    return elsewhere.map_or(Left::Gone(e), Left::Moved);
                }
                2
            }
        };
        let nap = tokio::time::sleep(Duration::from_secs(wait));
        tokio::pin!(nap);
        loop {
            tokio::select! {
                _ = &mut nap => break,
                _ = sub.rung() => {
                    quiet = STOPPED;
                    // An event is sent as the change begins; ask once it's done.
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    break;
                }
                a = heard.next() => {
                    if a.udn != r.udn || cfg.egress.check_ip(a.from).is_err() {
                        continue;
                    }
                    if !a.alive {
                        return Left::Gone("The renderer was switched off".into());
                    }
                    elsewhere = (a.location != r.location.as_str()).then_some(a.location);
                }
            }
        }
    }
}

#[cfg(fuzzing)]
pub fn fuzz(text: &str) {
    let base = Url::parse("http://192.0.2.1/d.xml").expect("a constant");
    let _ = description::parse(text, &base);
    let _ = didl::parse(text);
    let tree = xml::parse(text);
    let r = Renderer::for_tests("http://192.0.2.1/d.xml");
    let _ = reading(&r, "PLAYING", &tree, Some(&tree));
}

#[cfg(test)]
mod tests;
