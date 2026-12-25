//! What WiiM streamers get wrong, kept away from every other renderer.
//!
//! Seen on a WiiM Pro Plus with its firmware of 28 October 2026:
//!
//! * it answers `Connection: keep-alive` and then hangs up, so the next
//!   request on that connection fails;
//! * whatever it is sent over AirPlay it describes as `audio/mpeg`, beside
//!   its own fields saying 44.1 kHz, 16 bits and 900 kbit/s;
//! * its AirPlay playhead ran two and a quarter minutes ahead, then stood at
//!   the end while the rest of the track played.

use super::description::Renderer;
use super::TIMEOUT;
use crate::sources::egress::Egress;
use crate::sources::zones::ZoneReading;

const AIRPLAY: &str = "wiimu_airplay";

/// By its model, which its owner can't change. The maker's name would take in
/// other brands built on the same modules.
pub fn is_one(r: &Renderer) -> bool {
    r.model.as_deref().is_some_and(|m| m.trim().to_lowercase().starts_with("wiim"))
}

/// A client that connects anew for every request.
pub fn client(egress: Egress) -> reqwest::Client {
    egress.client_without_reuse(TIMEOUT)
}

/// Take out what it can't know. Without a playhead the track is timed by the
/// clock on the wall, which is right here: the sound arrives as it is played.
pub fn correct(reading: &mut ZoneReading) {
    if reading.item == AIRPLAY {
        reading.quality = None;
        reading.position_ms = None;
        reading.playhead_hidden = true;
    }
}

#[cfg(test)]
mod tests {
    use super::super::{reading, xml};
    use super::*;

    const AT: &str = "http://192.0.2.7/d.xml";

    fn wiim() -> Renderer {
        let at = reqwest::Url::parse(AT).unwrap();
        super::super::description::parse(include_str!("../../fixtures/upnp/description.xml"), &at)
            .unwrap()
    }

    fn position(uri: &str) -> xml::Node {
        let text = include_str!("../../fixtures/upnp/wiim-airplay-position-info.xml");
        xml::parse(&text.replace(AIRPLAY, uri)).find("GetPositionInfoResponse").unwrap().clone()
    }

    #[test]
    fn a_wiim_is_known_by_its_model() {
        assert!(is_one(&wiim()));
        let mut other = wiim();
        other.model = Some("Up2Stream".into());
        assert!(!is_one(&other), "the same maker, another brand");
        assert!(!is_one(&Renderer::for_tests(AT)));
    }

    /// Captured from a WiiM Pro Plus playing over AirPlay.
    #[test]
    fn over_airplay_it_knows_neither_format_nor_playhead() {
        let z = reading(&wiim(), "PLAYING", &position(AIRPLAY), None).unwrap();
        let play = z.play.unwrap();
        assert_eq!((play.title.as_str(), play.artist.as_str()), ("Tone", "The Signals"));
        assert_eq!(play.duration, Some(269));
        assert!(z.quality.is_none(), "{:?}", z.quality);
        assert_eq!((z.position_ms, z.playhead_hidden, z.playing), (None, true, true));
    }

    #[test]
    fn a_file_on_a_wiim_and_any_other_renderer_are_believed() {
        let mp3 = |z: ZoneReading| (z.quality.unwrap().codec, z.position_ms);
        let said = (Some("mp3".to_string()), Some(255_000));
        let file = position("http://192.0.2.9/tone.mp3");
        assert_eq!(mp3(reading(&wiim(), "PLAYING", &file, None).unwrap()), said);
        let other = Renderer::for_tests(AT);
        assert_eq!(mp3(reading(&other, "PLAYING", &position(AIRPLAY), None).unwrap()), said);
    }

    /// It says `keep-alive`, answers once and hangs up.
    #[tokio::test]
    async fn it_stays_in_reach_although_it_hangs_up_after_every_answer() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/d.xml", l.local_addr().unwrap());
        tokio::spawn(async move {
            loop {
                let (mut s, _) = l.accept().await.unwrap();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let _ = s.read(&mut buf).await;
                    let answer =
                        "HTTP/1.1 200 OK\r\nConnection: keep-alive\r\nContent-Length: 2\r\n\r\nok";
                    s.write_all(answer.as_bytes()).await.unwrap();
                    // A second request on this connection is read and dropped.
                    let _ = s.read(&mut buf).await;
                });
            }
        });
        let ask = |http: reqwest::Client| {
            let url = url.clone();
            async move {
                let mut ok = 0;
                for _ in 0..4 {
                    ok += u8::from(super::super::get(&http, &url).await.is_ok());
                }
                ok
            }
        };
        assert_eq!(ask(client(Egress::Open)).await, 4);
        assert!(ask(super::super::client(Egress::Open)).await < 4, "the fake is not a WiiM");
    }
}
