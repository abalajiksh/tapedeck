use super::egress::Egress;
use crate::models::{AudioQuality, Play, ScrobbleThreshold};
use crate::sources::plex_video::{
    chapter_at, concert_title, folder_artist, tracklist, video_kind, PlexChapter, VideoKind,
};
use crate::sources::MusicSource;
use async_trait::async_trait;
use reqwest::Client;
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::HashMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tracing::{debug, info, warn};

// ==================== Deserialization Helpers ====================

fn deserialize_u64_flexible<'de, D>(deserializer: D) -> Result<Option<u64>, D::Error>
where
    D: Deserializer<'de>,
{
    use serde::de::{self, Visitor};
    struct U64Visitor;
    impl<'de> Visitor<'de> for U64Visitor {
        type Value = Option<u64>;
        fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
            formatter.write_str("a u64 as either a number or a string")
        }
        fn visit_u64<E>(self, value: u64) -> Result<Self::Value, E>
        where
            E: de::Error,
        {
            Ok(Some(value))
        }
        fn visit_i64<E>(self, value: i64) -> Result<Self::Value, E>
        where
            E: de::Error,
        {
            Ok(Some(value as u64))
        }
        fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
        where
            E: de::Error,
        {
            value.parse::<u64>().map(Some).map_err(de::Error::custom)
        }
        fn visit_none<E>(self) -> Result<Self::Value, E>
        where
            E: de::Error,
        {
            Ok(None)
        }
        fn visit_unit<E>(self) -> Result<Self::Value, E>
        where
            E: de::Error,
        {
            Ok(None)
        }
    }
    deserializer.deserialize_any(U64Visitor)
}

fn deserialize_i32_flexible<'de, D>(deserializer: D) -> Result<Option<i32>, D::Error>
where
    D: Deserializer<'de>,
{
    use serde::de::{self, Visitor};
    struct I32Visitor;
    impl<'de> Visitor<'de> for I32Visitor {
        type Value = Option<i32>;
        fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
            formatter.write_str("an i32 as either a number or a string")
        }
        fn visit_i64<E>(self, value: i64) -> Result<Self::Value, E>
        where
            E: de::Error,
        {
            Ok(Some(value as i32))
        }
        fn visit_u64<E>(self, value: u64) -> Result<Self::Value, E>
        where
            E: de::Error,
        {
            Ok(Some(value as i32))
        }
        fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
        where
            E: de::Error,
        {
            value.parse::<i32>().map(Some).map_err(de::Error::custom)
        }
        fn visit_none<E>(self) -> Result<Self::Value, E>
        where
            E: de::Error,
        {
            Ok(None)
        }
        fn visit_unit<E>(self) -> Result<Self::Value, E>
        where
            E: de::Error,
        {
            Ok(None)
        }
    }
    deserializer.deserialize_any(I32Visitor)
}

// ==================== Unified Track Structure ====================

#[derive(Debug, Clone)]
pub struct PlexTrack {
    pub title: String,
    pub artist: String,
    pub track_artist: Option<String>,
    pub album: Option<String>,
    pub duration: Option<u64>,
    pub view_offset: Option<u64>,
    pub rating_key: String,
    pub parent_rating_key: Option<String>,
    pub grandparent_rating_key: Option<String>,
    pub session_key: Option<String>,
    pub viewed_at: Option<u64>,
    /// When a live play **started**, set as it is banked: the moment it counted
    /// less how far into the track it was. A listen's timestamp is when the
    /// play began (the API document, Last.fm and ListenBrainz all mean that),
    /// and stamping the moment it crossed put every Plex listen half a track
    /// late. History rows have `viewed_at` instead.
    pub started_at: Option<u64>,
    /// Audio quality extracted from Plex Media/Stream metadata
    pub audio_quality: Option<AudioQuality>,
    /// Plex account name (from the session's `User` element). None for
    /// history-derived tracks, which carry `plex_account_id` instead.
    pub plex_user: Option<String>,
    /// Plex account id, present only on history rows. This is the history
    /// path's half of per-user isolation: `validate_session` gates live
    /// sessions on the account *name*, and for a long time nothing gated
    /// history at all, so every play by every member of a Plex Home was
    /// attributed to whichever user's source row happened to walk it.
    pub plex_account_id: Option<i64>,
    /// Plex's own id for a *play event*, present only on history rows. It is
    /// the one stable key a re-walked history entry keeps, so it becomes the
    /// `source_id` — the old suffix was the poll's wall clock, which made every
    /// walk of the same 50 rows look like 50 new plays to `Database::exists`.
    pub history_key: Option<String>,
    /// The player this came off, when it came from a live session.
    ///
    /// A Plex listen carries no submitting token, so three of the four rungs of
    /// the chain ladder can never match and every one of them landed with no
    /// signal chain at all. The `Player` element is the missing evidence: it
    /// maps onto `devices` exactly, which makes the device rung reachable.
    /// History rows have no player — nothing is playing by then.
    pub player: Option<PlexPlayer>,
    /// Whether the player said it was anything but `playing` (paused or
    /// buffering) when this was read. Live sessions only; the deck holds its
    /// clock while it is set. History rows are never paused.
    pub paused: bool,
    /// Set when this came off a video (#161): a concert's chapter, or a music
    /// video. Its listen is filed under `plex-video-…` and scored as video.
    pub video: Option<VideoKind>,
    /// A concert chapter's place in its tracklist.
    pub track_number: Option<i32>,
}

/// An account on the Plex server — the server owner plus any managed or shared
/// users. `id` is Plex's own account id; sessions are matched on `name`, which
/// is what the `User` element on a session carries.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct PlexAccount {
    pub id: i64,
    pub name: String,
}

/// The playing device, reduced to what `devices` stores.
#[derive(Debug, Clone)]
pub struct PlexPlayer {
    pub machine_id: String,
    pub name: Option<String>,
    pub platform: Option<String>,
    pub product: Option<String>,
}

/// Are these two spellings of the same artist?
///
/// Delegates to `db::artist_matches` so there is exactly one answer to this in
/// the codebase — this used to be a second, subtly different implementation.
pub fn artist_matches(a: &str, b: &str) -> bool {
    crate::db::artist_matches(a, b)
}

/// Does this track credit already name `artist`?
///
/// Substring rather than equality, because the overlapping case is a credit
/// like "Anirudh Ravichander & Shruti Haasan" on a record whose artist is
/// "Anirudh Ravichander" — he directed it and sang this one. Bounded to whole
/// names so "Karthik" doesn't match inside "Karthika".
fn credit_includes(credit: &str, artist: &str) -> bool {
    let (credit, artist) = (credit.trim().to_lowercase(), artist.trim().to_lowercase());
    if artist.is_empty() {
        return false;
    }
    credit.match_indices(&artist).any(|(i, m)| {
        let before = credit[..i].chars().next_back();
        let after = credit[i + m.len()..].chars().next();
        let boundary = |c: Option<char>| c.is_none_or(|c| !c.is_alphanumeric());
        boundary(before) && boundary(after)
    })
}

impl PlexTrack {
    fn from_session(s: SessionMetadata) -> Option<Self> {
        let audio_quality = Self::extract_quality(&s);

        Some(Self {
            title: s.title?,
            artist: s.grandparent_title.unwrap_or_else(|| "Unknown".to_string()),
            track_artist: s.original_title,
            album: s.parent_title,
            duration: s.duration,
            view_offset: s.view_offset,
            rating_key: s.rating_key?,
            parent_rating_key: s.parent_rating_key,
            grandparent_rating_key: s.grandparent_rating_key,
            session_key: s.session_key,
            viewed_at: None,
            started_at: None,
            audio_quality,
            plex_user: s.user.as_ref().and_then(|u| u.title.clone()),
            plex_account_id: None,
            history_key: None,
            // No machineIdentifier means nothing stable to key a device on, so
            // the listen keeps its old behaviour rather than getting a device
            // row that a rename or reconnect would orphan.
            player: s.player.as_ref().and_then(|p| {
                p.machine_identifier.clone().map(|machine_id| PlexPlayer {
                    machine_id,
                    name: p.title.clone(),
                    // "Linux" is more use on a device list than "Linux" the
                    // platform, but Plex only sends `device` on some clients.
                    platform: p.device.clone().or_else(|| p.platform.clone()),
                    product: p.product.clone(),
                })
            }),
            paused: false,
            video: None,
            track_number: None,
        })
    }

    fn from_history(h: HistoryTrack) -> Option<Self> {
        Some(Self {
            title: h.title?,
            artist: h.artist.unwrap_or_else(|| "Unknown".to_string()),
            track_artist: h.track_artist,
            history_key: h.history_key,
            album: h.album,
            duration: h.duration,
            view_offset: None,
            rating_key: h.rating_key?,
            parent_rating_key: h.parent_rating_key,
            grandparent_rating_key: h.grandparent_rating_key,
            session_key: None,
            viewed_at: h.viewed_at,
            started_at: None,
            audio_quality: None,
            plex_user: None,
            plex_account_id: h.account_id,
            player: None,
            paused: false,
            video: None,
            track_number: None,
        })
    }

    fn extract_quality(session: &SessionMetadata) -> Option<AudioQuality> {
        let media = session.media.as_ref()?.first()?;

        let audio_stream = media
            .part
            .as_ref()
            .and_then(|parts| parts.first())
            .and_then(|part| part.stream.as_ref())
            .and_then(|streams| {
                // A video carries several audio tracks (TrueHD Atmos, AC3,
                // LPCM …); the one playing is marked `selected`.
                let mut audio = streams.iter().filter(|s| s.stream_type == Some(2));
                audio.clone().find(|s| s.is_selected()).or_else(|| audio.next())
            });

        let codec =
            audio_stream.and_then(|s| s.codec.clone()).or_else(|| media.audio_codec.clone());

        let bitrate = audio_stream.and_then(|s| s.bitrate).or(media.bitrate);

        let sample_rate = audio_stream.and_then(|s| s.sampling_rate);
        let bit_depth = audio_stream.and_then(|s| s.bit_depth);
        let channels = audio_stream.and_then(|s| s.channels).or(media.audio_channels);

        let container = media.container.clone();
        let (mut codec, mut bitrate, mut sample_rate, mut bit_depth, mut channels) =
            (codec, bitrate, sample_rate, bit_depth, channels);

        let (is_transcoded, delivery_codec, delivery_bitrate, transcode_reason) =
            if let Some(ref tc) = session.transcode_session {
                let tc_codec = tc.audio_codec.clone();
                // Plex says what it did with the audio. Older servers don't,
                // and then a codec that changed is the only sign.
                let is_tc = match tc.audio_decision.as_deref() {
                    Some(d) => d == "transcode",
                    None => tc_codec.as_deref() != codec.as_deref(),
                };
                // While it transcodes, the session's stream describes what
                // comes *out* (Plex Web: AAC 2.0 at 256 kbps from a FLAC or
                // a TrueHD Atmos track, captures 2026-12-17). That is the
                // delivery; the source is `sourceAudioCodec`, and its rate and
                // depth are unknown here until the item itself is read.
                let describes_output =
                    is_tc && audio_stream.and_then(|s| s.decision.as_deref()) == Some("transcode");
                let delivered_bitrate = describes_output.then_some(bitrate).flatten();
                if describes_output {
                    codec = tc.source_audio_codec.clone();
                    (bitrate, sample_rate, bit_depth, channels) = (None, None, None, None);
                } else if is_tc && tc.source_audio_codec.is_some() {
                    codec = tc.source_audio_codec.clone();
                }
                let reason = if is_tc {
                    tc.transcode_hw_requested
                        .map(|_| "server_transcode".to_string())
                        .or_else(|| Some("bandwidth".to_string()))
                } else {
                    None
                };
                (
                    Some(is_tc),
                    if is_tc { tc_codec } else { None },
                    if is_tc { delivered_bitrate } else { None },
                    reason,
                )
            } else {
                (Some(false), None, None, None)
            };

        if codec.is_none() && bitrate.is_none() && sample_rate.is_none() {
            return None;
        }

        let mut quality = AudioQuality {
            codec,
            bitrate,
            sample_rate,
            bit_depth: bit_depth.map(|b| b as i16),
            channels: channels.map(|c| c as i16),
            container,
            delivery_codec,
            delivery_bitrate,
            is_transcoded,
            transcode_reason,
            ..Default::default()
        };

        quality.classify_codec();
        quality.compute_score();
        Some(quality)
    }

    /// A transcoded play's quality with the source filled in from the item's
    /// own selected stream: what was sent stays, what was played is the file.
    fn with_source(delivered: Option<AudioQuality>, source: &AudioQuality) -> AudioQuality {
        let mut q = source.clone();
        if let Some(d) = delivered {
            q.is_transcoded = d.is_transcoded;
            q.delivery_codec = d.delivery_codec;
            q.delivery_bitrate = d.delivery_bitrate;
            q.transcode_reason = d.transcode_reason;
        }
        q.classify_codec();
        q.compute_score();
        q
    }

    pub fn to_play(&self, source_id_suffix: &str) -> Play {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
        let timestamp = self.viewed_at.or(self.started_at).unwrap_or(now);
        // A history row carries Plex's own play-event id, which is stable
        // across walks; a live row has only the caller's suffix.
        let source_id = match (&self.history_key, self.video) {
            (Some(hk), _) => format!("{}{}", crate::db::PLEX_HISTORY_PREFIX, hk),
            (None, Some(_)) => {
                format!(
                    "{}{}-{}",
                    crate::scoring::VIDEO_SOURCE_PREFIX,
                    self.rating_key,
                    source_id_suffix
                )
            }
            (None, None) => format!("plex-{}-{}", self.rating_key, source_id_suffix),
        };

        // Plex gives two attributions and they are not the same question.
        // `grandparentTitle` is the record's artist — for a film soundtrack the
        // music director — and `originalTitle` is who performed this track.
        // Both are real credits and both are wanted; what was happening instead
        // is that the live path took one and the history path the other, so the
        // same play landed twice under two names and MusicBrainz then resolved
        // those to two different recordings.
        //
        // The record's artist is primary: it is how the album is filed, and it
        // keeps one row per record rather than one per performer combination.
        //
        // **Unless the record has no artist.** "Various Artists" is not an
        // artist — it is a placeholder that means *look at the track*. A
        // compilation files every track under it, so taking it as primary
        // recorded all of "Do You Like Brahms?" as Various Artists instead of
        // Punch and Kim Na Young, which is strictly worse than what it
        // replaced. The rule is "the record's artist wins", and a placeholder
        // is the case where there isn't one.
        //
        // These two are *not* disjoint roles. A music director routinely sings
        // on their own soundtrack, so the same person can be both the record's
        // artist and a performer on some of its tracks. Nothing here labels a
        // role for that reason — the credit is a list of everyone named, in
        // record-artist-first order, and `credit_includes` keeps a name from
        // appearing twice when the two overlap.
        //
        // Deliberately not asked of MusicBrainz. Its coverage for this
        // repertoire is empty (no composer relations at all on the recordings
        // checked) and its artist credits disagree with themselves, sometimes
        // listing the director, sometimes the singers, sometimes both — with
        // duplicate recordings for each. Plex already knows, for free.
        //
        // `originalTitle` is one string, and Plex joins a multi-valued artist
        // tag with a **bare `;`** ("Ilse Varga;Tomas Brandt", media lab
        // 2026-11-21). Kept whole, that string became one "artist" and the
        // co-artists were lost, so it is cut on the separators ingest already
        // honours (`db::split_credit`: `;`, " feat. ", " / " …, never `&` or
        // `,`, which are inside real names).
        let performers: Vec<String> = self
            .track_artist
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(crate::db::split_credit)
            .unwrap_or_default();

        let (primary, artists) = match performers.first() {
            // A compilation has no artist of its own, so the performer is it.
            // Keeping the placeholder in the credit would only assert that the
            // record is a compilation, which the album already says.
            Some(first) if crate::db::is_various_artists(&self.artist) => {
                (first.clone(), performers.clone())
            }
            // The performers already name the record's artist — the common case
            // when a music director sings on their own soundtrack, which
            // Anirudh Ravichander, Ilaiyaraaja, Harris Jayaraj and A. R. Rahman
            // all do. The credit is then simply the fuller one, and listing
            // them separately would repeat a name.
            Some(_) if performers.iter().any(|p| credit_includes(p, &self.artist)) => {
                (self.artist.clone(), performers.clone())
            }
            Some(_) => {
                let mut all = vec![self.artist.clone()];
                all.extend(performers.iter().cloned());
                (self.artist.clone(), all)
            }
            None => (self.artist.clone(), vec![self.artist.clone()]),
        };

        Play {
            title: self.title.clone(),
            // Decided above, never `artists.first()`. The credit list can
            // legitimately start with the fuller performer string when the two
            // overlap, and deriving the primary from it would put the whole
            // combination in `artist` — the fragmentation this exists to stop.
            artist: primary,
            artists: if artists.is_empty() { None } else { Some(artists) },
            album: self.album.clone(),
            timestamp,
            duration: self.duration.map(|d| d / 1000),
            track_number: self.track_number,
            mbid_artist: None,
            mbid_release: None,
            mbid_release_group: None,
            mbid_release_track: None,
            mbid_work: None,
            mbid_album_artist: None,
            // `grandparentTitle`: the record's artist, "Various Artists" on a
            // compilation — what the album is filed under, whoever performed.
            album_artist: Some(self.artist.clone()).filter(|a| !a.trim().is_empty()),
            mbid_recording: None,
            caa_id: None,
            caa_release_mbid: None,
            isrc: None,
            heard: Default::default(),
            source_id,
            source_name: "Plex".to_string(),
        }
    }
}

// ==================== Plex API Response Structures ====================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct SessionsResponse {
    pub media_container: SessionsContainer,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct SessionsContainer {
    #[serde(default)]
    pub metadata: Vec<SessionMetadata>,
}

/// One of an item's `Guid` entries.
#[derive(Debug, Deserialize, Clone)]
pub struct PlexGuid {
    pub id: String,
}

/// The MusicBrainz id among an item's GUIDs, if Plex has one.
pub(crate) fn mbid_guid(guids: &[PlexGuid]) -> Option<String> {
    guids
        .iter()
        .filter_map(|g| g.id.strip_prefix("mbid://"))
        .map(str::trim)
        .find(|id| id.len() == 36 && id.chars().all(|c| c.is_ascii_hexdigit() || c == '-'))
        .map(str::to_string)
}

/// What Plex's GUIDs say about a listen, from its track, album and artist.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PlexMusicBrainz {
    pub release_track: Option<String>,
    pub release: Option<String>,
    pub album_artist: Option<String>,
}

impl PlexMusicBrainz {
    /// Fill the blanks on a play; never overwrite an id something else gave.
    pub fn apply(&self, play: &mut Play) {
        if play.mbid_release_track.is_none() {
            play.mbid_release_track = self.release_track.clone();
        }
        if play.mbid_release.is_none() {
            play.mbid_release = self.release.clone();
        }
        if play.mbid_album_artist.is_none() {
            play.mbid_album_artist = self.album_artist.clone().map(|id| vec![id]);
        }
    }
}

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct SessionMetadata {
    #[serde(rename = "type")]
    pub media_type: Option<String>,
    /// `clip` on an Other Videos item, `musicVideo` on a music video (#161).
    pub subtype: Option<String>,
    /// Plex's own id. A music video's is its file URL, whose folder is the
    /// artist.
    pub guid: Option<String>,
    /// Only on an item read with `includeChapters=1`; sessions carry none.
    #[serde(rename = "Chapter", default)]
    pub chapters: Vec<PlexChapter>,
    /// Outside ids Plex matched the item to. A file tagged with MusicBrainz
    /// ids lists them as `mbid://<uuid>`: on a **track** that is the
    /// *release-track* id, on an album the release, on an artist the artist
    /// (Plex 1.43.5, media lab 2026-11-21). See [`PlexSource::musicbrainz_ids`].
    #[serde(rename = "Guid", default)]
    pub guids: Vec<PlexGuid>,
    pub title: Option<String>,
    pub parent_title: Option<String>,
    pub grandparent_title: Option<String>,
    pub original_title: Option<String>,
    pub rating_key: Option<String>,
    pub parent_rating_key: Option<String>,
    pub grandparent_rating_key: Option<String>,
    pub library_section_title: Option<String>,
    /// Art path Plex itself reports, e.g. `/library/metadata/55821/thumb/1699`.
    /// A track usually has none of its own and inherits the album's, which is
    /// what `parent_thumb` carries.
    pub thumb: Option<String>,
    pub parent_thumb: Option<String>,
    #[serde(deserialize_with = "deserialize_u64_flexible", default)]
    pub duration: Option<u64>,
    #[serde(deserialize_with = "deserialize_u64_flexible", default)]
    pub view_offset: Option<u64>,
    pub session_key: Option<String>,
    #[serde(rename = "Player")]
    pub player: Option<Player>,
    #[serde(rename = "User")]
    pub user: Option<User>,
    #[serde(rename = "Media", default)]
    pub media: Option<Vec<PlexMedia>>,
    #[serde(rename = "TranscodeSession")]
    pub transcode_session: Option<TranscodeSession>,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Player {
    pub state: Option<String>,
    /// The player's own name — "fedora.fritz.box", "Living Room".
    pub title: Option<String>,
    /// The app: "Plexamp", "Plex for Android", "Plex Web".
    pub product: Option<String>,
    /// Stable per-player id, and the natural `devices.machine_id`.
    pub machine_identifier: Option<String>,
    pub platform: Option<String>,
    /// Hardware descriptor — "Linux", "iPhone", "Windows".
    pub device: Option<String>,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct User {
    pub title: Option<String>,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct PlexMedia {
    #[serde(deserialize_with = "deserialize_i32_flexible", default)]
    pub bitrate: Option<i32>,
    pub audio_codec: Option<String>,
    #[serde(deserialize_with = "deserialize_i32_flexible", default)]
    pub audio_channels: Option<i32>,
    pub container: Option<String>,
    #[serde(rename = "Part", default)]
    pub part: Option<Vec<PlexPart>>,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct PlexPart {
    pub container: Option<String>,
    #[serde(rename = "Stream", default)]
    pub stream: Option<Vec<PlexStream>>,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct PlexStream {
    #[serde(deserialize_with = "deserialize_i32_flexible", default)]
    pub stream_type: Option<i32>,
    /// Where an independently streamable stream can be fetched from, e.g.
    /// `/library/streams/1`. The spec's words, and it is how a lyric stream is
    /// read — `streamType == 4` says one is *there*, this says where.
    pub key: Option<String>,
    pub codec: Option<String>,
    #[serde(deserialize_with = "deserialize_i32_flexible", default)]
    pub bitrate: Option<i32>,
    #[serde(deserialize_with = "deserialize_i32_flexible", default)]
    pub channels: Option<i32>,
    #[serde(deserialize_with = "deserialize_i32_flexible", default)]
    pub sampling_rate: Option<i32>,
    #[serde(deserialize_with = "deserialize_i32_flexible", default)]
    pub bit_depth: Option<i32>,
    /// The audio track playing, among a video's several. `true` in JSON, `1`
    /// in XML: kept loose so an odd spelling costs the field, not the session.
    #[serde(default)]
    pub selected: Option<serde_json::Value>,
    /// `transcode`, `copy` or `directplay`, on a session's stream.
    pub decision: Option<String>,
}

impl PlexStream {
    fn is_selected(&self) -> bool {
        match &self.selected {
            Some(serde_json::Value::Bool(b)) => *b,
            Some(serde_json::Value::Number(n)) => n.as_i64() == Some(1),
            Some(serde_json::Value::String(s)) => s == "1" || s == "true",
            _ => false,
        }
    }
}

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct TranscodeSession {
    pub audio_codec: Option<String>,
    /// What the file's audio was before Plex re-encoded it.
    pub source_audio_codec: Option<String>,
    /// `transcode` or `copy`.
    pub audio_decision: Option<String>,
    #[serde(deserialize_with = "deserialize_i32_flexible", default)]
    pub audio_channels: Option<i32>,
    pub transcode_hw_requested: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct LibrariesResponse {
    pub media_container: LibrariesContainer,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct LibrariesContainer {
    #[serde(default)]
    pub directory: Vec<Library>,
}

#[derive(Debug, Deserialize, Clone)]
pub struct Library {
    /// The section id, which is what addresses it: `/library/sections/{key}/…`.
    /// `default` because every other reader of this struct wants only the
    /// title, and a Plex that somehow omitted it should not fail the whole
    /// library list.
    #[serde(default)]
    pub key: String,
    pub title: String,
    #[serde(rename = "type")]
    pub collection_type: String,
}

// ==================== Playlist push ====================

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct MetadataResponse<T> {
    media_container: MetadataContainer<T>,
}

#[derive(Deserialize)]
struct MetadataContainer<T> {
    #[serde(rename = "Metadata", default = "Vec::new")]
    metadata: Vec<T>,
}

/// A track as a search, a section listing and `/library/metadata` each give it.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PushTrack {
    #[serde(rename = "type", default)]
    kind: Option<String>,
    #[serde(default)]
    rating_key: Option<String>,
    #[serde(default)]
    title: Option<String>,
    /// A track's artist. `originalTitle` is the per-track credit and wins where
    /// it exists, for the same reason the ingest path keeps it: on a
    /// compilation `grandparentTitle` is "Various Artists".
    #[serde(default)]
    grandparent_title: Option<String>,
    #[serde(default)]
    original_title: Option<String>,
    #[serde(default)]
    parent_title: Option<String>,
    /// A number here, though `/library/sections` spells the same key a string.
    #[serde(rename = "librarySectionID", default)]
    library_section_id: Option<serde_json::Value>,
}

impl PushTrack {
    fn candidate(self) -> Option<crate::playlists::Candidate> {
        Some(crate::playlists::Candidate {
            id: self.rating_key?,
            title: self.title?,
            artist: self
                .original_title
                .filter(|s| !s.trim().is_empty())
                .or(self.grandparent_title)
                .unwrap_or_default(),
            album: self.parent_title,
            library_id: match self.library_section_id {
                Some(serde_json::Value::Number(n)) => Some(n.to_string()),
                Some(serde_json::Value::String(s)) => Some(s),
                _ => None,
            },
        })
    }
}

// ==================== History Track ====================

#[derive(Debug)]
struct HistoryTrack {
    media_type: Option<String>,
    viewed_at: Option<u64>,
    history_key: Option<String>,
    title: Option<String>,
    artist: Option<String>,
    album: Option<String>,
    track_artist: Option<String>,
    duration: Option<u64>,
    rating_key: Option<String>,
    parent_rating_key: Option<String>,
    grandparent_rating_key: Option<String>,
    /// Plex's own account id for whoever played this — the *only* thing on a
    /// history row that says whose listen it was. A live session carries a
    /// `User` element with a name; a history row carries this number instead,
    /// and nothing else. Without it the history path cannot tell one member of
    /// a Plex Home from another. See `accounts_allow`.
    account_id: Option<i64>,
    /// `librarySectionID`: which library the track is in, by section key. A
    /// history row names its library only by this number, so the library
    /// filters resolve it through `PlexSource::libraries` (#70).
    library_section_id: Option<String>,
}

// ==================== Session Tracking ====================

#[derive(Debug, Clone)]
struct SessionState {
    rating_key: String,
    last_seen: u64,
    scrobbled: bool,
    /// The track itself, so the one that just got displaced can be written as a
    /// skip. Held here because by the time Plex reports a new `ratingKey` the
    /// old item is gone from the payload — this map is the only thing that
    /// still knows what was playing a poll ago.
    track: PlexTrack,
    /// Previous playhead, in ms. A track on repeat keeps the same `sessionKey`
    /// *and* the same `ratingKey`, so the only evidence that it started over is
    /// the playhead jumping backwards — see `process_live_track`.
    last_offset: u64,
}

// ==================== Filter Configuration ====================

#[derive(Debug, Clone, Default)]
pub struct PlexFilters {
    pub users_allow: Vec<String>,
    /// `users_allow` resolved to Plex account ids, filled by `initialize`.
    ///
    /// It exists because the two endpoints identify a listener differently: a
    /// session says `User title="Colin"`, a history row says
    /// `accountID="777942758"` and carries no name at all. One allow-list
    /// expressed in the name-space of the source config therefore has to be
    /// translated once, at connect, into the number-space history speaks.
    pub accounts_allow: Vec<i64>,
    pub users_block: Vec<String>,
    pub devices_allow: Vec<String>,
    pub devices_block: Vec<String>,
    pub libraries_allow: Vec<String>,
    pub libraries_block: Vec<String>,
    /// "Count music videos" (#161): concerts with named chapters and music
    /// videos become listens. Off unless the owner turns it on.
    pub music_videos: bool,
}

/// Does a library, lowercased, pass the allow and block lists? A block always
/// wins; an empty allow list allows everything.
fn library_passes(filters: &PlexFilters, library: &str) -> bool {
    if filters.libraries_block.iter().any(|b| b == library) {
        return false;
    }
    filters.libraries_allow.is_empty() || filters.libraries_allow.iter().any(|a| a == library)
}

/// Why a session's player is filtered out by the device lists, if it is.
///
/// A player answers to any of the names Plex gives it — its own name
/// ("Living Room"), the app ("Plexamp"), the platform ("Chrome") or the
/// hardware ("iPhone") — since the Sources panel asks for "a device" and people
/// write whichever of those they see. A block on any of them wins. With an
/// allow list set, a session that names no player is refused (#70).
fn device_filtered_out(filters: &PlexFilters, player: Option<&Player>) -> Option<String> {
    if filters.devices_allow.is_empty() && filters.devices_block.is_empty() {
        return None;
    }
    let names: Vec<String> = player
        .map(|p| {
            [&p.title, &p.product, &p.platform, &p.device]
                .into_iter()
                .filter_map(|n| n.as_deref())
                .map(|n| n.trim().to_lowercase())
                .filter(|n| !n.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let shown = || names.first().cloned().unwrap_or_else(|| "unknown".into());
    if let Some(hit) = names.iter().find(|n| filters.devices_block.contains(n)) {
        return Some(format!("Device in block list: {hit}"));
    }
    if !filters.devices_allow.is_empty() && !names.iter().any(|n| filters.devices_allow.contains(n))
    {
        return Some(format!("Device not in allow list: {}", shown()));
    }
    None
}

// ==================== Main Plex Source ====================

pub struct PlexSource {
    url: String,
    token: String,
    client: Client,
    egress: Egress,
    filters: PlexFilters,
    session_states: HashMap<String, SessionState>,
    libraries: Vec<Library>,
    /// When the history endpoint was last walked. Sessions are polled every few
    /// seconds so the deck is live; history is a much heavier request and only
    /// exists to catch plays that finished between polls, which at this cadence
    /// is close to nothing. Throttled separately rather than tied to the caller.
    last_history_at: u64,
    /// Newest `viewedAt` any history walk has returned, which is where the next
    /// one resumes from. `None` until the first walk, so a cold start still
    /// sweeps the full window. See [`history_window_floor`].
    history_seen_through: Option<u64>,
    /// `rating_key` -> when the live path last emitted a scrobble for it.
    ///
    /// The history endpoint re-reports plays the live path already caught, and
    /// it reports them *differently*: Plex omits `originalTitle` there, so a
    /// compilation track that played as "Punch" comes back as "Various
    /// Artists". Neither dedup in `save_scrobble` catches that — `source_id`
    /// carried the poll's wall clock so it never matched, and `fuzzy_exists`
    /// keys on the artist, which is the very field that differs. The result was
    /// two rows per play, one with quality metadata and one without.
    recent_scrobbles: HashMap<String, u64>,
    /// `rating_key` -> the span, `(from, to)` in Unix seconds, over which the
    /// live tracker saw that item **paused past the point it would count**,
    /// and so refused it. A history row for the item stamped inside the span
    /// is that play, and the refusal stands (#134).
    ///
    /// Plex writes a play into its history once the playhead passes its mark,
    /// **paused or not**. A track dragged past halfway on a paused player was
    /// refused live (paused is not listening) and then banked a minute later
    /// by the history walk, which could tell a refused play from a missed one
    /// only by `recent_scrobbles`, and that holds only what was banked. Kept to
    /// refusals: a play that crossed in the seconds between the last poll and
    /// stopping was never refused, and history is right to catch it. If the
    /// refused play then resumes, the tracker banks it as usual.
    refused_paused: HashMap<String, (u64, u64)>,
    /// When a listen counts, per the owner of this source. Plex keeps its own
    /// copy of the state machine rather than using `SessionTracker`, so it needs
    /// its own copy of the threshold too — but the *decision* is one shared
    /// method, so the two cannot drift.
    threshold: ScrobbleThreshold,
    /// When the last `/status/sessions` request went out and came back, in
    /// wall-clock milliseconds — what the `playhead` trace measures against.
    last_fetch_ms: (u64, u64),
    /// Per session, for the `playhead` trace only. See [`PlayheadTrace`].
    playhead_trace: HashMap<String, PlayheadTrace>,
    /// What an item's own metadata says, read once per item: its chapters and
    /// its source audio. `None` is a read that failed, not retried until the
    /// cache is next cleared. See [`PlexSource::item_facts`].
    item_facts: HashMap<String, Option<ItemFacts>>,
    /// Videos already logged as not countable, so the reason is said once.
    refused_videos: std::collections::HashSet<String>,
}

/// What one library item's own metadata says (#161).
#[derive(Debug, Clone)]
struct ItemFacts {
    /// The file's selected audio stream — the source, which a transcoding
    /// session's `Media` no longer describes.
    source: Option<AudioQuality>,
    title: Option<String>,
    chapters: Vec<PlexChapter>,
}

/// More items than this and the cache starts over: one household's evening
/// is a few dozen.
const ITEM_FACTS_CAP: usize = 256;

/// The `playhead` trace's memory of one session: where the track was when it
/// was first seen, the last report, and the least stale report so far.
///
/// Diagnostic, and only touched when the `playhead` log target is enabled
/// (`RUST_LOG=…,playhead=debug`). It exists to answer one question with
/// numbers rather than a guess: how far behind the music is the `viewOffset`
/// Plex hands us, and how unevenly does that lag arrive?
#[derive(Debug, Clone)]
struct PlayheadTrace {
    rating_key: String,
    anchor_offset_ms: u64,
    anchor_wall_ms: u64,
    last_offset_ms: u64,
    last_wall_ms: u64,
    /// The smallest lag seen against the anchor's clock. A report's lag minus
    /// this is how much staler it is than the freshest one Plex ever sent.
    min_lag_ms: i64,
}

fn wall_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// How often the Plex history endpoint is walked, independent of how often
/// sessions are read.
/// Decide whether a lyric file Plex served is timed, as `(plain, synced)`.
///
/// **Plex serves the bytes and does not say which it is.** There is no field
/// for it, and the stream's `codec` is not dependable, so the shape of the file
/// is the only evidence. A timed lyric filed as plain silently stops the reader
/// following the deck — no error, the words are just static — which is why this
/// is a named function with tests rather than a condition inside a fetch.
///
/// A cued line is `[mm:ss.xx] words`. **One is enough**: an `.lrc` legitimately
/// opens with uncued metadata tags (`[ar:…]`, `[ti:…]`), so requiring every
/// line to be cued would read a perfectly good LRC as plain text. Requiring
/// *digits* after the bracket is what keeps those tags from counting as cues.
fn split_lyric_body(body: String) -> (Option<String>, Option<String>) {
    let timed = body.lines().any(|l| {
        let t = l.trim_start();
        t.starts_with('[') && t.get(1..3).is_some_and(|d| d.chars().all(|c| c.is_ascii_digit()))
    });
    if timed {
        (None, Some(body))
    } else {
        (Some(body), None)
    }
}

/// `streamType == 4` is a lyric stream — the Plex spec's own enumeration.
const LYRIC_STREAM_TYPE: i32 = 4;

const HISTORY_SYNC_INTERVAL_SECS: u64 = 60;

/// Rows per request on the history walk. Plex's own default, and the value this
/// asked for as a hard `limit` before it learned to page.
/// How many rated items to ask for at a time.
///
/// Larger than the history page because this is a manual, user-triggered walk
/// against a server on the user's own network rather than something on the
/// five-second tick, and the round trips are the cost here rather than the
/// rows.
const RATING_PAGE_SIZE: usize = 500;

/// Where the walk gives up, per library section per kind.
///
/// A ceiling rather than an expectation — the `userRating` filter should make
/// this unreachable, and reaching it means the filter was ignored and the
/// section is simply enormous. It is the one stopping condition that is a
/// *loss*, so it is the one that logs.
const RATING_MAX_ITEMS: usize = 50_000;

const HISTORY_PAGE_SIZE: usize = 50;

/// How far the history walk rewinds past what it has already seen.
///
/// The same trade `navidrome::resume_point` makes, and free here for the same
/// reason: a Plex history row's `source_id` is derived from the row itself, so
/// re-reading one yields an identical id that `save_scrobble`'s uniqueness
/// absorbs. Prefer a few redundant rows to a silent hole.
///
/// An hour, which is enormous next to the 60-second sync and deliberately so:
/// `viewedAt` is the Plex server's clock and everything else here is ours, and
/// the cost curve is almost flat. At a play every fifteen minutes an hour of
/// slack is four rows; even at a play a minute it is sixty, which is one extra
/// page. Set against that, a hole is permanent — nothing looks at those rows
/// again — so this buys a large margin for very little.
const HISTORY_SLACK_SECS: u64 = 3600;

/// The oldest a walk will ever reach back, and the floor a cold start uses.
const HISTORY_MAX_LOOKBACK_SECS: u64 = 7 * 86400;

/// How far back the next history walk should look.
///
/// **This walk used to sweep seven days on every single sync**, because the
/// `min_timestamp` parameter it takes was never read and the floor was
/// hardcoded. Measured on a real instance on 2026-08-27: **fourteen requests to
/// Plex and 650 rows, once a minute per user, forever** — of which ~602 were
/// pushed through the dedup path every time to be discarded. That is not a
/// catch-up cost, it was the steady state, and it was there in the healthy
/// hours too. The note claiming "at a healthy cadence the first page already
/// reaches past the window, so it is one request exactly as before" was simply
/// wrong: fifty rows reach back hours, not days, so the walk always ran to the
/// full seven.
///
/// Now it resumes from what the last walk saw, rewound by
/// [`HISTORY_SLACK_SECS`] — the trade `navidrome::resume_point` already makes,
/// and free here because a row's `source_id` is derived from the row, so
/// re-reading one produces an identical id that uniqueness absorbs. Prefer a
/// few redundant rows to a silent hole.
///
/// Two floors that must not be dropped: a cold start (`None`) still sweeps the
/// **full** window, which is what makes a restart after an outage catch up; and
/// the result is never older than that window however stale the cursor is, so
/// this cannot degenerate into an unbounded walk.
///
/// Pure and split out for the reason `wants_another_page` and
/// `own_history_tracks` are: it decides whether a listen is ever seen at all,
/// and a rule like that has to be testable without a server.
fn history_window_floor(seen_through: Option<u64>, now: u64) -> u64 {
    let oldest = now.saturating_sub(HISTORY_MAX_LOOKBACK_SECS);
    match seen_through {
        None => oldest,
        Some(seen) => seen.saturating_sub(HISTORY_SLACK_SECS).max(oldest),
    }
}

/// Ceiling on one walk, so a server with a pathological history cannot make a
/// single tick unbounded — the mistake this whole area is being fixed for. At
/// the 7-day window this is far more listening than anyone does; reaching it
/// says so in the log rather than truncating in silence.
const HISTORY_MAX_ROWS: usize = 2_000;

/// How far the playhead must jump backwards before it counts as the track
/// starting over rather than the user scrubbing. Plex reports `viewOffset` a
/// few seconds coarse, and a repeat always lands near zero, so this only has to
/// clear ordinary seek noise.
const REPEAT_REWIND_MS: u64 = 20_000;

/// How long a live scrobble suppresses the same item arriving from the history
/// endpoint. History is walked every 60s and returns the last 50 plays, so a
/// track the live path already banked shows up there for the rest of the
/// session — see `recent_scrobbles`.
///
/// **Longer than the hour each walk re-reads** ([`HISTORY_SLACK_SECS`]). It was
/// thirty minutes, so for the second half of that hour every play the live
/// path had banked came back as "new" and only `fuzzy_exists` stood between it
/// and a second listen — which it then failed to catch, because a history row
/// is stamped half a track after the live one (see `db::PLEX_HISTORY_PREFIX`).
/// Both are fixed; this one keeps the common case from reaching the database
/// at all. The span match is what holds after a restart, when this map starts
/// empty, and when no newer play moves the walk's resume point along.
const HISTORY_SUPPRESS_SECS: u64 = HISTORY_SLACK_SECS + 30 * 60;

/// A gap in the live tracker's refusals of one item longer than this starts a
/// new span: the item came back later, as a new play.
const WATCH_GAP_SECS: u64 = 5 * 60;

/// How far either side of a refused span a history row's `viewedAt` may fall
/// and still be that play. Plex stamps the row when the playhead passes its
/// mark, around when the tracker first sees it there; this covers the poll
/// interval and the two clocks disagreeing a little.
const WATCH_SLACK_SECS: u64 = 120;

#[derive(Debug, Default)]
pub struct SessionResult {
    pub now_playing: Vec<PlexTrack>,
    pub ready_to_scrobble: Vec<PlexTrack>,
    /// Tracks replaced before they ever counted. `view_offset` is how far in
    /// the listener got, which is the half that makes a skip mean anything.
    pub skipped: Vec<PlexTrack>,
    /// Why the live-session read produced nothing, when it *failed* rather than
    /// genuinely finding nothing playing. `None` means Plex was asked and
    /// answered; an empty session list is an answer.
    ///
    /// These two halves are reported rather than returned as `Err` because they
    /// fail independently and the other half is still worth having: a live read
    /// that cannot be made must not also cancel the history walk, which is the
    /// only thing that catches plays finishing between polls. `Err` from
    /// `fetch_sessions_extended` stays what it always was — the whole poll
    /// failed.
    pub live_error: Option<String>,
    /// Why the history walk produced nothing. Same rule as `live_error`.
    pub history_error: Option<String>,
}

impl SessionResult {
    /// Whatever went wrong this poll, as one line for `user_sources.last_error`.
    /// Both halves can fail at once and they mean different things, so both are
    /// named rather than the first one winning.
    pub fn trouble(&self) -> Option<String> {
        let parts: Vec<&str> = [self.live_error.as_deref(), self.history_error.as_deref()]
            .into_iter()
            .flatten()
            .collect();
        (!parts.is_empty()).then(|| parts.join("; "))
    }
}

impl PlexSource {
    pub fn new(url: String, token: String, egress: Egress) -> Self {
        Self::with_filters(url, token, PlexFilters::default(), egress)
    }

    pub fn with_filters(url: String, token: String, filters: PlexFilters, egress: Egress) -> Self {
        Self {
            url: url.trim_end_matches('/').to_string(),
            token,
            client: egress.client(Duration::from_secs(10)),
            egress,
            filters,
            session_states: HashMap::new(),
            libraries: Vec::new(),
            last_history_at: 0,
            history_seen_through: None,
            recent_scrobbles: HashMap::new(),
            refused_paused: HashMap::new(),
            threshold: ScrobbleThreshold::default(),
            last_fetch_ms: (0, 0),
            playhead_trace: HashMap::new(),
            item_facts: HashMap::new(),
            refused_videos: std::collections::HashSet::new(),
        }
    }

    /// Adopt the owner's scrobble threshold. Same reasoning as
    /// `SessionTracker::set_threshold`: the setting can change under a source
    /// that is already running, and rebuilding the source to carry a number
    /// would discard the per-session state that decides what has been banked.
    pub fn set_threshold(&mut self, threshold: ScrobbleThreshold) {
        self.threshold = threshold;
    }

    pub async fn initialize(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        self.libraries = self.fetch_libraries().await?;
        info!("Plex: Loaded {} libraries", self.libraries.len());
        self.resolve_allowed_accounts().await;
        Ok(())
    }

    /// Translate `users_allow` (names) into `accounts_allow` (Plex account ids).
    ///
    /// Failure here is deliberately **not** fatal and deliberately **not**
    /// ignored: the live path keys on the name and keeps working, while the
    /// history path fails closed (see `fetch_history_tracks`). Attributing a
    /// housemate's listen to the wrong person writes to a permanent public
    /// record — losing the between-polls catch-up until the operator fixes the
    /// token is the cheaper of the two failures by a wide margin.
    async fn resolve_allowed_accounts(&mut self) {
        if self.filters.users_allow.is_empty() {
            return;
        }
        match Self::list_accounts(&self.url, &self.token, self.egress).await {
            Ok(accounts) => {
                self.filters.accounts_allow = accounts
                    .iter()
                    .filter(|a| self.filters.users_allow.contains(&a.name.trim().to_lowercase()))
                    .map(|a| a.id)
                    .collect();
                if self.filters.accounts_allow.is_empty() {
                    warn!(
                        "Plex: none of {:?} matched an account on this server ({} known) — \
                         history-derived plays will be skipped rather than misattributed",
                        self.filters.users_allow,
                        accounts.len()
                    );
                } else {
                    info!(
                        "Plex: history isolated to account id(s) {:?} for {:?}",
                        self.filters.accounts_allow, self.filters.users_allow
                    );
                }
            }
            Err(e) => {
                warn!(
                    "Plex: could not read /accounts ({}) — history-derived plays will be \
                     skipped, since there is no way to tell whose they are",
                    e
                );
            }
        }
    }

    /// Which Plex account a token belongs to.
    ///
    /// This is what makes per-user Plex possible: a Tapedeck user supplies their
    /// *own* token, we resolve it to a Plex username, and only that account's
    /// sessions become their listens. Without it we'd be back to polling every
    /// session on the server and guessing owners by name.
    ///
    /// Asks plex.tv rather than the media server, because the server reports who
    /// is *playing*, not who a token belongs to. That means this needs outbound
    /// internet access even for a LAN-only Plex — callers should treat failure as
    /// "ask the user to type their Plex username" rather than fatal.
    /// Every account the server knows about, for the source-setup picker.
    ///
    /// `resolve_account` answers "whose token is this", which is the server
    /// owner's — so a household where one admin holds the token could only ever
    /// scrobble the admin's own listens. This is the other half: the server's
    /// own `/accounts` lists managed and shared users, so a Tapedeck user can be
    /// pointed at the account that is actually theirs.
    ///
    /// Plex keeps tombstones for removed accounts, which come back with an empty
    /// `name`; they're dropped rather than shown as blank rows in a dropdown.
    pub async fn list_accounts(
        url: &str,
        token: &str,
        egress: Egress,
    ) -> Result<Vec<PlexAccount>, Box<dyn std::error::Error>> {
        #[derive(Deserialize)]
        struct Container {
            #[serde(rename = "Account", default)]
            account: Vec<PlexAccount>,
        }
        #[derive(Deserialize)]
        struct Wrapper {
            #[serde(rename = "MediaContainer")]
            media_container: Container,
        }

        let client = egress.client(Duration::from_secs(10));

        let resp = client
            .get(format!("{}/accounts", url.trim_end_matches('/')))
            .header("X-Plex-Token", token)
            .header("Accept", "application/json")
            .send()
            .await?;

        if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
            return Err("Plex rejected that token".into());
        }
        if !resp.status().is_success() {
            return Err(format!("Plex returned {}", resp.status()).into());
        }

        let wrapper: Wrapper = resp.json().await?;
        Ok(wrapper
            .media_container
            .account
            .into_iter()
            .filter(|a| !a.name.trim().is_empty())
            .collect())
    }

    pub async fn resolve_account(
        url: &str,
        token: &str,
    ) -> Result<String, Box<dyn std::error::Error>> {
        #[derive(Deserialize)]
        struct PlexTvUser {
            username: Option<String>,
            title: Option<String>,
            email: Option<String>,
        }

        // plex.tv, a fixed public host — not the server URL anyone stored, which
        // is what Egress guards.
        let client = crate::outbound::builder()
            .timeout(Duration::from_secs(10))
            .user_agent(format!("{}/{}", env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION")))
            .build()?;

        let resp = client
            .get("https://plex.tv/api/v2/user")
            .header("X-Plex-Token", token)
            .header("Accept", "application/json")
            .header("X-Plex-Product", env!("CARGO_PKG_NAME"))
            .header("X-Plex-Client-Identifier", format!("tapedeck-{}", env!("CARGO_PKG_VERSION")))
            .send()
            .await?;

        if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
            return Err("Plex rejected that token".into());
        }
        if !resp.status().is_success() {
            return Err(format!("plex.tv returned {}", resp.status()).into());
        }

        let user: PlexTvUser = resp.json().await?;
        // Prefer the stable username; `title` is the display name shown in
        // sessions, which is what we actually match against, so it's the better
        // fallback than email.
        user.username.or(user.title).or(user.email).filter(|s| !s.trim().is_empty()).ok_or_else(
            || {
                let _ = url; // server URL unused here; kept for call-site symmetry
                "plex.tv did not report an account name for that token".into()
            },
        )
    }

    /// Cover art bytes for one library item (a track's `ratingKey`).
    ///
    /// Proxied for the same reason as Navidrome's: a LAN Plex isn't reachable
    /// from the browser, and the token must not leave the server.
    /// Find an artist in the library by name, returning their rating key.
    ///
    /// `/hubs/search` rather than a section filter: it ranks across the whole
    /// server and needs no section id, which `Library` doesn't carry. The match
    /// is checked rather than trusted — the hub is a *search*, so asking for
    /// "Cœur de pirate" also comes back with "Arkells", and taking the first
    /// result would hang someone else's face on the artist page.
    pub async fn find_artist(
        &self,
        name: &str,
    ) -> Result<Option<String>, Box<dyn std::error::Error + Send + Sync>> {
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct Resp {
            media_container: Container,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Container {
            #[serde(rename = "Hub", default)]
            hub: Vec<Hub>,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Hub {
            #[serde(rename = "type", default)]
            kind: Option<String>,
            #[serde(rename = "Metadata", default)]
            metadata: Vec<Hit>,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Hit {
            #[serde(default)]
            title: Option<String>,
            #[serde(default)]
            rating_key: Option<String>,
        }

        let resp = self
            .client
            .get(format!("{}/hubs/search", self.url))
            .query(&[("query", name), ("limit", "10")])
            .header("X-Plex-Token", &self.token)
            .header("Accept", "application/json")
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(format!("Plex search returned {}", resp.status()).into());
        }
        let body: Resp = resp.json().await?;

        Ok(body
            .media_container
            .hub
            .into_iter()
            .filter(|h| h.kind.as_deref() == Some("artist"))
            .flat_map(|h| h.metadata)
            .find(|m| m.title.as_deref().is_some_and(|t| artist_matches(t, name)))
            .and_then(|m| m.rating_key))
    }

    /// Every rated or starred item in this server's music libraries.
    ///
    /// **`userRating` is out of ten**, confirmed against Plex's own OpenAPI
    /// description of a `metadata` item (`minimum: 0, maximum: 10`) — the UI
    /// draws it as five stars at half-star granularity, so a 7 is three and a
    /// half. The raw ten-point number is what travels; see [`crate::ratings`]
    /// for why it is never normalised on the way in.
    ///
    /// **The `userRating>>=1` filter is an optimisation and never a
    /// correctness dependency.** `>>=` is Plex's own spelling of ">=", and a
    /// server that ignored it would simply return everything — which this then
    /// filters client-side anyway. So the worst a wrong filter can do here is
    /// make the walk slower, never make it miss a rating. That asymmetry is the
    /// whole reason the client-side test is kept rather than trusted away.
    ///
    /// All three entity kinds, because a love can point at any of them: tracks
    /// (`type=10`), albums (`9`) and artists (`8`).
    ///
    /// **Not verified against a live server.** The field name, its range and
    /// the container paging headers come from Plex's published spec and from
    /// the paging this module already does for history; what a real
    /// `/library/sections/{key}/all` body carries has not been captured. Same
    /// caveat `emby.rs` records, and for the same reason.
    pub async fn fetch_ratings(
        &self,
    ) -> Result<Vec<crate::db::IncomingRating>, Box<dyn std::error::Error + Send + Sync>> {
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct Resp {
            media_container: Container,
        }
        #[derive(Deserialize)]
        struct Container {
            #[serde(rename = "Metadata", default)]
            metadata: Vec<Item>,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Item {
            #[serde(default)]
            rating_key: Option<String>,
            #[serde(default)]
            title: Option<String>,
            /// The per-track credit, which wins over the record's artist for
            /// the reason ingest keeps it: on a compilation
            /// `grandparentTitle` is "Various Artists".
            #[serde(default)]
            original_title: Option<String>,
            #[serde(default)]
            grandparent_title: Option<String>,
            #[serde(default)]
            parent_title: Option<String>,
            #[serde(default)]
            user_rating: Option<f32>,
            #[serde(default)]
            last_rated_at: Option<i64>,
        }

        let mut out: Vec<crate::db::IncomingRating> = Vec::new();
        let sections: Vec<String> = self
            .libraries
            .iter()
            .filter(|l| l.collection_type == "artist" && !l.key.is_empty())
            .map(|l| l.key.clone())
            .collect();

        for section in sections {
            // 10 = track, 9 = album, 8 = artist — the three things a love can
            // point at, and the three entity kinds this maps onto.
            for (plex_type, kind) in [("10", "recording"), ("9", "release"), ("8", "artist")] {
                let mut start = 0usize;
                loop {
                    let resp = self
                        .client
                        .get(format!("{}/library/sections/{}/all", self.url, section))
                        .query(&[("type", plex_type), ("userRating>>", "1")])
                        .header("X-Plex-Token", &self.token)
                        .header("Accept", "application/json")
                        .header("X-Plex-Container-Start", start.to_string())
                        .header("X-Plex-Container-Size", RATING_PAGE_SIZE.to_string())
                        .send()
                        .await?;
                    if !resp.status().is_success() {
                        return Err(format!(
                            "Plex returned {} listing rated items in section {}",
                            resp.status(),
                            section
                        )
                        .into());
                    }
                    let body: Resp = resp.json().await?;
                    let n = body.media_container.metadata.len();

                    for m in body.media_container.metadata {
                        let (Some(remote_id), Some(title)) = (m.rating_key, m.title) else {
                            continue;
                        };
                        // Zero is how Plex spells "not rated", and the filter
                        // may not have been applied — see the note above.
                        let Some(value) = m.user_rating.filter(|v| *v > 0.0) else { continue };

                        // An artist *is* the name; a track and an album hang
                        // off one. That is the shape `entity_key` expects.
                        //
                        // `parentTitle` is the album for a track and the artist
                        // for an album, which is why one field feeds two very
                        // different slots below.
                        let parent = m.parent_title.clone();
                        let (artist, name) = match kind {
                            "artist" => (String::new(), title),
                            "release" => (parent.unwrap_or_default(), title),
                            _ => (
                                m.original_title
                                    .filter(|s| !s.trim().is_empty())
                                    .or(m.grandparent_title)
                                    .unwrap_or_default(),
                                title,
                            ),
                        };
                        if name.trim().is_empty() || (kind != "artist" && artist.trim().is_empty())
                        {
                            continue;
                        }

                        out.push(crate::db::IncomingRating {
                            kind: kind.to_string(),
                            remote_id,
                            artist,
                            name,
                            album: if kind == "recording" { m.parent_title } else { None },
                            mbid: None,
                            rating: Some(crate::ratings::Rating::new(
                                value,
                                crate::ratings::SourceScale::PLEX,
                            )),
                            // Plex has no favourite separate from the rating.
                            starred: false,
                            rated_at: m.last_rated_at,
                        });
                    }

                    if n < RATING_PAGE_SIZE {
                        break;
                    }
                    start += n;
                    if start >= RATING_MAX_ITEMS {
                        warn!(
                            "Plex: stopped listing rated items at {} — raise the cap if a library \
                             really holds more than this",
                            start
                        );
                        break;
                    }
                }
            }
        }
        Ok(out)
    }

    /// This server's `machineIdentifier`.
    ///
    /// Needed only to build a playlist: Plex takes its contents as a
    /// `server://<machineIdentifier>/…` URI rather than a list of ids, so a
    /// playlist cannot be created without asking the server what it calls
    /// itself. `/identity` is the cheapest endpoint that carries it.
    pub async fn machine_identifier(
        &self,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct Resp {
            media_container: Container,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Container {
            #[serde(default)]
            machine_identifier: Option<String>,
        }

        let resp = self
            .client
            .get(format!("{}/identity", self.url))
            .header("X-Plex-Token", &self.token)
            .header("Accept", "application/json")
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(format!("Plex identity returned {}", resp.status()).into());
        }
        let body: Resp = resp.json().await?;
        body.media_container
            .machine_identifier
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| "Plex did not report a machine identifier".into())
    }

    /// Tracks matching a free-text query, as candidates for a playlist push.
    ///
    /// Same endpoint and the same caution as `find_artist`: `/hubs/search` ranks
    /// across the whole server and will happily return something else entirely,
    /// so these are suggestions. `crate::playlists::pick` decides.
    ///
    /// With a `library` (a section key) the server is asked twice (#213).
    /// `sectionId` on `/hubs/search` only puts that section first, so what came
    /// from another is dropped here; and the section's own listing filtered by
    /// title makes sure fifty hits from elsewhere cannot crowd the right one
    /// out. The listing is not enough by itself: it compares the title as
    /// written, and does not find "Livin’ on a Prayer" for "Livin' on a Prayer"
    /// (Plex 1.43.5).
    pub async fn search_tracks(
        &self,
        query: &str,
        library: Option<&str>,
    ) -> Result<Vec<crate::playlists::Candidate>, Box<dyn std::error::Error + Send + Sync>> {
        let Some(section) = library else {
            return self.search_hubs(&[("query", query), ("limit", "50")]).await;
        };
        let mut found =
            self.search_hubs(&[("query", query), ("limit", "50"), ("sectionId", section)]).await?;
        found.retain(|c| c.library_id.as_deref() == Some(section));
        for c in self.section_tracks_titled(section, query).await? {
            if !found.iter().any(|f| f.id == c.id) {
                found.push(c);
            }
        }
        Ok(found)
    }

    /// The tracks in one section whose title holds `title`.
    async fn section_tracks_titled(
        &self,
        section: &str,
        title: &str,
    ) -> Result<Vec<crate::playlists::Candidate>, Box<dyn std::error::Error + Send + Sync>> {
        let resp = self
            .client
            .get(format!("{}/library/sections/{section}/all", self.url))
            .query(&[
                ("type", "10"),
                ("title", title),
                ("X-Plex-Container-Start", "0"),
                ("X-Plex-Container-Size", "50"),
            ])
            .header("X-Plex-Token", &self.token)
            .header("Accept", "application/json")
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(format!("Plex returned {} listing a library", resp.status()).into());
        }
        let body: MetadataResponse<PushTrack> = resp.json().await?;
        // A listing names its section once, on the container, not per track.
        Ok(body
            .media_container
            .metadata
            .into_iter()
            .filter_map(PushTrack::candidate)
            .map(|c| crate::playlists::Candidate { library_id: Some(section.to_string()), ..c })
            .collect())
    }

    /// The server's music libraries, for a playlist push to choose between.
    pub async fn music_libraries(
        &self,
    ) -> Result<Vec<crate::playlists::Library>, Box<dyn std::error::Error + Send + Sync>> {
        let all = self.fetch_libraries().await.map_err(|e| e.to_string())?;
        Ok(all
            .into_iter()
            .filter(|l| l.collection_type == "artist" && !l.key.is_empty())
            .map(|l| crate::playlists::Library { id: l.key, name: l.title })
            .collect())
    }

    async fn search_hubs(
        &self,
        query: &[(&str, &str)],
    ) -> Result<Vec<crate::playlists::Candidate>, Box<dyn std::error::Error + Send + Sync>> {
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct Resp {
            media_container: Container,
        }
        #[derive(Deserialize)]
        struct Container {
            #[serde(rename = "Hub", default)]
            hub: Vec<Hub>,
        }
        #[derive(Deserialize)]
        struct Hub {
            #[serde(rename = "type", default)]
            kind: Option<String>,
            #[serde(rename = "Metadata", default)]
            metadata: Vec<PushTrack>,
        }

        let resp = self
            .client
            .get(format!("{}/hubs/search", self.url))
            .query(query)
            .header("X-Plex-Token", &self.token)
            .header("Accept", "application/json")
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(format!("Plex search returned {}", resp.status()).into());
        }
        let body: Resp = resp.json().await?;

        Ok(body
            .media_container
            .hub
            .into_iter()
            .filter(|h| h.kind.as_deref() == Some("track"))
            .flat_map(|h| h.metadata)
            .filter_map(PushTrack::candidate)
            .collect())
    }

    /// The tracks behind `rating_keys`. Plex leaves out keys it no longer has,
    /// and answers 404 when it has none of them. Each says which section it is
    /// in, so one outside `library` is dropped.
    pub async fn tracks_by_id(
        &self,
        rating_keys: &[String],
        library: Option<&str>,
    ) -> Result<Vec<crate::playlists::Candidate>, Box<dyn std::error::Error + Send + Sync>> {
        if rating_keys.is_empty() {
            return Ok(Vec::new());
        }
        let path = format!("/library/metadata/{}", rating_keys.join(","));
        Ok(self
            .metadata_at::<PushTrack>(&path)
            .await?
            .unwrap_or_default()
            .into_iter()
            .filter(|t| t.kind.as_deref() == Some("track"))
            .filter_map(PushTrack::candidate)
            .filter(|c| library.is_none() || c.library_id.as_deref() == library)
            .collect())
    }

    /// The `Metadata` list at `path`, or `None` where Plex answers 404.
    async fn metadata_at<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
    ) -> Result<Option<Vec<T>>, Box<dyn std::error::Error + Send + Sync>> {
        let resp = self
            .client
            .get(format!("{}{path}", self.url))
            .header("X-Plex-Token", &self.token)
            .header("Accept", "application/json")
            .send()
            .await?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !resp.status().is_success() {
            return Err(format!("Plex returned {} for {path}", resp.status()).into());
        }
        let body: MetadataResponse<T> = resp.json().await?;
        Ok(Some(body.media_container.metadata))
    }

    /// Make an existing playlist hold exactly `rating_keys`, in that order.
    /// `false` when it is no longer there.
    ///
    /// Plex will not add a track a playlist already holds (measured on
    /// 1.42: four added to three, two of them shared, made five). So this adds
    /// what is missing, removes what has gone, then moves what is out of place.
    /// The playlist is never empty on the way.
    pub async fn replace_playlist(
        &self,
        playlist_id: &str,
        rating_keys: &[String],
    ) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Item {
            rating_key: String,
            #[serde(rename = "playlistItemID")]
            item_id: i64,
        }
        let base = format!("/playlists/{playlist_id}/items");
        let Some(old) = self.metadata_at::<Item>(&base).await? else { return Ok(false) };
        let mut wanted: Vec<&str> = Vec::new();
        for k in rating_keys {
            if !wanted.contains(&k.as_str()) {
                wanted.push(k);
            }
        }
        let missing: Vec<&str> =
            wanted.iter().filter(|k| !old.iter().any(|i| i.rating_key == **k)).copied().collect();
        if !missing.is_empty() {
            let uri = format!(
                "server://{}/com.plexapp.plugins.library/library/metadata/{}",
                self.machine_identifier().await?,
                missing.join(",")
            );
            self.playlist_call(reqwest::Method::PUT, &base, &[("uri", uri.as_str())]).await?;
        }
        for gone in old.iter().filter(|i| !wanted.contains(&i.rating_key.as_str())) {
            let path = format!("{base}/{}", gone.item_id);
            self.playlist_call(reqwest::Method::DELETE, &path, &[]).await?;
        }
        let Some(mut now) = self.metadata_at::<Item>(&base).await? else { return Ok(false) };
        for (at, key) in wanted.iter().enumerate() {
            let Some(from) = now.iter().position(|i| i.rating_key == *key) else { continue };
            if from == at || at >= now.len() {
                continue;
            }
            let item = now.remove(from);
            let path = format!("{base}/{}/move", item.item_id);
            // Without `after`, Plex moves an item to the front.
            let after = (at > 0).then(|| now[at - 1].item_id.to_string());
            let query: Vec<(&str, &str)> = after.iter().map(|a| ("after", a.as_str())).collect();
            self.playlist_call(reqwest::Method::PUT, &path, &query).await?;
            now.insert(at, item);
        }
        Ok(true)
    }

    async fn playlist_call(
        &self,
        method: reqwest::Method,
        path: &str,
        query: &[(&str, &str)],
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let resp = self
            .client
            .request(method, format!("{}{path}", self.url))
            .query(query)
            .header("X-Plex-Token", &self.token)
            .header("Accept", "application/json")
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(format!("Plex playlist update returned {}", resp.status()).into());
        }
        Ok(())
    }

    /// Create an audio playlist holding `rating_keys`, in that order.
    ///
    /// `smart=0` matters: a smart playlist stores a *filter* and Plex would
    /// re-evaluate it, so the fixed list Tapedeck just built would not be what
    /// the user ends up with.
    pub async fn create_playlist(
        &self,
        title: &str,
        rating_keys: &[String],
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        if rating_keys.is_empty() {
            return Err("Nothing to put in the playlist".into());
        }
        let machine = self.machine_identifier().await?;
        let uri = format!(
            "server://{}/com.plexapp.plugins.library/library/metadata/{}",
            machine,
            rating_keys.join(",")
        );

        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct Resp {
            media_container: Container,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Container {
            #[serde(rename = "Metadata", default)]
            metadata: Vec<Made>,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Made {
            #[serde(default)]
            rating_key: Option<String>,
        }

        let resp = self
            .client
            .post(format!("{}/playlists", self.url))
            .query(&[("type", "audio"), ("title", title), ("smart", "0"), ("uri", uri.as_str())])
            .header("X-Plex-Token", &self.token)
            .header("Accept", "application/json")
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(format!("Plex playlist create returned {}", resp.status()).into());
        }
        let body: Resp = resp.json().await?;
        body.media_container
            .metadata
            .into_iter()
            .find_map(|m| m.rating_key)
            .ok_or_else(|| "Plex created the playlist but reported no id".into())
    }

    /// The lyrics Plex holds for a track, as `(plain, synced)`.
    ///
    /// Plex has no lyrics endpoint. It has the **stream chain**, and the spec
    /// is explicit: `streamType` is *"`1` for video, `2` for audio, `3` for
    /// subtitles, `4` for lyrics"*, with `key` giving the path the stream can
    /// be fetched from. So this is the same `/library/metadata/<ratingKey>`
    /// walk `hydrate_from_library` already makes, one branch further along.
    ///
    /// These are **the user's own tags** and beat any provider for the reason
    /// their artwork does: it is the pressing they actually played, with their
    /// own corrections in it, and asking their server costs no rate limit.
    ///
    /// `.lrc` is told from plain text by the shape of the file rather than by
    /// its name — Plex serves the bytes and does not say which it is, and a
    /// timed lyric filed as plain would silently stop the reader following the
    /// deck.
    ///
    /// `Ok(None)` when there is no lyric stream, which is ordinary: most
    /// libraries are only partly tagged.
    pub async fn fetch_lyrics(
        &self,
        rating_key: &str,
    ) -> Result<Option<(Option<String>, Option<String>)>, Box<dyn std::error::Error + Send + Sync>>
    {
        let meta_url = format!("{}/library/metadata/{}", self.url, rating_key);
        let meta: SessionsResponse = self
            .client
            .get(&meta_url)
            .header("X-Plex-Token", &self.token)
            .header("Accept", "application/json")
            .send()
            .await?
            .json()
            .await?;

        let Some(path) = meta
            .media_container
            .metadata
            .first()
            .and_then(|m| m.media.as_ref())
            .into_iter()
            .flatten()
            .filter_map(|m| m.part.as_ref())
            .flatten()
            .filter_map(|p| p.stream.as_ref())
            .flatten()
            .find(|st| st.stream_type == Some(LYRIC_STREAM_TYPE))
            .and_then(|st| st.key.clone())
        else {
            return Ok(None);
        };

        let resp = self
            .client
            .get(format!("{}{}", self.url, path))
            .header("X-Plex-Token", &self.token)
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(format!("Plex lyrics returned {}", resp.status()).into());
        }
        let body = resp.text().await?;
        if body.trim().is_empty() {
            return Ok(None);
        }

        Ok(Some(split_lyric_body(body)))
    }

    pub async fn fetch_cover_art(
        &self,
        rating_key: &str,
    ) -> Result<(Vec<u8>, String), Box<dyn std::error::Error + Send + Sync>> {
        // Ask Plex where the art is rather than assuming the URL shape:
        // `/library/metadata/<key>/thumb` 404s for a track, because a track
        // normally has no art of its own and inherits the album's. The metadata
        // response carries both, already versioned.
        let meta_url = format!("{}/library/metadata/{}", self.url, rating_key);
        let meta: SessionsResponse = self
            .client
            .get(&meta_url)
            .header("X-Plex-Token", &self.token)
            .header("Accept", "application/json")
            .send()
            .await?
            .json()
            .await?;

        let art_path = meta
            .media_container
            .metadata
            .first()
            .and_then(|m| m.thumb.clone().or_else(|| m.parent_thumb.clone()))
            .ok_or("Plex has no artwork for that item")?;

        let endpoint = format!("{}{}", self.url, art_path);
        let resp = self.client.get(&endpoint).header("X-Plex-Token", &self.token).send().await?;

        if !resp.status().is_success() {
            return Err(format!("Plex artwork returned {}", resp.status()).into());
        }
        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("image/jpeg")
            .to_string();
        if !content_type.starts_with("image/") {
            return Err("no artwork for that item".into());
        }
        Ok((resp.bytes().await?.to_vec(), content_type))
    }

    /// Every picture Plex has for an artist: its own `/posters` (square) or
    /// `/arts` (wide) list — the same lists Plex's *Edit → Poster* and
    /// *Background* tabs draw, agents' alternates and uploads included.
    ///
    /// Neither list is in Plex's published spec. `/posters` was captured
    /// from a real server on 2026-10-24 and `a_real_poster_list_reads_into_tiles`
    /// is pinned to it: items under `Metadata` with `key`, `ratingKey`,
    /// `thumb`, `selected` (a bool) and `provider`. That artist had no
    /// backgrounds, so `/arts` has only been seen empty — an absent `Metadata`.
    /// Still read leniently (`Photo` too, `selected` as a number) since the
    /// non-empty `/arts` body has not been seen.
    pub async fn artist_images(
        &self,
        rating_key: &str,
        wide: bool,
    ) -> Result<Vec<super::LibraryImage>, Box<dyn std::error::Error + Send + Sync>> {
        let list = if wide { "arts" } else { "posters" };
        let resp = self
            .client
            .get(format!("{}/library/metadata/{}/{}", self.url, rating_key, list))
            .header("X-Plex-Token", &self.token)
            .header("Accept", "application/json")
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(format!("Plex {list} returned {}", resp.status()).into());
        }
        Ok(parse_plex_images(&resp.json::<serde_json::Value>().await?))
    }

    /// The bytes behind a key `artist_images` returned.
    ///
    /// A path on the server is fetched as it is, the way `fetch_cover_art`
    /// fetches a thumb. A remote URL — an agent's image Plex has not downloaded
    /// — goes through Plex's own photo transcoder, so the only host Tapedeck
    /// ever talks to is the Plex server the source names.
    pub async fn fetch_image(
        &self,
        key: &str,
        max: u32,
    ) -> Result<(Vec<u8>, String), Box<dyn std::error::Error + Send + Sync>> {
        if !plex_image_key_ok(key) {
            return Err("not a Plex image key".into());
        }
        let req = if key.starts_with('/') {
            self.client.get(format!("{}{}", self.url, key))
        } else {
            let size = max.to_string();
            self.client.get(format!("{}/photo/:/transcode", self.url)).query(&[
                ("url", key),
                ("width", size.as_str()),
                ("height", size.as_str()),
                ("minSize", "1"),
            ])
        };
        let resp = req.header("X-Plex-Token", &self.token).send().await?;
        if !resp.status().is_success() {
            return Err(format!("Plex image returned {}", resp.status()).into());
        }
        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("image/jpeg")
            .to_string();
        if !content_type.starts_with("image/") {
            return Err("Plex sent something that is not an image".into());
        }
        Ok((resp.bytes().await?.to_vec(), content_type))
    }

    /// Library titles discovered by `initialize`. Used by the settings UI to
    /// show what a URL/token pair can actually see.
    pub fn library_names(&self) -> Vec<String> {
        self.libraries.iter().map(|l| l.title.clone()).collect()
    }

    async fn fetch_libraries(&self) -> Result<Vec<Library>, Box<dyn std::error::Error>> {
        let endpoint = format!("{}/library/sections", self.url);
        let resp = self
            .client
            .get(&endpoint)
            .header("X-Plex-Token", &self.token)
            .header("Accept", "application/json")
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(format!("Plex API error: {}", resp.status()).into());
        }
        let lib_response: LibrariesResponse = resp.json().await?;
        Ok(lib_response.media_container.directory)
    }

    pub async fn fetch_sessions_extended(
        &mut self,
        _last_checked: Option<u64>,
    ) -> Result<SessionResult, Box<dyn std::error::Error>> {
        let mut result = SessionResult::default();

        // A. Live Sessions
        //
        // Every failure here used to be swallowed — a transport error, a
        // non-2xx status and an unreadable body all produced *no log line at
        // all*, and `last_error` never saw them because the poll still returned
        // `Ok`. So "Plex answered 401" and "Plex is fine and nothing is
        // playing" were indistinguishable from the log, from Operations and
        // from anywhere else. Same rule as `needs_setup` and the lyrics
        // coverage card: never report a failed read as an absence.
        let endpoint = format!("{}/status/sessions", self.url);
        let sent_at = wall_ms();
        let sent = self
            .client
            .get(&endpoint)
            .header("X-Plex-Token", &self.token)
            .header("Accept", "application/json")
            .send()
            .await;
        self.last_fetch_ms = (sent_at, wall_ms());
        let parsed = match sent {
            // The top-level message of a transport error names the operation
            // and not the fault, so a refused connection, a DNS failure and a
            // handshake the peer cut off all read alike. Print the chain.
            Err(e) => {
                Err(format!("live sessions unreachable: {}", crate::logging::error_chain(&e)))
            }
            Ok(resp) if !resp.status().is_success() => {
                Err(format!("live sessions: Plex answered {}", resp.status()))
            }
            Ok(resp) => resp.json::<SessionsResponse>().await.map_err(|e| {
                format!("live sessions unreadable: {}", crate::logging::error_chain(&e))
            }),
        };

        match parsed {
            Err(msg) => result.live_error = Some(msg),
            Ok(sessions) => {
                let total = sessions.media_container.metadata.len();
                // Counted rather than logged per session. Every Plex source on
                // the instance polls the same server and sees *every* session,
                // so in a three-account household two of every three are
                // rejected on every tick — logging each one at INFO would be
                // ~1,400 lines an hour saying nothing. One fact, logged once.
                let (mut not_mine, mut not_music, mut mine) = (0usize, 0usize, 0usize);

                for session in sessions.media_container.metadata {
                    let video =
                        video_kind(session.media_type.as_deref(), session.subtype.as_deref())
                            .filter(|_| self.filters.music_videos);
                    if let Some(reason) = self.validate_session(&session, video.is_some()) {
                        debug!("Skipping session: {}", reason);
                        not_mine += 1;
                        continue;
                    }
                    if session.media_type.as_deref() != Some("track") && video.is_none() {
                        not_music += 1;
                        continue;
                    }
                    mine += 1;

                    let is_playing = session
                        .player
                        .as_ref()
                        .map(|p| p.state.as_deref() == Some("playing"))
                        .unwrap_or(false);

                    // The item itself is read once when the session can't say
                    // enough: a video's chapters, or a transcode's source.
                    let transcoded = session
                        .transcode_session
                        .as_ref()
                        .is_some_and(|tc| tc.audio_decision.as_deref() == Some("transcode"));
                    let facts = match (&session.rating_key, video.is_some() || transcoded) {
                        (Some(key), true) => self.item_facts(&key.clone()).await,
                        _ => None,
                    };
                    let track = match video {
                        Some(kind) => self.video_track(session, kind, facts),
                        None => PlexTrack::from_session(session).map(|mut t| {
                            if let Some(src) = facts.as_ref().and_then(|f| f.source.as_ref()) {
                                t.audio_quality =
                                    Some(PlexTrack::with_source(t.audio_quality.take(), src));
                            }
                            t
                        }),
                    };
                    if let Some(track) = track {
                        if let Some(ref q) = track.audio_quality {
                            debug!(
                                "Plex quality: {} {} {}/{} score={:.0}{}",
                                q.codec.as_deref().unwrap_or("?"),
                                if q.is_lossless.unwrap_or(false) { "lossless" } else { "lossy" },
                                q.bit_depth.unwrap_or(0),
                                q.sample_rate.unwrap_or(0),
                                q.quality_score.unwrap_or(0.0),
                                if q.is_transcoded.unwrap_or(false) {
                                    format!(
                                        " → transcoded to {}",
                                        q.delivery_codec.as_deref().unwrap_or("?")
                                    )
                                } else {
                                    String::new()
                                },
                            );
                        }
                        self.process_live_track(track, is_playing, &mut result).await;
                    }
                }

                // `mine of total` is the line that answers the question this
                // log could not: an empty list means Plex says nothing is
                // playing, whereas `0 of 3` means it is playing for somebody
                // else on the server. Those look identical as a bare count and
                // need completely different things from the operator.
                let mut note = String::new();
                if not_mine > 0 {
                    note.push_str(&format!(", {} for another account", not_mine));
                }
                if not_music > 0 {
                    note.push_str(&format!(", {} not music", not_music));
                }
                info!("Processing {} of {} active Plex sessions{}", mine, total, note);
            }
        }

        // B. History Sync — on its own clock, see `last_history_at`.
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
        if now.saturating_sub(self.last_history_at) >= HISTORY_SYNC_INTERVAL_SECS {
            self.last_history_at = now;
            self.recent_scrobbles.retain(|_, at| now.saturating_sub(*at) < HISTORY_SUPPRESS_SECS);
            self.refused_paused
                .retain(|_, (_, to)| now.saturating_sub(*to) < HISTORY_SUPPRESS_SECS);
            // `map_err` to a `String` immediately, rather than binding the
            // whole Result: the error type is a bare `Box<dyn Error>`, which is
            // not `Send`, and keeping it alive across the hydrate await below
            // is enough to make the trait method's future non-`Send`. A String
            // is `Send`, so the reason survives where the error cannot — which
            // is the whole point, since `.ok()` used to drop it on the floor
            // and a history walk that never ran looked exactly like one that
            // found nothing.
            let history = self.fetch_history_tracks().await.map_err(|e| e.to_string());
            let history = match history {
                Ok(h) => Some(h),
                Err(msg) => {
                    result.history_error = Some(format!("history walk: {}", msg));
                    None
                }
            };
            if let Some(history) = history {
                let fetched = history.len();
                // Drop anything the live path already banked. History is the
                // fallback for plays that finished between polls, not a second
                // opinion on plays we watched happen — and its rows carry the
                // album artist and no quality metadata, so letting one through
                // is a visibly worse duplicate of a row we already have.
                let (fresh, refused): (Vec<PlexTrack>, Vec<PlexTrack>) = history
                    .into_iter()
                    .filter(|t| !self.recent_scrobbles.contains_key(&t.rating_key))
                    .partition(|t| !self.refused_live(t));
                info!(
                    "Fetched {} tracks from Plex history, {} new ({} already banked live, {} refused live while paused)",
                    fetched,
                    fresh.len(),
                    fetched - fresh.len() - refused.len(),
                    refused.len()
                );
                // Not hydrated here. "New" means only "not banked live this
                // run": after a restart the walk covers the whole 7-day window
                // and nearly every row is already stored. Hydrating them all
                // first was one sequential metadata request per row — ~720 on
                // the Pi on 2026-11-03, minutes with no poll tick — before the
                // pipeline could see they were duplicates. The pipeline
                // hydrates a row once it knows the row is not stored already.
                result.ready_to_scrobble.extend(fresh);
            }
        }

        debug!(
            "Session fetch complete: {} now playing, {} ready to scrobble",
            result.now_playing.len(),
            result.ready_to_scrobble.len()
        );
        Ok(result)
    }

    /// Read an item's own metadata once: its chapters and its source audio.
    async fn item_facts(&mut self, key: &str) -> Option<ItemFacts> {
        if let Some(hit) = self.item_facts.get(key) {
            return hit.clone();
        }
        if self.item_facts.len() >= ITEM_FACTS_CAP {
            self.item_facts.clear();
        }
        let read = self
            .client
            .get(format!("{}/library/metadata/{}?includeChapters=1", self.url, key))
            .header("X-Plex-Token", &self.token)
            .header("Accept", "application/json")
            .send()
            .await;
        let facts = match read {
            Ok(r) if r.status().is_success() => match r.json::<SessionsResponse>().await {
                Ok(parsed) => {
                    parsed.media_container.metadata.into_iter().next().map(|meta| ItemFacts {
                        source: PlexTrack::extract_quality(&meta),
                        title: meta.title.clone(),
                        chapters: meta.chapters,
                    })
                }
                Err(e) => {
                    debug!("Plex: metadata for {} did not parse: {}", key, e);
                    None
                }
            },
            Ok(r) => {
                debug!("Plex: metadata for {} returned {}", key, r.status());
                None
            }
            Err(e) => {
                debug!("Plex: metadata for {} failed: {}", key, e);
                None
            }
        };
        self.item_facts.insert(key.to_string(), facts.clone());
        facts
    }

    /// A video session as the track it is playing now (#161): a concert's
    /// current chapter, or a music video whole. `None` when it can't be
    /// counted; the reason is logged once per item.
    fn video_track(
        &mut self,
        session: SessionMetadata,
        kind: VideoKind,
        facts: Option<ItemFacts>,
    ) -> Option<PlexTrack> {
        let key = session.rating_key.clone()?;
        let guid = session.guid.clone();
        let mut track = PlexTrack::from_session(session)?;
        if let Some(src) = facts.as_ref().and_then(|f| f.source.as_ref()) {
            track.audio_quality = Some(PlexTrack::with_source(track.audio_quality.take(), src));
        }
        track.video = Some(kind);
        // Nothing above a video is an album or an artist in Plex's library,
        // and the performer credit is whatever the name says.
        track.parent_rating_key = None;
        track.grandparent_rating_key = None;
        track.track_artist = None;
        let refuse = |me: &mut Self, title: &str, why: &str| {
            if me.refused_videos.insert(key.clone()) {
                info!("📼 Plex: not counting '{}': {}", title, why);
            }
        };
        match kind {
            VideoKind::MusicVideo => {
                let artist = guid
                    .as_deref()
                    .and_then(folder_artist)
                    .or_else(|| (track.artist != "Unknown").then(|| track.artist.clone()));
                let Some(artist) = artist else {
                    refuse(self, &track.title, "its folder names no artist");
                    return None;
                };
                track.artist = artist;
                track.album = None;
                Some(track)
            }
            VideoKind::Concert => {
                let Some(facts) = facts else {
                    refuse(self, &track.title, "Plex did not return its chapters");
                    return None;
                };
                let name = facts.title.clone().unwrap_or_else(|| track.title.clone());
                let Some((artist, album)) = concert_title(&name) else {
                    refuse(self, &name, "its name is not \"Artist - Title\"");
                    return None;
                };
                let chapters = match tracklist(&facts.chapters) {
                    Ok(c) => c,
                    Err(why) => {
                        refuse(self, &name, why);
                        return None;
                    }
                };
                let offset = track.view_offset.unwrap_or(0);
                let chapter = chapter_at(&chapters, offset)?;
                track.rating_key = format!("{}:{}", key, chapter.index);
                track.title = chapter.title.clone();
                track.artist = artist;
                track.album = Some(album);
                track.duration = Some(chapter.end_ms - chapter.start_ms);
                track.view_offset = Some(offset.saturating_sub(chapter.start_ms));
                track.track_number = Some(chapter.index as i32);
                Some(track)
            }
        }
    }

    /// Is this history row a play the live tracker refused? See `refused_paused`.
    fn refused_live(&self, row: &PlexTrack) -> bool {
        let Some(at) = row.viewed_at else { return false };
        let Some(&(from, to)) = self.refused_paused.get(&row.rating_key) else { return false };
        at + WATCH_SLACK_SECS >= from && at <= to + WATCH_SLACK_SECS
    }

    /// One line per Plex report for the `playhead` trace.
    ///
    /// * `off` — the `viewOffset` Plex sent, in ms.
    /// * `Δoff` / `Δwall` — how far it moved, against how much real time
    ///   passed between the two responses. Equal means Plex's number is moving
    ///   with the music; `Δoff = 0` while playing means Plex had nothing new.
    /// * `rtt` — how long the request took.
    /// * `lag` — how far behind a steady clock started at the first report this
    ///   one is; `stale` — the same, less the freshest report seen, which is
    ///   the part that would drag a deck backwards.
    ///
    /// A jump of more than 15 s either way is a seek, and re-anchors.
    fn trace_playhead(&mut self, session: &str, rating_key: &str, off: u64, track: &PlexTrack) {
        let (sent, recv) = self.last_fetch_ms;
        let rtt = recv.saturating_sub(sent);
        let player = track.player.as_ref().and_then(|p| p.product.as_deref()).unwrap_or("?");
        let fresh = |off: u64| PlayheadTrace {
            rating_key: rating_key.to_string(),
            anchor_offset_ms: off,
            anchor_wall_ms: recv,
            last_offset_ms: off,
            last_wall_ms: recv,
            min_lag_ms: 0,
        };
        let Some(t) = self.playhead_trace.get_mut(session).filter(|t| t.rating_key == rating_key)
        else {
            debug!(
                target: "playhead",
                "plex {player} '{}' NEW off={off}ms rtt={rtt}ms",
                track.title
            );
            self.playhead_trace.insert(session.to_string(), fresh(off));
            return;
        };
        let d_off = off as i64 - t.last_offset_ms as i64;
        let d_wall = recv as i64 - t.last_wall_ms as i64;
        let expected = t.anchor_offset_ms as i64 + (recv as i64 - t.anchor_wall_ms as i64);
        let lag = expected - off as i64;
        if lag.abs() > 15_000 {
            debug!(
                target: "playhead",
                "plex {player} '{}' SEEK off={off}ms Δoff={d_off}ms Δwall={d_wall}ms rtt={rtt}ms",
                track.title
            );
            *t = fresh(off);
            return;
        }
        t.min_lag_ms = t.min_lag_ms.min(lag);
        let stale = lag - t.min_lag_ms;
        debug!(
            target: "playhead",
            "plex {player} '{}' off={off}ms Δoff={d_off}ms Δwall={d_wall}ms rtt={rtt}ms lag={lag}ms stale={stale}ms",
            track.title
        );
        t.last_offset_ms = off;
        t.last_wall_ms = recv;
    }

    async fn process_live_track(
        &mut self,
        track: PlexTrack,
        is_playing: bool,
        result: &mut SessionResult,
    ) {
        let session_key = track.session_key.clone().unwrap_or_default();
        let rating_key = track.rating_key.clone();
        let duration = track.duration.unwrap_or(0);
        let view_offset = track.view_offset.unwrap_or(0);
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
        if is_playing && tracing::enabled!(target: "playhead", tracing::Level::DEBUG) {
            self.trace_playhead(&session_key, &rating_key, view_offset, &track);
        }

        if let Some(state) = self.session_states.get(&session_key) {
            if state.rating_key != rating_key {
                debug!(
                    "Track changed in session {}: {} -> {}",
                    session_key, state.rating_key, rating_key
                );
                // Replaced before it ever counted: the listener moved on from
                // it deliberately. A track that *did* cross is already banked
                // and is simply over. Same rule as `SessionTracker`, which the
                // other session sources share — this is Plex's own copy of that
                // state machine, so it needs its own copy of the rule.
                if !state.scrobbled {
                    let mut gone = state.track.clone();
                    gone.view_offset = Some(state.last_offset);
                    result.skipped.push(gone);
                }
                self.session_states.remove(&session_key);
            }
        }

        // Copied out before the entry below borrows `self` mutably. It is
        // `Copy`, so this is two numbers, not a clone of anything.
        let threshold = self.threshold;

        let (should_scrobble, needs_np, refused_paused) = {
            let state =
                self.session_states.entry(session_key.clone()).or_insert_with(|| SessionState {
                    rating_key: rating_key.clone(),
                    last_seen: now,
                    scrobbled: false,
                    last_offset: view_offset,
                    track: track.clone(),
                });
            state.last_seen = now;
            state.track = track.clone();

            // A track on repeat is invisible to the `rating_key` check above:
            // Plex keeps the same session *and* the same item, so `scrobbled`
            // stayed true forever and only the first of N plays was ever
            // banked. The playhead jumping backwards is the one signal that
            // the track started over. Require a real rewind (not a small
            // seek-back) *and* that we'd already banked this pass, so scrubbing
            // around inside one listen can't mint extra scrobbles.
            if state.last_offset > view_offset
                && state.last_offset.saturating_sub(view_offset) >= REPEAT_REWIND_MS
            {
                if state.scrobbled {
                    debug!(
                        "Playhead rewound in session {} ({}ms -> {}ms): '{}' started over",
                        session_key, state.last_offset, view_offset, track.title
                    );
                }
                state.scrobbled = false;
            }
            state.last_offset = view_offset;

            // Plex works in milliseconds throughout; the threshold works in
            // seconds, like every other source.
            let seconds = view_offset / 1000;
            let length = (duration > 0).then_some(duration / 1000);

            // Not while paused: a playhead dragged past halfway on a paused
            // player is not listening, and the Jellyfin/Emby tracker has always
            // refused it (`SessionTracker::observe`). It counts once it plays.
            let due = !state.scrobbled && threshold.reached(seconds, length);
            let ready = due && is_playing;
            // Whether we've already banked the scrobble says nothing about
            // what's on the deck. Gating now-playing on `!scrobbled` meant a
            // track stopped being reported the moment it passed the halfway
            // mark, and the pipeline reads an empty session list as
            // "stopped" — so the deck went blank for the back half of every
            // track and fell back to the last listen.
            //
            // Paused and buffering sessions are reported too, marked as such.
            // Leaving them out made a pause read as "nothing is playing", so
            // the deck went blank on every pause and a paused track's clock
            // was never held (#60).
            (ready, true, due && !is_playing)
        };

        // Refused for being paused: remembered, so the history walk leaves
        // Plex's row for this play alone (#134).
        if refused_paused {
            let span = self.refused_paused.entry(rating_key.clone()).or_insert((now, now));
            if now.saturating_sub(span.1) > WATCH_GAP_SECS {
                *span = (now, now);
            } else {
                span.1 = now;
            }
        }

        if should_scrobble {
            info!("Track ready for scrobble: '{}' by '{}'", track.title, track.artist);
            if let Some(state) = self.session_states.get_mut(&session_key) {
                state.scrobbled = true;
            }
            // Claim this item so the history sync doesn't re-report the same
            // play under its album artist a minute later.
            self.recent_scrobbles.insert(rating_key.clone(), now);
            let mut banked = track.clone();
            banked.started_at = Some(now.saturating_sub(view_offset / 1000));
            result.ready_to_scrobble.push(banked);
        }
        if needs_np {
            debug!("Track now playing: '{}' by '{}'", track.title, track.artist);
            let mut track = track;
            track.paused = !is_playing;
            result.now_playing.push(track);
        }
    }

    /// Parse Plex history XML manually using quick_xml::Reader.
    ///
    /// quick_xml's serde deserializer fails on repeated same-name elements
    /// ("duplicate field `Track`"), so we extract <Track> attributes directly.
    fn parse_history_xml(xml: &str) -> Vec<HistoryTrack> {
        use quick_xml::escape::unescape;
        use quick_xml::events::Event;
        use quick_xml::Reader;

        let mut reader = Reader::from_str(xml);
        let mut tracks = Vec::new();

        loop {
            match reader.read_event() {
                Ok(Event::Empty(ref e)) | Ok(Event::Start(ref e))
                    if e.name().as_ref() == b"Track" =>
                {
                    let mut track = HistoryTrack {
                        media_type: None,
                        viewed_at: None,
                        history_key: None,
                        title: None,
                        artist: None,
                        album: None,
                        track_artist: None,
                        duration: None,
                        rating_key: None,
                        parent_rating_key: None,
                        grandparent_rating_key: None,
                        account_id: None,
                        library_section_id: None,
                    };

                    for attr in e.attributes().flatten() {
                        // FIX: Decode XML/HTML entities (&#339; → œ, &#8217; → ', etc.)
                        let raw = String::from_utf8_lossy(&attr.value);
                        let val = unescape(&raw)
                            .map(|s| s.into_owned())
                            .unwrap_or_else(|_| raw.into_owned());
                        match attr.key.as_ref() {
                            b"type" => track.media_type = Some(val),
                            b"viewedAt" => track.viewed_at = val.parse().ok(),
                            b"historyKey" => track.history_key = Some(val),
                            b"title" => track.title = Some(val),
                            b"grandparentTitle" => track.artist = Some(val),
                            b"parentTitle" => track.album = Some(val),
                            b"originalTitle" => track.track_artist = Some(val),
                            b"duration" => track.duration = val.parse().ok(),
                            b"ratingKey" => track.rating_key = Some(val),
                            b"parentRatingKey" => track.parent_rating_key = Some(val),
                            b"grandparentRatingKey" => track.grandparent_rating_key = Some(val),
                            b"accountID" => track.account_id = val.parse().ok(),
                            b"librarySectionID" => track.library_section_id = Some(val),
                            _ => {}
                        }
                    }

                    tracks.push(track);
                }
                Ok(Event::Eof) => break,
                Err(e) => {
                    warn!("Error parsing history XML: {}", e);
                    break;
                }
                _ => {}
            }
        }

        tracks
    }

    /// Fill in the duration and audio quality a history row does not carry.
    ///
    /// `/status/sessions/history/all` returns *no* `duration` and *no* `Media`
    /// element — verified against a live 1.42 server: a history row has 19
    /// attributes and neither is among them. So a listen banked from history
    /// landed with no running time and no codec, which is the whole of the
    /// "one track on the album lost its FLAC badge" report: the badge and the
    /// duration column go blank together, on exactly the tracks the live path
    /// missed (finished between polls, or the player stopped before the
    /// halfway gate).
    ///
    /// `/library/metadata/<ratingKey>` has both, and it describes the *file*
    /// rather than a playback session — which is the honest source for this.
    /// The one thing it cannot know is whether Plex transcoded on the way out;
    /// that is a property of a session that has already ended, so a
    /// history-derived listen keeps `is_transcoded` unset rather than claiming
    /// a direct play it cannot vouch for.
    /// The MusicBrainz ids Plex holds for a track, its album and its artist.
    ///
    /// Plex lists them only on the library items (`/library/metadata/<key>`),
    /// never in a session or a history row, so a listen asks for them once, as
    /// it is banked — three requests to the user's own server, none to
    /// MusicBrainz. The track's id is the **release track**, not the recording,
    /// so it is stored as that; a wrong recording id is worse than none. A
    /// failed request costs the id, never the listen.
    pub async fn musicbrainz_ids(&self, track: &PlexTrack) -> PlexMusicBrainz {
        // A video has no album or artist above it, and a concert chapter's key
        // is not Plex's: MusicBrainz enrichment finds its ids by name.
        if track.video.is_some() {
            return PlexMusicBrainz::default();
        }
        let guids = |key: Option<&String>| {
            let key = key.cloned();
            async move {
                let key = key?;
                let resp = self
                    .client
                    .get(format!("{}/library/metadata/{}", self.url, key))
                    .header("X-Plex-Token", &self.token)
                    .header("Accept", "application/json")
                    .send()
                    .await
                    .ok()
                    .filter(|r| r.status().is_success())?;
                let parsed = resp.json::<SessionsResponse>().await.ok()?;
                mbid_guid(&parsed.media_container.metadata.first()?.guids)
            }
        };
        PlexMusicBrainz {
            release_track: guids(Some(&track.rating_key)).await,
            release: guids(track.parent_rating_key.as_ref()).await,
            album_artist: guids(track.grandparent_rating_key.as_ref()).await,
        }
    }

    pub async fn hydrate_from_library(&self, track: &mut PlexTrack) {
        let endpoint = format!("{}/library/metadata/{}", self.url, track.rating_key);
        let resp = match self
            .client
            .get(&endpoint)
            .header("X-Plex-Token", &self.token)
            .header("Accept", "application/json")
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => r,
            Ok(r) => {
                debug!("Plex: metadata for {} returned {}", track.rating_key, r.status());
                return;
            }
            Err(e) => {
                debug!("Plex: metadata for {} failed: {}", track.rating_key, e);
                return;
            }
        };

        let Ok(parsed) = resp.json::<SessionsResponse>().await else {
            debug!("Plex: metadata for {} did not parse", track.rating_key);
            return;
        };
        let Some(meta) = parsed.media_container.metadata.into_iter().next() else {
            return;
        };

        if track.duration.is_none() {
            track.duration = meta.duration;
        }
        if track.audio_quality.is_none() {
            track.audio_quality = PlexTrack::extract_quality(&meta);
        }
    }

    /// Walk `/status/sessions/history/all` newest-first until it reaches
    /// something older than the window, then stop.
    ///
    /// **It used to ask for one page of 50 and stop there**, which is fine at a
    /// 60-second cadence and silently wrong after any gap: this walk exists to
    /// catch plays that finished between polls, and it was structurally
    /// incapable of catching more than fifty of them. On 2026-08-24 the tick
    /// stretched to 45–92 minutes and this page came back saturated at exactly
    /// fifty rows twenty-eight times — within roughly 2× of losing listens
    /// outright, with nothing anywhere saying so.
    ///
    /// Paging costs nothing in the ordinary case: at a healthy cadence the
    /// first page already reaches past the window at its bottom, so the loop
    /// stops after one request exactly as before. It spends more only when
    /// there is more to find, which is the case it exists for. Overlap is free
    /// — `source_id` is derived from the row, so `save_scrobble`'s uniqueness
    /// absorbs a row seen twice. Prefer a few redundant rows to a silent hole,
    /// which is the rule `navidrome::resume_point` already follows.
    async fn fetch_history_tracks(&mut self) -> Result<Vec<PlexTrack>, Box<dyn std::error::Error>> {
        let endpoint = format!("{}/status/sessions/history/all", self.url);

        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
        let window_floor = history_window_floor(self.history_seen_through, now);

        let mut history_tracks: Vec<HistoryTrack> = Vec::new();
        let mut start = 0usize;
        let mut pages = 0usize;
        loop {
            let resp = self
                .client
                .get(&endpoint)
                .query(&[("sort", "viewedAt:desc")])
                // Plex pages with these two headers rather than with `limit`.
                .header("X-Plex-Container-Start", start.to_string())
                .header("X-Plex-Container-Size", HISTORY_PAGE_SIZE.to_string())
                .header("X-Plex-Token", &self.token)
                .header("Accept", "application/xml")
                .send()
                .await?;

            if !resp.status().is_success() {
                warn!("History fetch failed: HTTP {}", resp.status());
                // Whatever earlier pages produced is still good — returning it
                // beats throwing the walk away because page four timed out.
                break;
            }

            let text = resp.text().await?;
            let page = Self::parse_history_xml(&text);
            let got = page.len();
            pages += 1;
            let more = Self::wants_another_page(&page, window_floor, start + got);
            history_tracks.extend(page);

            if !more {
                if start + got >= HISTORY_MAX_ROWS {
                    warn!(
                        "Plex history walk stopped at its {}-row ceiling without reaching the \
                         7-day edge — anything older is not being caught up",
                        HISTORY_MAX_ROWS
                    );
                }
                break;
            }
            start += got;
        }

        // Only when it is *not* the steady state. One page a minute is the
        // normal shape and logging it is 1,440 lines a day per source saying
        // nothing; more than one page means the walk is catching up, which is
        // the thing worth seeing — and it is the number that made the
        // seven-day-sweep bug visible in the first place.
        if pages > 1 {
            info!(
                "Plex history walk took {} pages for {} rows — catching up",
                pages,
                history_tracks.len()
            );
        } else {
            debug!("Processing {} history tracks from Plex (1 page)", history_tracks.len());
        }

        // Resume from what this walk actually saw, on the *server's* clock, so
        // a disagreement between its clock and ours cannot open a hole. A walk
        // that returned nothing leaves the cursor where it was, which widens
        // the next window by exactly the quiet period — correct, and
        // self-limiting at `HISTORY_MAX_LOOKBACK_SECS`.
        if let Some(newest) = history_tracks.iter().filter_map(|t| t.viewed_at).max() {
            self.history_seen_through =
                Some(self.history_seen_through.map_or(newest, |seen| seen.max(newest)));
        }

        let isolated = !self.filters.users_allow.is_empty();
        let history_tracks = Self::filtered_history(history_tracks, &self.filters, &self.libraries);
        Ok(Self::own_history_tracks(
            history_tracks,
            isolated,
            &self.filters.accounts_allow,
            window_floor,
        ))
    }

    /// Is another page of history worth asking for?
    ///
    /// Split out and pure for the reason `own_history_tracks` and
    /// `consume_sessions` are: it decides whether a listen is ever seen at all,
    /// and a rule like that must be testable without a server. The old code had
    /// no rule — it asked for fifty rows and stopped — so the answer to "did we
    /// catch everything?" was "only if fewer than fifty things happened", and
    /// nothing ever said which.
    ///
    /// Three ways to stop, and each is a different fact:
    ///
    /// * **A short page** is the end of the server's history. Nothing left.
    /// * **A page reaching past the window** is the end of what is wanted. Rows
    ///   come back `viewedAt:desc`, so once one predates the floor every row
    ///   after it does too.
    /// * **The ceiling** is the safety net, and the only one that is a *loss* —
    ///   so it is the only one the caller logs about.
    fn wants_another_page(page: &[HistoryTrack], window_floor: u64, rows_so_far: usize) -> bool {
        if page.len() < HISTORY_PAGE_SIZE {
            return false;
        }
        if rows_so_far >= HISTORY_MAX_ROWS {
            return false;
        }
        // A row with no `viewedAt` cannot place itself in time, so it is not
        // evidence that the edge has been reached — erring towards one more
        // request rather than towards a silent hole.
        !page.iter().filter_map(|t| t.viewed_at).any(|v| v < window_floor)
    }

    /// Keep the history rows that are this source's own, recent, and tracks.
    ///
    /// Split out of `fetch_history_tracks` so the ownership rule is testable
    /// without a server — the same reason `consume_sessions` was split out of
    /// `fetch_sessions`. It is state-free but it decides whose permanent public
    /// record a play lands on, which is the worst thing in this codebase to get
    /// wrong silently.
    ///
    /// `isolated` means the source is pinned to a Plex account (which every
    /// source built by `pipeline::build_source` is). When it is set and
    /// `accounts_allow` is empty, the allow-list could not be resolved to an
    /// id — so ownership is unknowable and **everything is dropped**. Banking
    /// them instead would attribute a housemate's listening to whoever's source
    /// row happened to walk the history first.
    fn own_history_tracks(
        history_tracks: Vec<HistoryTrack>,
        isolated: bool,
        accounts_allow: &[i64],
        oldest_allowed: u64,
    ) -> Vec<PlexTrack> {
        if isolated && accounts_allow.is_empty() {
            warn!(
                "Plex: skipping {} history rows — the allowed account id is unknown, so \
                 whose plays these are cannot be established",
                history_tracks.len()
            );
            return Vec::new();
        }

        let mut tracks = Vec::new();
        let mut foreign = 0usize;
        for h_track in history_tracks {
            if h_track.media_type.as_deref() != Some("track") {
                continue;
            }
            // A row with no `accountID` at all is unowned, not ours. Same rule
            // as an id belonging to someone else — an absent field must not be
            // the one gap that reopens this.
            if isolated && !h_track.account_id.is_some_and(|id| accounts_allow.contains(&id)) {
                foreign += 1;
                continue;
            }
            if let Some(ts) = h_track.viewed_at {
                if ts < oldest_allowed {
                    debug!("Skipping old history track (viewed_at: {})", ts);
                    continue;
                }
            }
            if let Some(track) = PlexTrack::from_history(h_track) {
                tracks.push(track);
            }
        }
        if foreign > 0 {
            debug!("Plex: {} history row(s) belonged to another account", foreign);
        }
        tracks
    }

    /// The library and device filters, applied to history rows (#70).
    ///
    /// A history row names its library only by section key and its device only
    /// by a numeric `deviceID`, so: the library is resolved through the
    /// server's section list, and a row whose library cannot be named is
    /// dropped whenever a library list is set. No device *name* is on the row
    /// at all, so with either device list set every history row is dropped —
    /// fail closed, like the account check. History only catches plays that
    /// ended between two polls; the live sessions, which do name the player,
    /// still record everything the device lists allow.
    fn filtered_history(
        rows: Vec<HistoryTrack>,
        filters: &PlexFilters,
        libraries: &[Library],
    ) -> Vec<HistoryTrack> {
        if !filters.devices_allow.is_empty() || !filters.devices_block.is_empty() {
            if !rows.is_empty() {
                debug!(
                    "Plex: {} history row(s) left to the live sessions — a device filter is set \
                     and a history row names no device",
                    rows.len()
                );
            }
            return Vec::new();
        }
        if filters.libraries_allow.is_empty() && filters.libraries_block.is_empty() {
            return rows;
        }
        rows.into_iter()
            .filter(|row| {
                let title = row.library_section_id.as_deref().and_then(|key| {
                    libraries.iter().find(|l| l.key == key).map(|l| l.title.to_lowercase())
                });
                match title {
                    Some(t) => library_passes(filters, &t),
                    None => false,
                }
            })
            .collect()
    }

    fn validate_session(&self, session: &SessionMetadata, video: bool) -> Option<String> {
        let user = session
            .user
            .as_ref()
            .and_then(|u| u.title.as_deref())
            .unwrap_or("unknown")
            .to_lowercase();

        if !self.filters.users_allow.is_empty() && !self.filters.users_allow.contains(&user) {
            return Some(format!("User not in allow list: {}", user));
        }
        if self.filters.users_block.contains(&user) {
            return Some(format!("User in block list: {}", user));
        }

        match &session.library_section_title {
            Some(lib) => {
                if !library_passes(&self.filters, &lib.to_lowercase()) {
                    return Some(format!("Library filtered out: {}", lib));
                }
                // A video counted under "Count music videos" comes from a
                // video library by definition; the lists still apply.
                if !video
                    && !self
                        .libraries
                        .iter()
                        .any(|l| l.title == *lib && l.collection_type == "artist")
                {
                    return Some(format!("Not a music library: {}", lib));
                }
            }
            // A library list is a promise about which library a play came from;
            // a session that doesn't say cannot keep it.
            None if !self.filters.libraries_allow.is_empty()
                || !self.filters.libraries_block.is_empty() =>
            {
                return Some("Library filtered out: the session names none".into());
            }
            None => {}
        }

        device_filtered_out(&self.filters, session.player.as_ref())
    }

    pub fn cleanup_sessions(&mut self, max_age_seconds: u64) {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
        let before_count = self.session_states.len();
        self.session_states.retain(|_, state| now - state.last_seen < max_age_seconds);
        let removed = before_count - self.session_states.len();
        if removed > 0 {
            debug!("Cleaned up {} stale sessions", removed);
        }
    }

    pub async fn get_playback_data(&mut self) -> Result<SessionResult, Box<dyn std::error::Error>> {
        self.fetch_sessions_extended(None).await
    }

    pub async fn fetch_sessions(&mut self) -> Result<Vec<Play>, Box<dyn std::error::Error>> {
        let result = self.fetch_sessions_extended(None).await?;
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
        Ok(result
            .ready_to_scrobble
            .into_iter()
            .map(|track| track.to_play(&format!("scrobble-{}", now)))
            .collect())
    }
}

#[async_trait]
impl MusicSource for PlexSource {
    fn name(&self) -> &str {
        "Plex"
    }
    fn set_scrobble_threshold(&mut self, threshold: crate::models::ScrobbleThreshold) {
        self.threshold = threshold;
    }
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
    async fn fetch_new_plays(
        &mut self,
        _last_checked: u64,
    ) -> Result<Vec<Play>, Box<dyn std::error::Error>> {
        self.fetch_sessions().await
    }
}

/// Is this a key `PlexSource::fetch_image` may ask for?
///
/// It arrives back from the browser when a picture is chosen, so it is checked
/// rather than trusted: a path must stay under `/library/metadata/`, and
/// anything else must be an `http(s)` URL, which only ever reaches Plex's
/// transcoder as a parameter and is never fetched by Tapedeck.
pub(crate) fn plex_image_key_ok(key: &str) -> bool {
    if key.starts_with('/') {
        return key.starts_with("/library/metadata/") && !key.contains("..");
    }
    reqwest::Url::parse(key).is_ok_and(|u| matches!(u.scheme(), "http" | "https"))
}

/// What a person calls one of Plex's image providers.
fn plex_provider_name(p: &str) -> String {
    match p {
        "lastfm" => "Last.fm".into(),
        "discogs" => "Discogs".into(),
        "tivo" => "TiVo".into(),
        "fanarttv" => "fanart.tv".into(),
        "theaudiodb" => "TheAudioDB".into(),
        other => other.to_string(),
    }
}

/// Read a `/posters` or `/arts` body. See `PlexSource::artist_images`.
pub(crate) fn parse_plex_images(body: &serde_json::Value) -> Vec<super::LibraryImage> {
    let container = &body["MediaContainer"];
    let items = ["Metadata", "Photo"].iter().filter_map(|k| container[*k].as_array()).flatten();
    let text = |v: &serde_json::Value| v.as_str().map(str::to_string).filter(|s| !s.is_empty());
    let mut out = Vec::new();
    for item in items {
        // **`key`, not `thumb`.** For a picture Plex holds the two are the same
        // path. For one an agent found online, `key` is the original (Discogs,
        // `metadata-static.plex.tv`) and `thumb` is a 225×336 crop of it on
        // `images.plex.tv` — choosing that would keep a thumbnail as the
        // picture. Confirmed against a real server on 2026-10-24.
        let Some(key) = text(&item["key"]).or_else(|| text(&item["thumb"])) else { continue };
        if !plex_image_key_ok(&key) {
            continue;
        }
        let selected = match &item["selected"] {
            serde_json::Value::Bool(b) => *b,
            serde_json::Value::Number(n) => n.as_i64() == Some(1),
            serde_json::Value::String(s) => s == "1" || s == "true",
            _ => false,
        };
        // Plex's own music agent names its sources plainly (`lastfm`,
        // `discogs`, `tivo`); a legacy agent sends a dotted id whose last
        // segment is the same thing.
        let provider = text(&item["provider"])
            .map(|p| p.rsplit('.').next().unwrap_or(&p).to_string())
            .filter(|p| p != "music" && p != "local")
            .map(|p| plex_provider_name(&p));
        out.push(super::LibraryImage {
            // Never handed to the browser, even when it is a URL: an agent's
            // image can sit behind plex.tv's own auth, and the transcoder
            // already knows how to reach it.
            remote: false,
            key,
            provider,
            selected,
            width: None,
            height: None,
            thumb: None,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `/library/metadata/{id}/posters`, **captured from a real Plex on
    /// 2026-10-24** (The Marías, Plex's own music agent) and trimmed to one of
    /// each kind: the poster Plex holds and shows, and two an agent found
    /// online. `thumb` on the online ones is a 225×336 crop on
    /// `images.plex.tv`, which is exactly what must not become the key.
    #[test]
    fn a_real_poster_list_reads_into_tiles() {
        let body = serde_json::json!({ "MediaContainer": {
            "size": 3,
            "identifier": "com.plexapp.plugins.library",
            "mediaTagPrefix": "/system/bundle/media/flags/",
            "mediaTagVersion": 1786914632,
            "Metadata": [
                {
                    "key": "/library/metadata/101357/file?url=metadata%3A%2F%2Fposters%2Ftv%2Eplex%2Eagents%2Emusic_37e648aaf6783c81a2926225b0f990e4e572091f",
                    "ratingKey": "metadata://posters/tv.plex.agents.music_37e648aaf6783c81a2926225b0f990e4e572091f",
                    "thumb": "/library/metadata/101357/file?url=metadata%3A%2F%2Fposters%2Ftv%2Eplex%2Eagents%2Emusic_37e648aaf6783c81a2926225b0f990e4e572091f",
                    "selected": true,
                    "provider": "lastfm"
                },
                {
                    "key": "https://i.discogs.com/nDoj8dyBGhUMed7l8XWjKYyNXOQxZHhW1UYuDzG_5Qc/rs:fit/g:sm/q:90/h:600/w:600/czM6Ly9kaXNjb2dz/LWRhdGFiYXNlLWlt/YWdlcy9BLTY4NjY1/MjctMTc0NjkyNTQw/Ni0xMzg4LmpwZWc.jpeg",
                    "ratingKey": "https://i.discogs.com/nDoj8dyBGhUMed7l8XWjKYyNXOQxZHhW1UYuDzG_5Qc/rs:fit/g:sm/q:90/h:600/w:600/czM6Ly9kaXNjb2dz/LWRhdGFiYXNlLWlt/YWdlcy9BLTY4NjY1/MjctMTc0NjkyNTQw/Ni0xMzg4LmpwZWc.jpeg",
                    "thumb": "https://images.plex.tv/photo?height=336&width=225&minSize=1&upscale=1&url=https%3A%2F%2Fi%2Ediscogs%2Ecom%2FnDoj8dyBGhUMed7l8XWjKYyNXOQxZHhW1UYuDzG_5Qc%2Frs%3Afit%2Fg%3Asm%2Fq%3A90%2Fh%3A600%2Fw%3A600%2FczM6Ly9kaXNjb2dz%2FLWRhdGFiYXNlLWlt%2FYWdlcy9BLTY4NjY1%2FMjctMTc0NjkyNTQw%2FNi0xMzg4LmpwZWc%2Ejpeg",
                    "selected": false,
                    "provider": "discogs"
                },
                {
                    "key": "https://metadata-static.plex.tv/8/3504b0f3b0/8b5a1ef84fd9441c28f184fc99125adf.jpg",
                    "ratingKey": "https://metadata-static.plex.tv/8/3504b0f3b0/8b5a1ef84fd9441c28f184fc99125adf.jpg",
                    "thumb": "https://images.plex.tv/photo?height=336&width=225&minSize=1&upscale=1&url=https%3A%2F%2Fmetadata-static%2Eplex%2Etv%2F8%2F3504b0f3b0%2F8b5a1ef84fd9441c28f184fc99125adf%2Ejpg",
                    "selected": false,
                    "provider": "tivo"
                }
            ]
        }});
        let got = parse_plex_images(&body);
        assert_eq!(got.len(), 3);
        assert!(got[0].selected && got[0].key.starts_with("/library/metadata/101357/file?url="));
        assert_eq!(got[0].provider.as_deref(), Some("Last.fm"));
        assert!(got[1].key.starts_with("https://i.discogs.com/"), "the original, not the crop");
        assert_eq!(got[1].provider.as_deref(), Some("Discogs"));
        assert_eq!(
            got[2].key,
            "https://metadata-static.plex.tv/8/3504b0f3b0/8b5a1ef84fd9441c28f184fc99125adf.jpg"
        );
        assert_eq!(got[2].provider.as_deref(), Some("TiVo"));
        assert!(got.iter().all(|i| !i.key.contains("images.plex.tv")));
        assert!(got.iter().all(|i| !i.remote), "Plex pictures always go through Plex");

        // An artist with no backgrounds: the same container, no `Metadata`.
        let empty = serde_json::json!({ "MediaContainer": {
            "size": 0, "identifier": "com.plexapp.plugins.library",
            "mediaTagPrefix": "/system/bundle/media/flags/", "mediaTagVersion": 1786914632
        }});
        assert!(parse_plex_images(&empty).is_empty());
    }

    /// The leniency kept for the `/arts` body nobody has seen full: items under
    /// `Photo`, `selected` as a string, an entry that is not a picture.
    #[test]
    fn an_unseen_spelling_still_reads() {
        let photo = serde_json::json!({ "MediaContainer": { "Photo": [
            { "thumb": "/library/metadata/41/thumb/1700000000", "selected": "1" },
            { "key": "/:/prefs", "thumb": "/:/prefs" }
        ]}});
        let got = parse_plex_images(&photo);
        assert_eq!(got.len(), 1);
        assert!(got[0].selected);
    }

    fn track(offset_ms: u64) -> PlexTrack {
        PlexTrack {
            title: "Xtal".into(),
            artist: "Aphex Twin".into(),
            track_artist: None,
            album: Some("Selected Ambient Works 85-92".into()),
            duration: Some(300_000),
            view_offset: Some(offset_ms),
            rating_key: "rk1".into(),
            parent_rating_key: None,
            grandparent_rating_key: None,
            session_key: Some("sk1".into()),
            viewed_at: None,
            started_at: None,
            audio_quality: None,
            plex_user: None,
            plex_account_id: None,
            history_key: None,
            player: None,
            paused: false,
            video: None,
            track_number: None,
        }
    }

    fn hrow(viewed_at: Option<u64>) -> HistoryTrack {
        HistoryTrack {
            media_type: Some("track".into()),
            viewed_at,
            history_key: None,
            title: Some("Xtal".into()),
            artist: Some("Aphex Twin".into()),
            album: None,
            track_artist: None,
            duration: None,
            rating_key: Some("rk1".into()),
            parent_rating_key: None,
            grandparent_rating_key: None,
            account_id: Some(1),
            library_section_id: None,
        }
    }

    // ── #70: the library and device filters ──

    fn filtered(lists: &[(&str, &[&str])]) -> PlexSource {
        let mut f = PlexFilters { users_allow: vec!["ashwin".into()], ..Default::default() };
        for (key, items) in lists {
            let v: Vec<String> = items.iter().map(|i| i.to_lowercase()).collect();
            match *key {
                "libraries_allow" => f.libraries_allow = v,
                "libraries_block" => f.libraries_block = v,
                "devices_allow" => f.devices_allow = v,
                "devices_block" => f.devices_block = v,
                _ => unreachable!(),
            }
        }
        let mut plex = PlexSource::with_filters("http://plex".into(), "t".into(), f, Egress::Open);
        plex.libraries = vec![
            Library { key: "3".into(), title: "Music".into(), collection_type: "artist".into() },
            Library { key: "7".into(), title: "Podcasts".into(), collection_type: "artist".into() },
        ];
        plex
    }

    /// A live session as Plex sends it, from `library` on `player`.
    fn live(library: Option<&str>, player: Option<serde_json::Value>) -> SessionMetadata {
        let mut v = serde_json::json!({
            "type": "track", "title": "Xtal", "grandparentTitle": "Aphex Twin",
            "User": { "title": "Ashwin" },
        });
        if let Some(l) = library {
            v["librarySectionTitle"] = l.into();
        }
        if let Some(p) = player {
            v["Player"] = p;
        }
        serde_json::from_value(v).unwrap()
    }

    fn living_room() -> serde_json::Value {
        serde_json::json!({ "title": "Living Room", "product": "Plexamp",
                            "platform": "Android", "device": "Shield", "machineIdentifier": "m1" })
    }

    #[test]
    fn a_blocked_library_is_not_recorded_live() {
        let plex = filtered(&[("libraries_block", &["Podcasts"])]);
        assert!(plex.validate_session(&live(Some("Podcasts"), None), false).is_some());
        assert_eq!(plex.validate_session(&live(Some("Music"), None), false), None);
    }

    #[test]
    fn a_block_wins_over_an_allow() {
        let plex = filtered(&[("libraries_allow", &["Music"]), ("libraries_block", &["Music"])]);
        assert!(plex.validate_session(&live(Some("Music"), None), false).is_some());
    }

    #[test]
    fn a_session_naming_no_library_fails_a_library_filter() {
        let plex = filtered(&[("libraries_block", &["Podcasts"])]);
        assert!(plex.validate_session(&live(None, None), false).is_some());
        // …and passes when nothing is filtered by library.
        assert_eq!(filtered(&[]).validate_session(&live(None, None), false), None);
    }

    #[test]
    fn a_blocked_device_is_not_recorded_by_any_of_its_names() {
        for name in ["Living Room", "plexamp", "ANDROID", "Shield"] {
            let plex = filtered(&[("devices_block", &[name])]);
            let why = plex.validate_session(&live(Some("Music"), Some(living_room())), false);
            assert!(why.is_some_and(|w| w.contains("block")), "{name}");
        }
        let plex = filtered(&[("devices_block", &["Chrome"])]);
        assert_eq!(plex.validate_session(&live(Some("Music"), Some(living_room())), false), None);
    }

    #[test]
    fn a_device_allow_list_admits_only_its_devices() {
        let plex = filtered(&[("devices_allow", &["Living Room"])]);
        assert_eq!(plex.validate_session(&live(Some("Music"), Some(living_room())), false), None);
        let web = serde_json::json!({ "title": "Firefox", "product": "Plex Web",
                                      "platform": "Firefox", "machineIdentifier": "m2" });
        assert!(plex.validate_session(&live(Some("Music"), Some(web)), false).is_some());
        // A session that names no player cannot be shown to be on the list.
        assert!(plex.validate_session(&live(Some("Music"), None), false).is_some());
    }

    fn hrow_in(section: Option<&str>) -> HistoryTrack {
        HistoryTrack { library_section_id: section.map(Into::into), ..hrow(Some(FLOOR)) }
    }

    #[test]
    fn history_rows_answer_to_the_library_lists_by_section_key() {
        let plex = filtered(&[("libraries_block", &["Podcasts"])]);
        let rows = vec![hrow_in(Some("3")), hrow_in(Some("7")), hrow_in(Some("99")), hrow_in(None)];
        let kept = PlexSource::filtered_history(rows, &plex.filters, &plex.libraries);
        // Music kept; Podcasts blocked; a section or row that can't be named is
        // not shown to pass, so it goes too.
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].library_section_id.as_deref(), Some("3"));

        let plex = filtered(&[("libraries_allow", &["Podcasts"])]);
        let kept = PlexSource::filtered_history(
            vec![hrow_in(Some("3")), hrow_in(Some("7"))],
            &plex.filters,
            &plex.libraries,
        );
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].library_section_id.as_deref(), Some("7"));
    }

    #[test]
    fn history_rows_are_left_to_live_sessions_under_a_device_filter() {
        for list in ["devices_allow", "devices_block"] {
            let plex = filtered(&[(list, &["Living Room"])]);
            let kept = PlexSource::filtered_history(
                vec![hrow_in(Some("3"))],
                &plex.filters,
                &plex.libraries,
            );
            assert!(kept.is_empty(), "{list}");
        }
        // No filter at all: history is untouched.
        let plex = filtered(&[]);
        let kept = PlexSource::filtered_history(
            vec![hrow_in(Some("3")), hrow_in(None)],
            &plex.filters,
            &plex.libraries,
        );
        assert_eq!(kept.len(), 2);
    }

    #[test]
    fn a_history_row_carries_its_library_section() {
        let rows = PlexSource::parse_history_xml(REAL_HISTORY_XML);
        assert_eq!(rows[0].library_section_id.as_deref(), Some("3"));
    }

    const DAY: u64 = 86_400;
    /// An arbitrary window floor, standing in for "seven days ago".
    const FLOOR: u64 = 1_000_000;

    /// The case reported on 2026-08-24, and the reason this paginates at all.
    ///
    /// The tick had stretched to 45–92 minutes, so a catch-up legitimately had
    /// ~70 plays waiting. One page of fifty came back **full**, which the old
    /// code read as "done" — the other twenty were never asked for and nothing
    /// anywhere said so. A saturated page still inside the window means there
    /// is more behind it.
    /// **The steady state is one page, not fourteen.**
    ///
    /// Measured on the real instance on 2026-08-27, in the *healthy* hours as
    /// well as the sick ones: 650 rows over 14 requests, once a minute, per
    /// user, forever — because the floor was hardcoded to seven days and the
    /// `min_timestamp` parameter was never read. A minute of listening is a
    /// handful of rows, and that is what a walk resuming from its own cursor
    /// asks for.
    #[test]
    fn a_resumed_walk_asks_for_a_minute_of_history_and_not_a_week() {
        const NOW: u64 = 1_800_000_000;
        let floor = history_window_floor(Some(NOW - 60), NOW);
        assert_eq!(floor, NOW - 60 - HISTORY_SLACK_SECS);
        assert!(
            NOW - floor < HISTORY_MAX_LOOKBACK_SECS / 24,
            "a steady-state walk should look back hours at most, not {}s",
            NOW - floor
        );
    }

    /// A cold start still sweeps the whole window — that is what makes a
    /// restart after an outage catch up, and it is the half a resume cursor is
    /// most likely to break.
    #[test]
    fn a_cold_start_still_sweeps_the_full_window() {
        const NOW: u64 = 1_800_000_000;
        assert_eq!(history_window_floor(None, NOW), NOW - HISTORY_MAX_LOOKBACK_SECS);
    }

    /// And a cursor left behind by a long silence never walks further back than
    /// the window, so this cannot become an unbounded scan of somebody's whole
    /// Plex history.
    #[test]
    fn a_stale_cursor_is_clamped_to_the_window() {
        const NOW: u64 = 1_800_000_000;
        let ancient = NOW - 400 * 86400;
        assert_eq!(history_window_floor(Some(ancient), NOW), NOW - HISTORY_MAX_LOOKBACK_SECS);
    }

    /// The rewind is the whole safety argument: two clocks are involved
    /// (`viewedAt` is Plex's, everything else is ours) and a row landing just
    /// under the mark between two walks would otherwise never be looked at
    /// again. Overlap is free — a row's `source_id` is derived from the row.
    #[test]
    fn the_cursor_rewinds_rather_than_resuming_exactly() {
        const NOW: u64 = 1_800_000_000;
        let seen = NOW - 60;
        let floor = history_window_floor(Some(seen), NOW);
        // A row stamped *at* the cursor, and one stamped just under it, must
        // both still be inside the next window — that is the hole a cursor
        // that resumed exactly would leave, and nothing would ever look again.
        assert!(floor <= seen, "a row at the cursor must be re-read");
        assert!(floor < seen.saturating_sub(1), "so must one just under it");
        assert_eq!(floor, seen - HISTORY_SLACK_SECS, "the rewind is the slack, not an accident");
    }

    #[test]
    fn a_full_page_inside_the_window_is_not_the_end_of_the_backfill() {
        let page: Vec<HistoryTrack> =
            (0..HISTORY_PAGE_SIZE).map(|i| hrow(Some(FLOOR + DAY + i as u64))).collect();
        assert!(
            PlexSource::wants_another_page(&page, FLOOR, page.len()),
            "fifty rows all inside the window means there are probably more"
        );
    }

    /// And the ordinary case is one request — but only because the *window*
    /// is a minute wide. This used to be justified by "at a healthy cadence the
    /// first page already reaches past the window", which was wrong: fifty rows
    /// reach back hours and the window was seven days, so the walk always ran
    /// to the full seven. See `history_window_floor`.
    #[test]
    fn a_page_reaching_past_the_window_stops_the_walk() {
        let mut page: Vec<HistoryTrack> =
            (0..HISTORY_PAGE_SIZE - 1).map(|i| hrow(Some(FLOOR + DAY + i as u64))).collect();
        page.push(hrow(Some(FLOOR - 1))); // older than the floor
        assert!(!PlexSource::wants_another_page(&page, FLOOR, page.len()));
    }

    /// **The whole point, counted in requests.** A week of ordinary listening
    /// walked fourteen pages every sync; the same history behind a resumed
    /// cursor walks one. Asserted on the *number of requests* rather than on
    /// the floor, because that is the cost that was actually being paid — 14
    /// round trips to Plex and 650 rows through dedup, once a minute per user,
    /// in the healthy hours as much as the sick ones.
    #[test]
    fn a_week_of_history_costs_one_page_to_resume_and_fourteen_to_sweep() {
        const NOW: u64 = 1_800_000_000;
        // A play every fifteen minutes for a week: 672 rows, newest first.
        let history: Vec<HistoryTrack> =
            (0..672).map(|i| hrow(Some(NOW - i as u64 * 900))).collect();

        // Walk the same loop `fetch_history_tracks` runs, counting requests.
        let pages_for = |floor: u64| {
            let mut start = 0usize;
            let mut pages = 0usize;
            loop {
                let end = (start + HISTORY_PAGE_SIZE).min(history.len());
                let page = &history[start..end];
                let got = page.len();
                pages += 1;
                if !PlexSource::wants_another_page(page, floor, start + got) {
                    break pages;
                }
                start += got;
            }
        };

        let swept = pages_for(history_window_floor(None, NOW));
        let resumed = pages_for(history_window_floor(Some(NOW - 60), NOW));

        assert!(swept >= 13, "a cold start really does sweep the week: {swept} page(s)");
        assert_eq!(resumed, 1, "a resumed walk is one request, not {resumed}");
    }

    /// A short page is the end of the server's history, whatever its dates.
    #[test]
    fn a_short_page_is_the_end_of_the_history() {
        let page: Vec<HistoryTrack> = (0..3).map(|i| hrow(Some(FLOOR + DAY + i as u64))).collect();
        assert!(!PlexSource::wants_another_page(&page, FLOOR, page.len()));
    }

    /// The ceiling bounds one walk, so a pathological history cannot make a
    /// single tick unbounded — the failure this whole area is being fixed for.
    #[test]
    fn the_walk_has_a_ceiling_so_one_tick_cannot_run_away() {
        let page: Vec<HistoryTrack> =
            (0..HISTORY_PAGE_SIZE).map(|i| hrow(Some(FLOOR + DAY + i as u64))).collect();
        assert!(!PlexSource::wants_another_page(&page, FLOOR, HISTORY_MAX_ROWS));
    }

    /// A row with no `viewedAt` cannot place itself in time, so it is not
    /// evidence that the edge was reached. Erring towards one more request
    /// beats erring towards a silent hole — the rule `resume_point` follows.
    #[test]
    fn a_row_with_no_timestamp_does_not_end_the_walk() {
        let mut page: Vec<HistoryTrack> =
            (0..HISTORY_PAGE_SIZE - 1).map(|i| hrow(Some(FLOOR + DAY + i as u64))).collect();
        page.push(hrow(None));
        assert!(PlexSource::wants_another_page(&page, FLOOR, page.len()));
    }

    /// A track dropped before it counted is a skip, and says how far in.
    ///
    /// Plex keeps its own copy of the session state machine rather than using
    /// `SessionTracker`, so it needs its own copy of this rule — and its own
    /// test, because the two can drift without anything erroring.
    /// The playhead dragged past halfway on a **paused** player is not a
    /// listen; it counts once the player plays (media lab, 2026-11-21:
    /// PLEX_PAUSED_COUNTS). The Jellyfin/Emby tracker has the same gate.
    #[tokio::test]
    async fn a_track_moved_past_halfway_while_paused_counts_only_once_it_plays() {
        let mut src = PlexSource::new("http://localhost:32400".into(), "t".into(), Egress::Open);
        let mut r = SessionResult::default();
        src.process_live_track(track(90_000), true, &mut r).await;
        let mut r = SessionResult::default();
        src.process_live_track(track(180_000), false, &mut r).await;
        assert!(r.ready_to_scrobble.is_empty(), "paused at 60 %: not yet");
        let mut r = SessionResult::default();
        src.process_live_track(track(182_000), true, &mut r).await;
        assert_eq!(r.ready_to_scrobble.len(), 1, "playing again: now it counts");
    }

    /// #134: Plex writes the paused play into its history once the playhead
    /// passes its mark, and the history walk must leave that row alone: the
    /// live tracker refused it. Plays it never refused still come through.
    #[tokio::test]
    async fn the_history_walk_leaves_a_play_refused_while_paused_alone() {
        let mut src = PlexSource::new("http://localhost:32400".into(), "t".into(), Egress::Open);
        let mut r = SessionResult::default();
        src.process_live_track(track(90_000), true, &mut r).await;
        src.process_live_track(track(180_000), false, &mut r).await;
        assert!(r.ready_to_scrobble.is_empty(), "refused live: paused");

        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
        let mut row = track(0);
        row.viewed_at = Some(now);
        assert!(src.refused_live(&row), "the paused play, in Plex's history");

        // The same item, played an hour earlier while nothing watched.
        row.viewed_at = Some(now - 3_600);
        assert!(!src.refused_live(&row), "a play the tracker never saw");
        // Another item.
        row.viewed_at = Some(now);
        row.rating_key = "another".into();
        assert!(!src.refused_live(&row));

        // Watched playing, never refused: history still catches what crossed
        // between the last poll and the stop.
        let mut src = PlexSource::new("http://localhost:32400".into(), "t".into(), Egress::Open);
        src.process_live_track(track(80_000), true, &mut SessionResult::default()).await;
        let mut row = track(0);
        row.viewed_at = Some(now);
        assert!(!src.refused_live(&row));
    }

    /// A live listen is stamped with when it **started**, not when it crossed.
    #[tokio::test]
    async fn a_live_listen_is_stamped_when_the_play_began() {
        let mut src = PlexSource::new("http://localhost:32400".into(), "t".into(), Egress::Open);
        let mut r = SessionResult::default();
        src.process_live_track(track(160_000), true, &mut r).await;
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
        let play = r.ready_to_scrobble[0].to_play("scrobble-1");
        assert!((now - 162..=now - 159).contains(&play.timestamp), "{}", play.timestamp);
    }

    /// Plex joins a multi-valued artist tag with a bare `;`, and a credit can
    /// carry "feat."; each name is its own artist, the record's artist first.
    #[test]
    fn a_joined_performer_credit_is_split_into_its_artists() {
        let credit = |record: &str, performer: &str| {
            let mut t = track(0);
            t.artist = record.into();
            t.track_artist = Some(performer.into());
            let p = t.to_play("np");
            (p.artist, p.artists.unwrap_or_default().join("; "))
        };
        let both = ("Ilse Varga".to_string(), "Ilse Varga; Tomas Brandt".to_string());
        assert_eq!(credit("Ilse Varga", "Ilse Varga;Tomas Brandt"), both);
        assert_eq!(credit("Ilse Varga", "Ilse Varga; Tomas Brandt"), both);
        assert_eq!(credit("Ilse Varga", "Ilse Varga feat. Tomas Brandt"), both);
        assert_eq!(
            credit("Lab Orchestra", "Meera Iyer;Arjun Rao"),
            ("Lab Orchestra".into(), "Lab Orchestra; Meera Iyer; Arjun Rao".into())
        );
        // An ampersand is inside a name, never a separator.
        assert_eq!(
            credit("Ilse Varga", "Moss & Fern"),
            ("Ilse Varga".into(), "Ilse Varga; Moss & Fern".into())
        );
        // A compilation: the performers are the credit.
        assert_eq!(
            credit("Various Artists", "Meera Iyer;Arjun Rao"),
            ("Meera Iyer".into(), "Meera Iyer; Arjun Rao".into())
        );
    }

    /// `Guid` as Plex 1.43.5 lists it on a tagged track (media lab).
    #[test]
    fn plex_mbid_guids_are_read_and_only_fill_blanks() {
        let meta: SessionMetadata = serde_json::from_str(
            r#"{"type":"track","guid":"plex://track/5d07d262403c6402905cb2d3",
                "Guid":[{"id":"mbid://0eb09320-6af5-39b9-86ef-a4a00572bc82"}]}"#,
        )
        .unwrap();
        assert_eq!(mbid_guid(&meta.guids).as_deref(), Some("0eb09320-6af5-39b9-86ef-a4a00572bc82"));
        assert_eq!(mbid_guid(&[PlexGuid { id: "plex://track/x".into() }]), None);

        let ids = PlexMusicBrainz {
            release_track: Some("rt".into()),
            release: Some("rel".into()),
            album_artist: Some("aa".into()),
        };
        let mut play = track(0).to_play("np");
        play.mbid_release = Some("from-the-source".into());
        ids.apply(&mut play);
        assert_eq!(play.mbid_release_track.as_deref(), Some("rt"));
        assert_eq!(play.mbid_release.as_deref(), Some("from-the-source"), "never overwritten");
        assert_eq!(play.mbid_album_artist, Some(vec!["aa".to_string()]));
        assert_eq!(play.mbid_recording, None, "a release track is not a recording");
    }

    #[tokio::test]
    async fn a_track_dropped_before_the_threshold_is_recorded_as_a_skip() {
        let mut src = PlexSource::new("http://localhost:32400".into(), "t".into(), Egress::Open);

        // Twenty seconds into a five-minute track, then the listener moves on.
        let mut r = SessionResult::default();
        src.process_live_track(track(20_000), true, &mut r).await;
        assert!(r.skipped.is_empty(), "nothing has been displaced yet");

        let mut next = track(0);
        next.rating_key = "rk2".into();
        next.title = "Ageispolis".into();
        let mut r = SessionResult::default();
        src.process_live_track(next, true, &mut r).await;

        assert_eq!(r.skipped.len(), 1, "the displaced track is a skip");
        assert_eq!(r.skipped[0].title, "Xtal");
        assert_eq!(
            r.skipped[0].view_offset,
            Some(20_000),
            "how far in they got, not where the new track is"
        );
        assert!(r.ready_to_scrobble.is_empty());
    }

    // ---- music on the video side (#161), against real captures ----

    fn fixture_item(json: &str) -> SessionMetadata {
        serde_json::from_str::<SessionsResponse>(json)
            .expect("a captured Plex response parses")
            .media_container
            .metadata
            .remove(0)
    }

    fn facts_of(meta: SessionMetadata) -> ItemFacts {
        ItemFacts {
            source: PlexTrack::extract_quality(&meta),
            title: meta.title.clone(),
            chapters: meta.chapters,
        }
    }

    const CONCERT_SESSION: &str = include_str!("../fixtures/plex/session-concert-transcoded.json");
    const CONCERT_ITEM: &str = include_str!("../fixtures/plex/metadata-concert-blues-pills.json");

    #[test]
    fn a_transcoding_session_is_scored_by_its_source_and_what_was_sent() {
        // Plex Web turned the concert's FLAC into AAC 2.0 at 256 kbps. The
        // session's own stream says "aac": read alone, that was a plain AAC
        // play that was never transcoded.
        let q = PlexTrack::extract_quality(&fixture_item(CONCERT_SESSION)).unwrap();
        assert_eq!(q.codec.as_deref(), Some("flac"));
        assert_eq!(q.is_transcoded, Some(true));
        assert_eq!(q.delivery_codec.as_deref(), Some("aac"));
        assert_eq!(q.delivery_bitrate, Some(256));
        assert_eq!(q.bitrate, None, "256 kbps is what was sent, not the file");
        assert_eq!(q.quality_score, Some(90.0), "AAC 256 is the weakest link");
    }

    #[test]
    fn a_concert_plays_as_its_chapters() {
        let mut src = PlexSource::new("http://plex".into(), "t".into(), Egress::Open);
        let facts = facts_of(fixture_item(CONCERT_ITEM));
        assert_eq!(facts.chapters.len(), 9);
        let src_q = facts.source.clone().unwrap();
        assert_eq!((src_q.codec.as_deref(), src_q.sample_rate), (Some("flac"), Some(48_000)));

        // Three minutes in: the first song, 4:56 long.
        let t = src
            .video_track(fixture_item(CONCERT_SESSION), VideoKind::Concert, Some(facts.clone()))
            .unwrap();
        assert_eq!(t.title, "High Class Woman");
        assert_eq!(t.artist, "Blues Pills");
        assert_eq!(t.album.as_deref(), Some("Lady in Gold - Live in Paris"));
        assert_eq!(t.rating_key, "247286:1");
        assert_eq!((t.duration, t.view_offset), (Some(296_160), Some(180_000)));
        assert_eq!(t.track_number, Some(1));
        let q = t.audio_quality.as_ref().unwrap();
        assert_eq!(q.sample_rate, Some(48_000), "the file's own stream fills the source");
        assert_eq!(q.delivery_codec.as_deref(), Some("aac"));
        assert_eq!(q.quality_score, Some(90.0));

        let play = t.to_play("scrobble-1");
        assert!(play.source_id.starts_with(crate::scoring::VIDEO_SOURCE_PREFIX));
        assert_eq!(
            crate::scoring::Medium::for_listen(&play.source_name, &play.source_id, None),
            crate::scoring::Medium::Video
        );
        assert_eq!(play.album_artist.as_deref(), Some("Blues Pills"));
        assert_eq!(play.track_number, Some(1));

        // Twenty minutes in is the fourth song.
        let mut later = fixture_item(CONCERT_SESSION);
        later.view_offset = Some(1_200_000);
        let t = src.video_track(later, VideoKind::Concert, Some(facts)).unwrap();
        assert_eq!((t.title.as_str(), t.rating_key.as_str()), ("Dig In", "247286:4"));
    }

    #[test]
    fn a_concert_with_unnamed_chapters_counts_nothing() {
        let mut src = PlexSource::new("http://plex".into(), "t".into(), Egress::Open);
        let queen = facts_of(fixture_item(include_str!(
            "../fixtures/plex/metadata-concert-queen-disc2.json"
        )));
        assert!(!queen.chapters.is_empty());
        let mut session = fixture_item(CONCERT_SESSION);
        session.rating_key = Some("247288".into());
        assert!(src.video_track(session, VideoKind::Concert, Some(queen)).is_none());
        assert!(src.refused_videos.contains("247288"), "the reason is logged once");
    }

    #[test]
    fn a_music_video_is_one_track_filed_under_its_folder() {
        let mut src = PlexSource::new("http://plex".into(), "t".into(), Egress::Open);
        let session =
            fixture_item(include_str!("../fixtures/plex/session-musicvideo-transcoded.json"));
        assert_eq!(
            video_kind(session.media_type.as_deref(), session.subtype.as_deref()),
            Some(VideoKind::MusicVideo)
        );
        let facts = facts_of(fixture_item(include_str!(
            "../fixtures/plex/metadata-musicvideo-pineapple-thief.json"
        )));
        let t = src.video_track(session, VideoKind::MusicVideo, Some(facts)).unwrap();
        assert_eq!(t.artist, "The Pineapple Thief");
        assert_eq!(t.title, "The Final Thing On My Mind");
        assert_eq!(t.album, None);
        assert_eq!(t.rating_key, "247320");
        let q = t.audio_quality.unwrap();
        // TrueHD 7.1 Atmos in the file, AAC 2.0 to the browser.
        assert_eq!(q.codec.as_deref(), Some("truehd"));
        assert_eq!(q.channels, Some(8));
        assert_eq!(q.delivery_codec.as_deref(), Some("aac"));
    }

    #[test]
    fn a_counted_video_may_come_from_a_video_library() {
        let plex = filtered(&[]);
        let mut s = live(Some("Music Videos"), None);
        s.media_type = Some("movie".into());
        assert!(plex.validate_session(&s, false).is_some(), "not a music library");
        assert_eq!(plex.validate_session(&s, true), None);
        let blocked = filtered(&[("libraries_block", &["Music Videos"])]);
        assert!(blocked.validate_session(&s, true).is_some(), "the lists still apply");
    }

    #[tokio::test]
    async fn each_song_of_a_concert_is_judged_on_its_own() {
        let mut src = PlexSource::new("http://plex".into(), "t".into(), Egress::Open);
        let facts = facts_of(fixture_item(CONCERT_ITEM));
        let at = |src: &mut PlexSource, ms: u64| {
            let mut s = fixture_item(CONCERT_SESSION);
            s.view_offset = Some(ms);
            src.video_track(s, VideoKind::Concert, Some(facts.clone())).unwrap()
        };

        // 3:00 of High Class Woman's 4:56: past half, so it counts.
        let mut r = SessionResult::default();
        let t = at(&mut src, 180_000);
        src.process_live_track(t, true, &mut r).await;
        assert_eq!(r.ready_to_scrobble.len(), 1);
        assert_eq!(r.ready_to_scrobble[0].title, "High Class Woman");

        // Into Ain't No Change, then a seek to Dig In after ten seconds:
        // Ain't No Change is a skip, and nothing in between is counted.
        let mut r = SessionResult::default();
        let t = at(&mut src, 306_160);
        src.process_live_track(t, true, &mut r).await;
        assert!(r.skipped.is_empty() && r.ready_to_scrobble.is_empty());
        let mut r = SessionResult::default();
        let t = at(&mut src, 1_200_000);
        src.process_live_track(t, true, &mut r).await;
        assert_eq!(r.skipped.len(), 1);
        assert_eq!(r.skipped[0].title, "Ain't No Change");
        assert_eq!(r.skipped[0].view_offset, Some(10_000), "how far into that song");
    }

    /// A track that crossed the threshold is over, not skipped — otherwise
    /// every completed track in a queue would be filed as one.
    #[tokio::test]
    async fn a_banked_plex_track_is_not_also_a_skip() {
        let mut src = PlexSource::new("http://localhost:32400".into(), "t".into(), Egress::Open);

        let mut r = SessionResult::default();
        src.process_live_track(track(160_000), true, &mut r).await;
        assert_eq!(r.ready_to_scrobble.len(), 1);

        let mut next = track(0);
        next.rating_key = "rk2".into();
        let mut r = SessionResult::default();
        src.process_live_track(next, true, &mut r).await;
        assert!(r.skipped.is_empty(), "a banked listen is over, not abandoned");
    }

    /// The deck must keep reporting a track after it has been banked for
    /// scrobbling. Gating now-playing on `!scrobbled` blanked it for the back
    /// half of every track, and the pipeline reads an empty list as "stopped".
    #[tokio::test]
    async fn now_playing_survives_the_scrobble_threshold() {
        let mut src = PlexSource::new("http://localhost:32400".into(), "t".into(), Egress::Open);

        // 20% in — playing, nothing to scrobble yet.
        let mut r = SessionResult::default();
        src.process_live_track(track(60_000), true, &mut r).await;
        assert!(r.ready_to_scrobble.is_empty());
        assert_eq!(r.now_playing.len(), 1);

        // Crosses halfway: scrobble queued *and* still on the deck.
        let mut r = SessionResult::default();
        src.process_live_track(track(160_000), true, &mut r).await;
        assert_eq!(r.ready_to_scrobble.len(), 1);
        assert_eq!(r.now_playing.len(), 1);

        // Rest of the track: still on the deck, never scrobbled twice.
        let mut r = SessionResult::default();
        src.process_live_track(track(260_000), true, &mut r).await;
        assert!(r.ready_to_scrobble.is_empty());
        assert_eq!(r.now_playing.len(), 1);

        // Paused is reported, marked paused. Leaving it out made every pause
        // read as a stop (#60); how long a pause may hold the deck is the
        // registry's rule (`PAUSE_KEEP_SECS`), not this state machine's.
        let mut r = SessionResult::default();
        src.process_live_track(track(270_000), false, &mut r).await;
        assert_eq!(r.now_playing.len(), 1);
        assert!(r.now_playing[0].paused);
        assert!(r.ready_to_scrobble.is_empty(), "a pause never banks anything");
    }

    /// A track on repeat keeps the same `sessionKey` *and* `ratingKey`, so the
    /// track-changed reset never fires and only the first of N plays was
    /// banked. The playhead rewinding is the only evidence it started over.
    #[tokio::test]
    async fn a_looped_track_scrobbles_once_per_pass() {
        let mut src = PlexSource::new("http://localhost:32400".into(), "t".into(), Egress::Open);

        let mut scrobbles = 0;
        for pass in 0..3 {
            // Each pass walks the playhead from near zero to the end. Same
            // session, same item — only the offset says a new play began.
            for offset in [5_000u64, 160_000, 280_000] {
                let mut r = SessionResult::default();
                src.process_live_track(track(offset), true, &mut r).await;
                scrobbles += r.ready_to_scrobble.len();
            }
            assert_eq!(scrobbles, pass + 1, "pass {pass} should have banked exactly one");
        }
    }

    /// Scrubbing backwards inside one listen is not a new play. Only a rewind
    /// past `REPEAT_REWIND_MS` counts, so nudging the playhead back a few
    /// seconds must not mint a second scrobble.
    #[tokio::test]
    async fn a_small_seek_back_is_not_a_repeat() {
        let mut src = PlexSource::new("http://localhost:32400".into(), "t".into(), Egress::Open);

        let mut r = SessionResult::default();
        src.process_live_track(track(160_000), true, &mut r).await;
        assert_eq!(r.ready_to_scrobble.len(), 1);

        // Back five seconds, then forward again: still the same listen.
        for offset in [155_000u64, 158_000, 200_000] {
            let mut r = SessionResult::default();
            src.process_live_track(track(offset), true, &mut r).await;
            assert!(r.ready_to_scrobble.is_empty(), "seek at {offset}ms re-scrobbled");
        }
    }

    /// Ligatures and capitals are exactly what a media server and a scrobble
    /// tag disagree about — "Cœur de pirate" against "Coeur de Pirate" — and
    /// getting this wrong puts a stranger's photograph on an artist page.
    #[test]
    fn artist_names_match_across_ligatures_and_case() {
        assert!(artist_matches("Cœur de pirate", "Coeur de Pirate"));
        assert!(artist_matches("cœur de pirate", "Cœur De Pirate"));
        assert!(artist_matches("Sigur Rós", "Sigur Rós"));
        assert!(artist_matches("A.R. Rahman", "A R Rahman"));
        // Different artists must not collapse into one another.
        assert!(!artist_matches("Cœur de pirate", "Arkells"));
        assert!(!artist_matches("Karthik", "Karthika"));
        assert!(!artist_matches("", ""));
    }

    /// A film soundtrack names two different things and both are wanted: the
    /// album artist is the music director, the track artist is the singers.
    ///
    /// The director is primary — the live path used to take the singers while
    /// the history path took the director, which is how one play became two
    /// rows under two names and then two MusicBrainz recordings. Making both
    /// paths agree is half of that fix; keeping the performers in the credit is
    /// what stops it being a loss.
    #[test]
    fn a_soundtrack_keeps_the_director_and_the_singers() {
        let mut t = track(0);
        t.title = "Vaarayo Vaarayo".into();
        t.artist = "Harris Jayaraj".into();
        t.track_artist = Some("Unnikrishnan, Chinmayi & Megha".into());
        t.album = Some("Aadhavan".into());

        let play = t.to_play("np");
        assert_eq!(play.artist, "Harris Jayaraj", "the director is what charts and scrobbles use");
        assert_eq!(
            play.artists.as_deref(),
            Some(&["Harris Jayaraj".to_string(), "Unnikrishnan, Chinmayi & Megha".to_string()][..]),
            "the singers are kept alongside, not discarded"
        );
    }

    /// "Various Artists" is not an artist — it is a placeholder meaning *look
    /// at the track*. Taking it as the record's artist recorded the whole of
    /// "Do You Like Brahms?" under it instead of Punch and Kim Na Young, which
    /// was strictly worse than the behaviour it replaced.
    #[test]
    fn a_compilation_credits_the_performer_not_the_placeholder() {
        let mut t = track(0);
        t.artist = "Various Artists".into();
        t.album = Some("Do You Like Brahms? (Original Television Soundtrack)".into());
        t.track_artist = Some("Punch".into());

        let play = t.to_play("np");
        assert_eq!(play.artist, "Punch", "the performer is the artist on a compilation");
        assert_eq!(
            play.artists.as_deref(),
            Some(&["Punch".to_string()][..]),
            "and the placeholder is not kept — the album already says it is a compilation"
        );

        // With no performer named there is nothing better to use, so the
        // placeholder stands rather than the listen being dropped.
        t.track_artist = None;
        assert_eq!(t.to_play("np").artist, "Various Artists");
    }

    /// The forms that actually appear, and the ones that must not match —
    /// this decides which of two real names wins.
    #[test]
    fn various_artists_placeholders_are_recognised_narrowly() {
        for yes in ["Various Artists", "various artists", "  VARIOUS  ", "VA", "Various Artist"] {
            assert!(crate::db::is_various_artists(yes), "{yes:?} should be a placeholder");
        }
        for no in ["Various Production", "Varius Manx", "The Various", "V.A.S.", ""] {
            assert!(!crate::db::is_various_artists(no), "{no:?} is a real name");
        }
    }

    /// A music director singing on their own soundtrack is normal — Anirudh
    /// Ravichander, Ilaiyaraaja, Harris Jayaraj and A. R. Rahman all do it. The
    /// record's artist and the track's performers overlap rather than being
    /// disjoint roles, so the credit must not name the same person twice.
    #[test]
    fn a_director_who_sings_is_not_credited_twice() {
        let mut t = track(0);
        t.artist = "Anirudh Ravichander".into();
        t.album = Some("Vikram".into());

        // Sings it with someone else: the fuller credit already names him.
        t.track_artist = Some("Anirudh Ravichander & Shruti Haasan".into());
        let play = t.to_play("np");
        assert_eq!(play.artist, "Anirudh Ravichander");
        assert_eq!(
            play.artists.as_deref(),
            Some(&["Anirudh Ravichander & Shruti Haasan".to_string()][..]),
            "the record artist is already in the credit — don't repeat him"
        );

        // Sings it alone.
        t.track_artist = Some("Anirudh Ravichander".into());
        assert_eq!(
            t.to_play("np").artists.as_deref(),
            Some(&["Anirudh Ravichander".to_string()][..])
        );

        // Doesn't sing this one: both names, record artist first.
        t.track_artist = Some("Shreya Ghoshal".into());
        assert_eq!(
            t.to_play("np").artists.as_deref(),
            Some(&["Anirudh Ravichander".to_string(), "Shreya Ghoshal".to_string()][..])
        );
    }

    /// The containment check is on whole names — a shorter name that happens to
    /// sit inside a longer one is a different person.
    #[test]
    fn credit_containment_respects_name_boundaries() {
        assert!(credit_includes("Anirudh Ravichander & Shruti Haasan", "Anirudh Ravichander"));
        assert!(credit_includes("Shreya Ghoshal, Karthik", "Karthik"));
        assert!(!credit_includes("Karthika", "Karthik"), "Karthika is not Karthik");
        assert!(!credit_includes("Shreya Ghoshal", "Anirudh Ravichander"));
        assert!(!credit_includes("Anything", ""));
    }

    /// Most records name one artist twice over, and that must not become a
    /// credit listing the same name twice.
    #[test]
    fn a_single_artist_record_gets_no_redundant_credit() {
        let mut t = track(0);
        t.artist = "Aphex Twin".into();

        // No track artist at all.
        let play = t.to_play("np");
        assert_eq!(play.artist, "Aphex Twin");
        assert_eq!(play.artists.as_deref(), Some(&["Aphex Twin".to_string()][..]));

        // Track artist present but identical — Plex does send this.
        t.track_artist = Some("Aphex Twin".into());
        let play = t.to_play("np");
        assert_eq!(play.artists.as_deref(), Some(&["Aphex Twin".to_string()][..]));
    }

    /// The `Player` element is what makes a Plex listen resolvable to a signal
    /// chain, and a wrong field name here would be completely silent — the
    /// device would just never be recorded and every listen would keep landing
    /// with no chain, exactly the bug this fixed. Pinned against a real
    /// /status/sessions response.
    #[test]
    fn the_player_element_maps_onto_a_device() {
        let body = r#"{
            "MediaContainer": {
                "size": 1,
                "Metadata": [{
                    "ratingKey": "113444",
                    "type": "track",
                    "title": "Wicked Game",
                    "grandparentTitle": "Chris Isaak",
                    "parentTitle": "Best of Chris Isaak",
                    "sessionKey": "49",
                    "duration": 286880,
                    "viewOffset": 182656,
                    "User": { "id": "1", "title": "s.ashwinbalaji" },
                    "Player": {
                        "address": "192.168.178.96",
                        "device": "Linux",
                        "machineIdentifier": "721c1772-4434-4275-aa9a-39b37237f1b2",
                        "platform": "Linux",
                        "product": "Plexamp",
                        "state": "playing",
                        "title": "fedora.fritz.box"
                    }
                }]
            }
        }"#;
        let mut resp: SessionsResponse = serde_json::from_str(body).expect("parses");
        let meta = resp.media_container.metadata.pop().expect("one track");
        let track = PlexTrack::from_session(meta).expect("becomes a track");

        let player = track.player.expect("Player was parsed");
        assert_eq!(player.machine_id, "721c1772-4434-4275-aa9a-39b37237f1b2");
        assert_eq!(player.name.as_deref(), Some("fedora.fritz.box"));
        assert_eq!(player.product.as_deref(), Some("Plexamp"));
        // `device` is preferred over `platform` — both say "Linux" here, but
        // only `device` is meaningful on clients that send both.
        assert_eq!(player.platform.as_deref(), Some("Linux"));
        assert_eq!(track.plex_user.as_deref(), Some("s.ashwinbalaji"));
    }

    /// The art path is read off Plex's own metadata response, so the field
    /// names have to match what it actually sends. A track carries no `thumb`
    /// of its own — it inherits the album's `parentThumb`, and missing that is
    /// how `fetch_cover_art` ends up with nothing to fetch.
    #[test]
    fn track_metadata_falls_back_to_the_album_thumb() {
        let body = r#"{
            "MediaContainer": {
                "size": 1,
                "Metadata": [{
                    "ratingKey": "55821",
                    "type": "track",
                    "title": "Xtal",
                    "parentRatingKey": "55820",
                    "parentTitle": "Selected Ambient Works 85-92",
                    "parentThumb": "/library/metadata/55820/thumb/1699999999",
                    "grandparentTitle": "Aphex Twin"
                }]
            }
        }"#;
        let parsed: SessionsResponse = serde_json::from_str(body).expect("Plex metadata shape");
        let m = parsed.media_container.metadata.first().expect("one item");
        assert_eq!(m.thumb, None);
        assert_eq!(
            m.thumb.clone().or_else(|| m.parent_thumb.clone()).as_deref(),
            Some("/library/metadata/55820/thumb/1699999999")
        );
    }

    /// An album asked for directly does have its own thumb, and it wins.
    #[test]
    fn an_items_own_thumb_wins() {
        let body = r#"{"MediaContainer":{"Metadata":[{
            "ratingKey":"55820","type":"album",
            "thumb":"/library/metadata/55820/thumb/17",
            "parentThumb":"/library/metadata/900/thumb/12"
        }]}}"#;
        let parsed: SessionsResponse = serde_json::from_str(body).unwrap();
        let m = parsed.media_container.metadata.first().unwrap();
        assert_eq!(
            m.thumb.clone().or_else(|| m.parent_thumb.clone()).as_deref(),
            Some("/library/metadata/55820/thumb/17")
        );
    }

    /// Two rows captured from a live Plex 1.42 server on 2026-08-11: one played
    /// by the server owner (`accountID="1"`) and one by a Plex Home member
    /// (`accountID="777942758"`). Both are real; the second is the play that
    /// was being attributed to the wrong person.
    ///
    /// Note what is *not* in either row: no `duration`, no `Media` element, and
    /// no user name anywhere. That is the whole reason both bugs existed.
    const REAL_HISTORY_XML: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<MediaContainer size="2">
<Track historyKey="/status/sessions/history/14747" key="/library/metadata/155345" ratingKey="155345" librarySectionID="3" title="Bom diggy diggy" parentTitle="Sonu Ke Titu Ki Sweety" grandparentTitle="Various Artists" type="track" index="4" parentIndex="1" viewedAt="1786478964" accountID="1" deviceID="90" />
<Track historyKey="/status/sessions/history/14317" key="/library/metadata/109501" ratingKey="109501" librarySectionID="3" title="Shape of You" parentTitle="&#247;" grandparentTitle="Ed Sheeran" type="track" index="4" parentIndex="1" viewedAt="1786300696" accountID="777942758" deviceID="86" />
</MediaContainer>"#;

    #[test]
    fn a_history_row_carries_the_account_that_played_it() {
        let rows = PlexSource::parse_history_xml(REAL_HISTORY_XML);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].account_id, Some(1));
        assert_eq!(rows[1].account_id, Some(777_942_758));
        // The fields that make a history-derived listen worse than a live one.
        assert_eq!(rows[1].duration, None);
        assert_eq!(rows[1].title.as_deref(), Some("Shape of You"));
    }

    /// The bug this exists to stop: a Plex Home member's play landing in
    /// somebody else's history. Both people poll the same server with their own
    /// token, so without this each one's history walk returns the other's plays
    /// and both accounts end up with both.
    #[test]
    fn another_home_members_play_is_not_mine() {
        let rows = PlexSource::parse_history_xml(REAL_HISTORY_XML);
        let mine = PlexSource::own_history_tracks(rows, true, &[1], 0);
        assert_eq!(mine.len(), 1);
        assert_eq!(mine[0].title, "Bom diggy diggy");
        assert_eq!(mine[0].plex_account_id, Some(1));
    }

    /// …and the mirror image, from the other member's source row.
    #[test]
    fn my_play_is_not_another_home_members() {
        let rows = PlexSource::parse_history_xml(REAL_HISTORY_XML);
        let theirs = PlexSource::own_history_tracks(rows, true, &[777_942_758], 0);
        assert_eq!(theirs.len(), 1);
        assert_eq!(theirs[0].title, "Shape of You");
    }

    /// An unresolved allow-list fails closed. Losing the between-polls catch-up
    /// is recoverable; writing a housemate's listen to someone's public
    /// scrobble history is not.
    #[test]
    fn an_unresolvable_account_banks_nothing_rather_than_guessing() {
        let rows = PlexSource::parse_history_xml(REAL_HISTORY_XML);
        assert!(PlexSource::own_history_tracks(rows, true, &[], 0).is_empty());
    }

    /// A row with no `accountID` is unowned, not ours — an absent field must
    /// not be the gap that reopens the leak.
    #[test]
    fn a_row_with_no_account_is_not_claimed() {
        let xml = r#"<MediaContainer size="1">
<Track ratingKey="1" title="Xtal" grandparentTitle="Aphex Twin" type="track" viewedAt="1786478964" />
</MediaContainer>"#;
        let rows = PlexSource::parse_history_xml(xml);
        assert_eq!(rows[0].account_id, None);
        assert!(PlexSource::own_history_tracks(rows, true, &[1], 0).is_empty());
    }

    /// A source with no allow-list at all keeps the old unfiltered behaviour,
    /// so a single-user install is not broken by the isolation.
    #[test]
    fn an_unisolated_source_still_walks_the_whole_history() {
        let rows = PlexSource::parse_history_xml(REAL_HISTORY_XML);
        assert_eq!(PlexSource::own_history_tracks(rows, false, &[], 0).len(), 2);
    }

    /// The FLAC-badge drop. A history row has no `Media`, so the listen landed
    /// with no codec *and* no running time — the two blanks always arrive
    /// together, which is what the screenshots showed. `/library/metadata/:id`
    /// is where both live; this pins that the response shape parses and that
    /// `extract_quality` reads it. Body captured from the live server for
    /// ratingKey 109501, the same track as the history row above.
    #[test]
    fn library_metadata_supplies_what_a_history_row_lacks() {
        let body = r#"{"MediaContainer":{"Metadata":[{
            "ratingKey":"109501","type":"track","title":"Shape of You","duration":233720,
            "Media":[{"bitrate":1637,"audioCodec":"flac","audioChannels":2,"container":"flac",
              "Part":[{"container":"flac","Stream":[
                {"streamType":2,"codec":"flac","bitrate":1637,"samplingRate":44100,"bitDepth":24,"channels":2}
              ]}]}]
        }]}}"#;
        let parsed: SessionsResponse = serde_json::from_str(body).unwrap();
        let meta = parsed.media_container.metadata.into_iter().next().unwrap();
        assert_eq!(meta.duration, Some(233_720));

        let q = PlexTrack::extract_quality(&meta).expect("quality from library metadata");
        assert_eq!(q.codec.as_deref(), Some("flac"));
        assert_eq!(q.is_lossless, Some(true));
        assert_eq!(q.sample_rate, Some(44_100));
        assert_eq!(q.bit_depth, Some(24));
    }

    /// Plex does not say whether a lyric file is timed, so the file must.
    ///
    /// The failure is silent either way round: an LRC read as plain stops the
    /// reader following the deck, and plain text read as an LRC gives a timed
    /// lyric with no usable cues.
    #[test]
    fn a_plex_lyric_is_timed_only_when_it_carries_cues() {
        let (plain, synced) = super::split_lyric_body("[00:12.30] first\n[00:15.00] second".into());
        assert!(plain.is_none());
        assert!(synced.unwrap().contains("[00:12.30] first"));

        let (plain, synced) = super::split_lyric_body("first\nsecond".into());
        assert!(synced.is_none(), "no cues, so not timed");
        assert_eq!(plain.unwrap(), "first\nsecond");
    }

    /// An LRC's metadata tags are not cues, and its words are still timed.
    ///
    /// `[ar:Artist]` opens a great many real `.lrc` files. Counting it as a cue
    /// would call a plain lyric timed; requiring *every* line to be cued would
    /// call this real LRC plain. Both are wrong, and this is the case that
    /// tells the two rules apart.
    #[test]
    fn lrc_metadata_tags_are_not_mistaken_for_cues() {
        let lrc = "[ar:Halden Vale]\n[ti:Brake Light Country]\n[00:09.10] the words";
        let (plain, synced) = super::split_lyric_body(lrc.into());
        assert!(plain.is_none(), "a real LRC with tags above the words is still timed");
        assert!(synced.unwrap().contains("[00:09.10] the words"));

        // Tags and nothing else is not a timed lyric.
        let (plain, synced) = super::split_lyric_body("[ar:Halden Vale]\nthe words".into());
        assert!(synced.is_none(), "tags alone are not cues");
        assert_eq!(plain.unwrap(), "[ar:Halden Vale]\nthe words");
    }

    // ---------------------------------------------------------------
    //  A failed live read is not an empty deck
    // ---------------------------------------------------------------

    /// A one-request HTTP stub on an ephemeral port. Enough to drive the real
    /// `fetch_sessions_extended` against a transport, a status line and a body
    /// — the three things that were being swallowed, and none of which a pure
    /// function can reach.
    async fn stub(response: &'static str) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = [0u8; 4096];
                let _ = sock.read(&mut buf).await;
                let _ = sock.write_all(response.as_bytes()).await;
                let _ = sock.flush().await;
            }
        });
        format!("http://{}", addr)
    }

    use crate::sources::stub::{body, routed_stub};

    /// Plex rates out of **ten**, and the ten is what is stored.
    ///
    /// The number on the wire is `userRating` with `minimum: 0, maximum: 10`
    /// per Plex's own OpenAPI description of a metadata item — the UI draws it
    /// as five stars at half-star granularity, so a 7 is three and a half. What
    /// must never happen is the ten-point number being folded to five on the
    /// way in: a bare `3.5` can no longer say what the person actually clicked,
    /// and if this reading of the field ever turns out to be wrong there is
    /// nothing left to re-derive from.
    #[tokio::test]
    async fn plex_rates_out_of_ten_and_the_ten_is_what_is_kept() {
        let tracks = r#"{"MediaContainer":{"Metadata":[
            {"ratingKey":"101","title":"Archangel","grandparentTitle":"Burial",
             "parentTitle":"Untrue","userRating":8.0,"lastRatedAt":1789000000},
            {"ratingKey":"102","title":"Xtal","grandparentTitle":"Aphex Twin",
             "originalTitle":"AFX","parentTitle":"SAW","userRating":7.0},
            {"ratingKey":"103","title":"Never Rated","grandparentTitle":"Can",
             "parentTitle":"Ege","userRating":0.0}
        ]}}"#;
        let (url, asked) = routed_stub(
            vec![("type=10", tracks.to_string()), ("", r#"{"MediaContainer":{}}"#.into())],
            3,
        )
        .await;

        let mut src = PlexSource::new(url, "t".into(), Egress::Open);
        src.libraries = vec![Library {
            key: "1".into(),
            title: "Music".into(),
            collection_type: "artist".into(),
        }];
        let got = src.fetch_ratings().await.expect("the walk");

        let arch = got.iter().find(|r| r.name == "Archangel").expect("Archangel");
        let rating = arch.rating.expect("a rating");
        assert_eq!(rating.value, 8.0, "the raw number, not a five-point one");
        assert_eq!(rating.scale.max, 10.0, "and out of ten, or the eight means nothing");
        assert_eq!(arch.artist, "Burial");
        assert_eq!(arch.album.as_deref(), Some("Untrue"));
        assert_eq!(arch.kind, "recording");

        // `originalTitle` is the per-track credit and wins, for the reason
        // ingest keeps it: on a compilation `grandparentTitle` is the
        // placeholder rather than whoever played.
        let xtal = got.iter().find(|r| r.name == "Xtal").expect("Xtal");
        assert_eq!(xtal.artist, "AFX");

        // **Zero is how Plex spells "not rated".** The `userRating>>=1` filter
        // is an optimisation, not a correctness dependency — a server that
        // ignored it returns everything, and this is what stops the unrated
        // half of a library arriving as nought-star verdicts.
        assert!(!got.iter().any(|r| r.name == "Never Rated"), "a zero is not a rating");

        let asked = asked.lock().unwrap().clone();
        assert!(
            asked.iter().any(|l| l.contains("userRating%3E%3E=1")),
            "the filter is still sent, because it makes the walk cheap: {asked:?}"
        );
        // Tracks, albums and artists — a love can point at any of the three.
        for t in ["type=10", "type=9", "type=8"] {
            assert!(asked.iter().any(|l| l.contains(t)), "{t} was never asked for: {asked:?}");
        }
    }

    /// Silences part B so these tests are about the live read alone.
    fn live_only(url: String) -> PlexSource {
        let mut src = PlexSource::new(url, "t".into(), Egress::Open);
        src.last_history_at = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
        src
    }

    /// The defect this guards: a transport error, a non-2xx status and an
    /// unreadable body were all swallowed, so the poll returned `Ok` with an
    /// empty session list and `last_error` was never written. "Plex answered
    /// 401" and "Plex is fine and nothing is playing" were indistinguishable
    /// from the log, from Operations, and from anywhere else.
    ///
    /// Asserted on `trouble()` rather than on the private field, because that
    /// is what the pipeline reads and what reaches the operator.
    #[tokio::test]
    async fn a_live_read_that_failed_is_not_reported_as_nothing_playing() {
        // 1. A status Plex chose.
        let url = stub(&*Box::leak(body("401 Unauthorized", "{}").into_boxed_str())).await;
        let r = live_only(url).fetch_sessions_extended(None).await.unwrap();
        let msg = r.trouble().expect("a 401 must not read as an idle deck");
        assert!(msg.contains("401"), "the status is the whole diagnosis, got: {msg}");

        // 2. A body that is not the shape we parse. Plex answered, so this is
        //    not a transport fault and must not be described as one.
        let url = stub(&*Box::leak(body("200 OK", "not json at all").into_boxed_str())).await;
        let r = live_only(url).fetch_sessions_extended(None).await.unwrap();
        assert!(
            r.trouble()
                .expect("an unreadable body must not read as an idle deck")
                .contains("unreadable"),
            "an unparseable body is its own fault and should say so"
        );

        // 3. Nothing listening at all.
        let dead = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = dead.local_addr().unwrap();
        drop(dead);
        let r = live_only(format!("http://{}", addr)).fetch_sessions_extended(None).await.unwrap();
        assert!(
            r.trouble()
                .expect("an unreachable server must not read as an idle deck")
                .contains("unreachable"),
            "a transport failure is its own fault and should say so"
        );
    }

    /// The other half, and the one that stops this being "fixed" by reporting
    /// every quiet moment as an outage. An empty session list is an **answer**:
    /// Plex was asked and said nothing is playing, which is the normal state
    /// for most of any day and must stay clean.
    #[tokio::test]
    async fn nothing_playing_is_an_answer_and_not_an_error() {
        let payload = r#"{"MediaContainer":{"size":0,"Metadata":[]}}"#;
        let url = stub(&*Box::leak(body("200 OK", payload).into_boxed_str())).await;
        let r = live_only(url).fetch_sessions_extended(None).await.unwrap();
        assert!(r.trouble().is_none(), "an idle Plex is not a fault: {:?}", r.trouble());
        assert!(r.now_playing.is_empty());
    }

    /// Both halves fail independently and mean different things — the live read
    /// going dark stops the deck, the history walk going dark stops the
    /// catch-up. Reporting only the first would hide whichever came second.
    #[test]
    fn both_halves_of_a_poll_are_named_when_both_fail() {
        let mut r = SessionResult::default();
        assert!(r.trouble().is_none());

        r.live_error = Some("live sessions: Plex answered 401 Unauthorized".into());
        r.history_error = Some("history walk: connection closed".into());
        let msg = r.trouble().unwrap();
        assert!(msg.contains("401"), "lost the live half: {msg}");
        assert!(msg.contains("history walk"), "lost the history half: {msg}");
    }

    // ── One library of several (#213) ──
    //
    // Shapes captured from Plex 1.43.5: a hit in `/hubs/search` numbers its
    // section, a section listing names it once on the container, and
    // `/library/sections` spells the same key as a string.

    fn plex_at(url: &str) -> PlexSource {
        PlexSource::with_filters(
            url.to_string(),
            "t".into(),
            PlexFilters::default(),
            crate::sources::egress::Egress::Open,
        )
    }

    const TWO_COPIES: &str = r#"{"MediaContainer":{"size":2,"Hub":[
        {"type":"album","Metadata":[{"ratingKey":"268","title":"Sampler One","librarySectionID":1}]},
        {"type":"track","Metadata":[
          {"librarySectionTitle":"Music","ratingKey":"269","type":"track","title":"Sampler One",
           "librarySectionID":1,"librarySectionKey":"/library/sections/1",
           "grandparentTitle":"Various Artists","parentTitle":"Lab Sampler Vol. 1",
           "originalTitle":"Northfield"},
          {"librarySectionTitle":"Second Shelf","ratingKey":"901","type":"track","title":"Sampler One",
           "librarySectionID":4,"librarySectionKey":"/library/sections/4",
           "grandparentTitle":"Northfield","parentTitle":"Lab Sampler Vol. 1"}]}]}}"#;

    #[tokio::test]
    async fn a_plex_search_limited_to_a_library_drops_the_copy_in_another() {
        let listing = r#"{"MediaContainer":{"size":2,"librarySectionID":4,"Metadata":[
            {"ratingKey":"901","type":"track","title":"Sampler One","grandparentTitle":"Northfield"},
            {"ratingKey":"902","type":"track","title":"Sampler One (Live)",
             "grandparentTitle":"Northfield"}]}}"#;
        let (url, asked) = routed_stub(
            vec![("/hubs/search", TWO_COPIES.into()), ("/library/sections/4/all", listing.into())],
            3,
        )
        .await;
        let plex = plex_at(&url);

        let all = plex.search_tracks("Sampler One", None).await.unwrap();
        let at = |c: &[crate::playlists::Candidate]| {
            c.iter().map(|c| (c.id.clone(), c.library_id.clone())).collect::<Vec<_>>()
        };
        assert_eq!(
            at(&all),
            [("269".into(), Some("1".into())), ("901".into(), Some("4".into()))],
            "the whole server: both copies, each with its section"
        );
        assert_eq!(all[0].artist, "Northfield", "the track's own credit");

        let one = plex.search_tracks("Sampler One", Some("4")).await.unwrap();
        assert_eq!(
            at(&one),
            [("901".into(), Some("4".into())), ("902".into(), Some("4".into()))],
            "one library: nothing from the other, and what only its listing had"
        );
        let asked = asked.lock().unwrap();
        assert!(!asked[0].contains("sectionId"), "unlimited, the question is as it was");
        assert!(asked[1].contains("sectionId=4"), "{}", asked[1]);
        assert!(asked[2].contains("type=10") && asked[2].contains("title=Sampler+One"));
    }

    #[tokio::test]
    async fn a_plex_id_from_the_history_counts_only_in_its_own_library() {
        let meta = r#"{"MediaContainer":{"size":1,"librarySectionID":1,"Metadata":[
            {"ratingKey":"269","type":"track","title":"Sampler One","librarySectionID":1,
             "grandparentTitle":"Various Artists","originalTitle":"Northfield"}]}}"#;
        let (url, _) = routed_stub(vec![("/library/metadata/269", meta.into())], 3).await;
        let plex = plex_at(&url);
        let ids = ["269".to_string()];
        assert_eq!(plex.tracks_by_id(&ids, None).await.unwrap().len(), 1);
        assert_eq!(plex.tracks_by_id(&ids, Some("1")).await.unwrap().len(), 1);
        assert!(plex.tracks_by_id(&ids, Some("4")).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn plex_offers_its_music_libraries_and_no_others() {
        let sections = r#"{"MediaContainer":{"size":3,"Directory":[
            {"key":"1","title":"Music","type":"artist"},
            {"key":"2","title":"Films","type":"movie"},
            {"key":"4","title":"Second Shelf","type":"artist"}]}}"#;
        let (url, _) = routed_stub(vec![("/library/sections", sections.into())], 1).await;
        let found = plex_at(&url).music_libraries().await.unwrap();
        let found: Vec<_> = found.iter().map(|l| (l.id.as_str(), l.name.as_str())).collect();
        assert_eq!(found, [("1", "Music"), ("4", "Second Shelf")]);
    }
}
