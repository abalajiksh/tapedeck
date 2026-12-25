//! Deezer as an artwork and artist-image provider.
//!
//! Chosen because its public search API needs no authentication, no registered
//! application, and no per-user setup — and because its limits are generous
//! enough to backfill a large history in minutes rather than the hours
//! MusicBrainz's one-request-per-second would take.
//!
//! **We store URLs, not images.** Deezer's terms discourage persisting their
//! artwork, and their CDN URLs are stable and content-addressed, so keeping the
//! link is both lighter and better behaved than mirroring the file.

use async_trait::async_trait;
use reqwest::Client;
use serde::Deserialize;
use std::time::Duration;

use super::{ArtworkProvider, TrackArtwork};

const SEARCH_URL: &str = "https://api.deezer.com/search";

pub struct DeezerProvider {
    client: Client,
}

#[derive(Deserialize)]
struct SearchResponse {
    #[serde(default)]
    data: Vec<SearchHit>,
    /// Deezer reports quota problems in-band with HTTP 200.
    #[serde(default)]
    error: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct SearchHit {
    #[serde(default)]
    title: String,
    /// The title without Deezer's version suffix ("Seven Nation Army" for
    /// "Seven Nation Army (Remastered)"), when it sends one.
    #[serde(default)]
    title_short: Option<String>,
    #[serde(default)]
    artist: Option<DeezerArtist>,
    #[serde(default)]
    album: Option<DeezerAlbum>,
}

#[derive(Deserialize)]
struct DeezerArtist {
    #[serde(default)]
    name: String,
    #[serde(default)]
    picture_medium: Option<String>,
    #[serde(default)]
    picture_big: Option<String>,
}

#[derive(Deserialize)]
struct DeezerAlbum {
    #[serde(default)]
    title: String,
    #[serde(default)]
    cover_medium: Option<String>,
    #[serde(default)]
    cover_big: Option<String>,
}

impl Default for DeezerProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl DeezerProvider {
    pub fn new() -> Self {
        Self {
            client: crate::outbound::builder()
                .timeout(Duration::from_secs(10))
                .user_agent(format!("{}/{}", env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION")))
                .build()
                // Fails only where Client::new() would panic too (no TLS backend);
                // falling back to it would quietly drop the timeout.
                .expect("reqwest client"),
        }
    }

    /// A plain search: the artist and the title, nothing else (#106).
    ///
    /// It was a fielded search — `artist:"…" track:"…" album:"…"` — and Deezer
    /// answers that with nothing far more often than a plain one: an album
    /// name spelled differently, or an edition in the title, and the whole
    /// query misses. Plain text finds the track; [`Self::best_hit`] is what
    /// decides whether it is the right one. Quotes are dropped so a title
    /// cannot turn part of the query into a phrase.
    fn query(artist: &str, title: &str) -> String {
        let clean = |s: &str| s.replace('"', " ").split_whitespace().collect::<Vec<_>>().join(" ");
        format!("{} {}", clean(artist), clean(title))
    }

    /// The hit that is this track by this artist, or none.
    ///
    /// Strict on purpose: attaching the wrong cover is worse than showing
    /// none, and a plain search returns covers, karaoke and tributes too.
    /// - The artist must be the credit, or its primary artist when the credit
    ///   is joint ("Calvin Harris feat. Rihanna" is Calvin Harris on Deezer),
    ///   compared with `db::artist_matches` (case, accents, punctuation).
    /// - The title must be the same once folded the same way; failing that,
    ///   the same once a release suffix is taken off either side —
    ///   "(Remastered)", "- Deluxe Edition" — but never "(Live)" or "(Remix)",
    ///   which are other recordings.
    /// - Among the matches, one from the listen's own album wins.
    fn best_hit(
        hits: Vec<SearchHit>,
        artist: &str,
        title: &str,
        album: Option<&str>,
    ) -> Option<SearchHit> {
        let primary = crate::db::split_credit(artist).into_iter().next().unwrap_or_default();
        let by_artist = |h: &SearchHit| {
            h.artist.as_ref().is_some_and(|a| {
                crate::db::artist_matches(&a.name, artist)
                    || (!primary.trim().is_empty() && crate::db::artist_matches(&a.name, &primary))
            })
        };
        let fold = crate::db::normalise_artist;
        let want = fold(title);
        let want_loose = fold(without_release_suffix(title));
        if want.is_empty() {
            return None;
        }
        let exact = |h: &SearchHit| {
            fold(&h.title) == want || h.title_short.as_deref().is_some_and(|t| fold(t) == want)
        };
        let loose = |h: &SearchHit| {
            let got = h.title_short.as_deref().unwrap_or(&h.title);
            fold(without_release_suffix(&h.title)) == want_loose
                || fold(without_release_suffix(got)) == want_loose
        };
        let on_album = |h: &SearchHit| {
            album.filter(|a| !a.trim().is_empty()).is_some_and(|a| {
                h.album.as_ref().is_some_and(|b| {
                    fold(without_release_suffix(&b.title)) == fold(without_release_suffix(a))
                })
            })
        };
        let candidates: Vec<SearchHit> = hits.into_iter().filter(by_artist).collect();
        let tier: Vec<SearchHit> = if candidates.iter().any(exact) {
            candidates.into_iter().filter(exact).collect()
        } else {
            candidates.into_iter().filter(loose).collect()
        };
        let pos = tier.iter().position(on_album).unwrap_or(0);
        tier.into_iter().nth(pos)
    }
}

/// `title` without a trailing release suffix: `(Remastered 2011)`,
/// `[Deluxe Edition]`, ` - 2003 Remaster`, `- Mono Version`. Only suffixes
/// that name an edition of the same recording; a bracket that says `Live`,
/// `Remix`, `Acoustic` or anything else is kept, because that is a different
/// recording and often a different cover. `(Explicit)` and `(Clean)` come off
/// only when that is all the suffix says: "(Clean Slate)" is part of a title.
pub(crate) fn without_release_suffix(title: &str) -> &str {
    const EDITION: [&str; 12] = [
        "remaster",
        "deluxe",
        "edition",
        "anniversary",
        "expanded",
        "bonus",
        "mono",
        "stereo",
        "version",
        "reissue",
        "single",
        "album",
    ];
    const ALONE: [&str; 2] = ["explicit", "clean"];
    const OTHER: [&str; 8] =
        ["live", "remix", "mix", "acoustic", "demo", "instrumental", "karaoke", "edit"];
    let names_an_edition = |tail: &str| {
        let t = tail.to_lowercase();
        let words: Vec<&str> =
            t.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
        matches!(words[..], [only] if ALONE.contains(&only))
            || (words.iter().any(|w| EDITION.iter().any(|e| w.starts_with(e)))
                && !words.iter().any(|w| OTHER.contains(w)))
    };
    let mut s = title.trim();
    loop {
        let before = s;
        if let Some(close) = s.chars().last().filter(|c| *c == ')' || *c == ']') {
            let open = if close == ')' { '(' } else { '[' };
            if let Some(i) = s.rfind(open) {
                let stem = s[..i].trim_end();
                if !stem.is_empty() && names_an_edition(&s[i + 1..s.len() - 1]) {
                    s = stem;
                }
            }
        }
        if let Some(i) = s.rfind(" - ") {
            let stem = s[..i].trim_end();
            if !stem.is_empty() && names_an_edition(&s[i + 3..]) {
                s = stem;
            }
        }
        if s == before {
            return s;
        }
    }
}

#[async_trait]
impl ArtworkProvider for DeezerProvider {
    fn name(&self) -> &'static str {
        "deezer"
    }

    async fn lookup(
        &self,
        artist: &str,
        title: &str,
        album: Option<&str>,
    ) -> Result<Option<TrackArtwork>, Box<dyn std::error::Error + Send + Sync>> {
        if artist.trim().is_empty() || title.trim().is_empty() {
            return Ok(None);
        }

        let resp = self
            .client
            .get(SEARCH_URL)
            .query(&[("q", Self::query(artist, title)), ("limit", "10".into())])
            .send()
            .await?;

        if resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
            crate::heartbeat::rate_limited(
                crate::heartbeat::Worker::Artwork,
                "Deezer answered 429",
                None,
            );
            return Err("Deezer rate limit reached".into());
        }
        if !resp.status().is_success() {
            return Err(format!("Deezer returned {}", resp.status()).into());
        }

        let body: SearchResponse = resp.json().await?;
        if let Some(e) = body.error {
            // Quota exhaustion arrives as a 200 with an error object, so it has
            // to be checked explicitly or it looks like "no results".
            crate::heartbeat::rate_limited(
                crate::heartbeat::Worker::Artwork,
                format!("Deezer error: {e}"),
                None,
            );
            return Err(format!("Deezer error: {e}").into());
        }

        let Some(hit) = Self::best_hit(body.data, artist, title, album) else {
            return Ok(None);
        };

        let image_url =
            hit.album.as_ref().and_then(|a| a.cover_big.clone().or_else(|| a.cover_medium.clone()));
        let artist_image_url = hit
            .artist
            .as_ref()
            .and_then(|a| a.picture_big.clone().or_else(|| a.picture_medium.clone()));

        let found = TrackArtwork {
            image_url,
            artist_image_url,
            release_year: None, // search hits carry no date; the album endpoint would
            provider: "deezer",
        };
        Ok((!found.is_empty()).then_some(found))
    }
}

/// `/search/artist`'s body.
#[derive(Deserialize)]
struct ArtistSearch {
    #[serde(default)]
    data: Vec<ArtistHit>,
    #[serde(default)]
    error: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct ArtistHit {
    #[serde(default)]
    name: String,
    #[serde(default)]
    picture_xl: Option<String>,
    #[serde(default)]
    picture_big: Option<String>,
}

impl DeezerProvider {
    /// Deezer's picture of an artist, as a candidate for the picker.
    ///
    /// Its own search rather than the track search the artwork chain uses: the
    /// picker knows a name and nothing else. Hits are checked with
    /// `artist_matches`, and Deezer's placeholder — a URL with an empty hash,
    /// `/images/artist//…` — is not a picture of anybody.
    pub async fn artist_pictures(
        &self,
        name: &str,
    ) -> Result<Vec<String>, Box<dyn std::error::Error + Send + Sync>> {
        let resp = self
            .client
            .get("https://api.deezer.com/search/artist")
            .query(&[("q", name), ("limit", "10")])
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(format!("Deezer returned {}", resp.status()).into());
        }
        let body: ArtistSearch = resp.json().await?;
        if let Some(e) = body.error {
            return Err(format!("Deezer error: {e}").into());
        }
        Ok(artist_picture_urls(body.data, name))
    }
}

fn artist_picture_urls(hits: Vec<ArtistHit>, name: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for hit in hits {
        if !crate::sources::plex::artist_matches(&hit.name, name) {
            continue;
        }
        if let Some(url) = hit.picture_xl.or(hit.picture_big) {
            if !url.contains("/artist//") && !out.contains(&url) {
                out.push(url);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `/search/artist`: a near miss is not the artist, and Deezer's
    /// placeholder (an empty hash in the path) is not a picture.
    #[test]
    fn an_artist_search_keeps_real_pictures_of_the_right_artist() {
        let body: ArtistSearch = serde_json::from_value(serde_json::json!({ "data": [
            { "id": 1, "name": "The Marías",
              "picture_xl": "https://e-cdns-images.dzcdn.net/images/artist/abc/1000x1000-000000-80-0-0.jpg" },
            { "id": 2, "name": "The Marias",
              "picture_xl": "https://e-cdns-images.dzcdn.net/images/artist//1000x1000-000000-80-0-0.jpg" },
            { "id": 3, "name": "María Zardoya",
              "picture_xl": "https://e-cdns-images.dzcdn.net/images/artist/zzz/1000x1000.jpg" }
        ], "total": 3 }))
        .unwrap();
        let got = artist_picture_urls(body.data, "The Marías");
        assert_eq!(
            got,
            vec!["https://e-cdns-images.dzcdn.net/images/artist/abc/1000x1000-000000-80-0-0.jpg"
                .to_string()]
        );
    }

    #[test]
    fn the_query_is_plain_text_and_quote_free() {
        assert_eq!(
            DeezerProvider::query("The White Stripes", "Seven Nation Army"),
            "The White Stripes Seven Nation Army"
        );
        let q = DeezerProvider::query(r#"Guns N" Roses"#, r#"Don"t  Cry"#);
        assert!(!q.contains('"'), "{q}");
        assert!(!q.contains("artist:"), "{q}");
    }

    fn hit(artist: &str, title: &str, album: &str) -> SearchHit {
        SearchHit {
            title: title.into(),
            title_short: None,
            artist: Some(DeezerArtist {
                name: artist.into(),
                picture_medium: Some("pic".into()),
                picture_big: None,
            }),
            album: Some(DeezerAlbum {
                title: album.into(),
                cover_medium: Some(format!("cover of {album}")),
                cover_big: None,
            }),
        }
    }

    fn cover(h: Option<SearchHit>) -> Option<String> {
        h.and_then(|h| h.album).and_then(|a| a.cover_medium)
    }

    /// The reporter's own example (#106), as a plain search answers it.
    #[test]
    fn the_right_track_is_found_among_covers_and_editions() {
        let hits = || {
            vec![
                hit("Seven Nation Army Tribute", "Seven Nation Army", "Karaoke Hits"),
                hit("The White Stripes", "Seven Nation Army (Live)", "Under Blackpool Lights"),
                hit("The White Stripes", "Seven Nation Army (Remastered)", "Elephant (XX Edition)"),
                hit("The White Stripes", "Seven Nation Army", "Elephant"),
            ]
        };
        let got = DeezerProvider::best_hit(
            hits(),
            "The White Stripes",
            "Seven Nation Army",
            Some("Elephant"),
        );
        assert_eq!(cover(got).as_deref(), Some("cover of Elephant"));

        // Only an edition there: the suffix is not a different song.
        let only_remaster =
            vec![hit("The White Stripes", "Seven Nation Army (Remastered)", "Elephant")];
        assert!(DeezerProvider::best_hit(
            only_remaster,
            "the white stripes",
            "Seven Nation Army",
            None
        )
        .is_some());

        // But a live recording is.
        let only_live =
            vec![hit("The White Stripes", "Seven Nation Army (Live)", "Under Blackpool Lights")];
        assert!(DeezerProvider::best_hit(
            only_live,
            "The White Stripes",
            "Seven Nation Army",
            None
        )
        .is_none());
    }

    #[test]
    fn the_artist_is_a_hard_gate_with_the_primary_of_a_joint_credit_allowed() {
        let hits =
            vec![hit("Tribute Band", "Xtal", "Tributes"), hit("Aphex Twin", "Xtal", "SAW 85-92")];
        assert!(DeezerProvider::best_hit(hits, "Aphex Twin", "Xtal", None).is_some());
        let hits = vec![hit("Someone Else", "Xtal", "X")];
        assert!(DeezerProvider::best_hit(hits, "Aphex Twin", "Xtal", None).is_none());
        let hits = vec![hit("Calvin Harris", "We Found Love", "Talk That Talk")];
        assert!(DeezerProvider::best_hit(
            hits,
            "Calvin Harris feat. Rihanna",
            "We Found Love",
            None
        )
        .is_some());
        let hits = vec![hit("  aphex TWIN ", "XTAL", "X")];
        assert!(DeezerProvider::best_hit(hits, "Aphex Twin", "Xtal", None).is_some());
    }

    #[test]
    fn a_different_song_by_the_right_artist_is_not_an_answer() {
        let hits = vec![hit("Aphex Twin", "Ageispolis", "SAW 85-92")];
        assert!(DeezerProvider::best_hit(hits, "Aphex Twin", "Xtal", None).is_none());
    }

    #[test]
    fn release_suffixes_come_off_and_other_brackets_stay() {
        for (t, want) in [
            ("Seven Nation Army (Remastered)", "Seven Nation Army"),
            ("Seven Nation Army - 2011 Remaster", "Seven Nation Army"),
            ("Elephant [Deluxe Edition]", "Elephant"),
            ("Song (Mono Version) - Remastered 2009", "Song"),
            ("Song (Live)", "Song (Live)"),
            ("Song - Radio Edit", "Song - Radio Edit"),
            ("Song (Remix)", "Song (Remix)"),
            ("(Remastered)", "(Remastered)"),
            ("Love Song - Single Version", "Love Song"),
            ("Song (Explicit)", "Song"),
            ("Song [Clean]", "Song"),
            ("Song - Explicit", "Song"),
            ("Song (Explicit) [Deluxe Edition]", "Song"),
            ("Song (Remix) (Explicit)", "Song (Remix)"),
            ("Song (Clean Edit)", "Song (Clean Edit)"),
            ("Song (Clean Slate)", "Song (Clean Slate)"),
            ("Song (Cleaner)", "Song (Cleaner)"),
            ("Song - Cleaning Day", "Song - Cleaning Day"),
            ("(Explicit)", "(Explicit)"),
        ] {
            assert_eq!(without_release_suffix(t), want, "{t}");
        }
    }
}
