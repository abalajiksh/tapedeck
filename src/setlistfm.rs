//! One setlist from setlist.fm, when somebody asks for it by address (#178).
//!
//! Never on its own and never in bulk: their limits are low, and their data is
//! CC BY-NC-SA, so a concert keeps the page it came from and says so. Without
//! the admin's key nothing is asked.

use std::sync::RwLock;
use std::time::Duration;

use serde::Deserialize;

const HOME: &str = "https://api.setlist.fm";
const MAX_BODY: usize = 1024 * 1024;

static ACCESS: RwLock<Option<(String, String)>> = RwLock::new(None);

pub fn configure(key: Option<&str>, url: Option<&str>) {
    let key = key.map(str::trim).filter(|k| !k.is_empty());
    let url = url.map(|u| u.trim().trim_end_matches('/')).filter(|u| !u.is_empty());
    if let Ok(mut a) = ACCESS.write() {
        *a = key.map(|k| (k.to_string(), url.unwrap_or(HOME).to_string()));
    }
}

pub fn enabled() -> bool {
    ACCESS.read().is_ok_and(|a| a.is_some())
}

/// The id in a setlist's address, or the id itself.
pub fn id_of(given: &str) -> Option<String> {
    let last = given.trim().split(['?', '#']).next()?.trim_end_matches('/').rsplit('/').next()?;
    let last = last.strip_suffix(".html").unwrap_or(last);
    let id = last.rsplit('-').next()?;
    ((6..=10).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| id.to_ascii_lowercase())
}

#[derive(Debug, Default, PartialEq)]
pub struct Setlist {
    pub artist: String,
    pub date: Option<chrono::NaiveDate>,
    pub tour: Option<String>,
    pub venue: Option<String>,
    pub city: Option<String>,
    pub country: Option<String>,
    pub url: Option<String>,
    pub songs: Vec<Song>,
}

#[derive(Debug, Default, PartialEq)]
pub struct Song {
    pub title: String,
    pub cover_of: Option<String>,
    pub encore: bool,
    /// Played from tape, such as an intro.
    pub tape: bool,
}

pub fn read(body: &str) -> Result<Setlist, String> {
    #[derive(Deserialize, Default)]
    #[serde(default)]
    struct Named {
        name: Option<String>,
    }
    #[derive(Deserialize, Default)]
    #[serde(default)]
    struct Country {
        code: Option<String>,
    }
    #[derive(Deserialize, Default)]
    #[serde(default)]
    struct City {
        name: Option<String>,
        country: Country,
    }
    #[derive(Deserialize, Default)]
    #[serde(default)]
    struct Venue {
        name: Option<String>,
        city: City,
    }
    #[derive(Deserialize, Default)]
    #[serde(default)]
    struct RawSong {
        name: Option<String>,
        cover: Option<Named>,
        tape: bool,
    }
    #[derive(Deserialize, Default)]
    #[serde(default)]
    struct Set {
        encore: Option<i64>,
        song: Vec<RawSong>,
    }
    #[derive(Deserialize, Default)]
    #[serde(default)]
    struct Sets {
        set: Vec<Set>,
    }
    #[derive(Deserialize)]
    struct Raw {
        artist: Named,
        #[serde(rename = "eventDate")]
        date: Option<String>,
        #[serde(default)]
        tour: Option<Named>,
        #[serde(default)]
        venue: Venue,
        #[serde(default)]
        sets: Sets,
        url: Option<String>,
    }
    let said = |s: Option<String>| s.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let raw: Raw = serde_json::from_str(body)
        .map_err(|_| "setlist.fm's answer could not be read".to_string())?;
    let artist = said(raw.artist.name).ok_or("setlist.fm named no artist for that setlist")?;
    let songs = raw.sets.set.into_iter().flat_map(|set| {
        let encore = set.encore.is_some_and(|n| n > 0);
        set.song.into_iter().filter_map(move |s| {
            Some(Song {
                // A song nobody could name is listed with an empty one.
                title: said(s.name)?,
                cover_of: s.cover.and_then(|c| said(c.name)),
                encore,
                tape: s.tape,
            })
        })
    });
    Ok(Setlist {
        artist,
        date: raw.date.and_then(|d| chrono::NaiveDate::parse_from_str(&d, "%d-%m-%Y").ok()),
        tour: raw.tour.and_then(|t| said(t.name)),
        venue: said(raw.venue.name),
        city: said(raw.venue.city.name),
        country: said(raw.venue.city.country.code),
        url: said(raw.url).filter(|u| u.starts_with("https://www.setlist.fm/")),
        songs: songs.collect(),
    })
}

pub async fn fetch(id: &str) -> Result<Setlist, String> {
    let (key, home) = ACCESS
        .read()
        .ok()
        .and_then(|a| a.clone())
        .ok_or("setlist.fm is not set up on this instance")?;
    let client = crate::outbound::builder()
        .timeout(Duration::from_secs(12))
        // The key goes to the address the admin gave and nowhere else.
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| "Could not ask setlist.fm")?;
    let res = client
        .get(format!("{home}/rest/1.0/setlist/{id}"))
        .header("x-api-key", key)
        .header("accept", "application/json")
        .send()
        .await
        .map_err(|_| "setlist.fm did not answer")?;
    match res.status().as_u16() {
        200 => {}
        404 => return Err("setlist.fm has no setlist with that address".into()),
        401 | 403 => return Err("setlist.fm refused this instance's API key".into()),
        429 => return Err("setlist.fm is getting too many requests. Try again later".into()),
        n => return Err(format!("setlist.fm answered {n}")),
    }
    let body = crate::sources::body_within(res, MAX_BODY).await?;
    read(&String::from_utf8_lossy(&body))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_or_an_id_names_a_setlist() {
        let id = Some("63de4613".to_string());
        let page = "https://www.setlist.fm/setlist/the-beatles/1964/hollywood-bowl-63de4613.html";
        assert_eq!(id_of(page), id);
        assert_eq!(id_of(&format!("{page}?x=1#y")), id);
        assert_eq!(id_of(" 63DE4613 "), id);
        for bad in ["", "https://www.setlist.fm/", "hollywood-bowl", "../../63de4613x", "a/b"] {
            assert_eq!(id_of(bad), None, "{bad}");
        }
    }

    /// The shape of setlist.fm's documented example answer.
    #[test]
    fn a_setlist_is_read_with_its_encore_covers_and_tapes() {
        let s = read(
            r#"{"id":"63de4613","eventDate":"23-08-1964","artist":{"mbid":"b10bbbfc","name":"The Beatles"},
              "venue":{"name":"Hollywood Bowl","city":{"name":"Hollywood","country":{"code":"US","name":"United States"}}},
              "tour":{"name":"North American Tour 1964"},"url":"https://www.setlist.fm/setlist/x-63de4613.html",
              "sets":{"set":[{"song":[{"name":"Intro","tape":true},{"name":"Twist and Shout","cover":{"name":"The Top Notes"}},{"name":""}]},
                             {"encore":1,"song":[{"name":"Long Tall Sally"}]}]}}"#,
        )
        .unwrap();
        assert_eq!((s.artist.as_str(), s.country.as_deref()), ("The Beatles", Some("US")));
        assert_eq!(s.date, chrono::NaiveDate::from_ymd_opt(1964, 8, 23));
        let songs: Vec<_> = s.songs.iter().map(|s| (s.title.as_str(), s.encore, s.tape)).collect();
        let want = [
            ("Intro", false, true),
            ("Twist and Shout", false, false),
            ("Long Tall Sally", true, false),
        ];
        assert_eq!(songs, want);
        assert_eq!(s.songs[1].cover_of.as_deref(), Some("The Top Notes"));
        assert!(read(r#"{"artist":{}}"#).is_err() && read("<html>").is_err());
        assert!(read(r#"{"artist":{"name":"X"}}"#).unwrap().songs.is_empty());
    }
}
