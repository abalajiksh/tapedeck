//! What WiiM streamers get wrong, kept away from every other renderer.
//!
//! Seen on a WiiM Pro Plus with its firmware of 28 October 2026:
//!
//! * it answers `Connection: keep-alive` and then hangs up, so the next
//!   request on that connection fails;
//! * whatever it is sent over AirPlay it describes as `audio/mpeg`, beside
//!   its own fields saying 44.1 kHz, 16 bits and 900 kbit/s;
//! * its AirPlay playhead ran two and a quarter minutes ahead, then stood at
//!   the end while the rest of the track played;
//! * it calls everything sent over AirPlay a `musicTrack`, the sound of a
//!   video too, and says nothing of the app it came from.

use super::description::Renderer;
use super::TIMEOUT;
use crate::sources::egress::Egress;
use crate::sources::zones::ZoneReading;
use regex::Regex;
use std::sync::LazyLock;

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

/// `E15 - …`, `Episode 3: …`, `S2 E15`, `S1:E3 …`, `Season 2, Episode 5`. A
/// number alone is not enough without a season: "E11" could be a song.
static EPISODE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?ix)^\s*(?:
            s(?:eason)?\s*\d{1,3}\s*[:.,\-–—]?\s*e(?:p\.?|pisode)?\s*\d{1,4}\b
          | e(?:p\.?|pisode)?\s*\d{1,4}\s*[:\-–—]\s*\S
        )",
    )
    .expect("the episode pattern")
});

/// The sound of a series sent over AirPlay, as Crunchyroll's comes: the show
/// as the artist, "E15 - An Unsettling Feeling" as the title and no album.
/// No album on its own proves nothing: some music apps send none either.
pub fn is_an_episode(reading: &ZoneReading) -> bool {
    reading.item == AIRPLAY
        && reading.play.as_ref().is_some_and(|p| {
            p.album.as_deref().is_none_or(|a| a.trim().is_empty()) && EPISODE.is_match(&p.title)
        })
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

    /// Crunchyroll's episodes, scrobbled on 2026-12-28: the WiiM's own answer
    /// for one of them, then other names in the answer captured for music.
    #[test]
    fn an_episode_sent_over_airplay_is_no_listen() {
        let text = include_str!("../../fixtures/upnp/wiim-airplay-episode-position-info.xml");
        let node = xml::parse(text).find("GetPositionInfoResponse").unwrap().clone();
        assert!(reading(&wiim(), "PLAYING", &node, None).is_none());
        let mut other = wiim();
        other.model = Some("Another".into());
        let play = reading(&other, "PLAYING", &node, None).unwrap().play.unwrap();
        assert_eq!((play.title.as_str(), play.album), ("E15 - An Unsettling Feeling", None));

        let sent = |uri: &str, title: &str, album: &str| {
            let text = include_str!("../../fixtures/upnp/wiim-airplay-position-info.xml")
                .replace(AIRPLAY, uri)
                .replace("title&gt;Tone&", &format!("title&gt;{title}&"))
                .replace("The Signals", "That Time I Got Reincarnated as a Slime")
                .replace("Codec Matrix", album)
                .replace("00:04:29", "00:23:59");
            let node = xml::parse(&text).find("GetPositionInfoResponse").unwrap().clone();
            reading(&wiim(), "PLAYING", &node, None).map(|z| z.play.unwrap().title)
        };
        for title in [
            "E13 - New Companions",
            "E15 - An Unsettling Feeling",
            "S2 E15 - An Unsettling Feeling",
            "S02E15",
            "S1:E3 The Third",
            "Season 2, Episode 5",
            "Episode 12: The Twelfth",
            "Ep. 7 – The Seventh",
        ] {
            assert_eq!(sent(AIRPLAY, title, ""), None, "{title}");
        }
        for title in [
            "Tone",
            "E11",
            "E 1999 Eternal",
            "Episode",
            "Eleven - Live",
            "S.O.S.",
            "Season 2",
            "7 - Seven",
            "Everything 4 - Me",
        ] {
            assert_eq!(sent(AIRPLAY, title, "").as_deref(), Some(title), "no album, but a song");
        }
        let title = "E15 - An Unsettling Feeling";
        assert!(sent(AIRPLAY, title, "Season Two (Soundtrack)").is_some(), "it is on a record");
        assert!(sent("http://192.0.2.9/e15.flac", title, "").is_some(), "a file somebody chose");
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
