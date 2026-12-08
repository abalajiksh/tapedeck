//! Where artwork and track metadata come from, in preference order.
//!
//! MusicBrainz used to be the only answer, which made it the bottleneck: its API
//! allows one request per second, so resolving artwork for a twenty-thousand
//! listen history takes the better part of a day, and most of those calls are
//! asking a public service for something the user already has on their own disk.
//!
//! The chain, cheapest and most accurate first:
//!
//! 1. **The user's own library** (Navidrome, Plex). Zero external calls, and it
//!    returns the artwork of *the actual file that was played* rather than a
//!    best guess at the release.
//! 2. **Local cache** — already handled inside the MusicBrainz client.
//! 3. **Deezer.** No auth, generous limits, good coverage of mainstream releases.
//! 4. **MusicBrainz / Cover Art Archive.** Last, for the things only it knows.
//!
//! Providers return *URLs*, never image bytes. Deezer's terms discourage
//! persisting their artwork, and library art needs the user's credentials to
//! fetch — so it's proxied on demand instead (`server/artwork.rs`).

pub mod bio;
pub mod deezer;
pub mod release_lookup;

use async_trait::async_trait;
use std::sync::atomic::{AtomicBool, Ordering};

// ── The switch on looking artwork up (#106) ──
//
// Two of them, and both must be on. `TAPEDECK_ARTWORK_LOOKUPS=off` is the
// operator's, read once at start and final for the process: for an instance
// whose address must not be seen asking Deezer or MusicBrainz anything. The
// Settings → Operations toggle is the admin's, stored as the app setting
// `artwork_lookups`, and read on every pass so it takes effect at once.
//
// Off stops every request to a third party for pictures — Deezer covers and
// portraits, Cover Art Archive lookups through MusicBrainz — and the portrait
// pass's searches of the users' own media servers. What needs no request at
// all (a library listen's own cover, a Cover Art Archive id already held)
// still fills in.

static ALLOWED_BY_ENV: AtomicBool = AtomicBool::new(true);

/// The app setting the Operations toggle writes. `off` is the only value
/// that means anything; absent is on.
pub const LOOKUPS_SETTING: &str = "artwork_lookups";

/// Set once, by `init_process`, from `Config::artwork_lookups`.
pub fn set_lookups_allowed_by_env(allowed: bool) {
    ALLOWED_BY_ENV.store(allowed, Ordering::Relaxed);
}

/// `TAPEDECK_ARTWORK_LOOKUPS` did not switch them off.
pub fn lookups_allowed_by_env() -> bool {
    ALLOWED_BY_ENV.load(Ordering::Relaxed)
}

/// Both switches are on. A database error reads as on: the setting only ever
/// turns lookups off, and a read that failed says nothing about it.
pub async fn lookups_enabled(db: &crate::db::Database) -> bool {
    lookups_allowed_by_env()
        && !matches!(
            db.get_app_setting(LOOKUPS_SETTING).await,
            Ok(Some(v)) if v.trim().eq_ignore_ascii_case("off")
        )
}

/// What a provider can tell us about one track.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct TrackArtwork {
    /// Cover image, ready to put in an `<img src>`. Either an external URL or a
    /// Tapedeck proxy path for library art the browser can't reach directly.
    pub image_url: Option<String>,
    /// Artist image, when the provider has one. MusicBrainz never does.
    pub artist_image_url: Option<String>,
    /// Release year, if the provider knows it — saves a separate lookup.
    pub release_year: Option<i32>,
    /// Which provider answered, for debugging and the inspect view.
    pub provider: &'static str,
}

impl TrackArtwork {
    pub fn is_empty(&self) -> bool {
        self.image_url.is_none() && self.artist_image_url.is_none() && self.release_year.is_none()
    }
}

#[async_trait]
pub trait ArtworkProvider: Send + Sync {
    fn name(&self) -> &'static str;

    /// Look up one track. `Ok(None)` means "not found here, try the next
    /// provider"; `Err` means the provider itself failed and the chain should
    /// still continue — a Deezer outage must not stop MusicBrainz answering.
    async fn lookup(
        &self,
        artist: &str,
        title: &str,
        album: Option<&str>,
    ) -> Result<Option<TrackArtwork>, Box<dyn std::error::Error + Send + Sync>>;
}

/// Try each provider in order, returning the first real answer.
///
/// A provider erroring is logged and skipped rather than aborting: the whole
/// point of a chain is that one source being down degrades quality, not
/// availability.
pub async fn resolve(
    providers: &[Box<dyn ArtworkProvider>],
    artist: &str,
    title: &str,
    album: Option<&str>,
) -> Option<TrackArtwork> {
    for p in providers {
        match p.lookup(artist, title, album).await {
            Ok(Some(found)) if !found.is_empty() => return Some(found),
            Ok(_) => continue,
            Err(e) => {
                tracing::debug!("{} lookup failed for {} - {}: {}", p.name(), artist, title, e);
                continue;
            }
        }
    }
    None
}
