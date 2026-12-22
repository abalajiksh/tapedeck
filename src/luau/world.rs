//! What a script may read: one member's whole history and everything attached
//! to it, in memory. `Database::script_world` fills it.
//!
//! In memory rather than behind queries because a script asks "how often had I
//! played this before?" once per listen: against an index in RAM that is a
//! binary search, and it can't be made to scan a table.

use std::collections::{BTreeMap, HashMap};

use serde_json::Value;

use crate::models::AudioQuality;

/// One listen, or one skip.
#[derive(Debug, Clone, Default)]
pub struct Listen {
    pub id: i64,
    pub at: i64,
    pub skipped: bool,
    pub title: String,
    /// The primary artist.
    pub artist: String,
    /// Everyone credited, the primary first.
    pub artists: Vec<String>,
    pub album: Option<String>,
    /// Whom the album is filed under.
    pub album_artist: Option<String>,
    pub track_number: Option<i64>,
    pub duration: Option<i64>,
    pub listened_ms: Option<i64>,
    pub shuffle: Option<bool>,
    pub quality: AudioQuality,
    pub medium: String,
    /// The standard score.
    pub standard: Option<f64>,
    pub source: String,
    pub client: Option<String>,
    pub service: Option<String>,
    pub player: Option<String>,
    pub chain_id: Option<i64>,
    pub variant_id: Option<i64>,
    pub context: Option<String>,
    pub company: Option<String>,
    pub genres: Vec<String>,
    pub year: Option<i64>,
    pub language: Option<String>,
    pub isrc: Option<String>,
    pub mbid_recording: Option<String>,
    pub mbid_release: Option<String>,
    pub mbid_release_group: Option<String>,
    pub mbid_work: Option<String>,
    pub session_id: Option<i64>,
    /// The tag of the pass that last scored it, and what it said.
    pub scored: Option<String>,
    pub custom: Option<f64>,
}

#[derive(Debug, Clone, Default)]
pub struct Sitting {
    pub id: i64,
    pub at: i64,
    pub end: i64,
    pub title: Option<String>,
    pub notes: Option<String>,
    pub duration: i64,
    pub context: Option<String>,
    pub chain_id: Option<i64>,
    pub updated_at: i64,
}

/// A piece of gear, a love, a note, a shelf entry: whatever has a date and
/// fields. The date is when it came to be, so `ctx.before` can leave out what
/// was not there yet.
#[derive(Debug, Clone)]
pub struct Thing {
    pub at: i64,
    pub fields: Value,
}

/// What a signal chain ran through, by (chain, variant).
#[derive(Debug, Clone, Default)]
pub struct Chain {
    pub id: i64,
    pub name: String,
    pub variant: Option<String>,
    pub context: String,
    /// Gear ids, in the order of the path.
    pub gear: Vec<i64>,
}

#[derive(Debug, Clone, Default)]
pub struct World {
    pub zone: Option<chrono_tz::Tz>,
    /// Oldest first.
    pub listens: Vec<Listen>,
    /// Oldest first, with the listens (by place in `listens`) of each.
    pub sittings: Vec<Sitting>,
    pub loves: Vec<Thing>,
    pub not_for_me: Vec<Thing>,
    pub notes: Vec<Thing>,
    pub gear: Vec<Thing>,
    pub shelf: Vec<Thing>,
    pub crate_: Vec<Thing>,
    pub chains: HashMap<(i64, Option<i64>), Chain>,
    /// Sittings, albums and artists already scored: `(kind, key)` to the tag,
    /// and for a sitting the `updated_at` it was scored at.
    pub scored: HashMap<(String, String), (String, i64)>,
    pub index: Index,
}

/// Where each thing's listens are, in playing order. Skips are in `skips` and
/// nowhere else: they are never counted.
#[derive(Debug, Clone, Default)]
pub struct Index {
    pub all: Vec<u32>,
    pub skips: Vec<u32>,
    pub tracks: HashMap<String, Vec<u32>>,
    pub albums: BTreeMap<String, Vec<u32>>,
    pub artists: BTreeMap<String, Vec<u32>>,
    pub genres: HashMap<String, Vec<u32>>,
    pub sittings: HashMap<i64, Vec<u32>>,
}

/// The keys loves use (`Database::match_key`), so `listen.track.key` finds a
/// love however two players spelled the song.
pub fn track_key(artist: &str, title: &str) -> String {
    crate::db::Database::match_key("recording", artist, title)
}
pub fn album_key(artist: &str, album: &str) -> String {
    crate::db::Database::match_key("release", artist, album)
}
pub fn artist_key(name: &str) -> String {
    crate::db::Database::match_key("artist", "", name)
}

impl Listen {
    pub fn track_key(&self) -> String {
        track_key(&self.artist, &self.title)
    }
    pub fn filed_under(&self) -> &str {
        self.album_artist.as_deref().unwrap_or(&self.artist)
    }
    pub fn album_key(&self) -> Option<String> {
        self.album.as_deref().map(|a| album_key(self.filed_under(), a))
    }
}

impl World {
    /// Put the listens in order and note where everything is.
    pub fn index(mut self) -> World {
        self.listens.sort_by_key(|l| (l.at, l.id));
        self.sittings.sort_by_key(|s| (s.at, s.id));
        let mut x = Index::default();
        for (i, l) in self.listens.iter_mut().enumerate() {
            let i = i as u32;
            if l.artists.is_empty() {
                l.artists.push(l.artist.clone());
            }
            if l.skipped {
                x.skips.push(i);
                continue;
            }
            x.all.push(i);
            x.tracks.entry(l.track_key()).or_default().push(i);
            if let Some(k) = l.album_key() {
                x.albums.entry(k).or_default().push(i);
            }
            let mut keys: Vec<String> = l.artists.iter().map(|a| artist_key(a)).collect();
            keys.sort();
            keys.dedup();
            for k in keys {
                x.artists.entry(k).or_default().push(i);
            }
            for g in &l.genres {
                x.genres.entry(g.to_lowercase()).or_default().push(i);
            }
            if let Some(s) = l.session_id {
                x.sittings.entry(s).or_default().push(i);
            }
        }
        self.index = x;
        self
    }

    pub fn zone(&self) -> chrono_tz::Tz {
        self.zone.unwrap_or(chrono_tz::UTC)
    }
}
