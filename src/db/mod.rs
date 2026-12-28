use crate::crypto::SecretBox;
use crate::models::*;
use argon2::{
    password_hash::{rand_core::OsRng, PasswordHash, PasswordHasher, PasswordVerifier, SaltString},
    Argon2,
};
use sha2::{Digest, Sha256};
use sqlx::{FromRow, Pool};
// Only the SQLite build opens a SQLite pool. The Postgres build still links the
// driver — that is what will let it read an old file to migrate out of — but it
// does not configure one here.
#[cfg(not(feature = "postgres"))]
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use std::collections::{HashMap, HashSet};
#[cfg(not(feature = "postgres"))]
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;
use tracing::{debug, error, info, warn};

/// A stored listen. The quality columns are **flat**, not nested under a
/// `quality` object — the frontend reads them raw so its own `qualityLabel()`
/// produces the same tag everywhere, and a server-side copy of that logic
/// would drift.
///
/// The audio fields are null for most of any real history: they are only ever
/// written by ingest and the session-shaped sources, so an imported listen
/// carries none of them. Any share computed over them is a share of *that*
/// population, not of the listening.
#[derive(Debug, FromRow, serde::Serialize, utoipa::ToSchema)]
#[schema(as = Listen)]
pub struct ScrobbleRecord {
    pub id: i64,
    pub user_id: i64,
    pub title: String,
    /// The primary artist. Everyone credited lives in `scrobble_artists` and is
    /// what the artist pages and charts aggregate over, so a listen crediting a
    /// soloist appears under both names there while this field still names the
    /// one the record is filed under.
    pub artist: String,
    /// Everyone credited, `"; "`-joined and primary first, when there is more
    /// than one — what a listen row splits into one link per artist.
    #[sqlx(default)]
    pub artist_credit: Option<String>,
    /// The record's artist, when a source or MusicBrainz named it.
    #[sqlx(default)]
    pub album_artist: Option<String>,
    /// Who the album is filed under — what opens it and what an album love is
    /// keyed by. Null means `artist`.
    #[sqlx(default)]
    pub album_filed_under: Option<String>,
    pub album: Option<String>,
    /// Unix seconds, UTC, **start** of play.
    pub timestamp: i64,
    /// Seconds.
    pub duration: Option<i64>,
    /// Dedup key. Unique per user per play.
    pub source_id: String,
    /// `Plex`, `Jellyfin`, `Navidrome`, `ingest:<client>`, `Import`…
    pub source_name: String,
    /// `pending` is queued for forwarding, `synced` has been forwarded, and
    /// `imported` is stored only and will never be forwarded. Both an import
    /// and a skip land as `imported` — forwarding either would put a wrong
    /// scrobble on a permanent public record. So does a track of 30 seconds or
    /// less, unless the listener set `forward_short_tracks`: it is counted
    /// like any other listen, but not forwarded.
    ///
    /// There is no `sent` and no `failed`. A delivery that fails stays
    /// `pending` and is retried, and which sinks it has already reached is in
    /// `delivered_sinks` — that is what stops a partial failure
    /// double-scrobbling.
    pub status: String,
    pub mbid_recording: Option<String>,
    pub mbid_release: Option<String>,
    /// A **JSON-encoded array**, not an array — the column stores what was
    /// written to it. Parse it before use.
    pub mbid_artist: Option<String>,
    /// The release group, which is what relates a reissue, a remaster and a
    /// regional edition to one another. Filled from a submitting client's
    /// `additional_info`, a ListenBrainz export's `mbid_mapping`, or a
    /// Jellyfin/Emby session — never by a lookup.
    pub mbid_release_group: Option<String>,
    /// The track *on a particular release*, as distinct from the recording:
    /// the same recording is a different release-track on an album, a single
    /// and a compilation. Only a tagging client ever knows it.
    pub mbid_release_track: Option<String>,
    /// The composition rather than a performance of it — the identifier that
    /// relates every recording of one piece. Only a tagging client ever knows
    /// it.
    pub mbid_work: Option<String>,
    /// A **JSON-encoded array**, like `mbid_artist`. Whoever the *record* is
    /// credited to, which on a compilation or a soundtrack is not the
    /// performer of the track.
    pub mbid_album_artist: Option<String>,
    /// Cover Art Archive id. **`-1` is a tombstone** meaning "asked, no artwork
    /// exists" — treat any non-positive value as no artwork.
    pub caa_id: Option<i64>,
    pub caa_release_mbid: Option<String>,
    pub isrc: Option<String>,
    /// `pcm`, `dsd`, `mqa`.
    pub format_type: Option<String>,
    pub codec: Option<String>,
    /// kbps.
    #[sqlx(try_from = "crate::db::dialect::Int32")]
    pub bitrate: Option<i32>,
    /// Hz.
    #[sqlx(try_from = "crate::db::dialect::Int32")]
    pub sample_rate: Option<i32>,
    #[sqlx(try_from = "crate::db::dialect::Int32")]
    pub bit_depth: Option<i32>,
    #[sqlx(try_from = "crate::db::dialect::Int32")]
    pub channels: Option<i32>,
    pub container: Option<String>,
    pub source_quality: Option<String>,
    pub is_lossless: Option<bool>,
    /// Hz.
    pub dsd_rate: Option<i64>,
    #[sqlx(try_from = "crate::db::dialect::Int32")]
    pub dsd_multiplier: Option<i32>,
    pub dsd_to_pcm_converted: Option<bool>,
    /// Set only on a genuine transcode.
    pub delivery_codec: Option<String>,
    /// kbps.
    #[sqlx(try_from = "crate::db::dialect::Int32")]
    pub delivery_bitrate: Option<i32>,
    /// Hz.
    #[sqlx(try_from = "crate::db::dialect::Int32")]
    pub delivery_sample_rate: Option<i32>,
    #[sqlx(try_from = "crate::db::dialect::Int32")]
    pub delivery_bit_depth: Option<i32>,
    pub is_transcoded: Option<bool>,
    pub transcode_reason: Option<String>,
    /// 0–100, computed once at ingest and never recomputed. Null for anything
    /// imported, so an average over it has the same narrow population as the
    /// audio fields.
    pub quality_score: Option<f64>,
    /// The format you said this was, through a rule or a listening profile:
    /// only ever for a listen whose client sent none, and never counted as
    /// measured.
    // JSON text in the column.
    #[serde(default, with = "crate::formats::as_json_text")]
    #[schema(value_type = Option<crate::formats::Format>)]
    #[sqlx(default)]
    pub declared_format: Option<String>,
    /// What said so: `rule:<id>` or `profile:<id>`.
    #[serde(default)]
    #[sqlx(default)]
    pub declared_by: Option<String>,
    /// What your own scoring script made of it, 0–100. Null when it left the
    /// listen unscored, and when no script has been over it: `custom_version`
    /// tells the two apart. `quality_score` stays the standard score.
    #[sqlx(default)]
    pub custom_score: Option<f64>,
    /// The script's short label for it.
    #[sqlx(default)]
    pub custom_badge: Option<String>,
    /// Why, in the script's words.
    #[sqlx(default)]
    pub custom_reason: Option<String>,
    /// Which run of the script scored it. Ends in `!` where the script failed
    /// and this is the standard score instead. Null: not scored by a script.
    #[sqlx(default)]
    pub custom_version: Option<String>,
    pub device_id: Option<i64>,
    /// The resolved signal chain.
    pub chain_id: Option<i64>,
    /// Which setup of that chain was fitted.
    // Exposed so the History edit dialog can preselect it — without this the
    // picker could offer setups but never show which one a listen is already
    // on, and every edit would silently look like a change.
    pub chain_variant_id: Option<i64>,
    pub session_id: Option<i64>,
    /// From the resolved chain.
    pub listening_context: Option<String>,
    pub submission_client: Option<String>,
    /// What it was heard on: `digital`, `video`, `cd`, `sacd`, `vinyl`,
    /// `cassette`, or `live` for a concert.
    pub medium: String,
    /// The concert it was heard at.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[sqlx(skip)]
    pub concert: Option<concerts::ListenConcert>,
    #[sqlx(try_from = "crate::db::dialect::Int32")]
    pub track_number: Option<i32>,
    /// Empty string is a tombstone, same idea as `caa_id: -1`.
    pub artwork_url: Option<String>,
    /// The `user_sources` row this was polled from.
    pub source_ref: Option<i64>,
    /// Milliseconds actually heard, paused time excluded. A pushing client
    /// reports it, and so does an import whose export recorded it (Spotify's
    /// `ms_played`, a file's `additional_info.listened_ms`); it is null for
    /// everything polled. What `skipped` cannot express — "cut short three
    /// seconds in" and "cut short with thirty seconds left" are opposite
    /// behaviours.
    pub listened_ms: Option<i64>,
    /// Shuffle chose this, not the listener.
    pub is_shuffle: Option<bool>,
    /// What it played from, in the client's own words.
    pub queue_source: Option<String>,
    /// Who this was heard with, as names. Filled automatically for a listen
    /// that happened inside a Shared Spool, and by hand via
    /// `POST /api/v1/scrobbles/bulk-company` otherwise.
    ///
    /// **`null` means unmarked, not alone.** Nobody recorded who was there —
    /// which is true of every listen predating the field. Counting marked
    /// listens is exact; reporting a *share* of listening that was solitary is
    /// not, and would be a fact about how much has been marked.
    pub company: Option<String>,
    /// The Shared Spool this listen belonged to, as the spool's uuid. A joint
    /// listen is N rows across N decks sharing this — never one row with
    /// several owners. Only a sitting ever sets it.
    pub joint_session_id: Option<String>,
    /// JSON array of the sinks this has already reached, so a retry only hits
    /// the ones that have not. A string, not an array.
    #[serde(default)]
    pub delivered_sinks: Option<String>,
    /// JSON object of the sinks that took this listen and declined it for
    /// good, each with the service's reason: Last.fm's ignored scrobbles
    /// (#85). A string, not an object; null when none.
    #[serde(default)]
    #[sqlx(default)]
    pub refused_sinks: Option<String>,
    /// The service the client said this was played on, as ListenBrainz names
    /// it (`spotify.com`), and its display name (`Spotify`).
    #[sqlx(default)]
    pub music_service: Option<String>,
    #[sqlx(default)]
    pub music_service_name: Option<String>,
    /// A link to the track on that service; always `http`/`https`.
    #[sqlx(default)]
    pub origin_url: Option<String>,
    /// The program that played it, when the submitter was a relay
    /// (multi-scrobbler reporting Rhythmbox).
    #[sqlx(default)]
    pub media_player: Option<String>,
    #[sqlx(default)]
    pub media_player_version: Option<String>,
    #[sqlx(default)]
    pub submission_client_version: Option<String>,
    /// The listen's `additional_info` object exactly as the client sent it,
    /// as JSON text: every key, including those with no column of their own.
    /// Null for polled listens and for anything stored before v0.137.4.
    #[sqlx(default)]
    pub additional_info: Option<String>,
    /// A skip: stored, never counted, never forwarded. Only the backup export
    /// and a single listen read by id ever return one; every list of listens
    /// leaves skips out.
    // `sqlx(default)` for a query that names its columns; every reader of this
    // struct is `SELECT *` today.
    #[sqlx(default)]
    pub skipped: bool,
}

/// The `scrobbles` columns a [`crate::models::ClientReport`] fills, all TEXT.
/// One list for both migration arms and every writer.
pub(crate) const CLIENT_COLUMNS: &[&str] = &[
    "music_service",
    "music_service_name",
    "origin_url",
    "media_player",
    "media_player_version",
    "submission_client_version",
    "additional_info",
];

/// A deck on this instance that plays a given artist.
#[derive(Debug, FromRow, serde::Serialize, utoipa::ToSchema)]
pub struct ArtistDeck {
    pub user_id: i64,
    pub username: String,
    pub display_name: Option<String>,
    pub avatar_url: Option<String>,
    pub actor_uri: Option<String>,
    /// Their plays of this artist, through shared chains only.
    pub plays: i64,
    /// Whether you already have an accepted patch with them, either direction.
    /// Decides whether their deck can be opened or has to be asked for.
    pub patched: bool,
}

/// A deck you are patched into, without any of its listening.
#[derive(Debug, FromRow, serde::Serialize)]
pub struct DeckPeer {
    pub user_id: i64,
    pub username: String,
    pub display_name: Option<String>,
    pub avatar_url: Option<String>,
}

/// A sitting somebody handed you, as it appears in the inbox.
#[derive(Debug, FromRow, serde::Serialize, utoipa::ToSchema)]
pub struct HandedSitting {
    pub uuid: String,
    pub session_uuid: String,
    pub note: Option<String>,
    pub created_at: i64,
    pub seen_at: Option<i64>,
    pub from_username: String,
    pub from_display_name: Option<String>,
    /// The sitting's own name, and when it ran. Null when it has since been
    /// regrouped out of existence — a real state rather than an error.
    pub title: Option<String>,
    pub started_at: Option<i64>,
    pub ended_at: Option<i64>,
}

/// Whether a patched deck may see a listen, and whether its format goes with
/// it.
///
/// Two answers rather than one because since 2026-08-26 they can differ: a deck
/// that has opened up shows every listen, and shows its format only on the
/// ones whose chain it shares.
#[derive(Debug, Clone, PartialEq)]
pub enum Visible {
    /// Not shown at all.
    No,
    /// Shown. `true` when the chain is shared, so the listen's format and
    /// transcode details may go with it; the chain itself is never named.
    Yes { format_shared: bool },
}

/// One sitting **you** passed on, for the sender's own list.
//
// A separate type from [`HandedSitting`] rather than a nullable-both-ways
// version of it: the recipient's row is about who sent it, this one is about
// who got it, and a struct carrying `from_*` and `to_*` with one half always
// null is how a reader ends up showing the wrong name.
#[derive(Debug, FromRow, serde::Serialize, utoipa::ToSchema)]
pub struct SentSitting {
    pub uuid: String,
    pub session_uuid: String,
    pub note: Option<String>,
    pub created_at: i64,
    /// When they opened it. `None` means it is still unread — which is the
    /// difference between withdrawing something nobody saw and taking back
    /// something already read, and the screen says which.
    pub seen_at: Option<i64>,
    pub to_username: String,
    pub to_display_name: Option<String>,
    pub title: Option<String>,
    pub started_at: Option<i64>,
    pub ended_at: Option<i64>,
}

/// One listen inside a handed-over sitting. **Not a listen of the reader's** —
/// this enters no history, count or chart.
// Which is why it is its own type rather than a `ScrobbleRecord`.
#[derive(Debug, FromRow, serde::Serialize, utoipa::ToSchema)]
pub struct HandedListen {
    pub title: String,
    pub artist: String,
    pub album: Option<String>,
    pub timestamp: i64,
    pub duration: Option<i64>,
    pub artwork_url: Option<String>,
    pub caa_id: Option<i64>,
    pub caa_release_mbid: Option<String>,
    /// Format and transcode details, **only when the chain is shared**.
    #[sqlx(flatten)]
    #[serde(flatten)]
    pub format: SharedFormat,
}

/// The document a hand-over renders to.
#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
pub struct HandedSittingDetail {
    pub uuid: String,
    pub note: Option<String>,
    pub from_username: String,
    pub from_display_name: Option<String>,
    pub title: Option<String>,
    pub started_at: i64,
    pub ended_at: Option<i64>,
    pub listens: Vec<HandedListen>,
    /// Listens in the sitting that ran through chains the owner does not
    /// share, and are therefore not shown. **Stated rather than silently
    /// dropped** — a document with invisible holes misrepresents the evening.
    pub omitted: i64,
    /// The sitting has been regrouped out of existence since it was handed
    /// over. The document is empty and says so.
    pub gone: bool,
}

/// A pending scrobble awaiting delivery, with the set of sinks it has already
/// been delivered to (so retries only hit sinks that haven't succeeded).
pub struct PendingScrobble {
    pub id: i64,
    pub user_id: i64,
    pub play: Play,
    pub delivered: Vec<String>,
    /// The sinks that declined it for good (`refused_sinks`): settled like a
    /// delivery, never sent again, never counted as one.
    pub refused: Vec<String>,
    /// The `additional_info` keys a ListenBrainz sink passes on as the client
    /// sent them ([`crate::models::ClientReport::FORWARDED`]). Empty for most.
    pub forward: serde_json::Map<String, serde_json::Value>,
}

/// One distinct track of a history, ordered by how much it was played, with a
/// media-server reference that really came from one of its listens.
///
/// **`source_name` and `source_id` are picked together and that is not a
/// nicety.** They are only meaningful as a pair — `remote_item_id` reads the
/// prefix of one according to the other — and a group holds several listens
/// which may have come from different sources. Two separate `MAX()`es would
/// take them from whichever row won each comparison, which is the defect
/// v0.74.0 found putting a compilation's sleeve on a record: three columns,
/// three different source rows, each one individually plausible. So they are
/// packed into one value before the aggregate and split afterwards.
pub struct TrackByPlays {
    pub artist: String,
    pub title: String,
    pub plays: i64,
    pub source_name: String,
    pub source_id: String,
}

/// An output device, and the chain it maps to — rung 2 of the chain ladder.
#[derive(Debug, FromRow, serde::Serialize, utoipa::ToSchema)]
#[schema(as = Binding)]
pub struct BindingRow {
    pub id: i64,
    pub user_id: i64,
    /// The output device, as a client reports it in `tapedeck_device.output_device`.
    pub identifier: String,
    pub interface: Option<String>,
    /// Null for one seen but not mapped yet — offered for one-tap assignment.
    pub chain_id: Option<i64>,
    /// Which setup (variant) of that chain listens through this output get.
    /// Null is the chain as wired.
    pub chain_variant_id: Option<i64>,
    /// Unix seconds.
    pub last_seen: i64,
    /// Listens that reported it.
    pub hits: i64,
}

/// Something a note or a love can point at: a recording, a release, an artist.
#[derive(Debug, Clone, FromRow, serde::Serialize, utoipa::ToSchema)]
#[schema(as = Entity)]
pub struct EntityRow {
    pub id: i64,
    /// `recording`, `release` or `artist`.
    pub kind: String,
    pub name: String,
    /// Empty for `kind = 'artist'`, where the name *is* the artist.
    pub artist_name: String,
    pub mbid: Option<String>,
    pub created_at: i64,
}

/// One row on the Loved page: the entity, plus what the user's own history
/// says about it. Loves span three kinds, so `album` and the artwork columns
/// are absent for an artist and present for the other two.
#[derive(Debug, serde::Serialize)]
pub struct LovedEntity {
    pub id: i64,
    pub kind: String,
    pub name: String,
    pub artist_name: String,
    pub mbid: Option<String>,
    pub loved_at: i64,
    pub plays: i64,
    pub last_played: Option<i64>,
    pub album: Option<String>,
    pub artwork_url: Option<String>,
    pub caa_id: Option<i64>,
    pub caa_release_mbid: Option<String>,
    pub note_id: Option<i64>,
    pub note_excerpt: Option<String>,
}

/// Aggregates behind the album and artist pages (UX 4). These are shapes for
/// one user's own history, not catalogue facts — `plays` is *your* plays.
#[derive(Debug, FromRow, serde::Serialize)]
pub struct AlbumSummary {
    pub plays: i64,
    pub seconds: i64,
    pub track_count: i64,
    pub first_heard: Option<i64>,
    pub last_heard: Option<i64>,
    #[sqlx(try_from = "crate::db::dialect::Int32")]
    pub year: Option<i32>,
}

#[derive(Debug, FromRow, serde::Serialize)]
pub struct ArtistSummary {
    pub plays: i64,
    pub seconds: i64,
    pub track_count: i64,
    pub album_count: i64,
    pub first_heard: Option<i64>,
    pub last_heard: Option<i64>,
}

/// One distinct track. The quality columns are carried raw so the frontend's
/// existing `qualityLabel()` produces the same tag it does on a history row —
/// duplicating that logic server-side would let the two drift.
#[derive(Debug, FromRow, serde::Serialize, utoipa::ToSchema)]
pub struct TrackAggregate {
    pub title: String,
    pub plays: i64,
    pub duration: Option<i64>,
    #[sqlx(try_from = "crate::db::dialect::Int32")]
    pub track_number: Option<i32>,
    /// Set on artist top-tracks (where the album varies), null on an album page.
    pub album: Option<String>,
    /// Everyone credited on the track, `"; "`-joined and primary first, when
    /// there is more than one.
    #[sqlx(default)]
    pub artist_credit: Option<String>,
    /// The artist the track's *album* is filed under. Set on artist
    /// top-tracks, where it can be someone else — a soloist's concerto filed
    /// under its composer — and is what opens the album; null on an album page.
    #[sqlx(default)]
    pub artist: Option<String>,
    /// The first artist of the track's own listens, which with the title
    /// names the track.
    #[sqlx(default)]
    pub track_artist: Option<String>,
    /// A link to the track on the service it was played through, as a
    /// client reported it (`origin_url`). One of them, when listens disagree.
    #[sqlx(default)]
    pub origin_url: Option<String>,
    pub format_type: Option<String>,
    pub codec: Option<String>,
    #[sqlx(try_from = "crate::db::dialect::Int32")]
    pub bit_depth: Option<i32>,
    #[sqlx(try_from = "crate::db::dialect::Int32")]
    pub sample_rate: Option<i32>,
    #[sqlx(try_from = "crate::db::dialect::Int32")]
    pub dsd_multiplier: Option<i32>,
    pub delivery_codec: Option<String>,
    pub is_lossless: Option<bool>,
}

#[derive(Debug, FromRow, serde::Serialize, utoipa::ToSchema)]
pub struct AlbumAggregate {
    pub name: String,
    /// The artist the record is filed under, which is what opens it — on an
    /// artist page that can be someone else (a soloist on a composer's record).
    #[sqlx(default)]
    pub artist: Option<String>,
    pub plays: i64,
    #[sqlx(try_from = "crate::db::dialect::Int32")]
    pub year: Option<i32>,
    /// A cover, from one of the listens counted.
    // Filled from `cover_pick` after the query, never selected directly —
    // see [`COVER_PICK`] for why the three must come from one listen.
    #[sqlx(default)]
    pub artwork_url: Option<String>,
    #[sqlx(default)]
    pub caa_id: Option<i64>,
    #[sqlx(default)]
    pub caa_release_mbid: Option<String>,
    // The packed pick, unpacked by `resolve_cover` before the row is served.
    #[serde(skip)]
    #[sqlx(default)]
    pub cover_pick: Option<String>,
}

#[derive(Debug, Clone, FromRow, serde::Serialize)]
pub struct NoteRow {
    pub id: i64,
    pub user_id: i64,
    pub entity_id: Option<i64>,
    pub scrobble_id: Option<i64>,
    /// `<unit>:<key>` — `month:2026-08`, `week:2026-W32`, `year:2026`. See
    /// [`NoteTarget::Period`].
    pub period_key: Option<String>,
    /// A **pin**: the folded coordinate of one lyric line —
    /// `<artist_key>\x1f<folded title>\x1f<n>`. See [`NoteTarget::Line`].
    pub line_key: Option<String>,
    /// The same line's names as they were written — `<artist>\x1f<title>`.
    ///
    /// A display snapshot beside a folded key, which is the pair
    /// `scrobbles.artist_credit` and a spool's `company` already are. It exists
    /// because the identity fold has to happen in **Rust**: SQLite's `LOWER()`
    /// folds ASCII only, so an index built on it would disagree with
    /// [`Database::artist_key`] for every non-Latin name — and a list of the
    /// lines you have written about has to be able to say "Cœur de pirate"
    /// rather than the key it was filed under.
    pub line_label: Option<String>,
    pub body_md: String,
    pub visibility: String,
    pub created_at: i64,
    pub updated_at: i64,
}

/// What a note is about. Exactly one, which a CHECK on `notes` enforces.
///
/// An enum rather than three `Option` arguments on `upsert_note`, because three
/// nullable parameters where exactly one may be set is precisely the shape that
/// lets a caller pass none of them and find out from a constraint violation at
/// runtime. This makes the impossible states unwritable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoteTarget {
    /// A record, an artist or a recording.
    Entity(i64),
    /// One particular playing of something — "heard this on the train at 2am"
    /// is a different thing from what you think of the record.
    Listen(i64),
    /// A week, a month or a year of listening: `<unit>:<key>`, matching
    /// `reports::period_of`.
    ///
    /// A string rather than a foreign key because a period is not a row
    /// anywhere — reports are folded out of the history on every request, so
    /// there is nothing to point at. Build it with [`Self::period`], which is
    /// what stops an unparseable key reaching the table.
    Period(String),
    /// One numbered line of a lyric — a **pin**.
    ///
    /// The design's footnote form: the pin *is* the note, targeted at the line,
    /// and it is the one rendering that can ever federate, because nothing of
    /// the provider's text is quoted into the prose — a patched-in reader sees
    /// your words and a stub.
    ///
    /// Two fields because identity and display are different jobs. `key` is
    /// folded in Rust and is what the unique index and the CHECK see; `label`
    /// is the spelling to show. Built only by [`Self::line`], so the two cannot
    /// be set apart — the same reason this is an enum rather than four
    /// nullable arguments.
    ///
    /// **Absolute, not relative.** `[[line:12]]` in a note's prose is read
    /// against whatever that note is about, because it sits inside a sentence
    /// that already has a subject. A pin has no other subject — it *is* the
    /// target — and it has to be findable from the reader and from a list of
    /// every line you have written about, neither of which has a note to read
    /// it against. So the artist and title are named outright.
    Line { key: String, label: String },
}

/// See [`NoteTarget::columns`].
type NoteColumns<'a> =
    (Option<i64>, Option<i64>, Option<&'a str>, Option<&'a str>, Option<&'a str>);

impl NoteTarget {
    /// The three units a report is bucketed by, matching `reports::Unit`.
    pub const PERIOD_UNITS: [&'static str; 3] = ["week", "month", "year"];

    /// A period target from a unit and one of `period_of`'s keys, validated.
    ///
    /// Validated at the door rather than trusted, because this key is the note's
    /// *identity*: a note filed under a malformed key is not findable again by
    /// the page that wrote it, and would look to its author like the note had
    /// silently failed to save. The shapes are exactly the three `period_of`
    /// produces — `2026`, `2026-08`, `2026-W32`.
    pub fn period(unit: &str, key: &str) -> Option<Self> {
        let unit = unit.trim().to_lowercase();
        let key = key.trim();
        if !Self::PERIOD_UNITS.contains(&unit.as_str()) {
            return None;
        }
        let shaped = match unit.as_str() {
            "year" => key.len() == 4 && key.bytes().all(|b| b.is_ascii_digit()),
            "month" => {
                let (y, m) = key.split_once('-')?;
                y.len() == 4
                    && m.len() == 2
                    && y.bytes().chain(m.bytes()).all(|b| b.is_ascii_digit())
                    && (1..=12).contains(&m.parse::<u32>().ok()?)
            }
            _ => {
                let (y, w) = key.split_once("-W")?;
                y.len() == 4
                    && w.len() == 2
                    && y.bytes().chain(w.bytes()).all(|b| b.is_ascii_digit())
                    // ISO weeks run to 53 in a long year.
                    && (1..=53).contains(&w.parse::<u32>().ok()?)
            }
        };
        shaped.then(|| Self::Period(format!("{unit}:{key}")))
    }

    /// The separator inside a line key.
    ///
    /// ASCII 31, the unit separator — the same answer [`COVER_PICK`] gives to
    /// the same question, and for the same reason: a title may legitimately
    /// contain a pipe ("Intro | Outro") and a control character may not.
    pub const SEP: char = '\u{1f}';

    /// A pin on line `n` of a track, validated.
    ///
    /// Refuses an empty artist or title and a line number of zero, because the
    /// key *is* the note's identity: a pin filed under a malformed coordinate
    /// is one the reader can never find again, which reads to its author as a
    /// save that silently did nothing. Same rule [`Self::period`] follows.
    ///
    /// The fold is [`Database::artist_key`] — trim and lowercase — which is
    /// what [`crate::lyrics::LyricsClient::track_key`] folds with, so a pin and
    /// the lyric it points at agree about which track they mean. Deliberately
    /// *not* `normalise_artist`: that one strips punctuation and accents to
    /// answer "same performer?", and over-folding here would file one artist's
    /// lines under another's name.
    pub fn line(artist: &str, title: &str, n: usize) -> Option<Self> {
        let (artist, title) = (artist.trim(), title.trim());
        if artist.is_empty() || title.is_empty() || n == 0 {
            return None;
        }
        Some(Self::Line {
            key: format!(
                "{}{}{}{}{}",
                Database::artist_key(artist),
                Self::SEP,
                title.to_lowercase(),
                Self::SEP,
                n
            ),
            label: format!("{artist}{}{title}", Self::SEP),
        })
    }

    /// The line number out of a stored `line_key`.
    pub fn line_number(key: &str) -> Option<usize> {
        key.rsplit(Self::SEP).next()?.parse().ok()
    }

    /// The artist and title out of a stored `line_label`.
    pub fn line_names(label: &str) -> Option<(&str, &str)> {
        label.split_once(Self::SEP)
    }

    /// The five nullable columns a target writes, in the order `upsert_note`
    /// binds them: entity, listen, period, line key, line label.
    ///
    /// A named type because the tuple is now five wide and a caller binding it
    /// in the wrong order would compile perfectly and file every note against
    /// the wrong thing.
    fn columns(&self) -> NoteColumns<'_> {
        match self {
            Self::Entity(id) => (Some(*id), None, None, None, None),
            Self::Listen(id) => (None, Some(*id), None, None, None),
            Self::Period(key) => (None, None, Some(key.as_str()), None, None),
            Self::Line { key, label } => {
                (None, None, None, Some(key.as_str()), Some(label.as_str()))
            }
        }
    }
}

#[derive(Debug, FromRow, serde::Serialize)]
pub struct NoteRevisionRow {
    pub id: i64,
    pub note_id: i64,
    pub body_md: String,
    pub created_at: i64,
}

#[derive(Debug, FromRow, serde::Serialize)]
pub struct ImportHistoryRow {
    pub id: i64,
    pub user_id: i64,
    pub source: String,
    pub state: String,
    pub fetched: i64,
    pub imported: i64,
    pub status: String,
    pub created_at: i64,
}

/// One suggestion on the Rediscovery screen.
///
/// Same shape whichever list produced it, so the page renders one row type and
/// the reason lives on the list rather than the item.
#[derive(Debug, Clone, sqlx::FromRow, serde::Serialize, utoipa::ToSchema)]
pub struct RediscoveryRow {
    pub name: String,
    pub artist: String,
    pub album: Option<String>,
    pub plays: i64,
    /// Unix seconds; null when never played (a loved or shelved item).
    pub last_played: Option<i64>,
    /// A cover, from one of the listens counted. See `caa_id` on `Listen` for
    /// the tombstones.
    // Filled from `cover_pick` after the query, never selected directly —
    // see [`COVER_PICK`] for why the three must come from one listen.
    #[sqlx(default)]
    pub artwork_url: Option<String>,
    #[sqlx(default)]
    pub caa_id: Option<i64>,
    #[sqlx(default)]
    pub caa_release_mbid: Option<String>,
    // The packed pick, unpacked by `resolve_cover` before the row is served.
    #[serde(skip)]
    #[sqlx(default)]
    pub cover_pick: Option<String>,
}

/// A record, tape or disc you own — an *object* with a pressing, a barcode and
/// a side order. Two pressings of the same album are two of these.
//
// Distinct from an `entity`, which is a work you have listened to.
#[derive(Debug, Clone, sqlx::FromRow, serde::Serialize, utoipa::ToSchema)]
#[schema(as = ShelfItem)]
pub struct PhysicalRelease {
    pub id: i64,
    /// `vinyl`, `cassette`, `cd` or `sacd`.
    pub kind: String,
    pub artist: String,
    pub title: String,
    pub year: Option<i64>,
    pub mbid_release: Option<String>,
    pub discogs_id: Option<String>,
    pub barcode: Option<String>,
    pub catalog_number: Option<String>,
    pub artwork_url: Option<String>,
    /// The tracklist, **as a JSON-encoded string** of an array of tracks
    /// (`side`, `position`, `title`, `artist`, `duration_secs`, `disc`).
    //
    // Served through as-is — the browser is the only thing that reads its
    // shape.
    pub tracks: String,
    pub notes: Option<String>,
    pub added_at: i64,
    /// When you bought it — how long it has been on the shelf, which nothing
    /// else here can answer. Absent for everything shelved before the column.
    pub purchased_at: Option<i64>,
    /// How it came to be yours — `new`, `used`, `gift`, `inherited`. `None`
    /// means nobody said, never "new": an existing shelf must not be
    /// retroactively claimed as bought new.
    pub acquired_as: Option<String>,
    /// Where from — the shop, the fair, the person. Free text, because that is
    /// what makes a thrift find a story rather than a flag.
    pub acquired_from: Option<String>,
    /// What this normally gets played on. The deck pre-fills from these and
    /// writes the answer back, so a record with one turntable is asked once.
    pub chain_id: Option<i64>,
    pub equipment_id: Option<i64>,
    /// Which variant of that chain this pressing is normally played on — the
    /// cartridge you keep fitted for it. Pre-fills the deck the same way
    /// `chain_id` does.
    pub chain_variant_id: Option<i64>,
    /// Where the tape was left. Cassettes only — a record has random access and
    /// no state to remember, so these stay null for every other medium.
    pub parked_side: Option<String>,
    pub parked_secs: Option<i64>,
    /// The cassette's C-number in minutes (60 for a C60, 30 a side). Null when
    /// nobody said; the longer side's running time stands in.
    pub tape_minutes: Option<i64>,
    /// Where it lives — a room, a shelf, a box. Free text.
    pub location: Option<String>,
    /// The edition as the sleeve says it: a colour, a weight, "Record Store
    /// Day". Free text.
    pub edition: Option<String>,
    pub country: Option<String>,
    /// The record label.
    pub label: Option<String>,
    /// How many sides have been played, and for how long. Derived in the
    /// query rather than kept as a counter, so they cannot drift from the
    /// plays they claim to count.
    pub play_count: i64,
    pub played_secs: i64,
    pub last_played: Option<i64>,
    /// Sleeves, booklet pages and labels held for this pressing. Derived the
    /// same way, so a card can say "29 scans" without a second request.
    pub image_count: i64,
    /// The front sleeve from this pressing's own scans, when it has one.
    /// `artwork_url` is only what the lookup returned, and is often empty.
    //
    // Discogs and MusicBrainz both answer plenty of releases without one, and
    // nothing back-fills it. Meanwhile the add already pulls the Cover Art
    // Archive into `physical_images`, so the sleeve was sitting one table away
    // the whole time and the card was drawing a letter over it.
    pub cover_thumb: Option<String>,
}

/// One side played, with the gear it ran through resolved to names.
///
/// Names rather than ids because this is what leaves the building: an export
/// that says `equipment_id: 4` is unreadable anywhere except the database it
/// came from.
#[derive(Debug, Clone, sqlx::FromRow, serde::Serialize)]
pub struct PhysicalPlayRow {
    pub id: i64,
    pub release_id: i64,
    pub artist: String,
    pub title: String,
    pub kind: String,
    pub side: String,
    pub played_at: i64,
    pub duration_secs: i64,
    pub track_count: i64,
    pub equipment_name: Option<String>,
    pub chain_name: Option<String>,
}

/// One side of a pressing, and what it has been through.
///
/// Every field is derived from the plays on read.
#[derive(Debug, Clone, sqlx::FromRow, serde::Serialize, utoipa::ToSchema)]
#[schema(as = SidePlayed)]
pub struct SidePlays {
    /// As it was recorded: "A", "B", or a disc number.
    pub side: String,
    pub plays: i64,
    /// Running time of what actually played, summed over every play.
    pub secs: i64,
    pub last_played: Option<i64>,
}

/// One scan or photograph of a physical release.
///
/// Either a remote URL (the Cover Art Archive, Discogs) or a file this server
/// holds (a scan of the user's own copy). `file_path` is deliberately **not**
/// serialised: the browser is handed a Tapedeck URL to fetch it through, so a
/// server path can never reach the page.
/// The side currently on a user's deck.
///
/// Server-side because the shelf is the one source where the browser is the
/// player, and "the browser holds the state" turned out to mean "only that
/// browser knows, and a crash loses it". The clock still runs in the page —
/// the server holds *what* is on and when it started, which is everything
/// needed to rebuild the countdown anywhere.
#[derive(Debug, Clone, sqlx::FromRow, serde::Serialize)]
pub struct PhysicalSpin {
    pub user_id: i64,
    pub release_id: i64,
    pub side: String,
    pub started_at: i64,
    /// Null while running; set to the moment it was paused.
    pub paused_at: Option<i64>,
    /// Seconds spent stopped, so elapsed is wall clock minus this. A paused
    /// record is not playing, and counting it puts every later track late.
    pub paused_total: i64,
    /// JSON array of `{position, started_at, skipped}` — written and read
    /// whole, never queried into.
    pub outcomes: String,
    pub chain_id: Option<i64>,
    pub equipment_id: Option<i64>,
    /// How far into the side this spin began — non-zero when the needle was
    /// dropped mid-side or a tape resumed from where it was parked.
    pub start_secs: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, sqlx::FromRow, serde::Serialize)]
pub struct PhysicalImage {
    pub id: i64,
    pub release_id: i64,
    /// `front` | `back` | `booklet` | `medium` | `spine` | `tray` | `obi` |
    /// `sticker` | `poster` | `liner` | `matrix` | `other`.
    pub kind: String,
    /// `caa` | `discogs` | `upload`.
    pub provider: String,
    pub url: Option<String>,
    pub thumb_url: Option<String>,
    #[serde(skip_serializing)]
    pub file_path: Option<String>,
    pub mime: Option<String>,
    pub bytes: Option<i64>,
    pub caption: Option<String>,
    pub position: i64,
    pub remote_id: Option<String>,
    pub added_at: i64,
}

/// One source's liveness, with nothing secret in it.
// See [`Database::source_health`].
#[derive(Debug, Clone, serde::Serialize, sqlx::FromRow, utoipa::ToSchema)]
pub struct SourceHealth {
    pub id: i64,
    pub user_id: i64,
    pub username: String,
    pub kind: String,
    pub label: String,
    pub enabled: bool,
    pub poll_interval_secs: Option<i64>,
    pub last_polled_at: Option<i64>,
    pub last_error: Option<String>,
    /// In plugin mode: listens are pushed by a plugin on the server, so it is
    /// not polled and its `last_polled_at` is expected to stand still.
    pub plugin: bool,
}

/// A configured source, credentials decrypted. `credentials` is a per-kind
/// JSON blob (Plex: `{"token":…}`), empty where a kind needs none.
#[derive(Debug, Clone)]
pub struct UserSource {
    pub id: i64,
    pub user_id: i64,
    pub kind: String,
    /// User-supplied name, so two servers of the same kind are tellable apart.
    pub label: String,
    pub enabled: bool,
    pub url: String,
    pub credentials: String,
    /// The remote account the credentials resolve to — for Plex this is the Plex
    /// username, used to keep other people's sessions out of this user's history.
    pub remote_account: Option<String>,
    pub poll_interval_secs: Option<i64>,
    /// Per-source options as JSON — currently the library/device allow and block
    /// lists. A JSON blob rather than columns so a new source kind can carry its
    /// own knobs without a migration.
    pub options: String,
    pub last_polled_at: Option<i64>,
    pub last_error: Option<String>,
    pub updated_at: i64,
    /// The owner is an admin, which decides where this source may connect —
    /// `sources::egress`. Read with the row so no call site has to look it up.
    pub owner_is_admin: bool,
}

impl UserSource {
    /// Whose network rules this source's traffic follows.
    pub fn egress(&self) -> crate::sources::egress::Egress {
        crate::sources::egress::Egress::for_owner(self.owner_is_admin)
    }

    /// A yes/no option; absent or unreadable is no.
    pub fn option_bool(&self, key: &str) -> bool {
        serde_json::from_str::<serde_json::Value>(&self.options)
            .ok()
            .and_then(|v| v.get(key).and_then(|b| b.as_bool()))
            .unwrap_or(false)
    }

    /// A text option as it was written; blank or absent is none.
    pub fn option_text(&self, key: &str) -> Option<String> {
        serde_json::from_str::<serde_json::Value>(&self.options)
            .ok()
            .and_then(|v| v.get(key)?.as_str().map(str::to_string))
            .filter(|s| !s.trim().is_empty())
    }

    /// A comma-or-array option read as a lowercased list, which is the shape
    /// `PlexFilters` matches against.
    pub fn option_list(&self, key: &str) -> Vec<String> {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&self.options) else {
            return Vec::new();
        };
        match v.get(key) {
            Some(serde_json::Value::Array(items)) => items
                .iter()
                .filter_map(|i| i.as_str())
                .map(|s| s.trim().to_lowercase())
                .filter(|s| !s.is_empty())
                .collect(),
            Some(serde_json::Value::String(s)) => {
                s.split(',').map(|p| p.trim().to_lowercase()).filter(|p| !p.is_empty()).collect()
            }
            _ => Vec::new(),
        }
    }

    /// A list option as it was written: a player's id is somebody else's
    /// spelling, and MPD tells `Attic` from `attic`.
    pub fn option_names(&self, key: &str) -> Vec<String> {
        serde_json::from_str::<serde_json::Value>(&self.options)
            .ok()
            .and_then(|v| serde_json::from_value(v.get(key)?.clone()).ok())
            .unwrap_or_default()
    }

    /// Pull a field out of the credential blob.
    pub fn credential(&self, key: &str) -> Option<String> {
        serde_json::from_str::<serde_json::Value>(&self.credentials)
            .ok()?
            .get(key)?
            .as_str()
            .map(str::to_string)
    }

    pub fn is_usable(&self) -> bool {
        // Roon hands out its own credential, and only once it has been
        // reached: demanding one first meant a new Roon source never started.
        let needs_one = !matches!(self.kind.as_str(), "roon" | "mpd" | "lyrion" | "upnp");
        self.enabled
            && !self.url.trim().is_empty()
            && !(needs_one && self.credentials.trim().is_empty())
    }
}

/// Raw row, credentials still sealed. Never leaves `db.rs`.
#[derive(FromRow)]
struct UserSourceRow {
    id: i64,
    user_id: i64,
    kind: String,
    label: String,
    enabled: bool,
    url: String,
    credentials: String,
    remote_account: Option<String>,
    poll_interval_secs: Option<i64>,
    options: String,
    last_polled_at: Option<i64>,
    last_error: Option<String>,
    updated_at: i64,
    owner_role: String,
}

/// Server-wide Plex source config. The list fields are comma-separated so the
/// row stays a flat, hand-editable shape like the rest of the schema.
#[derive(Debug, Clone, Default, FromRow)]
pub struct PlexSettings {
    pub enabled: bool,
    pub url: String,
    pub token: String,
    pub users_allow: String,
    pub users_block: String,
    pub devices_allow: String,
    pub devices_block: String,
    pub libraries_allow: String,
    pub libraries_block: String,
    pub updated_at: i64,
}

impl PlexSettings {
    /// Split a stored comma-separated field into the `PlexFilters` shape.
    pub fn list(field: &str) -> Vec<String> {
        field.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()
    }

    /// Whether the engine can actually poll with this config.
    pub fn is_usable(&self) -> bool {
        self.enabled && !self.url.trim().is_empty() && !self.token.trim().is_empty()
    }
}

/// The database this binary was built for, chosen by the `postgres` cargo
/// feature. See [`dialect`] for what the switch does and does not cover.
///
/// **All four schemas switch together.** The main store, the MusicBrainz cache
/// (`SQLITE_DB_PATH`), the lyrics cache and the Every Noise map
/// (`EVERYNOISE_DB_PATH`) are separate SQLite *files* only because
/// `VACUUM INTO` copies a whole file and cannot exclude a table — the one way
/// to keep bulk reference data out of the user's backup. Postgres has
/// `pg_dump --exclude-table`, so under it they share one database and
/// `DATABASE_URL` is the only one to configure. Choosing Postgres should not
/// leave stray SQLite files behind that nobody asked for.
#[cfg(feature = "postgres")]
pub type Db = sqlx::Postgres;
#[cfg(not(feature = "postgres"))]
pub type Db = sqlx::Sqlite;

/// Execute a DDL blob against `pool`, translated into the active dialect and
/// split into individual statements.
///
/// One runner for all four schemas — the main store, the Every Noise map, the
/// MusicBrainz cache and the lyrics cache — so the translation cannot be
/// applied in three places and forgotten in the fourth.
/// Translate a query into the active dialect.
///
/// Every `sqlx::query*` call in this module and its children goes through it,
/// which is what turns `?` binds into `$1` and `LIKE` into `ILIKE` under
/// Postgres. Under SQLite it is the identity and borrows, so the default build
/// pays nothing — see [`dialect::rewrite`].
///
/// **A macro rather than a function**, because `sql` is a common local variable
/// name in this file and a function by that name is shadowed at two dozen call
/// sites — silently, since a `String` is callable-looking enough to produce a
/// confusing error rather than the right one. A macro cannot be shadowed by a
/// binding, and it leaves somewhere to put a per-site cache later without
/// touching 578 call sites a second time.
///
/// `migrate.rs` and `tests.rs` are the deliberate exceptions: both are
/// SQLite-only by construction, so their queries can never reach Postgres.
#[macro_export]
macro_rules! sql {
    ($q:expr $(,)?) => {
        $crate::db::dialect::rewrite($q)
    };
}

/// Begin a transaction that will write. **Every transaction here goes through
/// this, never `pool.begin()`** (house rule `deferred-write-transaction`).
///
/// On SQLite a plain `BEGIN` is deferred: it takes the write lock only at the
/// first write. A transaction that reads first and then writes, while another
/// connection holds the write lock, cannot wait for it (waiting could
/// deadlock), so SQLite fails it at once with `SQLITE_BUSY` whatever the
/// `busy_timeout`. That was a radio preset edit answering 500 "database is
/// locked" under four concurrent workers (#141). `BEGIN IMMEDIATE` takes the
/// write lock up front, where the busy timeout applies. Postgres has no such
/// upgrade and begins as usual.
pub async fn begin_write(pool: &Pool<Db>) -> Result<sqlx::Transaction<'static, Db>, sqlx::Error> {
    #[cfg(not(feature = "postgres"))]
    {
        pool.begin_with("BEGIN IMMEDIATE").await
    }
    #[cfg(feature = "postgres")]
    {
        pool.begin().await
    }
}

pub async fn run_ddl(pool: &Pool<Db>, sql: &str) -> Result<(), sqlx::Error> {
    for stmt in dialect::statements(&dialect::rewrite_ddl(sql)) {
        sqlx::query(&stmt).execute(pool).await?;
    }
    Ok(())
}

/// Open a pool for one of the **auxiliary** stores — the MusicBrainz cache and
/// the Every Noise map.
///
/// Under SQLite these are separate database *files*, and the reason is
/// `VACUUM INTO`: it copies a whole file and cannot exclude a table, so the
/// only way to keep 6,300 rows of someone else's reference data out of the
/// user's backup is to keep it out of the user's file.
///
/// **Under Postgres that reason disappears.** `pg_dump --exclude-table` leaves
/// them out of a backup while they live in the same database, so a Postgres
/// deployment configures **one** `DATABASE_URL` and `SQLITE_DB_PATH` /
/// `EVERYNOISE_DB_PATH` are ignored. Choosing Postgres should not leave a
/// couple of SQLite files lying about that nobody asked for.
///
/// Sharing one database is only safe because no table name collides across the
/// three schemas — `the_auxiliary_schemas_do_not_collide_with_the_main_one`
/// asserts it, so a new table named `sessions` in the lyrics cache fails the
/// build rather than shadowing the real one.
pub async fn open_aux_pool(
    sqlite_url: &str,
    primary_url: &str,
    max_connections: u32,
) -> Result<Pool<Db>, sqlx::Error> {
    #[cfg(not(feature = "postgres"))]
    {
        let _ = primary_url;
        let options = SqliteConnectOptions::from_str(sqlite_url)?
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .busy_timeout(Duration::from_secs(10))
            .synchronous(SqliteSynchronous::Normal);
        SqlitePoolOptions::new().max_connections(max_connections).connect_with(options).await
    }
    #[cfg(feature = "postgres")]
    {
        let _ = sqlite_url;
        sqlx::postgres::PgPoolOptions::new()
            .max_connections(max_connections)
            .connect(primary_url)
            .await
    }
}

pub struct Database {
    pool: Pool<Db>,
    /// Encrypts the credential blobs Tapedeck must keep replayable. Held here so
    /// ciphertext never escapes this module — callers pass and receive plaintext.
    secrets: Arc<SecretBox>,
    /// The session settler's nudge and lock (`db::sessions`).
    settle: sessions::SettleState,
    rules: preprocess::RulesCache,
    /// The URL the pool was opened with. Read only by the Postgres backup,
    /// which hands it to `pg_dump` through libpq's environment, never argv.
    #[cfg_attr(not(feature = "postgres"), allow(dead_code))]
    url: String,
}

/// What moving a listen in time actually did, and what it could not do.
///
/// Three of these four fields exist because a timestamp edit has consequences
/// this application cannot reach, and saying so is the whole difference
/// between a correction and a quiet inconsistency.
#[derive(Debug, Default, serde::Serialize, utoipa::ToSchema)]
pub struct TimeEdit {
    /// Listens whose timestamp moved.
    pub moved: i64,
    /// Of those, how many had already been forwarded to somebody's Last.fm or
    /// ListenBrainz.
    ///
    /// **Neither service has an edit API**, so their copy keeps the time it was
    /// sent with, permanently and silently. The edit is still the right thing
    /// to do — the local record is the one that has to be true — but a screen
    /// that did not say this would be letting somebody believe they had
    /// corrected a public record they had not.
    pub already_forwarded: i64,
    /// Sessions the moved listens were in. They are regrouped before the
    /// answer is sent.
    pub sessions_touched: i64,
    /// Always `false` since v0.138.0.
    ///
    /// It used to say a moved listen had left its session's grouping stale,
    /// because regrouping was a destructive rebuild the user had to ask for.
    /// Sittings are derived now (#102) — hand edits and names survive any
    /// regroup — so a time edit regroups its own stretch and nothing is left
    /// stale. Kept so clients reading it do not break.
    pub grouping_stale: bool,
}

/// How long after a listen a second report of it is still assumed to be the
/// same play rather than a repeat. See `fuzzy_exists`.
const DUPLICATE_WINDOW_SECS: i64 = 60;

/// The last second of the year 9999.
pub const LATEST_LISTEN: i64 = 253_402_300_799;

/// Whether a listen can be dated `ts`: from 1970 to the year 9999. Generous on
/// purpose, as a player's clock can be years out and its listen is still one.
/// What it keeps out is a number no calendar holds, which overflowed every sum
/// done on it (Schemathesis, v0.142.0).
pub fn is_listen_time(ts: i64) -> bool {
    (0..=LATEST_LISTEN).contains(&ts)
}

/// The `source_id` prefix of a listen read off Plex's play history.
///
/// Such a row is stamped with Plex's `viewedAt`, the moment Plex marked the
/// track played — measured on the Pi 4B (2026-12-01) at about halfway through
/// it, never at its start. The live path stamps the start, so the two copies of
/// one play sit roughly half a track apart, outside [`DUPLICATE_WINDOW_SECS`],
/// and `fuzzy_exists` matches a history row against the whole span of a stored
/// play instead. Written here, not in `sources::plex`, because the duplicate
/// check is what reads it.
pub const PLEX_HISTORY_PREFIX: &str = "plex-hist-";

/// Whether a play was found under way by a player that hides its playhead, by
/// the `-joined-<seconds>` its `source_id` then ends in (`sources::zones`).
///
/// Its time is when it was first seen, not when it began: a phone's song moved
/// to a WiiM over AirPlay 83 s in was stored once by the app at its start and
/// once by the renderer (2026-12-25). So another source's copy is the same play
/// when either falls within the other's length.
pub(crate) fn found_under_way(source_id: &str) -> bool {
    source_id.rsplit('-').nth(1) == Some("joined")
}

/// What stands between the first of several artists and the next, where a
/// source joined them in one string. Too common in real names to cut a credit
/// on (`split_credit` leaves them), but enough to see that two reports of one
/// title in the same minute name the same first artist.
const JOINED_BY: [&str; 4] = [", ", " & ", "; ", " / "];

/// "Epik High" of "Epik High, Younha": every start of `artist` that ends
/// where another name follows.
pub(crate) fn leading_artists(artist: &str) -> Vec<&str> {
    JOINED_BY
        .iter()
        .flat_map(|by| artist.match_indices(by))
        .map(|(at, _)| artist[..at].trim())
        .filter(|a| !a.is_empty())
        .collect()
}

/// The longest play a history row is looked back over: further back than
/// this, a stored row cannot still have been playing. A bound for the index
/// range only; each candidate is held to its own length.
const LONGEST_PLAY_SECS: i64 = 4 * 3600;

/// How far either side of a skip to look for the tracks that bracketed it.
///
/// Generous, because the neighbours are what make a skip legible — "it did not
/// sit between these two" — and a gap of a few minutes is still the same
/// sitting. Anything genuinely unrelated is filtered out by there being no
/// listen in the window at all, which reports as `None` rather than reaching.
const SKIP_CONTEXT_WINDOW_SECS: i64 = 1800;

/// One skipped listen, with what bracketed it.
#[derive(Debug, Clone)]
pub struct SkipRow {
    pub id: i64,
    pub title: String,
    pub artist: String,
    pub album: Option<String>,
    pub timestamp: i64,
    pub duration: Option<i64>,
    /// How far in they got. `None` when nothing measured a playhead — a
    /// submitting client that reports no position — and it stays `None` rather
    /// than being filled with wall-clock arithmetic.
    pub listened_ms: Option<i64>,
    pub source: String,
    pub chain: Option<String>,
    pub before: Option<(String, String)>,
    pub after: Option<(String, String)>,
}

/// How many listen ids one `UPDATE … WHERE id IN (…)` carries when the session
/// settler moves listens. Comfortably under SQLite's parameter limit, and large
/// enough that a 49k-listen regroup is about a hundred statements rather than
/// 49,000.
const SESSION_LINK_CHUNK: usize = 500;

/// How many track keys one duration lookup may bind at a time.
///
/// Comfortably under SQLite's bound-parameter ceiling, which the language
/// queue could otherwise walk into: the status endpoint used to ask this for
/// a hundred thousand tracks at once.
const DURATION_KEY_CHUNK: usize = 400;

/// How long `musicbrainz_cache`'s "asked, nothing there" answer is trusted.
///
/// Mirrors `NEGATIVE_CACHE_TTL_SECS` in `musicbrainz.rs`, which is the client's
/// own rule — this is the queue reading the same answer so it does not spend
/// every batch on tracks the client would refuse to look up anyway. Kept as a
/// separate constant rather than reaching across the module because it is a
/// *policy* about the queue, and a queue that skipped for longer than the
/// client caches would leave tracks unasked forever.
const MB_NEGATIVE_TTL_SECS: i64 = 7 * 24 * 3600;

/// How many listens one transaction of the artist-credit backfill covers.
///
/// This runs at startup on an existing database, so the trade is between
/// holding a write lock and paying a commit: a few thousand rows per commit
/// keeps a 49k-listen history to a couple of dozen commits without blocking
/// anything for long.
const CREDIT_BACKFILL_CHUNK: i64 = 2_000;

/// "this listen credits this artist" — the fan-out predicate, in one place.
///
/// Takes one bind: the folded artist key. Requires the outer query to alias
/// `scrobbles` as `s`.
///
/// `EXISTS` rather than a join, and that is a correctness rule rather than a
/// style one: a join multiplies the outer row by its matching credits, so
/// `COUNT(*)` would stop meaning listens the moment anything matched twice.
/// It is the same trap `get_equipment` hit when a chain naming one piece of
/// gear at two steps counted its whole running time twice.
///
/// **Where this is deliberately not used**: anything scoped to an *album*
/// (`artist` + `album` together) identifies a record, and a record's artist is
/// its primary — fanning out there would fold Hilary Hahn's own albums into
/// Bach's. Nor the sanitiser, which operates on the stored column by design,
/// nor `entity_key`, since a love points at one artist.
pub const CREDITS_ARTIST: &str = "EXISTS (SELECT 1 FROM scrobble_artists sa \
     WHERE sa.scrobble_id = s.id AND sa.artist_key = ?)";

/// The cover for a grouped row, taken from **one listen**.
///
/// A listen's artwork is three columns — `artwork_url`, and the
/// `caa_id`/`caa_release_mbid` pair a client turns into a Cover Art Archive
/// link — and they only mean anything *together*. Every grouped query used to
/// select them as three independent `MAX()`es, which is three separate
/// questions asked of the same group and answered by whichever row won each
/// one.
///
/// That is not theoretical. Reported 2026-08-21 against a Cœur de pirate record
/// whose Top Charts card wore a *5-CD compilation's* sleeve while the album page
/// showed the right one. The chart row read:
///
/// ```text
/// caa_id            44286336686   → belongs to release 9e5838c1 (the album)
/// caa_release_mbid  ead839e9-…    → a different release (the compilation)
/// artwork_url       …/ead839e9-…/32013642354-250.jpg   → a third combination
/// ```
///
/// `MAX()` on text is **lexicographic**, and `"ead839e9…" > "9e5838c1…"` because
/// `e` > `9`, so the compilation won the string comparison while `MAX(caa_id)`
/// independently picked the real album's id. Nothing errors; the group simply
/// held listens of more than one release — a track that also appears on a
/// compilation is the ordinary way that happens — and the answer was assembled
/// from whichever row won each column.
///
/// So the pick is made **once**, over a packed string whose first field is a
/// zero-padded timestamp. Lexicographic max over that is the newest row, and
/// because it is a single value the three columns cannot come from different
/// listens however the group is shaped.
///
/// Two properties worth keeping. It considers **only rows that actually have
/// artwork**, so an album whose most recent listen arrived from an import with
/// no cover keeps the one an earlier listen carried — the same semantics
/// `album_artwork` gets from its `WHERE`, which is why the chart and the album
/// page now agree. And the separator is `CHAR(31)`, the ASCII unit separator,
/// which cannot occur in a URL or an MBID.
///
/// Twelve queries share it. That is the point: a per-query fix would have left
/// the next grouped listing free to get it wrong again.
pub const COVER_PICK: &str = "MAX(CASE WHEN (artwork_url IS NOT NULL AND artwork_url != '') \
        OR caa_id > 0 \
     THEN printf('%012d', timestamp) || CHAR(31) || COALESCE(artwork_url, '') || CHAR(31) \
          || COALESCE(caa_id, 0) || CHAR(31) || COALESCE(caa_release_mbid, '') END)";

/// Gives a row type the `resolve_cover` step every grouped listing owes its
/// caller. A macro rather than a trait because there is nothing polymorphic
/// here — three identical structs, and the point is that none of them can be
/// served without unpacking.
macro_rules! resolves_cover {
    ($t:ty) => {
        impl $t {
            fn resolve_cover(&mut self) {
                let c = Cover::parse(self.cover_pick.take().as_deref());
                self.artwork_url = c.artwork_url;
                self.caa_id = c.caa_id;
                self.caa_release_mbid = c.caa_release_mbid;
            }
        }
    };
}
resolves_cover!(ChartRow);
resolves_cover!(RediscoveryRow);
resolves_cover!(AlbumAggregate);

/// Whether a write failed on a unique constraint, on either engine.
///
/// SQLite says `UNIQUE constraint failed` and Postgres `duplicate key value
/// violates unique constraint`; sqlx reads the error code of both, the
/// message is not to be matched.
pub(crate) fn is_unique_violation(e: &sqlx::Error) -> bool {
    matches!(e, sqlx::Error::Database(d) if d.is_unique_violation())
}

/// The three artwork columns of one listen, unpacked from [`COVER_PICK`].
/// A listen's `artwork_url` as it may go to somebody who is not its owner.
///
/// `/api/v1/art/{id}` — what `backfill_artwork` writes for every listen from a
/// media server — proxies the *owner's* server and answers only for the
/// caller's own listens, so on anyone else's screen it is a 404 and a lettered
/// tile. Dropping it lets the page fall back to the Cover Art Archive ids the
/// row also carries. Uploads (`/api/v1/art/upload/…`) are instance-wide and
/// stay.
pub(crate) fn foreign_artwork(url: Option<String>) -> Option<String> {
    url.filter(|u| {
        !u.strip_prefix("/api/v1/art/").is_some_and(|rest| rest.bytes().all(|b| b.is_ascii_digit()))
    })
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Cover {
    pub artwork_url: Option<String>,
    pub caa_id: Option<i64>,
    pub caa_release_mbid: Option<String>,
}

impl Cover {
    /// Unpack a `cover_pick`. Anything unreadable is "no cover", which renders
    /// the lettered tile — the one outcome that is never *wrong*, only plain.
    pub fn parse(packed: Option<&str>) -> Self {
        let Some(packed) = packed else { return Self::default() };
        let mut parts = packed.split('\u{1f}');
        // Field 0 is the timestamp the pick was made on; it has done its job.
        let _ = parts.next();
        let url = parts.next().unwrap_or_default();
        let caa_id: i64 = parts.next().unwrap_or_default().parse().unwrap_or(0);
        let mbid = parts.next().unwrap_or_default();
        Self {
            artwork_url: (!url.is_empty()).then(|| url.to_string()),
            // `-1` is the "asked, nobody has one" tombstone and 0 is the
            // packed absence, so anything non-positive is no artwork — the
            // rule `coverArtUrl` applies on the other side.
            caa_id: (caa_id > 0).then_some(caa_id),
            caa_release_mbid: (!mbid.is_empty()).then(|| mbid.to_string()),
        }
    }
}

/// Everyone credited on a listen, primary first, de-duplicated by key.
///
/// The primary is always `play.artist` — the name the rest of the row is
/// written with — so a query that fans out over the credits and one that reads
/// `scrobbles.artist` cannot disagree about who the record is by. Anything else
/// in `play.artists` follows.
///
/// MBIDs are positional in `play.mbid_artist`, which is how MusicBrainz and
/// ListenBrainz both send them — positional *in the source's own list*. So a
/// name gets an MBID only when that list and the MBIDs line up one for one;
/// otherwise nobody does, and the full list stays on the listen.
//
// Zipping by index whatever the lengths was the rule until 2026-11-04, and it
// put the wrong artist's MBID on thousands of rows: a box-set listen filed
// under Shostakovich with the set's three MBIDs gave Shostakovich the first
// (Hilary Hahn's), and `unify_artist_spellings` then folded him into Bach,
// who carried the same one. A name with no MBID costs a lookup; a name with
// someone else's costs the listen its artist.
pub fn credited_artists(play: &Play) -> Vec<(String, Option<String>)> {
    let mut names: Vec<String> = Vec::new();
    let mut push = |n: &str| {
        let n = n.trim();
        // **The placeholder is not a credit.** "Various Artists" is a filing
        // convention meaning *look at the track* — unresolved metadata, not a
        // performer — so it never becomes a row in `scrobble_artists`, and the
        // readouts that group over that table (Top Charts, the ranged stats,
        // `artist_rank`) are clean at the source rather than each remembering
        // to filter.
        //
        // The consequence is deliberate: a compilation listen carrying no real
        // credit belongs to **no artist at all**. That is the honest answer —
        // nobody recorded who played it — and it costs nothing, because every
        // count is made of the listen's own row rather than of its credits.
        if n.is_empty() || is_various_artists(n) {
            return;
        }
        let key = Database::artist_key(n);
        if !names.iter().any(|existing| Database::artist_key(existing) == key) {
            names.push(n.to_string());
        }
    };

    push(&play.artist);
    for extra in play.artists.iter().flatten() {
        push(extra);
    }

    let mbids = play.mbid_artist.as_deref().unwrap_or(&[]);
    // The list the MBIDs were sent alongside: the source's own, or the one
    // name when there was no list.
    let source: Vec<&str> = match play.artists.as_deref() {
        Some(list) if !list.is_empty() => list.iter().map(|s| s.trim()).collect(),
        _ => vec![play.artist.trim()],
    };
    let lined_up = source.len() == mbids.len();
    names
        .into_iter()
        .map(|name| {
            let key = Database::artist_key(&name);
            let mbid = lined_up
                .then(|| source.iter().position(|s| Database::artist_key(s) == key))
                .flatten()
                .and_then(|i| mbids.get(i))
                .filter(|m| !m.trim().is_empty())
                .cloned();
            (name, mbid)
        })
        .collect()
}

/// Where a single artist string is cut into several, when no list came with it.
///
/// **Navidrome's own defaults** (`resources/mappings.yaml`, `artists.split`),
/// matched case-insensitively, plus the parenthesised `feat.` forms and a bare
/// `;` — the Vorbis/ID3 multi-value separator ingest has always honoured —
/// and French `avec`, how French credits write "featuring" ("Cœur de pirate
/// avec Loud", "Clara Luciani avec Kool & the Gang"), which unlike `with` is
/// not found inside names. `with` counts only where a bracket opens on it
/// ("Silk City (with Dua Lipa)").
/// `,`, `&`, `and`, `x`, `vs.` and a bare `with` are deliberately absent: they
/// occur inside real names ("Simon & Garfunkel", "Earth, Wind & Fire", "House
/// vs. Hurricane"), and Navidrome leaves them alone for the same reason. Those
/// credits are fixed only when the source sends a list, or by a listener's own
/// delimiters (`preprocess`).
pub(crate) const CREDIT_SEPARATORS: [&str; 13] = [
    " (feat. ",
    " (ft. ",
    " (featuring ",
    " (avec ",
    " (with ",
    " / ",
    " feat. ",
    " feat ",
    " ft. ",
    " ft ",
    " featuring ",
    " avec ",
    ";",
];

/// Cut `s` on [`CREDIT_SEPARATORS`]. One element means nothing was cut.
pub(crate) fn split_credit(s: &str) -> Vec<String> {
    let b = s.as_bytes();
    let (mut parts, mut start, mut i) = (Vec::new(), 0, 0);
    while i < b.len() {
        // Every separator starts with an ASCII byte, so `i` is a char boundary
        // whenever one matches, and slicing there cannot panic.
        match CREDIT_SEPARATORS.iter().find(|sep| {
            b[i..].len() >= sep.len() && b[i..i + sep.len()].eq_ignore_ascii_case(sep.as_bytes())
        }) {
            Some(sep) => {
                parts.push(&s[start..i]);
                i += sep.len();
                start = i;
            }
            None => i += 1,
        }
    }
    parts.push(&s[start..]);

    credit_names(parts)
}

/// The pieces of a cut credit as names: trimmed, blanks and repeats dropped.
pub(crate) fn credit_names(parts: Vec<&str>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for p in parts {
        let mut p = p.trim();
        // The close of "A (feat. B)", but never a bracket that is part of a
        // name — "B (UK)" is balanced and keeps its own.
        if p.ends_with(')') && p.matches(')').count() > p.matches('(').count() {
            p = p[..p.len() - 1].trim_end();
        }
        if !p.is_empty() && !out.iter().any(|o| Database::artist_key(o) == Database::artist_key(p))
        {
            out.push(p.to_string());
        }
    }
    out
}

/// Reduce `play.artist` to **one** primary and put everyone credited in
/// `play.artists`, primary first. Returns the string the source sent when it
/// was changed, so the listen can still be forwarded exactly as named.
///
/// Called by both insert paths (`save_scrobble`, `import_listen_detailed`)
/// before dedup, so every source gets the same rule:
///
/// * **A list wins.** ListenBrainz `artist_names`, Navidrome `participants`,
///   Jellyfin `Artists`. The stored `artist` is kept when it is already one of
///   the names (Plex and Jellyfin pick a primary themselves); otherwise the
///   first name is the primary — Navidrome's display string "A, B" with the
///   list `[A, B]` is that case.
/// * **No list**: the string is cut on [`CREDIT_SEPARATORS`].
/// * **"Various Artists" is never touched** — compilations group on it.
pub fn normalise_credit(play: &mut Play) -> Option<String> {
    normalise_credit_by(play, &split_credit, false, Vec::new())
}

/// [`normalise_credit`] by a listener's own rules: `split` cuts a string into
/// names, `split_lists` also cuts the names of a list, and `guests` are
/// credited after everyone else.
pub(crate) fn normalise_credit_by(
    play: &mut Play,
    split: &dyn Fn(&str) -> Vec<String>,
    split_lists: bool,
    guests: Vec<String>,
) -> Option<String> {
    let display = play.artist.trim().to_string();
    if is_various_artists(&display) {
        return None;
    }
    let once = |mut acc: Vec<String>, n: String| {
        if !acc.iter().any(|a| Database::artist_key(a) == Database::artist_key(&n)) {
            acc.push(n);
        }
        acc
    };
    let listed: Vec<String> = play
        .artists
        .iter()
        .flatten()
        .map(|n| n.trim().to_string())
        .filter(|n| !n.is_empty())
        .fold(Vec::new(), once);
    let mut names = match listed.len() {
        0 | 1 => split(&display),
        _ if split_lists => listed.iter().flat_map(|n| split(n)).fold(Vec::new(), once),
        _ => listed,
    };
    names = names.into_iter().chain(guests).fold(Vec::new(), once);
    if names.len() < 2 {
        return None;
    }

    match names.iter().position(|n| Database::artist_key(n) == Database::artist_key(&display)) {
        // Already a primary. Move it to the front so position 0 is the primary
        // in `scrobble_artists`, and its MBID with it when the two line up.
        Some(i) => {
            if i > 0 {
                let n = names.remove(i);
                names.insert(0, n);
                if let Some(m) = play.mbid_artist.as_mut().filter(|m| m.len() == names.len()) {
                    let id = m.remove(i);
                    m.insert(0, id);
                }
            }
            play.artists = Some(names);
            None
        }
        None => {
            play.artist = names[0].clone();
            play.artists = Some(names);
            Some(display)
        }
    }
}

/// Does `names` account for **all** of `artist`, with only joining words and
/// punctuation left between them?
///
/// The guard on any split Tapedeck did not derive itself — a ListenBrainz
/// mapping (which sometimes names the wrong recording: "Boyz II Men, Mariah
/// Carey" mapped to Boyz II Men and an orchestra) or a hand split in the
/// sanitiser. It is what stops either from inventing an artist the string never
/// named. Fewer than two names is never a split.
pub fn credit_covers(artist: &str, names: &[&str]) -> bool {
    if names.len() < 2 {
        return false;
    }
    let mut rest = artist.to_lowercase();
    for name in names {
        let folded = name.trim().to_lowercase();
        if folded.is_empty() {
            return false;
        }
        let Some(at) = rest.find(&folded) else { return false };
        rest.replace_range(at..at + folded.len(), " ");
    }
    only_joining_words(&rest)
}

/// Is what is left of an artist string, once the names are taken out, only
/// punctuation and the words that join names?
pub(crate) fn only_joining_words(rest: &str) -> bool {
    rest.split(|c: char| c.is_whitespace() || matches!(c, ',' | '&' | '/' | ';' | '+' | '(' | ')'))
        .filter(|w| !w.is_empty())
        .all(|w| {
            matches!(
                w,
                "and" | "feat." | "feat" | "ft." | "ft" | "featuring" | "with" | "avec" | "x" | "×"
            )
        })
}

#[cfg(test)]
mod credit_tests {
    use super::*;

    fn play(artist: &str, artists: Option<&[&str]>) -> Play {
        let mut p = Play::new("t".into(), artist.into(), 0, "s".into(), "n".into());
        p.artists = artists.map(|a| a.iter().map(|s| s.to_string()).collect());
        p
    }

    #[test]
    fn a_list_names_the_primary_and_keeps_the_display_string() {
        let mut p = play("Lady Gaga, Bruno Mars", Some(&["Lady Gaga", "Bruno Mars"]));
        assert_eq!(normalise_credit(&mut p).as_deref(), Some("Lady Gaga, Bruno Mars"));
        assert_eq!(p.artist, "Lady Gaga");
        assert_eq!(p.artists.unwrap(), ["Lady Gaga", "Bruno Mars"]);
    }

    #[test]
    fn a_primary_the_source_chose_is_kept_and_moved_first() {
        let mut p = play("Bach", Some(&["Hilary Hahn", "Bach"]));
        p.mbid_artist = Some(vec!["hahn".into(), "bach".into()]);
        assert_eq!(normalise_credit(&mut p), None);
        assert_eq!(p.artist, "Bach");
        assert_eq!(p.artists.unwrap(), ["Bach", "Hilary Hahn"]);
        assert_eq!(p.mbid_artist.unwrap(), ["bach", "hahn"]);
    }

    #[test]
    fn navidromes_separators_split_without_a_list() {
        for (s, want) in [
            ("Daft Punk feat. Pharrell Williams", &["Daft Punk", "Pharrell Williams"][..]),
            ("Daft Punk FT Pharrell", &["Daft Punk", "Pharrell"]),
            ("A / B / C", &["A", "B", "C"]),
            ("Bach; Hilary Hahn", &["Bach", "Hilary Hahn"]),
            ("A (feat. B (UK))", &["A", "B (UK)"]),
            ("A (feat. B)", &["A", "B"]),
            ("Cœur de pirate avec Loud", &["Cœur de pirate", "Loud"]),
            ("Clara Luciani AVEC Kool & the Gang", &["Clara Luciani", "Kool & the Gang"]),
            ("A (avec B)", &["A", "B"]),
        ] {
            let mut p = play(s, None);
            assert_eq!(normalise_credit(&mut p).as_deref(), Some(s), "{s}");
            assert_eq!(p.artist, want[0], "{s}");
            assert_eq!(p.artists.unwrap(), want, "{s}");
        }
    }

    #[test]
    fn names_that_only_look_joined_are_left_alone() {
        for s in [
            "Simon & Garfunkel",
            "Earth, Wind & Fire",
            "AC/DC",
            "Crosby, Stills & Nash",
            "Daft Punk",
        ] {
            let mut p = play(s, None);
            assert_eq!(normalise_credit(&mut p), None, "{s}");
            assert_eq!(p.artist, s);
            assert!(p.artists.is_none());
        }
    }

    #[test]
    fn various_artists_is_never_rewritten() {
        let mut p = play("Various Artists", Some(&["A", "B"]));
        assert_eq!(normalise_credit(&mut p), None);
        assert_eq!(p.artist, "Various Artists");
    }

    #[test]
    fn a_hand_split_must_account_for_the_whole_string() {
        assert!(credit_covers("Lady Gaga, Bruno Mars", &["Lady Gaga", "Bruno Mars"]));
        assert!(credit_covers("Calvin Harris x Dua Lipa", &["calvin harris", "dua lipa"]));
        // Inventing a name, dropping one, or a single "split" are all refused.
        assert!(!credit_covers("Lady Gaga, Bruno Mars", &["Lady Gaga", "Burial"]));
        assert!(!credit_covers("Lady Gaga, Bruno Mars, Kendrick", &["Lady Gaga", "Bruno Mars"]));
        assert!(!credit_covers("Simon & Garfunkel", &["Simon & Garfunkel"]));
    }

    #[test]
    fn a_single_listed_name_falls_back_to_the_split() {
        let mut p = play("A feat. B", Some(&["A feat. B"]));
        assert_eq!(normalise_credit(&mut p).as_deref(), Some("A feat. B"));
        assert_eq!(p.artist, "A");
    }
}

/// The population every fidelity readout divides by: listens whose format is
/// actually known.
///
/// `is_lossless` is nullable, and most of a real history has nothing in it —
/// measured on a 21,390-listen export, **97.4% of rows carry no format at all**,
/// because an import from Last.fm or ListenBrainz has none to carry. Dividing a
/// lossless count by *every* play therefore scores "we never knew" as "not
/// lossless", and the card reports the user's import ratio rather than their
/// listening: someone who has only ever played FLAC reads 2%.
///
/// This is the [paired counts must share a population] rule again, after
/// `artwork_coverage` and `language_coverage`. The fidelity mix on the
/// Statistics page already had it right — it calls the unlabelled rows
/// `Unknown` instead of dropping them — so this constant is that bucket's
/// complement, and the mix is written in terms of it so the two cannot drift.
/// `a_fidelity_share_ignores_listens_of_unknown_format` pins them together.
///
/// Note a windowed share (last 7 days, say) does **not** fix this: an imported
/// listen from yesterday still has no format, and a Plex listen from 2019 does.
/// The period was never the problem.
///
/// [paired counts must share a population]: the note in CLAUDE.md under "Skips
/// leaking into a count is now a three-time bug".
///
/// **Every comparison here is NULL-safe, and it has to be.** `format_type =
/// 'dsd'` against a NULL column is NULL, not false — so in a `WHERE` it behaves
/// like false and counts correctly, but under the `NOT` the fidelity mix uses
/// it stays NULL, the branch never fires, and every unlabelled listen lands in
/// some *other* bucket. The two readouts would then disagree while both looked
/// reasonable. `COALESCE` is what makes the predicate mean the same thing in
/// both positions.
pub const FIDELITY_KNOWN: &str = "(COALESCE(format_type, '') = 'dsd' \
     OR is_lossless IS NOT NULL \
     OR COALESCE(codec, '') != '')";

/// Whether any listen in a group was lossless — `MAX(is_lossless)` on SQLite,
/// where a boolean is an integer. Postgres has no `max(boolean)`, so it is
/// spelled with integers both backends share; NULL when no listen said, as
/// `MAX` was, and the comparison hands back a boolean on Postgres and 0/1 on
/// SQLite, both of which decode into `Option<bool>`.
pub const LOSSLESS_ANY: &str = "(MAX(CASE WHEN is_lossless = TRUE THEN 1 \
     WHEN is_lossless = FALSE THEN 0 END) = 1)";

/// Refuse a `DATABASE_URL` this build cannot serve, in words rather than as a
/// driver error twenty frames down.
pub fn check_database_url(database_url: &str) -> Result<(), sqlx::Error> {
    // Getting handed "unsupported URL scheme" when the real answer is "you want
    // the other build" is the kind of message that costs an evening. `main`
    // calls this before anything connects: on a Postgres build the auxiliary
    // pool (`open_aux_pool`) opens DATABASE_URL first, and handed the SQLite
    // default the container image ships, the driver read the file path as a
    // database name ("database \"data/scrobbles.db\" does not exist").
    if dialect::ACTIVE.accepts(database_url) {
        return Ok(());
    }
    Err(sqlx::Error::Configuration(
        format!(
            "this build serves {}, but DATABASE_URL names something else. \
             Accepted schemes: {}. The two backends are separate builds of the \
             same binary: `cargo build --features postgres` is the Postgres \
             one, and so are the container image tags ending in `postgres`.",
            dialect::ACTIVE.name(),
            dialect::ACTIVE.schemes().join(", "),
        )
        .into(),
    ))
}

impl Database {
    pub async fn new(database_url: &str, secrets: Arc<SecretBox>) -> Result<Self, sqlx::Error> {
        check_database_url(database_url)?;
        let pool = Self::connect(database_url).await?;
        let db = Self {
            pool,
            secrets,
            settle: Default::default(),
            rules: Default::default(),
            url: database_url.to_string(),
        };
        // The current shape, then walking an existing database up to it, then
        // the indexes over whatever those two produced. `indexes()` is last
        // because it names columns `migrate()` may only just have added — see
        // its own docs, and v0.61.1.
        db.init().await?;
        db.migrate().await?;
        db.indexes().await?;
        db.session_triggers().await?;
        db.encrypt_legacy_credentials().await?;
        db.plan_stats().await;
        Ok(db)
    }

    /// Open the pool. Every knob here is per-backend and none of it transfers:
    /// WAL, `busy_timeout` and the page-cache pragmas are answers to SQLite's
    /// single-writer model and to running off an SD card.
    #[cfg(not(feature = "postgres"))]
    async fn connect(database_url: &str) -> Result<Pool<Db>, sqlx::Error> {
        // WAL + a busy_timeout let concurrent writers (poll engine, HTTP
        // handlers, background imports) wait for the lock instead of erroring
        // out with SQLITE_BUSY — which would otherwise drop listens on ingest.
        let options = SqliteConnectOptions::from_str(database_url)?
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .busy_timeout(Duration::from_secs(10))
            .synchronous(SqliteSynchronous::Normal)
            .foreign_keys(true)
            // Where a GROUP BY that cannot use an index puts its temp B-tree.
            //
            // The default is a file, which on the target hardware — a Pi with
            // its database on an SD card — is the difference between a sort
            // that happens in RAM and one that happens on the slowest storage
            // in the machine. Several of the analytics screens group by
            // `LOWER(TRIM(artist))`, which no index can serve directly, so this
            // is not a rare path.
            .pragma("temp_store", "MEMORY")
            // ~8 MB of page cache (negative = KiB). The default 2 MB makes a
            // repeated full scan of a 50k-listen history re-read from disk
            // every time; this is small enough for a 1 GB host and large enough
            // to hold the working set of the analytics queries.
            .pragma("cache_size", "-8000");
        SqlitePoolOptions::new().max_connections(5).connect_with(options).await
    }

    #[cfg(feature = "postgres")]
    async fn connect(database_url: &str) -> Result<Pool<Db>, sqlx::Error> {
        // Deliberately the same five connections as the SQLite build, which is
        // almost certainly too few for a server that has no single-writer
        // constraint. It is left alone because this codebase's two worst
        // incidents were pool exhaustion behind a slow query, and the honest
        // way to raise it is a measurement on the real host rather than a
        // number picked here.
        sqlx::postgres::PgPoolOptions::new().max_connections(5).connect(database_url).await
    }

    /// Give the query planner something to plan with.
    ///
    /// **This is not a nicety — without it the indexes are a net loss.** Added
    /// after the expression indexes shipped and made three endpoints *slower*
    /// on the real host: Statistics 3.9 → 6.4s, Reports 1.76 → 2.3s, dashboard
    /// 0.85 → 1.2s, while Rediscovery went 122s → 2.7s.
    ///
    /// The cause is visible in the plan and is hardware-independent. With no
    /// statistics SQLite guesses at selectivity, and it guessed that the new
    /// narrow `(user_id, LOWER(TRIM(artist)))` index served *everything* — so
    /// `report_rows`, which only wants every row in timestamp order, walked the
    /// **artist** index instead, paid a rowid lookup per row for the six columns
    /// it needed, and then sorted the result by timestamp. Two costs added where
    /// `idx_scrobbles_user_time` had been giving it the right order for free.
    /// On an SD card, 49k random reads is the whole regression.
    ///
    /// After `ANALYZE` the planner picks `idx_scrobbles_user_time` for that scan
    /// with no sort at all, and still picks the expression index for the
    /// groupings that genuinely want it.
    ///
    /// `PRAGMA optimize` is the maintained form — SQLite's own recommendation,
    /// it re-analyses only what has drifted — but it does nothing on a database
    /// that has never been analysed, so the first run is explicit. Measured at
    /// 64ms for `ANALYZE` on a 49k-listen history and 7ms for `optimize`
    /// thereafter; neither is worth deferring or making conditional on a flag.
    ///
    /// Failure is logged and ignored: stale statistics make queries slower,
    /// never wrong, and that is not a reason to refuse to start.
    ///
    /// **SQLite only.** `ANALYZE` and `PRAGMA optimize` are its vocabulary, and
    /// `sqlite_stat1` is its table. Postgres keeps its own statistics through
    /// autovacuum and needs nothing here — a Postgres build that ran this would
    /// log three failures on every start and change nothing.
    async fn plan_stats(&self) {
        #[cfg(feature = "postgres")]
        return;
        #[cfg(not(feature = "postgres"))]
        {
            let analysed: Option<(i64,)> = sqlx::query_as(&crate::sql!(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'sqlite_stat1'",
            ))
            .fetch_optional(&self.pool)
            .await
            .ok()
            .flatten();

            if analysed.map(|(n,)| n) == Some(0) {
                info!("⚙️ Analysing the database so the query planner has statistics...");
                if let Err(e) = sqlx::query(&crate::sql!("ANALYZE")).execute(&self.pool).await {
                    warn!("Could not analyse the database: {}", e);
                    return;
                }
            }
            if let Err(e) = sqlx::query(&crate::sql!("PRAGMA optimize")).execute(&self.pool).await {
                warn!("Could not run PRAGMA optimize: {}", e);
            }
        }
    }

    /// Refresh the planner's statistics after an import.
    ///
    /// A new install is analysed at its first start, while it is empty. A
    /// history imported after that is planned as though it were still empty
    /// until the next restart (#87).
    ///
    /// SQLite gives new statistics only to the connection that gathered them,
    /// so each idle connection in the pool is told to read them again. One that
    /// is busy just then keeps the old ones until the pool replaces it.
    pub async fn refresh_plan_stats(&self) {
        self.plan_stats().await;
        #[cfg(not(feature = "postgres"))]
        {
            let mut idle = Vec::new();
            while let Some(mut conn) = self.pool.try_acquire() {
                if let Err(e) =
                    sqlx::query(&crate::sql!("ANALYZE sqlite_schema")).execute(&mut *conn).await
                {
                    warn!("Could not reload the planner statistics: {}", e);
                }
                idle.push(conn);
            }
        }
    }

    /// How long an automatic resolution is trusted.
    ///
    /// Long, because a catalogue's id for a track it already has does not
    /// change often — but not forever, because a track can be pulled and a
    /// cached id would then be added to every future playlist and rejected by
    /// the far end with nothing saying why.
    pub const MATCH_TTL_SECS: i64 = 60 * 60 * 24 * 60;

    // ════════════════════════════════════════════════════════════
    //  Password Hashing (Argon2)
    // ════════════════════════════════════════════════════════════

    // ════════════════════════════════════════════════════════════
    //  Auth: Setup & Login
    // ════════════════════════════════════════════════════════════

    // ════════════════════════════════════════════════════════════
    //  Web Sessions (browser cookies)
    // ════════════════════════════════════════════════════════════

    /// Validate a session token from a cookie. Returns AuthUser if valid.
    /// How stale an activity stamp may get before it is worth a write.
    ///
    /// **Every authenticated request used to issue one**, which on a page whose
    /// deck polls every three seconds is twenty writes a minute per open tab —
    /// each taking SQLite's write lock, and each turning a read request into a
    /// write one. Thirty-three of them queued behind the stuck query in the
    /// v0.70.1 incident, where they were read as a symptom; they were also an
    /// amplifier, since each holds a pool connection while it waits.
    ///
    /// Five minutes is far finer than anything that reads these needs: nothing
    /// reads `web_sessions.last_active_at` at all, and `tokens.last_used_at`
    /// is shown in Settings as a relative time.
    const ACTIVITY_STAMP_INTERVAL_SECS: i64 = 300;

    // ════════════════════════════════════════════════════════════
    //  Scrobble CRUD
    // ════════════════════════════════════════════════════════════

    // ════════════════════════════════════════════════════════════
    //  Scrobble Reads
    // ════════════════════════════════════════════════════════════

    // ════════════════════════════════════════════════════════════
    //  Album & artist pages (UX 4)
    //
    //  All of these aggregate over `scrobbles` matched by *name*, not MBID.
    //  Most of a library is un-enriched and those are exactly the records worth
    //  a page, so an MBID join would leave the interesting ones blank. Every
    //  count filters `skipped = FALSE` like the rest of the counting queries.
    // ════════════════════════════════════════════════════════════

    // ════════════════════════════════════════════════════════════
    //  Metadata sanitiser
    //
    //  Scrobble clients tag per *track*, not per album, so one listen out of
    //  twelve routinely arrives carrying a compilation's release MBID. Nothing
    //  is wrong with that listen on its own — but the album page groups by name
    //  and the artwork comes from the release, so a single outlier shows the
    //  wrong cover and skews the record's stats.
    //
    //  The fix is a majority vote *within one album*, never across the library,
    //  and it is always offered as a preview before it is applied. Metadata that
    //  arrived from a real MusicBrainz mapping is still data; overwriting it
    //  silently would be worse than the problem.
    // ════════════════════════════════════════════════════════════

    // ════════════════════════════════════════════════════════════
    //  Physical media — records and tapes
    // ════════════════════════════════════════════════════════════

    // ── What is on the deck ──

    // ── Scans: sleeves, booklets, labels ──

    // ── Server-wide settings ──

    // ── Language enrichment ──

    // ════════════════════════════════════════════════════════════
    //  Scrobble Edit / Delete / Import / Export
    // ════════════════════════════════════════════════════════════

    // ════════════════════════════════════════════════════════════
    //  Ranged analytics  (GET /api/v1/stats?range=...)
    // ════════════════════════════════════════════════════════════

    // ════════════════════════════════════════════════════════════
    //  User preferences  (stored in users.settings JSON — no new table)
    // ════════════════════════════════════════════════════════════

    // ════════════════════════════════════════════════════════════
    //  Signal Chains
    // ════════════════════════════════════════════════════════════

    /// Every column of a chain, with `total_hours` **derived from the listens
    /// that carry it** rather than read from the column of the same name.
    ///
    /// `signal_chains.total_hours` was an accumulator, and it was wrong in three
    /// ways that all look the same from the outside — a chain that has plainly
    /// been used reading zero:
    ///
    /// * **Only `ingest.rs` ever added to it.** A listen polled from Plex,
    ///   Jellyfin or Navidrome goes through `pipeline.rs`, a side off the shelf
    ///   through `physical.rs`, and an import through `import.rs` — none of
    ///   which touched it. So for anyone whose listens come from a media server
    ///   rather than a scrobble client, chain hours never moved at all.
    /// * **Assigning a chain was retroactive to nothing.** Binding an output
    ///   device, pointing a token at a chain, or fixing a listen's chain by hand
    ///   all change which listens belong to which chain — and an accumulator
    ///   only ever counted what arrived *after* the change. This is what "I
    ///   assigned the chain and the hours didn't move" is.
    /// * **`equipment.total_hours` is derived from this**, so gear inherited
    ///   every one of those gaps. That column was fixed the same way in v0.20;
    ///   the level below it was left an accumulator, which is why the fix only
    ///   half worked.
    ///
    /// So the number now comes from the same place every other count in this
    /// app comes from: the listens. `skipped = FALSE` for the reason it is
    /// everywhere else — crediting the gear with a track's full running time for
    /// three seconds of audio is exactly the error that filter exists to stop.
    ///
    /// A listen with no `duration` contributes nothing, which is honest and
    /// matches what the accumulator did (it only ever added when the client sent
    /// one). The `CAST` is load-bearing for the same reason it is in
    /// `get_equipment`: SQLite types `SUM()` by what it actually summed, so a
    /// chain with no listens comes back INTEGER and sqlx refuses to decode it
    /// into `f64`.
    const CHAIN_COLUMNS: &'static str = "s.id, s.user_id, s.name, s.description, s.components,
                s.listening_context, s.icon, s.is_active, s.shared,
                CAST(COALESCE((
                    SELECT SUM(sc.duration) FROM scrobbles sc
                     WHERE sc.user_id = s.user_id AND sc.chain_id = s.id
                       AND sc.skipped = FALSE
                ), 0) AS REAL) / 3600.0 AS total_hours,
                s.created_at";

    // ════════════════════════════════════════════════════════════
    //  Output-device → chain bindings (Phase B)
    // ════════════════════════════════════════════════════════════

    // ════════════════════════════════════════════════════════════
    //  Import history (persisted; the live job registry is in-memory)
    // ════════════════════════════════════════════════════════════

    // ════════════════════════════════════════════════════════════
    //  Per-user scrobble connections
    // ════════════════════════════════════════════════════════════

    // ════════════════════════════════════════════════════════════
    //  Artists
    // ════════════════════════════════════════════════════════════

    /// Images for a set of artist names, keyed by the same normalised form the
    /// table uses. Returned as a map so a stats page can decorate its rows with
    /// one query rather than one per artist.
    // ════════════════════════════════════════════════════════════
    //  Rediscovery
    // ════════════════════════════════════════════════════════════
    //
    // Every list here answers "something you already chose, that you are not
    // choosing now". None of them recommend music you don't own — that is a
    // different product, and it needs a corpus this app deliberately doesn't
    // have. What it does have is your own history, which is enough to notice
    // what has slipped.
    //
    // All of them exclude skips, like every other counting query.

    // ════════════════════════════════════════════════════════════
    //  Entities, liner notes and loves (Phase 7)
    // ════════════════════════════════════════════════════════════

    /// The three things a note or a love can point at. Callers validate against
    /// this before writing — the column is a plain TEXT.
    pub const ENTITY_KINDS: [&'static str; 3] = ["recording", "release", "artist"];

    /// Title and artist of a recording this user has actually listened to,
    /// found by MusicBrainz recording id.
    ///
    /// A ListenBrainz `feedback.jsonl` row carries an MBID and a score but no
    /// names, so this is how a loved track becomes something nameable.
    // ════════════════════════════════════════════════════════════
    //  Sessions
    //
    //  `assign_session` has grouped listens since Phase 2, but nothing ever read
    //  the result. Making them visible also makes them **editable**, and that
    //  settles a question left open in the design notes: the grouping cannot be
    //  computed at read time, because a merge or a split is a decision no
    //  heuristic can re-derive. So `scrobbles.session_id` stays the source of
    //  truth and these operations rewrite it.
    //
    //  Every mutation recomputes the aggregates from the listens rather than
    //  adjusting them arithmetically — a session that disagrees with its own
    //  contents is the failure mode worth designing out.
    // ════════════════════════════════════════════════════════════

    // ════════════════════════════════════════════════════════════
    //  Per-user sources
    // ════════════════════════════════════════════════════════════

    // ════════════════════════════════════════════════════════════
    //  Plex source settings (legacy server-wide row, migrated away)
    // ════════════════════════════════════════════════════════════

    // ════════════════════════════════════════════════════════════
    //  Devices
    // ════════════════════════════════════════════════════════════

    // ════════════════════════════════════════════════════════════
    //  Equipment
    // ════════════════════════════════════════════════════════════

    /// Gear with its hours **derived from the chains that use it**.
    ///
    /// The stored `equipment.total_hours` was only ever written at creation, so
    /// it sat at zero forever while the chains above it accumulated — a chain
    /// reading "1.7h logged" over gear reading "0min" was the visible symptom.
    /// Now that a chain component carries `equipment_id`, the number is
    /// derivable, and deriving it means it can't drift from the chain's own
    /// total. Gear that predates the link (free-text steps) still reports zero,
    /// which is honest — nothing records what it was attached to.
    ///
    /// Two things about the shape of this, both found later:
    ///
    /// * It sums the **derived** chain hours, not `signal_chains.total_hours` —
    ///   that column is a vestigial accumulator that undercounted every listen
    ///   not arriving through the ingest API. See `CHAIN_COLUMNS`. Deriving here
    ///   too is what stops the two levels disagreeing.
    /// * `EXISTS` rather than a join against `json_each`. A chain that names the
    ///   same piece of gear at two steps — a preamp used twice, a cable listed
    ///   either side — matched twice and had its whole running time counted
    ///   twice. The question is "does this chain use this gear", which is
    ///   existence, not a row per mention.
    ///
    /// The `CAST` is load-bearing: SQLite types `SUM()` by what it actually
    /// summed, so gear on no chain at all comes back INTEGER through the
    /// `COALESCE` and sqlx refuses to decode it into `f64`. It shows up the
    /// moment a user has gear with no hours on it, which is every new install.
    // ── Chain variants ──

    // ════════════════════════════════════════════════════════════
    //  Listening Sessions
    // ════════════════════════════════════════════════════════════

    // ════════════════════════════════════════════════════════════
    //  User & Token Management
    // ════════════════════════════════════════════════════════════

    // ════════════════════════════════════════════════════════════
    //  Device-code pairing
    // ════════════════════════════════════════════════════════════

    /// How long a pairing request lives. Short on purpose: the user code is
    /// only eight characters, so its safety comes from the window being small,
    /// the code being single-use, and polling being rate limited — not from
    /// entropy.
    pub const PAIRING_TTL_SECS: i64 = 300;

    // ════════════════════════════════════════════════════════
    //  MCP connections
    // ════════════════════════════════════════════════════════

    // ════════════════════════════════════════════════════════
    //  OAuth 2.1
    // ════════════════════════════════════════════════════════

    // ════════════════════════════════════════════════════════
    //  The Crate
    // ════════════════════════════════════════════════════════

    // ════════════════════════════════════════════════════════
    //  Saved playlists
    // ════════════════════════════════════════════════════════

    // ════════════════════════════════════════════════════════════
    //  Patch — the actor layer (Phase 6, Step 1)
    // ════════════════════════════════════════════════════════════

    // ════════════════════════════════════════════════════════════
    //  Patch — patches and the Reel (Phase 6, Step 2)
    // ════════════════════════════════════════════════════════════

    /// The other end of a patch, as both directions need it. One list so the
    /// two cannot drift into describing a person differently.
    const PATCH_PEER_COLUMNS: &'static str = "u.id AS user_id, u.username, u.display_name, \
         u.bio, u.avatar_url, (u.share_all_with_patched <> 0) AS shares_everything, \
         (SELECT COUNT(*) FROM signal_chains c \
           WHERE c.user_id = u.id AND c.shared = TRUE) AS shared_chains";

    // ════════════════════════════════════════════════════════════
    //  Patch — the screens, Dubs and Spools (Phase 6, Step 3)
    // ════════════════════════════════════════════════════════════

    /// Every listen this user is entitled to see from other decks.
    ///
    /// The Reel's `FROM` and `WHERE`, factored out because the Artists tab, the
    /// Instance figures and a deck page all have to narrow the *same* way. Four
    /// clauses, and none may be relaxed: an accepted patch, a shared chain, a
    /// listen that **has** a chain, and no skips. Written once so a second
    /// reader cannot quietly publish more than the Reel does.
    ///
    /// `?` binds the reader's own user id.
    /// What a deck you are patched with may **see**.
    ///
    /// **The sharing unit moved from the chain to the patch** (Ashwin,
    /// 2026-08-26), and this is where that lives. It used to `JOIN
    /// signal_chains … AND c.shared = TRUE`, so a listen was published by the
    /// *equipment* it ran through — which meant a deck you had deliberately
    /// let in still saw nothing of anything played on gear you had not
    /// switched on, including everything with no chain at all (Navidrome, an
    /// unattributed submission). A signal chain is a gear configuration; using
    /// it as an access-control list was always an odd proxy for consent, and a
    /// patch is a decision about a *person*, which is what consent is.
    ///
    /// So a listen is visible when **either**:
    ///
    /// * its owner has `share_all_with_patched` on — the switch is off by
    ///   default and off for every account that predates it, because a patch
    ///   accepted under the old rule was accepted on the understanding that an
    ///   unshared chain published nothing; or
    /// * it ran through a chain its owner shares, which is the old rule intact.
    ///
    /// **`LEFT JOIN`, and that is deliberate here** — the opposite of the
    /// warning on `reel`, which said an inner join was what stopped every
    /// unattributed listen being published. That warning was right *while the
    /// chain was the gate*. It is not the gate any more, so the join is there
    /// to name the chain rather than to decide, and the deciding is in the
    /// `WHERE`. `c.shared = TRUE` over a missing row is NULL, which is false — so
    /// a chainless listen is still excluded unless the switch is on.
    ///
    /// Three narrowings are **unchanged and must stay**: the patch is
    /// `accepted`, skips never appear, and this is not what the Instance tab
    /// counts — that stays chain-gated, because a patch is consent to one
    /// person and there is no patch behind a figure the whole instance reads.
    pub(crate) const PATCH_VISIBLE_LISTENS: &'static str = "FROM scrobbles s \
         JOIN users u ON u.id = s.user_id \
         LEFT JOIN signal_chains c ON c.id = s.chain_id \
         JOIN patches p ON p.target_user_id = s.user_id \
        WHERE p.follower_user_id = ? AND p.state = 'accepted' AND s.skipped = FALSE \
          AND (u.share_all_with_patched = 1 OR c.shared = TRUE)";

    /// [`Self::PATCH_VISIBLE_LISTENS`] with every listen fanned out to its
    /// credits as `sa`, for counting artists the way the charts do.
    ///
    /// Written out rather than built from the other, because `db::guards` reads
    /// a fragment's skip filter from its literal text; that the two share one
    /// visibility rule is pinned by `patch_visibility_is_one_rule` instead.
    pub(crate) const PATCH_VISIBLE_CREDITS: &'static str = "FROM scrobbles s \
         JOIN scrobble_artists sa ON sa.scrobble_id = s.id \
         JOIN users u ON u.id = s.user_id \
         LEFT JOIN signal_chains c ON c.id = s.chain_id \
         JOIN patches p ON p.target_user_id = s.user_id \
        WHERE p.follower_user_id = ? AND p.state = 'accepted' AND s.skipped = FALSE \
          AND (u.share_all_with_patched = 1 OR c.shared = TRUE)";

    /// What a chain hands to somebody else who may see the listen.
    ///
    /// **A signal chain is private by design, shared or not** (Ashwin,
    /// 2026-11-06). Switching one to shared unlocks the *listen's own* format
    /// and transcode fields and nothing about the chain: no name, no icon, no
    /// components, no hours. Not shared, or no chain at all, and every one of
    /// these is NULL, so the row draws no format rather than a guess.
    //
    // Replaces `CHAIN_VISIBILITY`, which named a shared chain and labelled an
    // unshared one "Private signal chain". That made sense while a chain was a
    // thing you published; it is now one person's description of their own
    // room, and the only part of it worth another person's attention is what
    // the signal was when it got there. `c.shared = TRUE` over a missing chain
    // is NULL, which CASE treats as false.
    pub(crate) const SHARED_FORMAT: &'static str =
        "CASE WHEN c.shared = TRUE THEN s.format_type END AS format_type, \
         CASE WHEN c.shared = TRUE THEN s.codec END AS codec, \
         CASE WHEN c.shared = TRUE THEN s.bitrate END AS bitrate, \
         CASE WHEN c.shared = TRUE THEN s.sample_rate END AS sample_rate, \
         CASE WHEN c.shared = TRUE THEN s.bit_depth END AS bit_depth, \
         CASE WHEN c.shared = TRUE THEN s.is_lossless END AS is_lossless, \
         CASE WHEN c.shared = TRUE THEN s.dsd_rate END AS dsd_rate, \
         CASE WHEN c.shared = TRUE THEN s.dsd_multiplier END AS dsd_multiplier, \
         CASE WHEN c.shared = TRUE THEN s.dsd_to_pcm_converted END AS dsd_to_pcm_converted, \
         CASE WHEN c.shared = TRUE THEN s.delivery_codec END AS delivery_codec, \
         CASE WHEN c.shared = TRUE THEN s.delivery_bitrate END AS delivery_bitrate, \
         CASE WHEN c.shared = TRUE THEN s.delivery_sample_rate END AS delivery_sample_rate, \
         CASE WHEN c.shared = TRUE THEN s.delivery_bit_depth END AS delivery_bit_depth, \
         CASE WHEN c.shared = TRUE THEN s.is_transcoded END AS is_transcoded, \
         CASE WHEN c.shared = TRUE THEN s.transcode_reason END AS transcode_reason";

    // ── Dubs: a record passed hand to hand ──

    // ── Shared Spools ──

    // ── Handing over a past sitting ──
}

// ════════════════════════════════════════════════════════════
//  Row types
// ════════════════════════════════════════════════════════════

/// A local user's outward-facing identity, with the private key unsealed.
///
/// **Deliberately not `Serialize`.** Every other row type in this file derives
/// it, and this one must not: `private_key` is the whole of the identity, and a
/// struct that can be handed to `Json(...)` is one refactor away from being
/// handed to `Json(...)`. The handlers build their responses from
/// `patch::actor::document`, which takes only the public half.
#[derive(Debug, Clone)]
pub struct Actor {
    pub user_id: i64,
    pub username: String,
    /// Written once at creation. Never re-derived — see `actor_for_user`.
    pub uri: String,
    /// SPKI PEM, as published in the actor document.
    pub public_key: String,
    /// PKCS#8 PEM, plaintext. Sealed in the column it came from.
    pub private_key: String,
    /// Non-null once the username is load-bearing for another server.
    pub frozen_at: Option<i64>,
    pub display_name: Option<String>,
    pub bio: Option<String>,
    pub avatar_url: Option<String>,
    pub federation_enabled: bool,
}

/// The stored shape, before unsealing. Private to this file so no caller can
/// get hold of a ciphertext and treat it as a key.
#[derive(Debug, FromRow)]
struct ActorRow {
    user_id: i64,
    username: String,
    uri: String,
    public_key: String,
    private_key: String,
    frozen_at: Option<i64>,
    display_name: Option<String>,
    bio: Option<String>,
    avatar_url: Option<String>,
    federation_enabled: i64,
}

/// The other end of a patch — or a deck that could become one.
///
/// One type for three lists (out, in, and everyone patchable) so the three
/// cannot drift into describing a person differently. `uuid` and `state` are
/// null for a deck nobody has asked about yet, which is what tells "not
/// patched" apart from "asked and waiting".
#[derive(Debug, FromRow, serde::Serialize, utoipa::ToSchema)]
pub struct PatchPeer {
    /// The patch's own id, `None` when no edge exists yet.
    pub uuid: Option<String>,
    /// pending | accepted | rejected, or `None` for no edge.
    pub state: Option<String>,
    pub created_at: Option<i64>,
    pub user_id: i64,
    pub username: String,
    pub display_name: Option<String>,
    pub bio: Option<String>,
    pub avatar_url: Option<String>,
    /// How many chains this person publishes. **Zero is no longer the
    /// interesting case on its own** — read it with `shares_everything`, which
    /// is the gate. A deck sharing no chains and open to patched decks shows
    /// everything it plays; one sharing no chains and *closed* is the empty
    /// patch that needs saying on screen rather than looking broken.
    pub shared_chains: i64,
    /// Whether they let decks they have patched in see **everything** they
    /// play, not only listens through a chain they publish.
    ///
    /// Carried so the screen can say what a patch will actually show, which it
    /// could not do from `shared_chains` alone — and it leaks nothing: this
    /// only ever describes the far end of an *edge that exists*, and whoever
    /// can read it can already read the listens it is about.
    pub shares_everything: bool,
}

/// A listen's format and transcode details, as a shared chain hands them to
/// somebody else. Every field is null when the chain is not shared, when the
/// listen ran through no chain, or when the source never reported it.
//
// See `Database::SHARED_FORMAT`. Flattened into every row another person
// reads, so the gate is written once and a new surface cannot forget a field.
#[derive(Debug, Default, Clone, FromRow, serde::Serialize, utoipa::ToSchema)]
pub struct SharedFormat {
    pub format_type: Option<String>,
    pub codec: Option<String>,
    pub bitrate: Option<i64>,
    pub sample_rate: Option<i64>,
    pub bit_depth: Option<i64>,
    pub is_lossless: Option<bool>,
    pub dsd_rate: Option<i64>,
    pub dsd_multiplier: Option<i64>,
    pub dsd_to_pcm_converted: Option<bool>,
    pub delivery_codec: Option<String>,
    pub delivery_bitrate: Option<i64>,
    pub delivery_sample_rate: Option<i64>,
    pub delivery_bit_depth: Option<i64>,
    pub is_transcoded: Option<bool>,
    pub transcode_reason: Option<String>,
}

/// A listen on somebody else's deck, reaching this user through a patch.
//
// Deliberately **not** `ScrobbleRecord`. That type is the shape of the
// caller's own history and carries things nobody else is entitled to — the
// source id, the delivery state, the chain id, the session. This one carries
// what a Reel row draws and nothing more, so a field cannot leak by being
// added to a struct somebody else also serialises.
#[derive(Debug, FromRow, serde::Serialize, utoipa::ToSchema)]
pub struct ReelListen {
    pub id: i64,
    pub timestamp: i64,
    pub title: String,
    pub artist: String,
    pub album: Option<String>,
    pub artwork_url: Option<String>,
    pub caa_id: Option<i64>,
    pub caa_release_mbid: Option<String>,
    /// Format and transcode details, **only when the chain is shared**.
    #[sqlx(flatten)]
    #[serde(flatten)]
    pub format: SharedFormat,
    pub submission_client: Option<String>,
    pub user_id: i64,
    pub username: String,
    pub display_name: Option<String>,
    pub avatar_url: Option<String>,
    /// This deck's actor URI, or null when they have not switched federation
    /// on.
    //
    // The **handle is derived from this**, never from today's origin — the bug
    // v0.78.0 found on the settings page, where a handle built from the
    // current host sat beside a stored actor that disagreed with it, and the
    // larger of the two was the one that did not work. A deck with no actor
    // has no published address, and the row shows none rather than inventing
    // one that resolves nowhere.
    pub actor_uri: Option<String>,
}

/// An artist seen across the decks a user is patched into.
#[derive(Debug, FromRow, serde::Serialize, utoipa::ToSchema)]
pub struct PatchArtist {
    pub name: String,
    pub plays: i64,
    /// How many decks play them.
    pub decks: i64,
    /// Comma-joined usernames, for the little avatar stack on the card.
    pub who: Option<String>,
    pub last_played: Option<i64>,
    /// When this artist first appeared in the shared history — what "newest
    /// arrival" sorts on.
    pub first_played: Option<i64>,
    /// **The reader's own plays of this artist — the overlap.** Shown as
    /// *which artists* rather than as a similarity score: a score invites a
    /// ranking of people, which is not what this is for.
    pub mine: i64,
    /// The artist's own tags. Absent for anyone MusicBrainz has not tagged,
    /// which is a normal state.
    // From `artists.genres` — the same cache the genre map reads, so this
    // costs no lookup. Draws nothing rather than a placeholder.
    pub genre: Option<String>,
}

/// Somebody else's deck, as the person patched into it may see it.
#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
pub struct DeckView {
    pub user_id: i64,
    pub username: String,
    pub display_name: Option<String>,
    pub bio: Option<String>,
    pub avatar_url: Option<String>,
    pub created_at: i64,
    /// Listens a patch into this deck can see — everything they play when they
    /// have opened up, and otherwise only what ran through a chain they
    /// publish. Not, either way, their whole history: skips never appear.
    pub listens: i64,
    // `chains` (name, icon, components, hours of every shared chain) was
    // removed on 2026-11-06: a chain is private by design, shared or not.
    /// Overlap only — no score.
    pub both_play: Vec<String>,
    /// Their actor URI, when they have an identity at all. `None` is a normal
    /// state, because federation is opt-in, and the page says so rather than
    /// printing endpoints that would 404.
    pub actor: Option<String>,
}

/// A deck on the instance, with what the viewer has in common with it.
#[derive(Debug, FromRow, serde::Serialize, utoipa::ToSchema)]
pub struct DiscoverDeck {
    pub user_id: i64,
    pub username: String,
    pub display_name: Option<String>,
    pub bio: Option<String>,
    pub avatar_url: Option<String>,
    pub created_at: i64,
    pub shared_chains: i64,
    /// `pending` | `accepted` | `rejected`, or `None` if never asked.
    pub state: Option<String>,
    /// Artists you both play, unit-separated. **Computed against their shared
    /// chains only**, so this cannot become a way to learn what somebody plays
    /// privately by watching the list change.
    pub overlap: String,
}

#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
pub struct ChainTally {
    pub name: String,
    pub plays: i64,
}

/// One listen's contribution to a day's hours. Sent as raw timestamps rather
/// than pre-bucketed, because the day boundary belongs to the *reader's*
/// timezone and the server does not know it here.
#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
pub struct DailyHour {
    pub at: i64,
    pub hours: f64,
}

/// What the instance has been playing, over shared chains only.
#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
pub struct InstancePulse {
    pub decks: i64,
    /// How many of them publish at least one chain.
    pub publishing: i64,
    pub shared_chains: i64,
    pub listens: i64,
    pub hours: f64,
    /// Distinct artists heard across shared chains in the window — not the
    /// length of `artists`, which is cut to the top eight.
    // Counting `artists.len()` would report 8 forever.
    pub artists_heard: i64,
    pub artists: Vec<PatchArtist>,
    // `chains` (the instance's top chains by name) went on 2026-11-06, for the
    // reason `DeckView` lost its list: a shared chain shares a format, not
    // itself.
    pub daily: Vec<DailyHour>,
}

/// The admin Operations panel. Only what is actually recorded.
#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
pub struct FederationOps {
    pub identities: i64,
    pub published: i64,
    pub frozen: i64,
    pub remote_actors: i64,
    pub inbox_activities: i64,
    pub deliveries: i64,
}

/// A record somebody handed you.
#[derive(Debug, FromRow, serde::Serialize, utoipa::ToSchema)]
pub struct Dub {
    pub id: i64,
    pub kind: String,
    pub artist: String,
    pub name: Option<String>,
    pub reason: Option<String>,
    pub because: Option<String>,
    pub status: String,
    pub created_at: i64,
    pub from_username: String,
    pub from_display_name: Option<String>,
}

#[derive(Debug, FromRow, serde::Serialize, utoipa::ToSchema)]
pub struct SpoolMember {
    pub user_id: i64,
    pub username: String,
    pub display_name: Option<String>,
    /// invited | joined | left.
    pub state: String,
    /// When they were in the room from, or `None` for the whole sitting.
    ///
    /// Not `joined_at`, which is when they pressed the button — somebody added
    /// an hour in was usually there all along, and the host says which.
    pub present_from: Option<i64>,
    /// When they left, or `None` for stayed to the end.
    pub present_until: Option<i64>,
}

/// One sitting on the history list.
//
// Deliberately not [`SpoolView`]: that type answers *what is happening now*
// and carries a full roster and the caller's own membership state, where this
// answers *what happened* and has to stay cheap across a page of them. The
// same call [`SentSitting`] makes against [`HandedSitting`].
#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
pub struct SpoolSummary {
    pub uuid: String,
    pub title: Option<String>,
    pub notes: Option<String>,
    pub started_at: i64,
    pub ended_at: Option<i64>,
    pub hosting: bool,
    pub host_username: String,
    pub host_display_name: Option<String>,
    /// Who else was actually in the room — the caller is left out here.
    //
    // [`SpoolDetail`] keeps everybody and hands over a `viewer_id`, because a
    // page listing attendance has to be able to show you your own row. A
    // summary has one use, which is the sentence "with Noor and Tobias", and
    // giving it a roster plus an id to subtract would be handing every caller
    // the same small filter to get wrong.
    pub present: Vec<String>,
    /// Names with no account on this instance.
    pub guests: Vec<String>,
    /// Plays that reached this sitting's timeline, from every deck in it.
    pub plays: i64,
    /// Offers still sitting in the caller's inbox from this evening.
    pub pending: i64,
}

/// One play on a sitting's timeline, whoever's deck it came off.
///
/// **This is the first row type in the application that mixes several people's
/// listening into one sequence.** Everything else — the Reel included — keeps
/// one deck per row.
#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
pub struct SpoolPlay {
    pub title: String,
    pub artist: String,
    pub album: Option<String>,
    pub duration: Option<i64>,
    pub played_at: i64,
    pub from_username: String,
    pub from_display_name: Option<String>,
    /// `mine` | `accepted` | `declined` | `pending` | `theirs`.
    ///
    /// Four of those are facts about the caller and the fifth is the absence of
    /// one. Declined and never-answered are told apart deliberately: both mean
    /// "not in my history" and they are not the same decision.
    pub standing: String,
    /// The capture this row came from, where there is one to act on.
    pub capture_id: Option<i64>,
    pub artwork_url: Option<String>,
    pub caa_id: Option<i64>,
    pub caa_release_mbid: Option<String>,
}

/// What an evening came to.
///
/// **A sitting is the one thing in this application that has an ending**, and
/// until now ending one simply stopped it. These are the figures that make the
/// stop a summary — and every one of them is folded out of the timeline that
/// was already built, so the page costs no more to draw than it did.
#[derive(Debug, Default, serde::Serialize, utoipa::ToSchema)]
pub struct SpoolFigures {
    /// Plays on the timeline. The same count the history list shows, so the two
    /// screens cannot disagree about how long an evening was.
    pub plays: i64,
    /// Running time of the plays that reported one, and **how many did**.
    //
    // Both travel or neither does. A source that reported no length
    // contributes nothing, so this is a floor — the confession `total_hours`
    // already makes on the dashboard, in a place where an evening's length is
    // the headline rather than a detail.
    pub seconds: i64,
    pub duration_known: i64,
    pub artists: i64,
    pub albums: i64,
    /// The artist the evening kept coming back to, and how often.
    pub top_artist: Option<(String, i64)>,
    /// The record it kept coming back to, with its artist.
    pub top_album: Option<(String, String, i64)>,
    /// Whose deck played what, biggest first. A sitting is several people's
    /// listening in one sequence, and this is the only figure that says so.
    pub decks: Vec<(String, i64)>,
}

/// A sitting, in full.
#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
pub struct SpoolDetail {
    pub uuid: String,
    pub viewer_id: i64,
    pub title: Option<String>,
    pub notes: Option<String>,
    pub started_at: i64,
    pub ended_at: Option<i64>,
    pub host_user_id: i64,
    pub hosting: bool,
    pub my_state: String,
    pub members: Vec<SpoolMember>,
    pub guests: Vec<String>,
    pub plays: Vec<SpoolPlay>,
    /// Plays that happened in this sitting and are not on the timeline, because
    /// they ran through chains their owner does not share.
    //
    // **Counted and stated rather than silently dropped.** A document with
    // invisible holes misrepresents the evening and the reader could never
    // tell — the rule `handed_sitting` already carries, in the one other place
    // this application shows somebody an evening.
    pub withheld: i64,
    /// What the evening came to, folded out of `plays`.
    pub figures: SpoolFigures,
}

/// A sitting several people are in at once.
#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
pub struct SpoolView {
    pub uuid: String,
    /// Who is asking. The members list includes the caller, and a screen saying
    /// "with Noor and Tobias" has to leave the reader out of it — `hosting`
    /// cannot do that, since it only identifies one of the two cases.
    pub viewer_id: i64,
    pub title: Option<String>,
    pub started_at: i64,
    /// Null while it is running. An **ended** sitting still reaches this view
    /// when the caller was invited and never answered — an invitation you can
    /// no longer see is one you can no longer honour, and forgetting to press
    /// Join before the host closed the room is the ordinary case rather than
    /// the odd one.
    pub ended_at: Option<i64>,
    pub host_user_id: i64,
    pub hosting: bool,
    /// The *caller's* membership: `invited` until they join.
    pub my_state: String,
    pub members: Vec<SpoolMember>,
    /// Names with no account here, so the banner can say who else is in the
    /// room rather than only who else has a deck.
    pub guests: Vec<String>,
    /// How many offers this sitting has put in the caller's inbox.
    pub captured: i64,
}

/// A play from somebody else's deck, waiting to be accepted.
//
// **Not a listen.** It enters no history, no count and no chart until its
// owner says yes — which is why it lives in its own table rather than in
// `scrobbles` behind a flag.
#[derive(Debug, FromRow, serde::Serialize, utoipa::ToSchema)]
pub struct SpoolCapture {
    pub id: i64,
    pub title: String,
    pub artist: String,
    pub album: Option<String>,
    pub duration: Option<i64>,
    pub played_at: i64,
    pub state: String,
    pub from_username: String,
    pub from_display_name: Option<String>,
    pub spool_uuid: String,
    pub spool_title: Option<String>,
}

/// Somebody else's actor, as we last fetched it.
#[derive(Debug, Clone, FromRow, serde::Serialize)]
pub struct RemoteActor {
    pub id: i64,
    pub uri: String,
    /// `ash@deck.example`. Display only — `uri` is the identity, because a
    /// handle can be reused after a `Move` where a URI cannot.
    pub handle: Option<String>,
    pub name: Option<String>,
    pub inbox: String,
    pub shared_inbox: Option<String>,
    pub public_key: Option<String>,
    pub icon_url: Option<String>,
    pub fetched_at: i64,
}

/// An account, as an admin sees it in the user list.
#[derive(Debug, FromRow, serde::Serialize, utoipa::ToSchema)]
pub struct UserRecord {
    pub id: i64,
    pub username: String,
    pub display_name: Option<String>,
    /// `admin` or `user`.
    pub role: String,
    /// Unix seconds.
    pub created_at: i64,
    /// Blocked from signing in; nothing is deleted.
    pub disabled: bool,
    /// May use a scoring script of their own, where the instance leaves that
    /// to an admin (`scoring.scripts "chosen"`).
    pub scripting_allowed: bool,
}

/// A user's own account, as they see it on the profile screen.
///
/// Deliberately not `UserRecord` with two fields bolted on: that one is the
/// admin's view of *another* account and is rendered in a list, while this is
/// the owner's view of their own and carries the parts only they can set.
#[derive(Debug, FromRow, serde::Serialize)]
pub struct UserProfile {
    pub id: i64,
    pub username: String,
    pub display_name: Option<String>,
    pub role: String,
    pub created_at: i64,
    pub avatar_url: Option<String>,
    pub bio: Option<String>,
    pub disabled: bool,
}

/// One row of a chart. `sub` is the secondary line — an album's or track's
/// artist — and is null for an artist chart, where the name says it all.
#[derive(Debug, FromRow, serde::Serialize, utoipa::ToSchema)]
pub struct ChartRow {
    pub name: String,
    pub sub: Option<String>,
    /// Only set on a tracks chart — the record the track is on, so the row can
    /// open the album like every other track listing in the app.
    pub album: Option<String>,
    /// Only set on a tracks chart: everyone credited, `"; "`-joined and primary
    /// first, when there is more than one. `sub` is the primary alone.
    #[sqlx(default)]
    pub artist_credit: Option<String>,
    /// Only set on a tracks chart: who `album` is filed under, which opens it.
    #[sqlx(default)]
    pub album_artist: Option<String>,
    pub plays: i64,
    pub seconds: i64,
    /// A cover, from one of the listens counted.
    // Filled from `cover_pick` after the query, never selected directly —
    // see [`COVER_PICK`] for why the three must come from one listen.
    #[sqlx(default)]
    pub artwork_url: Option<String>,
    #[sqlx(default)]
    pub caa_id: Option<i64>,
    #[sqlx(default)]
    pub caa_release_mbid: Option<String>,
    // The packed pick, unpacked by `resolve_cover` before the row is served.
    #[serde(skip)]
    #[sqlx(default)]
    pub cover_pick: Option<String>,
}

/// A cached description. `bio IS NULL` means every provider was asked and none
/// had anything — a tombstone, not a miss to retry on the next page view.
#[derive(Debug, FromRow, serde::Serialize)]
pub struct BioRow {
    pub entity_id: i64,
    pub bio: Option<String>,
    pub attribution: Option<String>,
    pub provider: Option<String>,
    pub url: Option<String>,
    pub fetched_at: i64,
}

/// One release an album's listens claim to be, and how many say so.
#[derive(Debug, Clone, serde::Serialize, utoipa::ToSchema)]
pub struct ReleaseCandidate {
    pub mbid: String,
    pub plays: i64,
}

/// An album whose listens disagree about which release they belong to.
#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
pub struct MixedAlbum {
    pub artist: String,
    pub album: String,
    pub plays: i64,
    /// How many distinct release MBIDs the listens carry. Always > 1 here.
    pub variants: i64,
    /// The MBID the most listens agree on — the *proposed* fix, not a verdict.
    pub winner: Option<String>,
    pub winner_plays: i64,
    /// Listens of this album carrying no release MBID at all. Unifying stamps
    /// these with the chosen release too, so they're reported separately.
    pub untagged: i64,
    /// Every release the listens claim, most-claimed first, so the operator can
    /// pick a different one than the plurality.
    pub candidates: Vec<ReleaseCandidate>,
}

/// An artist string carrying a featured credit, and the primary artist it would
/// fold into.
#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
pub struct FeaturedArtist {
    pub artist: String,
    pub primary: String,
    pub plays: i64,
}

/// Listens whose `artist` is several artists written as one string.
///
/// One row per exact `(artist, artist_credit)` pair, because that pair is what
/// decides the split. `names` is the proposed credit, primary first — **empty
/// when nothing safe can be derived** ("A, B" with no stored list), which is
/// the row the operator splits by hand.
#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
pub struct JoinedCredit {
    pub artist: String,
    pub credit: Option<String>,
    pub names: Vec<String>,
    pub plays: i64,
}

impl JoinedCredit {
    /// What a hand split has to account for: the stored credit when there is
    /// one, because after an earlier split `artist` is only the primary and
    /// checking against it would let the hand split drop everyone else.
    pub fn subject(&self) -> &str {
        self.credit.as_deref().unwrap_or(&self.artist)
    }
}

/// One track carrying two different artists on the same record.
#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
pub struct SplitAttribution {
    /// Lowercased grouping keys.
    // The same normalisation the query grouped on.
    pub title: String,
    pub album: String,
    /// The record's own artist, and what everything else folds into.
    pub primary: String,
    /// This artist's plays *on this track*.
    pub primary_plays: i64,
    /// This artist's plays across the whole album.
    pub primary_album_plays: i64,
    /// How many distinct tracks of the album carry this artist. *This* is why
    /// they win, and it is shown so a weak case is visible as one: a director
    /// credited on twelve tracks is obvious, a winner with two is a guess.
    pub primary_album_tracks: i64,
    /// `(artist, plays)` for every other attribution on this track.
    pub folding: Vec<(String, i64)>,
}

/// An artist name with other spellings of itself in the same history.
#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
pub struct VariantArtist {
    /// The most-played spelling — the one the others fold into.
    pub primary: String,
    pub primary_plays: i64,
    /// `(spelling, plays)` for every other form of the same name.
    pub variants: Vec<(String, i64)>,
    /// These differ only in capitalisation or spacing.
    ///
    /// Worth separating because the consequences differ. A case-only variant
    /// costs nothing but display consistency — every read path that counts
    /// already lowercases. Anything else ("Cœur de pirate" against "Coeur de
    /// pirate") is genuinely two artists to every query, and splits the plays.
    pub case_only: bool,
}

/// A listening session: contiguous listening through one setup.
///
/// `chain_name` / `device_name` / `token_name` are joined so a list of sessions
/// renders without a request per row. `title` is a user label; when it's null
/// the UI derives one from the span.
#[derive(Debug, FromRow, serde::Serialize, utoipa::ToSchema)]
pub struct SessionRow {
    pub id: i64,
    /// Stable across merges and splits, and the id a shared session will carry.
    pub uuid: Option<String>,
    /// Your name for it; null means the screen derives one from the span.
    pub title: Option<String>,
    /// A note about the sitting itself. Distinct from a liner note, which is
    /// about a record and hangs off an entity or a single listen.
    pub notes: Option<String>,
    /// Unix seconds.
    pub started_at: i64,
    /// Unix seconds.
    pub ended_at: Option<i64>,
    pub track_count: i64,
    /// Seconds.
    pub total_duration: i64,
    pub avg_quality_score: Option<f64>,
    /// What your own scoring script made of the sitting, 0–100, when it
    /// scores sittings. Null otherwise: `avg_quality_score` stands.
    #[sqlx(default)]
    pub custom_score: Option<f64>,
    #[sqlx(default)]
    pub custom_badge: Option<String>,
    #[sqlx(default)]
    pub custom_reason: Option<String>,
    pub listening_context: Option<String>,
    pub chain_id: Option<i64>,
    pub chain_name: Option<String>,
    /// Which variant of that chain the sitting's listens carry. Read off the
    /// listens rather than stored on the session, so it cannot disagree with
    /// them — the same rule `recompute_session` follows for the aggregates.
    pub chain_variant_id: Option<i64>,
    pub chain_variant_name: Option<String>,
    pub device_id: Option<i64>,
    pub device_name: Option<String>,
    /// The API token that opened the session, for sessions from before
    /// v0.138.0. A listen never recorded its token, so a sitting grouped since
    /// then has none: read `clients` instead.
    pub token_id: Option<i64>,
    pub token_name: Option<String>,
    /// The clients its listens came from, `"; "`-joined in the order they first
    /// appear, e.g. `Plex; Pano Scrobbler`.
    pub clients: Option<String>,
}

/// How recent a Shared Spool play must be for accepting it to relay it onward.
/// Fourteen days.
///
/// **The number is Last.fm's, not one picked to feel about right.** That is
/// their own limit on how old a scrobble may be, so nothing inside this window
/// is anomalous to the sink and nothing outside it would land properly anyway.
/// Having a real anchor matters here for the reason a grid-size-dependent
/// breadth metric was rejected elsewhere: a threshold somebody invented, sitting
/// in front of an irreversible write to a public record, is a confident-looking
/// way of deciding nothing.
///
/// It is much wider than [`crate::server::ingest::IMPORT_LIVE_WINDOW_SECS`],
/// deliberately. That one bounds the lag between a play and a client flushing
/// its queue, which is hours. This one bounds the lag between a play and a
/// **person opening their inbox and pressing Accept**, which is legitimately
/// days — the whole design is that a capture waits until its owner answers it.
pub const SPOOL_FORWARD_WINDOW_SECS: i64 = 14 * 24 * 60 * 60;

/// Whether an accepted capture is fresh enough to relay.
///
/// The switch and this gate cover each other's blind spot, exactly as the token
/// and freshness gates do in `ingest::import_is_live`. The **switch** is the
/// person saying "plays I accept out of a sitting are my listens"; nothing else
/// can say it, since a capture looks identical whether it came from tonight or
/// from a sitting reconstructed out of 2019. The **window** then bounds how
/// wrong that statement can be: `retro_spool_from_session` can offer an evening
/// of any age, and `offer_spool_backlog` can hand over a sitting whose
/// invitation went unanswered for a month, so without it one Accept could
/// rewrite a year of somebody's public history in a single click.
///
/// A future timestamp is clock skew rather than a backfill and is allowed, but
/// only to an hour — the same bound and the same reason as the ingest rule.
pub fn spool_forward_is_live(played_at: i64, now: i64) -> bool {
    (now - played_at) <= SPOOL_FORWARD_WINDOW_SECS && (played_at - now) <= 3600
}

/// Split a stored free-text name list into names.
///
/// The same comma-joined shape `scrobbles.company` uses, so a sitting's guests
/// and a listen's company are the one format rather than two — which matters
/// because the first is written into the second on every fan-out.
///
/// Empty entries are dropped rather than kept as blanks: a trailing comma is
/// what somebody typing a list produces, not a person with no name.
pub fn split_names(raw: Option<&str>) -> Vec<String> {
    raw.map(|s| s.split(',').map(str::trim).filter(|n| !n.is_empty()).map(str::to_string).collect())
        .unwrap_or_default()
}

/// Join names back into the stored form, or `None` where there are none.
///
/// `None` rather than an empty string, so "nobody said" and "nobody was there"
/// stay the same absence they are everywhere else in this schema.
pub fn join_names(names: &[String]) -> Option<String> {
    let cleaned: Vec<&str> = names.iter().map(|n| n.trim()).filter(|n| !n.is_empty()).collect();
    (!cleaned.is_empty()).then(|| cleaned.join(", "))
}

/// A stable, opaque id for a session.
///
/// Not a real UUID library — a hex random is enough for something that only has
/// to be unique across instances and never parsed. It exists so a session keeps
/// one identity through merges, splits and (later) being handed to someone
/// else's Tapedeck.
fn new_uuid() -> String {
    use rand::Rng;
    let raw: [u8; 16] = rand::rng().random();
    hex::encode(raw)
}

/// Every spelling of the "no single artist" placeholder, already folded to the
/// `LOWER(TRIM(…))` form so it can be compared in Rust or bound into SQL.
///
/// A constant rather than a list inline in `is_various_artists`, because
/// `fuzzy_exists` has to ask the same question in SQL — and two copies of this
/// list would be free to disagree about which listens are duplicates.
pub const VARIOUS_ARTISTS_KEYS: &[&str] =
    &["various artists", "various artist", "various", "va", "verschiedene interpreten"];

/// The `WHERE` fragment that keeps the placeholder out of an artist-shaped
/// readout.
///
/// Appended to a column already folded to the artist key
/// (`sa.artist_key {NOT_VARIOUS}`) or to an expression folded the same way
/// (`LOWER(TRIM(s.artist)) {NOT_VARIOUS}`). Inlining the keys as literals is
/// safe because they are a compile-time constant with no quote in them, which
/// `the_sql_guard_lists_exactly_the_names_the_rust_one_knows` pins along with
/// the fact that it lists *all* of them.
///
/// **A guard on the rows, never on the totals.** Every one of these plays is
/// real listening and still counts in the play total, the hours, the heatmap
/// and its session. What it must not do is occupy a slot that means "an artist
/// you listen to". Excluding it from a *count of listens* would be the
/// paired-counts trap in reverse.
pub const NOT_VARIOUS: &str =
    "NOT IN ('various artists','various artist','various','va','verschiedene interpreten')";

/// The same test the other way round, for the one place that wants the
/// placeholder rows rather than everything else — the migration that clears
/// them. Spelled out rather than written as `NOT (… {NOT_VARIOUS})`, because a
/// double negative on a `DELETE` is the wrong place to be clever.
/// `the_sql_guard_lists_exactly_the_names_the_rust_one_knows` pins both.
pub const IS_VARIOUS: &str =
    "IN ('various artists','various artist','various','va','verschiedene interpreten')";

/// A "no single artist" placeholder, not an artist.
///
/// Shared with the Plex source, which must not record a compilation's tracks
/// under it. Here it keeps the sanitiser from folding real performers onto a
/// placeholder: "Various Artists" is on every track of a compilation, so it
/// wins the breadth test outright. `fuzzy_exists` reads it the other way round
/// — as the absence of a performer, which is why it cannot be trusted to tell
/// two listens apart.
pub fn is_various_artists(name: &str) -> bool {
    VARIOUS_ARTISTS_KEYS.contains(&name.trim().to_lowercase().as_str())
}

/// Collapse an artist name to its identity for duplicate detection.
///
/// **The one artist-identity function in the codebase.** There used to be two —
/// this and `sources::plex::artist_matches`, written for portrait lookup — and
/// they disagreed about whether "Cœur de pirate" and "Coeur de pirate" were the
/// same person. The portrait code said yes and the sanitiser said no, so a
/// history could hold both spellings as separate artists while sharing one
/// photograph. Two answers to one question is worse than either answer.
///
/// Three steps, each earning its place:
///
/// 1. **Ligature expansion.** `œ`, `æ` and `ß` have no Unicode decomposition —
///    they are letters, not accented forms — so they need naming explicitly.
///    This is the case that actually split 2,958 plays from 3 in a real
///    history.
/// 2. **NFKD, then drop combining marks.** Turns `ó` into `o`, `ü` into `u`.
///    Handles every accented Latin form without a table to maintain, and folds
///    the ligatures Unicode *does* decompose (`ﬁ`) for free.
/// 3. **Keep alphanumerics, lowercase.** So "A.R. Rahman", "A. R. Rahman" and
///    "AR Rahman" all reduce to `arrahman`.
///
/// Aggressive on purpose. It groups *candidates for review* and never rewrites
/// on its own, so a false pairing costs a line in a preview rather than
/// corrupted data — with one exception worth knowing: `artist_matches` uses it
/// to decide which artist a portrait belongs to, where a false pairing shows
/// the wrong face. Accent folding is safe there because an accent has never
/// distinguished two different artists; it is the same person, spelled by a
/// tagger who couldn't be bothered.
/// What an import did with one listen.
///
/// Three outcomes rather than a bool, because "already had it" and "already had
/// it and learned something from it" are different events and the job reports
/// them separately — `imported: 0` used to read as "nothing happened" when a
/// re-import had in fact filled in a great deal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportOutcome {
    /// A new listen.
    Inserted,
    /// Already held, and the incoming copy knew things this one did not.
    Enriched,
    /// Already held, with nothing to add.
    Duplicate,
}

/// The sparse columns an import can fill in, as they stand on the stored row.
#[derive(Debug, sqlx::FromRow)]
struct SparseColumns {
    artist: String,
    artist_credit: Option<String>,
    album: Option<String>,
    duration: Option<i64>,
    mbid_recording: Option<String>,
    mbid_release: Option<String>,
    mbid_release_group: Option<String>,
    mbid_release_track: Option<String>,
    mbid_work: Option<String>,
    mbid_album_artist: Option<String>,
    album_artist: Option<String>,
    mbid_artist: Option<String>,
    caa_id: Option<i64>,
    caa_release_mbid: Option<String>,
    track_number: Option<i64>,
    isrc: Option<String>,
    spotify_track_id: Option<String>,
    listened_ms: Option<i64>,
    music_service: Option<String>,
    music_service_name: Option<String>,
    origin_url: Option<String>,
    media_player: Option<String>,
    media_player_version: Option<String>,
    submission_client_version: Option<String>,
    additional_info: Option<String>,
}

pub fn normalise_artist(s: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    s.chars()
        .flat_map(|c| match c {
            'œ' | 'Œ' => "oe".chars().collect::<Vec<_>>(),
            'æ' | 'Æ' => "ae".chars().collect(),
            'ß' => "ss".chars().collect(),
            // Not decomposable either — a stroke through the letter.
            'ø' | 'Ø' => "o".chars().collect(),
            'đ' | 'Đ' | 'ð' | 'Ð' => "d".chars().collect(),
            'ł' | 'Ł' => "l".chars().collect(),
            'þ' | 'Þ' => "th".chars().collect(),
            c => vec![c],
        })
        .nfkd()
        .filter(|c| !unicode_normalization::char::is_combining_mark(*c))
        .filter(|c| c.is_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect()
}

/// Are these two strings the same artist?
///
/// Both sides go through `normalise_artist`, so this and the sanitiser can
/// never disagree again.
pub fn artist_matches(a: &str, b: &str) -> bool {
    let (a, b) = (normalise_artist(a), normalise_artist(b));
    !a.is_empty() && a == b
}

/// A title or album name without a trailing bracketed featuring credit:
/// "Give It Up (feat. Elizabeth Gillies & Ariana Grande)" → "Give It Up",
/// "Victorious: Music From The Hit TV Show (feat. Victoria Justice)" → the
/// release's own title. Spotify writes credits into titles this way; MusicBrainz
/// keeps them in the artist credit. Only `(…)`/`[…]` groups that start with
/// feat./ft./featuring, and only at the end, so "(Victorious Theme)" stays.
pub fn strip_featuring(s: &str) -> &str {
    let t = s.trim_end();
    let Some(close) = t.chars().last().filter(|c| *c == ')' || *c == ']') else {
        return t;
    };
    let open = if close == ')' { '(' } else { '[' };
    let Some(start) = t.rfind(open) else { return t };
    let inner = t[start + 1..].trim_start().to_lowercase();
    if ["feat. ", "feat ", "ft. ", "ft ", "featuring "].iter().any(|m| inner.starts_with(m)) {
        t[..start].trim_end()
    } else {
        t
    }
}

/// Split `Artist feat. Someone` into its primary artist.
///
/// Only the explicit credit forms are matched. `&` and `,` are deliberately
/// left alone: "Simon & Garfunkel" and "Earth, Wind & Fire" are names, and
/// folding them would invent artists that never existed. Case-insensitive, and
/// the separator has to be surrounded by whitespace so a track by a band called
/// "Feature" survives.
pub fn split_featured(artist: &str) -> Option<String> {
    const MARKERS: [&str; 6] = [" feat. ", " feat ", " ft. ", " ft ", " featuring ", " with "];
    let lower = artist.to_lowercase();
    for m in MARKERS {
        if let Some(pos) = lower.find(m) {
            let primary = artist[..pos].trim();
            if !primary.is_empty() && primary.len() != artist.trim().len() {
                return Some(primary.to_string());
            }
        }
    }
    None
}

/// What an API token resolves to. The id is carried because a session is now
/// split when the submitting token changes — a different app means a different
/// setup far more often than not.
/// A pending pairing, as the approval screen needs it.
#[derive(Debug, Clone)]
pub struct PairingDescription {
    pub client_name: String,
    pub scopes: String,
    pub approved: bool,
    /// The account whose session started it, when one did. `None` is a device
    /// with no account, which is what the flow is for.
    pub started_by: Option<i64>,
    pub started_by_name: Option<String>,
    pub created_at: i64,
}

/// What approving a pairing did.
#[derive(Debug, PartialEq, Eq)]
pub enum PairingApproval {
    Approved,
    /// Unknown, expired, or already approved — one answer for all three.
    Unavailable,
    /// Started from another account's session. Its token would be minted for
    /// the approver and handed to that account, so it is refused.
    OtherAccount,
}

/// What a polling client is told about its pairing request.
#[derive(Debug, PartialEq, Eq)]
pub enum PairingPoll {
    /// Not approved yet — keep polling.
    Pending,
    /// Approved; here is the token, once.
    Approved(String),
    /// The window closed. Start again.
    Expired,
    /// No such request. Deliberately distinct from `Expired` only to the
    /// server — the handler reports both the same way, so polling cannot be
    /// used to learn whether a device code was ever real.
    Unknown,
}

/// One listen, as a report reads it.
#[derive(Debug, FromRow)]
pub struct ReportRow {
    pub timestamp: i64,
    pub artist: String,
    /// Everyone credited on the track, when that differs from the record's
    /// artist. On a compilation the `artist` column is the placeholder
    /// "Various Artists" and this is where the real performer is — which is
    /// what lets a report name someone rather than a filing convention.
    pub artist_credit: Option<String>,
    pub title: String,
    pub album: Option<String>,
    /// Who the album is filed under; an album belongs to its record's artist,
    /// not to whoever performs one of its tracks.
    #[sqlx(default)]
    pub album_filed_under: Option<String>,
    pub duration: Option<i64>,
    /// JSON array of tag names, written by the genre backfill. Absent until
    /// that listen has been enriched.
    pub genres: Option<String>,
    pub chain_id: Option<i64>,
    /// Who this was heard with, as free text — a comma-joined list of names.
    ///
    /// **`None` means unmarked, and it must never be read as "alone".** Only a
    /// Shared Spool and a hand edit ever set it, so a report that presented a
    /// bare share would be answering "how much of this was recorded as social"
    /// while appearing to answer "how much of this was social". Anything using
    /// it states what has been marked — see `Bucket::company_plays`.
    pub company: Option<String>,
}

/// What an API token resolves to. The id is carried because a session is now
/// split when the submitting token changes — a different app means a different
/// setup far more often than not.
#[derive(Debug)]
pub struct TokenAuth {
    pub user: AuthUser,
    pub token_id: i64,
    pub default_chain_id: Option<i64>,
    /// Space- or comma-separated grants from `tokens.scopes`. Written since
    /// tokens existed and, until now, never read — so every token was
    /// effectively `submit`-only by virtue of nothing else accepting one.
    pub scopes: String,
    /// Whether this client's `listen_type: "import"` means "a live listen,
    /// batched" rather than "a chunk of history". It is a property of the
    /// *client*, not of the listen — fooyin hardcodes `import` for every
    /// scrobble it has ever sent, and nothing in the payload distinguishes that
    /// from a backfill — so the operator states it once per token, and
    /// `IMPORT_LIVE_WINDOW_SECS` bounds how far they can be wrong.
    pub imports_are_live: bool,
    /// The source this token was made on (a Navidrome plugin token), so its
    /// listens can name the server they came from.
    pub source_ref: Option<i64>,
}

impl TokenAuth {
    /// May this token read the caller's own data?
    ///
    /// Deliberately narrow: `read` is an explicit grant, not something `submit`
    /// implies. A scrobble client that only ever posts listens should not
    /// silently gain the ability to enumerate the user's gear because the
    /// scopes column happened to exist.
    pub fn can_read(&self) -> bool {
        self.has_scope("read")
    }

    /// May this token change the caller's own data?
    ///
    /// Same discipline as `can_read`, and for a sharper reason: `write` is the
    /// scope that lets a paired client edit a listen, love a track or rewrite a
    /// signal chain. `submit` deliberately does not imply it — posting listens
    /// is what every scrobble client on the internet does, and it must not
    /// quietly carry the power to delete the history it is appending to.
    ///
    /// `write` does **not** imply `read` either. They are separate grants
    /// because they are separately dangerous, and a client that needs both asks
    /// for both.
    pub fn can_write(&self) -> bool {
        self.has_scope("write")
    }

    fn has_scope(&self, want: &str) -> bool {
        self.scopes
            .split(|c: char| c == ',' || c.is_whitespace())
            .any(|s| s.trim() == want || s.trim() == "all")
    }

    /// Every grant this token actually carries, `all` expanded.
    ///
    /// Backs the introspection on `/1/validate-token`, so that a client can
    /// show its user what their token may do instead of finding out from a 403
    /// mid-use.
    ///
    /// Derived by asking `has_scope` rather than by parsing `scopes` a second
    /// time, and that is the whole point of it being here: a hand-written
    /// expansion would be a second answer to "what does this token grant",
    /// free to drift from the one the extractors enforce. Reporting `write` to
    /// a client that is then refused it is worse than reporting nothing.
    pub fn granted_scopes(&self) -> Vec<&'static str> {
        Self::SCOPES.iter().copied().filter(|s| self.has_scope(s)).collect()
    }

    /// The grants that exist. `all` is a wildcard over these, not one of them.
    const SCOPES: [&'static str; 3] = ["submit", "read", "write"];
}

/// An API token, without its secret.
#[derive(Debug, FromRow, serde::Serialize, utoipa::ToSchema)]
pub struct TokenRecord {
    pub id: i64,
    pub name: String,
    /// As stored: `submit`, `read`, `write`, `all`, space- or comma-separated.
    pub scopes: String,
    /// Unix seconds.
    pub created_at: i64,
    /// Unix seconds; null for a token never used.
    pub last_used_at: Option<i64>,
    /// Rung 3 of the chain ladder.
    pub default_chain_id: Option<i64>,
    /// Whether this client's `import` submissions are forwarded as live listens.
    // Nullable in the column (it was added by migration), but a token that has
    // never been told is not live — so it reads as a plain bool out here.
    #[sqlx(default)]
    pub imports_are_live: bool,
    /// The default chain's name.
    // Joined for display so the token list doesn't need a second round-trip.
    pub default_chain_name: Option<String>,
    /// The box this token's app runs on, when it has been tied to one.
    #[sqlx(default)]
    pub equipment_id: Option<i64>,
}

/// How big a history is and how much of it is actually populated.
///
/// Every `with_*` count is over the same population as `plays`, so they divide
/// into it directly. Nullable because a history with no listens at all has no
/// first or last one — `0` would be a date in 1970 and a model would say so.
#[derive(Debug, FromRow, serde::Serialize)]
pub struct ListeningCoverage {
    pub plays: i64,
    pub artists: i64,
    pub albums: i64,
    pub first_listen: Option<i64>,
    pub last_listen: Option<i64>,
    pub with_mbid: i64,
    pub with_isrc: i64,
    pub with_format: i64,
    pub with_duration: i64,
    pub with_chain: i64,
    pub with_quality: i64,
}

/// Something to put in the crate.
#[derive(Debug, Clone, serde::Deserialize, utoipa::ToSchema)]
#[schema(as = NewCrateEntry)]
pub struct NewRecommendation {
    /// `artist`, `album` or `track`.
    #[schema(example = "album", pattern = "^(artist|album|track)$")]
    pub kind: String,
    #[schema(pattern = "\\S")]
    pub artist: String,
    /// Album or track title. Omitted for an artist, whose name is already in
    /// `artist`.
    pub name: Option<String>,
    pub mbid: Option<String>,
    /// Why you would like it, in the suggester's words.
    pub reason: Option<String>,
    /// **Required.** What in *your own* listening prompted the suggestion. A
    /// recommendation with no grounding in the history is free association,
    /// and is refused.
    //
    // Optional in the type so the refusal is a sentence rather than a serde
    // error; `file` enforces it.
    #[schema(required, value_type = String, pattern = "\\S")]
    pub because: Option<String>,
}

#[derive(Debug, FromRow, serde::Serialize, utoipa::ToSchema)]
pub struct RecommendationRow {
    pub id: i64,
    /// `artist`, `album` or `track`.
    pub kind: String,
    pub artist: String,
    pub name: Option<String>,
    pub mbid: Option<String>,
    pub reason: Option<String>,
    pub because: Option<String>,
    /// `user`, or the name of the connection that suggested it.
    pub origin: String,
    /// `open`, `acquired` or `dismissed`.
    pub status: String,
    pub created_at: i64,
    pub acted_at: Option<i64>,
}

/// A crate entry with the bit only Tapedeck can supply: whether the
/// recommendation actually landed.
///
/// A recommendation is a *prediction*, and a scrobbler is the only thing in the
/// room that can score it. `first_played_at` is derived from the listens rather
/// than stored, so it cannot drift from them.
#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
pub struct CrateEntry {
    #[serde(flatten)]
    pub rec: RecommendationRow,
    /// When this first turned up in the listening history, if it ever did.
    /// **Derived from the listens, not stored**, so it cannot drift from what
    /// it summarises.
    pub first_played_at: Option<i64>,
    pub plays: i64,
}

/// A freshly minted MCP credential. Plaintext, returned once, stored hashed.
pub struct McpCredential {
    pub id: i64,
    pub token: String,
    /// Only ever set for an OAuth grant — see `create_mcp_connection`.
    pub refresh: Option<String>,
    pub expires_in: Option<i64>,
}

/// An authenticated MCP caller: which connection, whose data, what it may do.
///
/// The scope check lives on this type rather than in each tool for the reason
/// `TokenAuth::can_read` does — a grant that has to be remembered at 20 call
/// sites is a grant that will be forgotten at one of them.
#[derive(Debug, Clone)]
pub struct McpAuth {
    pub connection_id: i64,
    pub user: AuthUser,
    pub scopes: String,
}

impl McpAuth {
    /// Exact-token match, and **no wildcard**.
    ///
    /// `TokenAuth::has_scope` accepts `all`; this deliberately does not. An MCP
    /// consent screen names the things it is granting so the user can read
    /// them, and "everything, including whatever gets added later" is not
    /// something a person can meaningfully consent to. Splitting on both commas
    /// and whitespace mirrors the token parser, so an operator who writes the
    /// column by hand gets the same behaviour in both places.
    pub fn has_scope(&self, want: &str) -> bool {
        self.scopes.split(|c: char| c == ',' || c.is_whitespace()).any(|s| s.trim() == want)
    }
}

/// A standing grant to an AI assistant — deliberately not an API token, so
/// it can be granted, read and revoked on its own.
//
// `tokens.scopes` treats `all` as a wildcard (so an existing token would gain
// this reach from an upgrade), an OAuth credential expires and refreshes where
// a token does not, and revoking "the assistant I connected last month" should
// not mean reading past six players.
#[derive(Debug, FromRow, serde::Serialize, utoipa::ToSchema)]
#[schema(as = McpConnection)]
pub struct McpConnectionRecord {
    pub id: i64,
    pub name: String,
    /// Space-separated. **No wildcard** — a consent screen names what it is
    /// granting, and "everything, including whatever is added later" is not
    /// something a person can consent to.
    #[schema(example = "listening:read library:read")]
    pub scopes: String,
    /// Set when the grant came through OAuth.
    pub client_id: Option<String>,
    pub created_at: i64,
    pub last_used_at: Option<i64>,
    /// Null for a connection created by hand — those do not expire.
    pub expires_at: Option<i64>,
    /// How many calls it has made, ever.
    pub calls: i64,
}

#[derive(Debug, FromRow, serde::Serialize, utoipa::ToSchema)]
#[schema(as = McpAuditCall)]
pub struct McpAuditRow {
    pub id: i64,
    pub at: i64,
    /// The JSON-RPC method — `tools/call`, `resources/read`.
    pub method: String,
    /// The tool, resource URI or prompt name.
    pub tool: Option<String>,
    /// The arguments, truncated to 500 characters. A record of what was
    /// asked, not a copy of it.
    pub args: Option<String>,
    pub ok: bool,
    /// How much data left the building. Null where the answer was not a list.
    /// A tool that answered with 12 rows and one that answered with 20,000
    /// are different events however identical the call looks.
    pub rows_returned: Option<i64>,
    pub ms: Option<i64>,
    // Null once the connection has been deleted outright rather than revoked —
    // which nothing does, but the join has to allow for it.
    pub connection_name: Option<String>,
}

#[derive(Debug, FromRow)]
pub struct OAuthClient {
    pub client_id: String,
    pub client_name: String,
    /// A JSON array, kept as text — this is read once per authorization and
    /// parsed there rather than being a shape the database has to know.
    pub redirect_uris: String,
    pub registered_by_url: bool,
}

#[derive(Debug, FromRow)]
pub struct OAuthCode {
    pub client_id: String,
    pub user_id: i64,
    pub redirect_uri: String,
    pub scopes: String,
    pub code_challenge: String,
    pub resource: Option<String>,
    pub expires_at: i64,
}

/// Names, not ids — the only shape that survives the user not owning the
/// track on every server they have. Resolved against a real library at push
/// time.
#[derive(Debug, Clone, FromRow, serde::Serialize, serde::Deserialize, utoipa::ToSchema)]
pub struct SavedPlaylistTrack {
    pub title: String,
    pub artist: String,
    /// A tiebreaker at push time, never a requirement.
    pub album: Option<String>,
    /// Why this track is here, in the words of whatever chose it. Never
    /// generated by Tapedeck.
    pub note: Option<String>,
}

/// A playlist track with what the listening history already knows about it.
//
// Separate from `SavedPlaylistTrack` because that one is also the *input*
// shape — an assistant sends title, artist and album — and an input struct
// carrying derived fields invites somebody to try setting them.
#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
#[schema(as = SavedPlaylistEntry)]
pub struct PlaylistTrackView {
    #[serde(flatten)]
    pub track: SavedPlaylistTrack,
    /// Plays in this user's history. Zero for a track they have never played,
    /// which is a normal outcome rather than a problem.
    pub plays: i64,
    pub artwork_url: Option<String>,
    pub caa_id: Option<i64>,
    pub caa_release_mbid: Option<String>,
}

#[derive(Debug, FromRow, serde::Serialize, utoipa::ToSchema)]
#[schema(as = SavedPlaylist)]
pub struct SavedPlaylistRecord {
    pub id: i64,
    pub name: String,
    pub description: Option<String>,
    /// `user`, or `mcp` for one an assistant wrote — `connection_name` says
    /// which.
    pub origin: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub pushed_at: Option<i64>,
    /// The protocol it was last sent to — `Plex`, `Jellyfin`, `Subsonic`,
    /// `TIDAL`.
    pub pushed_to: Option<String>,
    pub connection_name: Option<String>,
    /// How many tracks.
    pub tracks: i64,
}

/// A variant as stored, before its overrides are parsed.
#[derive(Debug, FromRow)]
pub struct ChainVariantRow {
    pub id: i64,
    pub user_id: i64,
    pub chain_id: i64,
    pub name: String,
    pub overrides: String,
    pub created_at: i64,
    pub total_hours: f64,
    pub auto: bool,
}

/// What a fold moved, so the caller can say it rather than claim success.
///
/// Reported per table because they are different kinds of thing: listens
/// are the hours, a token or a device default is *future* attribution, and
/// a record on the shelf is the turntable it lives with.
#[derive(Debug, Default, Clone, serde::Serialize, utoipa::ToSchema)]
pub struct FoldOutcome {
    pub variant_id: i64,
    pub variant_name: String,
    pub variant_created: bool,
    pub listens: u64,
    pub sides: u64,
    pub sessions: u64,
    pub releases: u64,
    pub devices: u64,
    pub bindings: u64,
    pub tokens: u64,
}

/// Which variant a fold lands on: one that already exists, or one to derive.
///
/// A borrow rather than an owned name so the handler can hand its request
/// straight through — and two cases rather than an `Option<i64>` because
/// "create one called this" and "use that one" are different intents, not a
/// present-or-absent field.
#[derive(Debug, Clone, Copy)]
pub enum FoldTarget<'a> {
    Existing(i64),
    New(&'a str),
}

/// One pair of chains that look like the same rig, and what folding would do.
///
/// Reported, never acted on — the same preview-then-apply discipline the
/// metadata sanitiser follows, and for the same reason: a fold is not
/// reversible, and a plurality of one step is a weak signal the operator should
/// see before agreeing to it.
#[derive(Debug, Clone, serde::Serialize, utoipa::ToSchema)]
pub struct FoldSuggestion {
    pub base_chain_id: i64,
    pub base_name: String,
    pub base_hours: f64,
    pub fold_chain_id: i64,
    pub fold_name: String,
    pub fold_hours: f64,
    /// How many steps disagree. 0 is the same wiring under two names.
    pub distance: i64,
    /// What the folded chain becomes as a variant of the base.
    pub overrides: Vec<VariantOverride>,
    /// A variant of the base that is *already* wired this way, as
    /// `[id, name]` — the state someone is in when they built the variant and
    /// found the old chain still sitting in the list beside it.
    // A two-item array of an integer and a string; utoipa has no tuple
    // schema, and `Vec<Object>` was wrong for both (Schemathesis, v0.140.0).
    #[schema(value_type = Option<Vec<serde_json::Value>>, min_items = 2, max_items = 2)]
    pub matching_variant: Option<(i64, String)>,
    /// This one carries variants of its own, so it cannot be the side that
    /// folds. Surfaced here rather than left for the fold to refuse.
    pub fold_blocked_by_variants: bool,
}

/// A chain with one step swapped — two cartridges on one turntable, or the
/// same commute with different IEMs, are one chain and a choice.
#[derive(Debug, Clone, serde::Serialize, utoipa::ToSchema)]
#[schema(as = Variant)]
pub struct ChainVariant {
    pub id: i64,
    pub user_id: i64,
    /// The chain this is a variant of.
    pub chain_id: i64,
    pub name: String,
    /// Only the steps that differ from the chain.
    pub overrides: Vec<VariantOverride>,
    /// Unix seconds.
    pub created_at: i64,
    /// The listening that went through *this variant*, which is a different
    /// question from a chain's total — a chain's hours include every variant
    /// of it, since they all ran through the same chain.
    pub total_hours: f64,
    /// Kept by Tapedeck for a set of slot picks ("what's on now"); its name
    /// is internal and never shown. False for a setup someone named.
    pub auto: bool,
}

impl From<ChainVariantRow> for ChainVariant {
    fn from(r: ChainVariantRow) -> Self {
        ChainVariant {
            id: r.id,
            user_id: r.user_id,
            chain_id: r.chain_id,
            name: r.name,
            overrides: serde_json::from_str(&r.overrides).unwrap_or_default(),
            created_at: r.created_at,
            total_hours: r.total_hours,
            auto: r.auto,
        }
    }
}

#[derive(Debug, FromRow)]
pub struct ChainRow {
    pub id: i64,
    pub user_id: i64,
    pub name: String,
    pub description: Option<String>,
    pub components: String,
    pub listening_context: String,
    pub icon: Option<String>,
    pub is_active: bool,
    pub shared: bool,
    pub total_hours: f64,
    pub created_at: i64,
}

impl From<ChainRow> for SignalChain {
    fn from(r: ChainRow) -> Self {
        let components = serde_json::from_str(&r.components).unwrap_or_default();
        SignalChain {
            id: Some(r.id),
            user_id: r.user_id,
            name: r.name,
            description: r.description,
            components,
            listening_context: ListeningContext::from_str_loose(&r.listening_context),
            icon: r.icon,
            is_active: r.is_active,
            shared: r.shared,
            total_hours: r.total_hours,
            created_at: r.created_at,
        }
    }
}

/// A player that has submitted listens — rung 4 of the chain ladder.
#[derive(Debug, FromRow, serde::Serialize, utoipa::ToSchema)]
#[schema(as = Device)]
pub struct DeviceRow {
    pub id: i64,
    pub user_id: i64,
    /// `tapedeck_device.machine_id` — the key.
    pub machine_id: String,
    /// What the player calls itself. Every listen can change it.
    pub name: Option<String>,
    /// What you call it, shown instead of `name` where set.
    #[sqlx(default)]
    pub custom_name: Option<String>,
    pub platform: Option<String>,
    pub product: Option<String>,
    pub device_type: Option<String>,
    pub default_chain_id: Option<i64>,
    pub first_seen: i64,
    pub last_seen: i64,
    pub total_listens: i64,
    /// The box this device is, when it has been tied to one (the inbox asks).
    #[sqlx(default)]
    pub equipment_id: Option<i64>,
}

/// Where one piece of gear's hours came from.
//
// The gear total is a sum and a sum is not checkable — "Hexa: 1.9h" is a
// number you either believe or you do not, and with a variant in play the
// listening genuinely arrives from more than one chain. This is the same
// arithmetic `equipment_seconds` already does internally, kept instead of
// thrown away, so the total can be read as the addition it is.
#[derive(Debug, Clone, serde::Serialize, utoipa::ToSchema)]
pub struct GearHours {
    pub chain_id: i64,
    pub chain_name: String,
    /// Set when the listening went through a *variant* of that chain — which is
    /// the case the breakdown exists for, since that is when one piece of gear
    /// accrues hours through a chain that does not name it.
    pub variant_id: Option<i64>,
    pub variant_name: Option<String>,
    pub hours: f64,
}

/// One track in the language queue, before its running time is looked up:
/// `(grouping key, title, artist, album, plays)`, every spelling as SQLite
/// folded and picked it.
pub type LanguageQueueRow = (String, String, String, Option<String>, i64);

/// A track still wanting a language, and what is known about it.
///
/// `key` is the grouping key **as SQLite computed it** — carried rather than
/// recomputed so a second pass can join on it without a Rust fold disagreeing
/// with SQLite's ASCII-only `LOWER`.
#[derive(Debug, Clone)]
pub struct LanguageCandidate {
    pub key: String,
    pub title: String,
    pub artist: String,
    pub album: Option<String>,
    /// The modal running time across this track's listens, for the lyric match.
    pub duration: Option<i64>,
    pub plays: i64,
}

/// Where a track sits in one of the user's own media servers.
///
/// `source_ref` is which server, which is what makes this work when somebody
/// runs two of the same kind — the same reason the artwork proxy reads it.
#[derive(Debug, Clone)]
pub struct LibraryRef {
    pub user_id: i64,
    pub source_ref: i64,
    pub source_id: String,
    pub source_name: String,
    pub timestamp: i64,
}

/// A piece of gear.
///
/// **The type field is `equipment_type` on the way out and `type` on the way
/// in.** `POST`/`PATCH` take `type`, every read returns `equipment_type`.
#[derive(Debug, FromRow, serde::Serialize, utoipa::ToSchema)]
#[schema(as = Equipment)]
pub struct EquipmentRow {
    pub id: i64,
    pub user_id: i64,
    pub name: String,
    /// `dac`, `amp`, `transducer`, `cartridge`, `headshell`, `phono`,
    /// `turntable`, `tape-deck`, `transport`, …
    #[sqlx(rename = "type")]
    pub equipment_type: String,
    pub brand: Option<String>,
    pub model: Option<String>,
    /// Derived — summed from every chain referencing this gear, never
    /// accumulated. Free-text chain steps report zero, which is honest.
    pub total_hours: f64,
    /// When Tapedeck first saw it, unix seconds.
    pub first_used: Option<i64>,
    /// Unix seconds.
    pub last_used: Option<i64>,
    pub notes: Option<String>,
    /// When it was bought, unix seconds. Distinct from `first_used` — gear is
    /// usually owned for a while before anyone gets round to cataloguing it,
    /// and burn-in hours are counted from the purchase.
    pub purchased_at: Option<i64>,
    /// *(since v0.70.4)* What `total_hours` is made of, largest first — the
    /// same per-(chain, variant) seconds the hours are derived from, so the
    /// parts always add to the whole. Empty for gear nothing has logged time
    /// through.
    #[sqlx(skip)]
    pub sources: Vec<GearHours>,
    /// Where this piece stands, when it is not simply in use: `new`, `spare`,
    /// `lent` (ours, with someone else), `on_loan` (borrowed, a review unit),
    /// or gone for good — `sold`, `returned`, `retired`. Null is the usual
    /// state and means nothing has been said.
    pub status: Option<String>,
    /// *(since v0.140.0)* When it left, unix seconds: set for `sold`,
    /// `returned` and `retired` gear when a date was given. A piece that has
    /// left keeps every listen and hour.
    #[sqlx(default)]
    pub left_at: Option<i64>,
    /// *(since v0.140.0)* When a loan ends, unix seconds: for `on_loan` (it
    /// goes back) and `lent` (it comes home).
    #[sqlx(default)]
    pub due_back: Option<i64>,
    /// Other names this box reports as (a phone's model number), remembered
    /// from inbox answers or typed in. A reporter matching one is suggested as
    /// this box, never tied to it without asking.
    #[sqlx(skip)]
    pub aliases: Vec<String>,
    #[sqlx(rename = "aliases", default)]
    #[serde(skip)]
    #[schema(ignore)]
    pub aliases_raw: Option<String>,
    /// The devices and tokens tied to this box, by name: the apps and players
    /// that report plays from it.
    #[sqlx(skip)]
    pub reporters: Vec<String>,
}

mod auth;
mod chains;
pub mod concerts;
mod connections;
mod crate_shelf;
mod credits;
mod facets;
pub mod feeds;
pub use credits::{credit_extends, same_spelling, tracks_matched};
pub use facets::{
    ClassicalStatRow, DatedArtist, FacetListen, FacetOverride, InsightFilter, InsightRow,
    PerformerStatRow, RoleCoverage, TimelineRow,
};
pub(crate) mod aliases;
pub(crate) mod deck;
pub mod dialect;
pub(crate) mod feedback;
pub(crate) mod listen_rules;
pub use feedback::NotForMe;
pub mod gear;
#[cfg(test)]
pub(crate) mod guards;
pub(crate) mod identities;
mod import;
mod library;
mod listens;
pub(crate) mod mbid_edits;
pub(crate) mod reviews;
pub mod scripts;
pub(crate) mod unnamed;
pub use listens::{BackupError, HistoryFilter};
pub use notes::ChartSource;
mod migrate;
pub(crate) mod migrations;
mod notes;
mod patch;
pub mod preprocess;
mod session_stats;
pub use session_stats::{
    spawn_stats_worker, HygieneRow, BASELINE_DAYS_PREF, BASELINE_JOINT_PREF, HEADLINES_PREF,
};
mod sessions;
pub use sessions::spawn_settler;
mod physical;
mod pictures;
pub use pictures::{ArtistPicture, NewArtistPicture};
mod radio;
pub use radio::{
    AirLogEntry, NewAirLine, NewWebStation, RadioPreset, RadioSession, WebStationChange,
    WEB_PRESETS_UNAVAILABLE,
};
mod ratings;
mod rediscovery;
pub use rediscovery::RememberedMatch;
// The rating types are named by the sources that produce them and by the
// handler that serves them, so they surface here rather than being reached
// through the module.
pub use ratings::{IncomingRating, LibraryRatingRow, RatingApply, RatingSourceSummary};
mod relayed;
pub mod releases;
pub use relayed::{RelayedApplied, RelayedPreview};
mod plex_doubles;
pub use plex_doubles::{PlexDoublesApplied, PlexDoublesPreview};
mod inbox;
pub use inbox::{
    parse_aliases, DeviceBindingRow, InboxQuestion, InboxReporter, ListenOrigin, WhereAnswered,
    INBOX_WINDOW_SECS,
};
mod fittings;
pub use fittings::{FitOutcome, FitRefusal, InboxMerge, InboxSetup, MoodsRetired, Picks, WhatsOn};
mod friend;
pub use friend::InboxSpool;
mod route;
pub use route::RouteSaved;
mod rooms;
mod sanitise;
pub use rooms::{Room, RoomRefusal, ROOM_NAME_MAX};
pub mod ab;
mod artist_map;
pub mod radar;
mod schema;
pub use artist_map::{MapNodeRow, SimilarRow};
mod scoring;
pub use scoring::{prefs_from as scoring_prefs_from, spawn_rescorer, SCORING_PREF};
mod sources;
mod statistics;
mod stats;
pub mod stats_detail;
pub use physical::{ArtworkLookup, ArtworkQueued, DashboardStats, PressingDetails};
pub use statistics::{SoundRow, StatRow, WindowExtras};
pub use stats::{GraphRow, RangedStats};
pub(crate) mod transfer;
mod users;

// These build a temp SQLite file and drive it through the real `Database`.
// Under `--features postgres` that type is `Pool<Postgres>`, so they cannot run
// without a live server and are compiled out rather than left to fail.
//
// **That is a real gap, not a tidy-up.** The Postgres build's data layer has no
// test coverage at all today — 153 tests' worth. Pointing this module at a
// throwaway Postgres schema (a `TAPEDECK_TEST_DATABASE_URL`, a schema per test,
// dropped afterwards) is the work that closes it, and it should land before
// anyone points a Postgres build at data they care about.
#[cfg(all(test, feature = "postgres"))]
mod pg_live;

#[cfg(all(test, not(feature = "postgres")))]
mod tests;
