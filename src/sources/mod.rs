pub mod egress;
mod emby;
mod jellyfin;
pub mod lyrion;
pub mod mediabrowser;
pub mod mpd;
pub mod music_assistant;
mod navidrome;
pub mod plex;
pub mod plex_video;
pub mod roon;
#[cfg(test)]
pub(crate) mod stub;
pub mod upnp;
pub mod zones;

use crate::models::Play;
use async_trait::async_trait;
use std::any::Any;

#[async_trait]
pub trait MusicSource: Send + Sync {
    fn name(&self) -> &str;
    fn as_any_mut(&mut self) -> &mut dyn Any;
    async fn fetch_new_plays(
        &mut self,
        last_checked: u64,
    ) -> Result<Vec<Play>, Box<dyn std::error::Error>>;

    /// Whether this source has been told something changed since the last ask,
    /// and should be polled now rather than at its next interval.
    ///
    /// Defaults to false, which is every polled source: they have no way to
    /// know anything until they ask. Roon overrides it — its zone subscription
    /// rings the engine's bell and raises this, so a track change reaches the
    /// deck in about a second instead of up to five.
    ///
    /// A trait method with a default rather than a downcast, for the reason
    /// `ScrobbleSink::update_now_playing` is one: any push-shaped source has
    /// this concept, and the `Any` downcasting elsewhere is reserved for
    /// capabilities the traits genuinely cannot express. Consuming (`take`)
    /// rather than peeking is what stops one notification polling forever.
    fn take_wakeup(&mut self) -> bool {
        false
    }

    /// Adopt the owning user's scrobble threshold — how much of a track has to
    /// play before it is banked.
    ///
    /// The third defaulted trait method, and it follows the same rule as the
    /// first two: *any* session-shaped source has this concept, so it belongs on
    /// the trait rather than behind an `Any` downcast, and the default is a
    /// no-op for the sources that genuinely do not — a history walk is reading
    /// plays somebody else's software already decided were plays, and has no
    /// threshold of its own to apply.
    ///
    /// A setter rather than a constructor argument because the setting changes
    /// under a source that is already running, and rebuilding it to carry two
    /// numbers would throw away the per-session state machine that knows what
    /// has already been banked — which would re-scrobble whatever was mid-track.
    fn set_scrobble_threshold(&mut self, _threshold: crate::models::ScrobbleThreshold) {}
}

/// One picture a library holds, or can find, for an artist — a tile in the
/// picker.
///
/// `key` is what the library is asked for to get the bytes back, in that
/// server's own terms (a Plex path, a Jellyfin `item/Type/index`, a Subsonic
/// cover id). `remote` marks one that is already a public URL — a provider
/// image a server *found* rather than holds — which the browser loads itself.
#[derive(Debug, Clone, PartialEq)]
pub struct LibraryImage {
    pub key: String,
    pub remote: bool,
    /// The outside provider behind it, when the server says (TheAudioDB,
    /// fanart.tv, a Plex agent).
    pub provider: Option<String>,
    /// Whether the server itself is currently showing this one.
    pub selected: bool,
    pub width: Option<i64>,
    pub height: Option<i64>,
    /// A smaller public URL for the tile, when a remote one offers it.
    pub thumb: Option<String>,
}

/// Jellyfin and Emby share one client — they are one protocol with a prefix on
/// it, distinguished by [`mediabrowser::Flavour`]. They are deliberately *not*
/// two Rust types: the pipeline already dispatches on `user_sources.kind`
/// before it downcasts, so a second type would buy nothing and would mean two
/// copies of a state machine that took three attempts to get right.
pub use mediabrowser::{Flavour, MediaBrowserSource};
pub use navidrome::NavidromeSource;
pub use plex::PlexFilters;
pub use plex::PlexSource;
pub use roon::RoonSource;
pub use zones::StreamerSource;

/// Whether a kind is a player watched by its own task ([`StreamerSource`]),
/// rather than a server that is asked for its sessions.
pub fn is_player(kind: &str) -> bool {
    matches!(kind, "mpd" | "lyrion" | "music_assistant" | "upnp")
}

/// A failed request in words fit for Settings: the innermost cause, without
/// the address, which the reader typed and can see.
pub(crate) fn said(e: &reqwest::Error) -> String {
    if e.is_timeout() {
        return "It didn't answer in time".into();
    }
    let mut cause: &dyn std::error::Error = e;
    while let Some(next) = cause.source() {
        cause = next;
    }
    cause.to_string()
}

/// A response's body, refused past `max` bytes: a player on the network is
/// not trusted to stop.
pub(crate) async fn body_within(mut res: reqwest::Response, max: usize) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    while let Some(chunk) = res.chunk().await.map_err(|e| said(&e))? {
        if out.len() + chunk.len() > max {
            return Err("Its answer is too large".into());
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}
