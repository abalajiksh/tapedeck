use std::sync::Mutex;

use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{any, get as route_get};
use axum::Router;

use super::*;
use crate::sources::zones::{live_status, StreamerSource};

fn node(text: &str, action: &str) -> xml::Node {
    xml::parse(text).find(&format!("{action}Response")).unwrap().clone()
}

#[test]
fn a_real_renderer_playing_from_a_real_media_server() {
    let r = Renderer::for_tests("http://192.0.2.7/d.xml");
    let p = node(include_str!("../../fixtures/upnp/position-info.xml"), "GetPositionInfo");
    let z = reading(&r, "PLAYING", &p, None).unwrap();
    let play = z.play.unwrap();
    assert_eq!((play.title.as_str(), play.artist.as_str()), ("FLAC 24/96", "The Test Signals"));
    assert_eq!((play.duration, play.track_number), (Some(45), Some(2)));
    assert_eq!((z.position_ms, z.stream), (Some(5000), false));
    assert_eq!(z.quality.unwrap().bit_depth, Some(24));
    let idle = node(include_str!("../../fixtures/upnp/idle-position-info.xml"), "GetPositionInfo");
    assert!(reading(&r, "PLAYING", &idle, None).is_none());
}

fn position(uri: &str, didl: &str, duration: &str, at: &str) -> xml::Node {
    let didl = didl.replace('&', "&amp;").replace('<', "&lt;");
    let text = format!(
        "<GetPositionInfoResponse><TrackDuration>{duration}</TrackDuration>\
         <TrackMetaData>{didl}</TrackMetaData><TrackURI>{uri}</TrackURI>\
         <RelTime>{at}</RelTime></GetPositionInfoResponse>"
    );
    node(&text, "GetPositionInfo")
}

#[test]
fn a_station_names_song_and_artist_in_one_line() {
    let r = Renderer::for_tests("http://192.0.2.7/d.xml");
    let didl = "<DIDL-Lite><item><dc:title>Liftoff - Feathered Up</dc:title><upnp:artist>SomaFM</upnp:artist><upnp:class>object.item.audioItem.audioBroadcast</upnp:class></item></DIDL-Lite>";
    let z =
        reading(&r, "PLAYING", &position("http://s/x", didl, "NOT_IMPLEMENTED", "0:01:00"), None)
            .unwrap();
    assert!(z.stream);
    let p = z.play.unwrap();
    assert_eq!(
        (p.artist.as_str(), p.title.as_str(), p.duration),
        ("Liftoff", "Feathered Up", None)
    );
    // Between songs the station names only itself: on, but no track.
    let didl = "<DIDL-Lite><item><dc:title>SomaFM</dc:title><upnp:artist>SomaFM</upnp:artist></item></DIDL-Lite>";
    let z =
        reading(&r, "PLAYING", &position("http://s/x", didl, "0:00:00", "0:01:00"), None).unwrap();
    assert!(z.play.is_none());
}

#[test]
fn a_grouped_speaker_leaves_the_track_to_its_leader_and_names_the_service() {
    let r = Renderer::for_tests("http://192.0.2.7/d.xml");
    let didl = "<item><title>T</title><creator>A</creator></item>";
    let on = |uri: &str| reading(&r, "PLAYING", &position(uri, didl, "0:03:00", "0:00:09"), None);
    assert!(on("x-rincon:RINCON_000000000000").is_none());
    let spotify = on("x-sonos-spotify:spotify%3atrack%3ax?sid=12&amp;flags=0").unwrap();
    assert_eq!(spotify.service, Some("Spotify"));
    assert_eq!(on("x-sonos-http:x.flac?sid=174").unwrap().service, Some("TIDAL"));
}

#[test]
fn the_track_named_only_by_the_media_info() {
    let r = Renderer::for_tests("http://192.0.2.7/d.xml");
    let p = position("http://s/x.flac", "NOT_IMPLEMENTED", "0:03:00", "0:00:10");
    let media = node(
        "<GetMediaInfoResponse><CurrentURIMetaData>&lt;item&gt;&lt;title&gt;T&lt;/title&gt;&lt;creator&gt;A&lt;/creator&gt;&lt;/item&gt;</CurrentURIMetaData></GetMediaInfoResponse>",
        "GetMediaInfo",
    );
    let z = reading(&r, "PAUSED_PLAYBACK", &p, Some(&media)).unwrap();
    assert_eq!((z.play.unwrap().artist.as_str(), z.playing), ("A", false));
}

/// A renderer in memory: a description, `AVTransport`, and events.
#[derive(Default)]
struct Mock {
    state: String,
    title: String,
    callback: Option<String>,
    calls: Vec<String>,
}

type Shared = Arc<Mutex<Mock>>;

async fn control(State(m): State<Shared>, headers: HeaderMap) -> impl IntoResponse {
    let action = headers["soapaction"].to_str().unwrap().trim_matches('"').to_string();
    let action = action.rsplit('#').next().unwrap().to_string();
    let m = m.lock().unwrap();
    let inner = match action.as_str() {
        "GetTransportInfo" => format!("<CurrentTransportState>{}</CurrentTransportState>", m.state),
        "GetPositionInfo" => format!(
            "<TrackDuration>0:03:00</TrackDuration><TrackURI>http://s/{0}</TrackURI><RelTime>0:00:01</RelTime>\
             <TrackMetaData>&lt;item&gt;&lt;title&gt;{0}&lt;/title&gt;&lt;creator&gt;A&lt;/creator&gt;&lt;/item&gt;</TrackMetaData>",
            m.title
        ),
        _ => return (StatusCode::INTERNAL_SERVER_ERROR, String::new()),
    };
    (StatusCode::OK, format!("<s:Envelope><s:Body><u:{action}Response>{inner}</u:{action}Response></s:Body></s:Envelope>"))
}

async fn subscribe(
    State(m): State<Shared>,
    method: Method,
    headers: HeaderMap,
) -> impl IntoResponse {
    let mut m = m.lock().unwrap();
    m.calls.push(method.to_string());
    if let Some(c) = headers.get("callback") {
        m.callback = Some(c.to_str().unwrap().trim_matches(['<', '>']).to_string());
    }
    [("SID", "uuid:sub"), ("TIMEOUT", "Second-300")]
}

async fn renderer(m: Shared) -> String {
    let doc = "<root><device><UDN>uuid:mock</UDN><friendlyName>Mock</friendlyName><serviceList><service>\
        <serviceType>urn:schemas-upnp-org:service:AVTransport:1</serviceType><controlURL>/c</controlURL>\
        <eventSubURL>/e</eventSubURL></service></serviceList></device></root>";
    let app = Router::new()
        .route("/d.xml", route_get(move || async move { doc }))
        .route("/c", any(control))
        .route("/e", any(subscribe))
        .with_state(m);
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = format!("http://{}/d.xml", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    at
}

/// The whole source: it reads the description, subscribes, shows the track,
/// and an event makes it look again long before its next poll.
#[tokio::test]
async fn an_event_brings_the_next_track_at_once() {
    let mock: Shared = Arc::new(Mutex::new(Mock {
        state: "PLAYING".into(),
        title: "One".into(),
        ..Default::default()
    }));
    let url = renderer(mock.clone()).await;
    let bell = Arc::new(tokio::sync::Notify::new());
    let board = Board::new(-3, bell.clone());
    let cfg = Config {
        url,
        udn: Some("uuid:mock".into()),
        egress: Egress::Open,
        callback: Some("http://tapedeck.test/".into()),
    };
    let mut s = StreamerSource::start("upnp", board.clone(), watch(cfg, board));
    let wait = Duration::from_secs(3);
    tokio::time::timeout(wait, bell.notified()).await.unwrap();
    assert_eq!(s.poll().now_playing[0].play.title, "One");
    assert_eq!(live_status(-3).unwrap().transport, "events");

    let callback = mock.lock().unwrap().callback.clone().unwrap();
    let token = callback.strip_prefix(&format!("http://tapedeck.test{}/", events::PATH)).unwrap();
    assert!(!events::ring("somebody-elses"));
    mock.lock().unwrap().title = "Two".into();
    assert!(events::ring(token));
    tokio::time::timeout(wait, bell.notified()).await.expect("sooner than the 10 s poll");
    assert_eq!(s.poll().now_playing[0].play.title, "Two");

    // Stopped watching: it unsubscribes, and the token is dead.
    let token = token.to_string();
    drop(s);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!events::ring(&token));
    assert_eq!(mock.lock().unwrap().calls, ["SUBSCRIBE", "UNSUBSCRIBE"]);
}

#[tokio::test]
async fn another_device_at_the_same_address_is_not_ours() {
    let url = renderer(Arc::default()).await;
    let bell = Arc::new(tokio::sync::Notify::new());
    let board = Board::new(-4, bell.clone());
    let cfg = Config { url, udn: Some("uuid:other".into()), egress: Egress::Open, callback: None };
    let mut s = StreamerSource::start("upnp", board.clone(), watch(cfg, board));
    tokio::time::timeout(Duration::from_secs(3), bell.notified()).await.unwrap();
    assert!(s.poll().error.unwrap().contains("Another device"));
}
