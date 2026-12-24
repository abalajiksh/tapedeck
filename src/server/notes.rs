//! Liner notes and loves (Phase 7).
//!
//! A note targets either an **entity** (a recording, release or artist) or one
//! **listen**. Both are addressed through the same `TargetSpec` so the UI can
//! say "note about this album" and "note about this playing" without two
//! different request shapes.
//!
//! Three rules this module keeps:
//!
//! * **Everything is scoped to the caller.** `visibility` is stored from day one
//!   because Phase 6 needs it, but nothing here serves another user's notes yet
//!   — a `public` note is public *later*, not now. Do not add a read path that
//!   forgets this before patches exist.
//! * **Markdown never reaches a client unrendered-and-unsanitised.** `body_html`
//!   is produced here, by `crate::notes`, and that is the only place it happens.
//! * **Static paths register before `/:id`.** `preview` and `for` are literal
//!   segments; matchit prefers static siblings, but the order is kept explicit
//!   the same way `sources.rs` does it.

use crate::logging::OrWarn;
use crate::server::JsonObject;
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Json},
    routing::{get, post},
    Router,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use utoipa::{IntoParams, ToSchema};

use super::auth::{ReadAuth, WriteAuth};
use super::models::ErrorResponse;
use super::models::OkResponse;
use super::AppState;
use crate::db::{Database, EntityRow, NoteRow, NoteTarget};
use crate::notes::{self, RefKind, Resolved};
use crate::openapi::{BadRequest, Bytes, Forbidden, NotFound, Unauthorized};

const VISIBILITIES: [&str; 3] = ["private", "patched", "public"];

fn err(code: StatusCode, msg: impl Into<String>) -> axum::response::Response {
    (code, Json(ErrorResponse { code: code.as_u16(), error: msg.into() })).into_response()
}

/// A target `resolve_target` could not use. An entity or listen that does not
/// exist (for you) is a 404; anything else is the request's shape, a 400.
pub(super) fn target_refused(msg: String) -> axum::response::Response {
    let code = if msg == "No such entity" || msg == "No such listen" {
        StatusCode::NOT_FOUND
    } else {
        StatusCode::BAD_REQUEST
    };
    err(code, msg)
}

fn server_error(e: sqlx::Error) -> axum::response::Response {
    err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}

// `from_scrobble` is how the UI turns a row in the history into something
// annotatable without the browser having to know entity ids. A line is not an
// entity and never becomes one, the same refusal a period makes: it is a
// position in somebody else's text, so there is nothing to conjure a row for —
// and it cannot be loved for the same reason.
/// What a note (or a love) is about. Name it one way:
///
/// * `entity_id` — a track, album or artist already known;
/// * `scrobble_id` — one listen;
/// * `from_scrobble` + `kind` — the track, album or artist *of* that listen,
///   created if new;
/// * `kind` + `name` (+ `artist` for a track or album) — spelled out, created
///   if new;
/// * `period_unit` + `period_key` — a week, a month or a year of listening;
/// * `line` + `artist` + `name` — one numbered line of a lyric, a **pin**. A
///   pin is never an entity and cannot be loved.
#[derive(Debug, Deserialize, Default, ToSchema)]
pub struct TargetSpec {
    pub entity_id: Option<i64>,
    pub scrobble_id: Option<i64>,
    /// `week`, `month` or `year`, alongside `period_key`. Both or neither.
    #[schema(pattern = "^(week|month|year)$")]
    pub period_unit: Option<String>,
    /// As Reports names it — `2026`, `2026-08`, `2026-W32`.
    pub period_key: Option<String>,
    /// A **pin**: the line's number, alongside `artist` and `name` (the
    /// track's title). Blank lines are numbered.
    // The artist and title are named outright rather than read against
    // anything, because a pin has no other subject — it *is* the target, and
    // it has to be findable from the reader, which knows the names and has no
    // note to read them against. The `[[line:12]]` in a note's prose is the
    // relative form and lives in `resolve_line`.
    pub line: Option<usize>,
    /// With `kind: track`, prefer the album this listen was filed under.
    pub from_scrobble: Option<i64>,
    /// `track`/`recording`, `album`/`release` or `artist`.
    #[schema(pattern = "^(track|recording|song|album|release|artist)$")]
    pub kind: Option<String>,
    pub name: Option<String>,
    pub artist: Option<String>,
    pub mbid: Option<String>,
}

/// Accepts the shortcode spelling (`track`/`album`) as well as the stored one
/// (`recording`/`release`), because the UI thinks in the former.
fn entity_kind(raw: &str) -> Option<&'static str> {
    // `gear` parses as a shortcode kind but is not an entity, so it is not a
    // valid note or love target — it falls out here as `None`.
    RefKind::parse(raw).and_then(|k| k.entity_kind())
}

/// The words a spec may only take from a short list, right or absent.
fn check_words(spec: &TargetSpec) -> Result<(), String> {
    if spec.kind.as_deref().is_some_and(|k| entity_kind(k).is_none()) {
        return Err("kind must be one of track, album or artist".into());
    }
    if spec.period_unit.as_deref().is_some_and(|u| !matches!(u, "week" | "month" | "year")) {
        return Err("period_unit must be week, month or year".into());
    }
    Ok(())
}

/// Turn a spec into a concrete target, creating the entity if that's what was
/// asked for. Returns a message rather than an id when the spec doesn't name
/// anything resolvable.
pub(super) async fn resolve_target(
    db: &Database,
    user_id: i64,
    spec: &TargetSpec,
) -> Result<NoteTarget, String> {
    // A `kind` that names no entity is refused whatever else is sent: with an
    // `entity_id` it used to be ignored, so `kind: ""` was accepted against
    // the published pattern (Schemathesis, v0.140.0).
    check_words(spec)?;
    if let Some(id) = spec.entity_id {
        return match db.get_entity(id).await {
            Ok(Some(_)) => Ok(NoteTarget::Entity(id)),
            Ok(None) => Err("No such entity".into()),
            Err(e) => Err(e.to_string()),
        };
    }

    if let Some(id) = spec.scrobble_id {
        return match db.get_scrobble(user_id, id).await {
            Ok(Some(_)) => Ok(NoteTarget::Listen(id)),
            Ok(None) => Err("No such listen".into()),
            Err(e) => Err(e.to_string()),
        };
    }

    // A period is not an entity and never becomes one: there is no row to
    // create, because a report is folded out of the history on every request.
    // Validated rather than trusted — the key *is* the note's identity, so a
    // malformed one files a note the page that wrote it can never find again,
    // which reads to its author as a save that silently did nothing.
    if let (Some(unit), Some(key)) = (spec.period_unit.as_deref(), spec.period_key.as_deref()) {
        return NoteTarget::period(unit, key)
            .ok_or_else(|| format!("Not a period Reports names: {unit} {key}"));
    }

    // A pin, like a period, is never an entity. The coordinate is validated
    // here rather than trusted, because it *is* the note's identity: a pin
    // filed under a malformed one is not findable again by the reader that
    // wrote it, which reads to its author as a save that silently did nothing.
    if let Some(n) = spec.line {
        let artist = spec.artist.as_deref().unwrap_or("");
        let title = spec.name.as_deref().unwrap_or("");
        return NoteTarget::line(artist, title, n).ok_or_else(|| {
            "A pin needs an artist, a track title and a line number above zero".to_string()
        });
    }

    let kind = spec
        .kind
        .as_deref()
        .and_then(entity_kind)
        .ok_or("kind must be one of track, album or artist")?;

    // Derived from a listen: the names come from the stored row, so a note on
    // "the album this was on" can't disagree with the listen it came from.
    if let Some(sid) = spec.from_scrobble {
        let listen = db
            .get_scrobble(user_id, sid)
            .await
            .map_err(|e| e.to_string())?
            .ok_or("No such listen")?;
        let (name, artist, mbid) = match kind {
            "artist" => (listen.artist.clone(), String::new(), listen.mbid_artist.clone()),
            "release" => (
                listen
                    .album
                    .clone()
                    .filter(|a| !a.trim().is_empty())
                    .ok_or("That listen has no album to write about")?,
                listen.artist.clone(),
                listen.mbid_release.clone(),
            ),
            _ => (listen.title.clone(), listen.artist.clone(), listen.mbid_recording.clone()),
        };
        let id = db
            .upsert_entity(kind, &name, &artist, mbid.as_deref())
            .await
            .map_err(|e| e.to_string())?;
        return Ok(NoteTarget::Entity(id));
    }

    let name =
        spec.name.as_deref().map(str::trim).filter(|n| !n.is_empty()).ok_or("name is required")?;
    // An artist entity's name *is* the artist; carrying it twice would make
    // "Aphex Twin" and "Aphex Twin by Aphex Twin" two different rows.
    let artist = if kind == "artist" { "" } else { spec.artist.as_deref().unwrap_or("").trim() };
    let id = db
        .upsert_entity(kind, name, artist, spec.mbid.as_deref())
        .await
        .map_err(|e| e.to_string())?;
    Ok(NoteTarget::Entity(id))
}

/// Artist and album in scope for a note's shortcodes, so `[[track:3]]` and a
/// bare `[[album:…]]` mean what the writer expects.
/// Resolve `[[line:12]]` or `[[line:A:3:12]]` to the words and a reader link.
///
/// **Read against the thing the note is about**, which is the rule
/// `[[track:3]]` already follows: inside a note on a track, `[[line:12]]` is
/// line 12 of that track; inside a note on a record, the coordinate needs the
/// side and the track as well, which is the design's `A:3:12`. The design only
/// specifies the long form because it is a shelf design — the short one is what
/// makes a line reference usable for the majority of listening, which never
/// came off a record.
///
/// Returns `None` when there is no lyric held, and that is deliberate: an
/// unresolved reference renders as readable prose with a dotted underline,
/// never an error, exactly as an unresolved `[[track:…]]` does. The design says
/// the same thing — "degrades to plain `line A3·12` when no lyrics are held".
///
/// The **words are never stored**, only the index, so correcting a fetched
/// lyric later corrects every quote with it. That is the first of the design's
/// four rules, and this function is where it is true.
async fn resolve_line(
    db: &Database,
    lyrics: Option<&crate::lyrics::LyricsClient>,
    user_id: i64,
    target: &str,
    ctx: &NoteCtx,
    block: bool,
) -> Option<Resolved> {
    let LineRef { artist, title, n, chip } = line_ref(db, user_id, target, ctx).await?;
    line_resolution(lyrics, user_id, &artist, &title, n, chip, block).await
}

/// Which track and which line a `[[line:…]]` in some prose actually names.
///
/// Split out from the rendering because two things need it and only one of them
/// wants the words: the renderer, and the count of how many notes quote a given
/// line. Resolving the same reference twice in two shapes is how the two would
/// come to disagree about what it points at.
pub struct LineRef {
    pub artist: String,
    pub title: String,
    pub n: usize,
    /// What the inline chip says — `12`, or `A3·12` on a record.
    pub chip: String,
}

async fn line_ref(db: &Database, user_id: i64, target: &str, ctx: &NoteCtx) -> Option<LineRef> {
    let parts: Vec<&str> = target.split(':').map(str::trim).collect();
    match parts.as_slice() {
        // `[[line:12]]` — the track this note is about.
        [n] => {
            let n = n.parse::<usize>().ok().filter(|n| *n > 0)?;
            Some(LineRef {
                artist: ctx.artist.clone()?,
                title: ctx.track.clone()?,
                n,
                chip: n.to_string(),
            })
        }
        // `[[line:A:3:12]]` — side A, track 3 of the record this note is about.
        [side, track, n] => {
            let pos: i64 = track.parse().ok()?;
            let n = n.parse::<usize>().ok().filter(|n| *n > 0)?;
            let artist = ctx.artist.as_deref()?;
            let album = ctx.album.as_deref()?;
            let title = db
                .shelf_track_title(user_id, artist, album, side, pos)
                .await
                .or_warn("line_ref: shelf_track_title")??;
            Some(LineRef {
                artist: artist.to_string(),
                title,
                n,
                // The design's chip, which names the coordinate rather than the
                // line alone: on a record "A3·12" is what tells two tracks'
                // line twelves apart at a glance.
                chip: format!("{}{}\u{b7}{}", side.to_uppercase(), pos, n),
            })
        }
        _ => None,
    }
}

/// How many of this user's notes quote each line of one track.
///
/// The design's "quoted in N notes". Counted from the note bodies on read
/// rather than from a stored number, so it cannot drift from what is actually
/// written — the rule chain hours, gear hours and a crate entry's landing all
/// follow.
///
/// One note quoting one line twice is one note, which is what the inner set is
/// for: the badge answers "how many notes talk about this line", and a writer
/// who quotes a couplet either side of a sentence has not doubled it.
///
/// Bounded by `notes_quoting_lines`, which narrows in SQL to bodies that
/// contain a line shortcode at all — most notes contain none, and that is what
/// keeps them out of the per-note context lookup this loop makes.
pub async fn quoted_lines(
    db: &Database,
    user_id: i64,
    artist: &str,
    title: &str,
) -> HashMap<usize, usize> {
    let want = (Database::artist_key(artist), title.trim().to_lowercase());
    let mut out: HashMap<usize, usize> = HashMap::new();
    let Ok(rows) = db.notes_quoting_lines(user_id).await else {
        return out;
    };
    for note in &rows {
        let ctx = note_context(db, user_id, note).await;
        let mut seen: std::collections::HashSet<usize> = std::collections::HashSet::new();
        for code in notes::scan(&note.body_md) {
            if !code.kind.is_line() {
                continue;
            }
            if let Some(r) = line_ref(db, user_id, &code.target, &ctx).await {
                if (Database::artist_key(&r.artist), r.title.trim().to_lowercase()) == want {
                    seen.insert(r.n);
                }
            }
        }
        for n in seen {
            *out.entry(n).or_default() += 1;
        }
    }
    out
}

/// The shared half: look the lyric up and turn one line into a rendering.
async fn line_resolution(
    lyrics: Option<&crate::lyrics::LyricsClient>,
    user_id: i64,
    artist: &str,
    title: &str,
    n: usize,
    chip: String,
    block: bool,
) -> Option<Resolved> {
    let lyrics = lyrics?;
    // The words the note's writer reads, which are what its line numbers
    // count: their own library's first (#137).
    let view = lyrics.words_for(user_id, artist, title).await?;
    let shared = view.whose == crate::lyrics::Whose::Shared;
    let words = view.found;
    let crate::lyrics::Found::Lyrics { plain, synced, .. } = words.clone() else {
        // An instrumental has no lines, and saying so by not resolving is
        // better than linking to an empty reader.
        return None;
    };
    let lines = crate::lyrics::parse_lines(plain.as_deref(), synced.as_deref());
    let line = lines.iter().find(|l| l.index == n)?;
    if line.text.trim().is_empty() {
        // A stanza break is a numbered line — that is the point — but quoting
        // one is quoting nothing, so it stays unresolved rather than rendering
        // an empty quotation.
        return None;
    }
    let href = format!(
        "/lyrics?artist={}&title={}&line={}",
        urlencoding::encode(artist),
        urlencoding::encode(title),
        n
    );
    // The block form carries the coordinate and, where the lyric is timed, the
    // moment — which is the caption the design puts under a pull-quote. The
    // inline form carries the same coordinate as a chip instead, because it
    // sits inside a sentence and a caption would break it.
    let render = if block {
        let meta = match line.at {
            Some(at) => format!("line {n} \u{b7} {}:{:02}", at as u64 / 60, at as u64 % 60),
            None => format!("line {n}"),
        };
        // The same line in Latin letters, in the default style: a note is
        // rendered once for whoever reads it, not per reader's preference.
        let roman = lyrics
            .romanized_words(artist, title, &words, shared, crate::romanize::Options::default())
            .await
            .and_then(|r| r.lines.into_iter().nth(n - 1).flatten())
            .map(|r| r.text);
        crate::notes::Render::LineBlock { meta, roman }
    } else {
        crate::notes::Render::LineInline { chip }
    };
    Some(Resolved { label: line.text.clone(), href, render })
}

/// What a note is *about*, which is what its shortcodes are read against.
///
/// `track` is here for `[[line:12]]`: a line reference is read against the
/// thing being annotated, the same way `[[track:3]]` means "the third track of
/// this record". Without it a line reference on a track note has no track to
/// count lines in.
#[derive(Default, Clone)]
pub struct NoteCtx {
    pub artist: Option<String>,
    pub album: Option<String>,
    pub track: Option<String>,
}

pub(super) async fn note_context(db: &Database, user_id: i64, note: &NoteRow) -> NoteCtx {
    // A pin is about a line of a track, so that track is what its own prose is
    // read against — which is what makes "and line 11 sets it up" work inside a
    // footnote without naming the track a second time.
    if let Some(label) = note.line_label.as_deref() {
        if let Some((artist, title)) = NoteTarget::line_names(label) {
            return NoteCtx {
                artist: Some(artist.to_string()),
                album: None,
                track: Some(title.to_string()),
            };
        }
    }
    if let Some(sid) = note.scrobble_id {
        if let Ok(Some(s)) = db.get_scrobble(user_id, sid).await {
            return NoteCtx { artist: Some(s.artist), album: s.album, track: Some(s.title) };
        }
        return NoteCtx::default();
    }
    let Some(eid) = note.entity_id else {
        return NoteCtx::default();
    };
    let Ok(Some(e)) = db.get_entity(eid).await else {
        return NoteCtx::default();
    };
    match e.kind.as_str() {
        "artist" => NoteCtx { artist: Some(e.name), ..Default::default() },
        "release" => {
            NoteCtx { artist: Some(e.artist_name), album: Some(e.name), ..Default::default() }
        }
        // For a track, the album comes from where this user actually heard it.
        _ => {
            let album = db
                .album_for_track(user_id, &e.name, &e.artist_name)
                .await
                .or_warn("note_context: album_for_track")
                .flatten();
            NoteCtx { artist: Some(e.artist_name), album, track: Some(e.name) }
        }
    }
}

/// A pin's coordinate as the shape every screen reads it in.
///
/// The stored pair is a folded key and a display label; a client wants the
/// artist, the title and the number. Built in one place so the reader, the
/// notes list and `notes/for` cannot disagree about the shape — and so the
/// separator stays an implementation detail of the storage.
fn line_json(key: &str, label: &str, text: Option<&str>) -> LinePos {
    let (artist, title) = NoteTarget::line_names(label).unwrap_or(("", label));
    LinePos {
        artist: artist.to_string(),
        title: title.to_string(),
        line: NoteTarget::line_number(key).unwrap_or(0),
        // The words, when the lyric is still held. Resolved on read and never
        // stored — the first of the design's four rules, and the reason a pin
        // survives the lyric being corrected under it.
        text: text.map(str::to_string),
    }
}

/// One numbered line of a lyric.
#[derive(Serialize, ToSchema)]
pub struct LinePos {
    pub artist: String,
    pub title: String,
    /// 1-based, blank lines included.
    pub line: usize,
    /// The words, when this instance still holds the lyric. A pin outlives the
    /// lyric it points at, so null is not an error.
    pub text: Option<String>,
}

/// A pin, as it reads under the note it rolls up into.
#[derive(Serialize, ToSchema)]
pub struct PinFootnote {
    pub note_id: i64,
    pub line: LinePos,
    pub body_md: String,
    /// The first 200 characters, as text.
    pub excerpt: String,
    pub updated_at: i64,
}

/// A listen a note hangs off.
#[derive(Serialize, ToSchema)]
pub struct NoteListen {
    pub id: i64,
    pub title: String,
    pub artist: String,
    pub album: Option<String>,
    pub timestamp: i64,
}

/// A period a note hangs off.
#[derive(Serialize, ToSchema)]
pub struct NotePeriod {
    /// `week`, `month` or `year`.
    pub unit: String,
    /// `2026-W32`, `2026-08`, `2026`.
    pub key: String,
}

/// A liner note, with everything a screen needs: what it hangs off, the
/// rendered body, whether the subject is loved, and how many earlier versions
/// exist. Exactly one of `entity`, `listen`, `period` and `line` is set.
#[derive(Serialize, ToSchema)]
#[schema(as = Note)]
pub struct NoteView {
    pub id: i64,
    /// Markdown, with `[[kind:name]]` shortcodes.
    pub body_md: String,
    /// The first 140 characters, as text.
    pub excerpt: String,
    /// `private` or another of the allowed visibilities.
    pub visibility: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub entity: Option<EntityRow>,
    pub listen: Option<NoteListen>,
    pub period: Option<NotePeriod>,
    /// Set on a pin: the line it hangs off.
    pub line: Option<LinePos>,
    /// How many distinct lyric lines the body quotes.
    pub lines_quoted: usize,
    /// The pins that roll up under this note as footnotes, in the order the
    /// record plays. Empty in a listing.
    pub pins: Vec<PinFootnote>,
    pub loved: bool,
    /// Earlier versions kept.
    pub revisions: usize,
    /// The rendered, sanitised body with every shortcode resolved. Absent in a
    /// listing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body_html: Option<String>,
}

/// The words of one line, if this instance still holds them.
async fn line_text(
    lyrics: Option<&crate::lyrics::LyricsClient>,
    artist: &str,
    title: &str,
    n: usize,
) -> Option<String> {
    let crate::lyrics::Found::Lyrics { plain, synced, .. } = lyrics?.cached(artist, title).await?
    else {
        return None;
    };
    crate::lyrics::parse_lines(plain.as_deref(), synced.as_deref())
        .into_iter()
        .find(|l| l.index == n)
        .map(|l| l.text)
        .filter(|t| !t.trim().is_empty())
}

/// A pin as it reads under the note it belongs to.
///
/// The design's third rendering: *"Pins roll up into the record's own note as
/// footnotes."* Nothing of the provider's text is written into the prose — the
/// words are resolved on read and sit beside the footnote — which is what makes
/// a pin the one form of lyric reference that could ever federate: a reader
/// elsewhere sees your words and a stub.
async fn pin_footnotes(
    db: &Database,
    lyrics: Option<&crate::lyrics::LyricsClient>,
    user_id: i64,
    scope: &[(String, String)],
) -> Vec<PinFootnote> {
    if scope.is_empty() {
        return Vec::new();
    }
    // Folded once, so the comparison below is set membership rather than a
    // query per track. `line_notes` is a person's own pins — tens of rows.
    let want: std::collections::HashSet<(String, String)> =
        scope.iter().map(|(a, t)| (Database::artist_key(a), t.trim().to_lowercase())).collect();
    let Ok(rows) = db.line_notes(user_id, 500).await else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for note in &rows {
        let (Some(key), Some(label)) = (note.line_key.as_deref(), note.line_label.as_deref())
        else {
            continue;
        };
        let (Some((artist, title)), Some(n)) =
            (NoteTarget::line_names(label), NoteTarget::line_number(key))
        else {
            continue;
        };
        if !want.contains(&(Database::artist_key(artist), title.trim().to_lowercase())) {
            continue;
        }
        let text = line_text(lyrics, artist, title, n).await;
        out.push(PinFootnote {
            note_id: note.id,
            line: line_json(key, label, text.as_deref()),
            body_md: note.body_md.clone(),
            excerpt: notes::excerpt(&note.body_md, 200),
            updated_at: note.updated_at,
        });
    }
    // Footnotes read in the order the record plays, not the order they were
    // written: they are numbered markers under a piece of prose, and 3 before 1
    // would look like a mistake.
    out.sort_by_key(|v| {
        let t = v.line.title.to_lowercase();
        let n = v.line.line;
        let pos =
            scope.iter().position(|(_, st)| st.trim().to_lowercase() == t).unwrap_or(usize::MAX);
        (pos, n)
    });
    out
}

/// What a note is *about*, as one line.
///
/// The same string names the note in a listing, titles its exported file and is
/// what a wikilink in another exported note points at — so it is computed once,
/// here, rather than three times in three shapes.
pub(super) fn entity_title(e: &EntityRow) -> String {
    if e.artist_name.trim().is_empty() {
        e.name.clone()
    } else {
        format!("{} — {}", e.name, e.artist_name)
    }
}

/// Markdown → HTML with every shortcode resolved against this user's entities
/// and listening history.
pub(super) async fn render(
    db: &Database,
    lyrics: Option<&crate::lyrics::LyricsClient>,
    user_id: i64,
    body_md: &str,
    ctx: &NoteCtx,
) -> String {
    let mut resolved: HashMap<(RefKind, String), Resolved> = HashMap::new();
    for code in notes::scan(body_md) {
        let key = code.key();
        if resolved.contains_key(&key) {
            continue;
        }
        // Gear is the caller's own equipment, a line is a position in somebody
        // else's text, and the other three are entities. This is the only place
        // the three are told apart, which is why `notes.rs` takes an href
        // rather than building one.
        if code.kind.is_line() {
            let block = code.kind == RefKind::LineBlock;
            if let Some(r) = resolve_line(db, lyrics, user_id, &code.target, ctx, block).await {
                resolved.insert(key, r);
            }
            continue;
        }
        let Some(entity_kind) = code.kind.entity_kind() else {
            if let Ok(Some((id, label))) = db.find_equipment_by_name(user_id, &code.target).await {
                resolved.insert(key, Resolved::link(label, format!("/chains?gear={}", id)));
            }
            continue;
        };
        let hit = db
            .resolve_reference(
                user_id,
                entity_kind,
                &code.target,
                code.position(),
                ctx.artist.as_deref(),
                ctx.album.as_deref(),
            )
            .await;
        if let Ok(Some((entity_id, label))) = hit {
            resolved.insert(key, Resolved::link(label, format!("/notes?entity={}", entity_id)));
        }
    }
    notes::render(body_md, &resolved)
}

/// One note, with everything a screen needs: the target it hangs off, the
/// rendered body, whether the target is loved, and how many earlier versions
/// exist.
async fn note_json(
    db: &Database,
    lyrics: Option<&crate::lyrics::LyricsClient>,
    user_id: i64,
    note: &NoteRow,
    with_html: bool,
) -> NoteView {
    let ctx = note_context(db, user_id, note).await;
    let entity: Option<EntityRow> = match note.entity_id {
        Some(id) => db.get_entity(id).await.or_warn("note_json: get_entity").flatten(),
        None => None,
    };
    let listen = match note.scrobble_id {
        Some(id) => {
            db.get_scrobble(user_id, id).await.or_warn("note_json: get_scrobble").flatten().map(
                |s| NoteListen {
                    id: s.id,
                    title: s.title,
                    artist: s.artist,
                    album: s.album,
                    timestamp: s.timestamp,
                },
            )
        }
        None => None,
    };
    let loved = match note.entity_id {
        Some(id) => db.is_loved(user_id, id).await.or_warn("note_json: is_loved").unwrap_or(false),
        None => false,
    };
    let revisions = db.note_revisions(user_id, note.id).await.map(|r| r.len()).unwrap_or(0);

    // Split back into the pair the caller asked with, rather than handed back
    // as the stored `month:2026-08` — the Notes list has to name the period, and
    // formatting "2026-08" as "August 2026" needs to know which of the three it
    // is without parsing the key's shape a second time.
    let period = note.period_key.as_deref().map(|key| {
        let (unit, k) = key.split_once(':').unwrap_or(("", key));
        NotePeriod { unit: unit.to_string(), key: k.to_string() }
    });

    // A pin: the note *is* the footnote, so the line it hangs off is part of
    // what a listing has to show — a pin with no line named is unreadable in a
    // way an entity note never is.
    let line = match (note.line_key.as_deref(), note.line_label.as_deref()) {
        (Some(key), Some(label)) => {
            let text = match (NoteTarget::line_names(label), NoteTarget::line_number(key)) {
                (Some((artist, title)), Some(n)) => line_text(lyrics, artist, title, n).await,
                _ => None,
            };
            Some(line_json(key, label, text.as_deref()))
        }
        _ => None,
    };

    // How many lines this note quotes, which is the design's badge on a note in
    // the list and in the editor. Counted from the *scan*, not from a stored
    // number, so it cannot drift from the body — and de-duplicated, because
    // quoting one line twice is one line quoted.
    let quoted: std::collections::HashSet<String> = notes::scan(&note.body_md)
        .into_iter()
        .filter(|c| matches!(c.kind, RefKind::Line | RefKind::LineBlock))
        .map(|c| c.target.to_lowercase())
        .collect();

    // The pins that roll up under this note. A record's note gathers the pins on
    // every track of it that has been played; a track's note gathers its own.
    // An **artist** note gathers none: every line of every record they made is
    // not a footnote, it is a different screen.
    let pins = if with_html {
        let scope: Vec<(String, String)> = match entity.as_ref() {
            Some(e) if e.kind == "release" => db
                .album_track_list(user_id, &e.artist_name, &e.name)
                .await
                .or_warn("note_json: album_track_list")
                .unwrap_or_default()
                .into_iter()
                .map(|(title, ..)| (e.artist_name.clone(), title))
                .collect(),
            Some(e) if e.kind == "recording" => vec![(e.artist_name.clone(), e.name.clone())],
            _ => match (&ctx.artist, &ctx.track) {
                // A listen note is about one playing of one track, so its own
                // track is the scope.
                (Some(a), Some(t)) if note.scrobble_id.is_some() => {
                    vec![(a.clone(), t.clone())]
                }
                _ => Vec::new(),
            },
        };
        pin_footnotes(db, lyrics, user_id, &scope).await
    } else {
        Vec::new()
    };

    let body_html =
        if with_html { Some(render(db, lyrics, user_id, &note.body_md, &ctx).await) } else { None };
    NoteView {
        id: note.id,
        body_md: note.body_md.clone(),
        excerpt: notes::excerpt(&note.body_md, 140),
        visibility: note.visibility.clone(),
        created_at: note.created_at,
        updated_at: note.updated_at,
        entity,
        listen,
        period,
        line,
        lines_quoted: quoted.len(),
        pins,
        loved,
        revisions,
        body_html,
    }
}

// ── Handlers ──

/// A note's target, flattened alongside its body.
#[derive(Deserialize, ToSchema)]
pub struct SaveNoteRequest {
    #[serde(flatten)]
    pub target: TargetSpec,
    /// Markdown. `[[track:…]]`, `[[album:…]]`, `[[artist:…]]`, `[[gear:…]]` and
    /// `[[line:12]]` shortcodes resolve against your own history. Not blank.
    #[schema(pattern = "\\S")]
    pub body_md: String,
    /// `private` (the default), `patched` or `public`.
    #[schema(pattern = "^(private|patched|public)$")]
    pub visibility: Option<String>,
}

// POST /api/v1/notes — write the note for a target, creating it or editing the
// one already there. The previous body is archived by the database layer.
/// Create or update a note.
///
/// Scope: `write` *(since v0.39)*.
///
/// A note hangs off **exactly one** target: `entity_id`, `scrobble_id`, or
/// the `period_unit` + `period_key` pair. Editing archives the previous
/// body into revisions — but only when the body actually changed, so
/// flipping visibility is not a rewrite.
///
/// A **period** target names a week, a month or a year exactly as the
/// Reports page does. The key is validated against the shapes
/// `reports::period_of` produces and anything else is a 400 — the key is
/// the note's identity, so one that page cannot reproduce files a note its
/// author can never find again.
///
/// The body is Markdown. `[[track:…]]`, `[[album:…]]`, `[[artist:…]]`,
/// `[[track:3]]` and `[[gear:…]]` shortcodes resolve server-side; an
/// unresolved one is never an error.
#[utoipa::path(
    post,
    path = "/api/v1/notes",
    tag = "Notes",
    security(("sessionCookie" = []), ("apiToken" = ["write"])),
    request_body = SaveNoteRequest,
    responses(
        (status = 200, description = "Saved.", body = NoteView),
        (status = 400, description = "No target named, or a period key Reports would not produce.", body = ErrorResponse),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
        (status = 404, description = "No such entity or listen.", body = ErrorResponse),
    )
)]
pub async fn save_note(
    State(state): State<Arc<AppState>>,
    WriteAuth { user }: WriteAuth,
    JsonObject(body): JsonObject<SaveNoteRequest>,
) -> impl IntoResponse {
    let visibility = body.visibility.unwrap_or_else(|| "private".into());
    if !VISIBILITIES.contains(&visibility.as_str()) {
        return err(
            StatusCode::BAD_REQUEST,
            format!("visibility must be one of {}", VISIBILITIES.join(", ")),
        );
    }
    if body.body_md.trim().is_empty() {
        return err(StatusCode::BAD_REQUEST, "A note needs something in it");
    }

    let target = match resolve_target(&state.db, user.user_id, &body.target).await {
        Ok(t) => t,
        Err(msg) => return target_refused(msg),
    };
    match state.db.upsert_note(user.user_id, &target, &body.body_md, &visibility).await {
        Ok(id) => match state.db.get_note(user.user_id, id).await {
            Ok(Some(note)) => (
                StatusCode::OK,
                Json(
                    note_json(&state.db, state.lyrics.as_deref(), user.user_id, &note, true).await,
                ),
            )
                .into_response(),
            Ok(None) => err(StatusCode::INTERNAL_SERVER_ERROR, "Note vanished after saving"),
            Err(e) => server_error(e),
        },
        Err(e) => server_error(e),
    }
}

#[derive(Deserialize, Default, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListQuery {
    /// Free text, matched against the body *and* the subject.
    pub q: Option<String>,
    /// `recording` / `release` / `artist` / `listen`. Anything else is no
    /// filter — a stale bookmark should show everything, not nothing.
    pub kind: Option<String>,
    /// `updated` (default), `created` or `title`.
    pub sort: Option<String>,
}

// GET /api/v1/notes — everything this user has written, newest edit first.
//
// Takes a query and a kind because a notes collection is a thing that grows: at
// twenty notes a flat list is fine and at two hundred it is a wall. Both are
// applied in SQL rather than here — see `Database::search_notes` for why.
//
// `total` is the unfiltered count, so the UI can say "12 of 240" and a search
// returning nothing reads as a search rather than as an empty account.
/// Your liner notes.
///
/// Scope: `read` *(since v0.39)*. Self-only, whatever `visibility` says.
///
/// `q` matches the note's **body and its subject both** — someone looking
/// for what they wrote about Burial means either, and asking which is a
/// worse answer than searching both. Case-insensitivity is SQLite's `LIKE`,
/// which folds ASCII only: `BURIAL` finds `Burial`, `CŒUR` does not find
/// `Cœur`.
///
/// `total` is the count **before** filtering, so a search that finds nothing
/// reads as a search rather than as an empty account.
#[utoipa::path(
    get,
    path = "/api/v1/notes",
    tag = "Notes",
    security(("sessionCookie" = []), ("apiToken" = ["read"])),
    params(ListQuery),
    responses(
        (status = 200, description = "OK.", body = NoteList),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
    )
)]
pub async fn list_notes(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
    Query(q): Query<ListQuery>,
) -> impl IntoResponse {
    let query = q.q.unwrap_or_default();
    let kind = q.kind.unwrap_or_default();
    let sort = q.sort.unwrap_or_default();

    match state.db.search_notes(user.user_id, &query, &kind, &sort).await {
        Ok(rows) => {
            let mut out = Vec::with_capacity(rows.len());
            for note in &rows {
                out.push(
                    note_json(&state.db, state.lyrics.as_deref(), user.user_id, note, false).await,
                );
            }
            // Only worth a second query when something was actually filtered.
            let total = if query.trim().is_empty() && kind.is_empty() {
                out.len()
            } else {
                state.db.list_notes(user.user_id).await.map(|r| r.len()).unwrap_or(out.len())
            };
            (StatusCode::OK, Json(NoteList { notes: out, total })).into_response()
        }
        Err(e) => server_error(e),
    }
}

/// Your notes, and how many there are in all.
#[derive(Serialize, ToSchema)]
pub struct NoteList {
    /// Without `body_html` or `pins`.
    pub notes: Vec<NoteView>,
    /// Every note you have, filtered or not — "12 of 240".
    pub total: usize,
}

/// One note.
///
/// Scope: `read` *(since v0.39)*.
#[utoipa::path(
    get,
    path = "/api/v1/notes/{id}",
    tag = "Notes",
    security(("sessionCookie" = []), ("apiToken" = ["read"])),
    params(("id" = i64, Path, description = "The note.")),
    responses(
        (status = 200, description = "OK.", body = NoteView),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
        (status = 404, response = NotFound),
    )
)]
async fn get_note(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
    Path(id): Path<i64>,
) -> impl IntoResponse {
    match state.db.get_note(user.user_id, id).await {
        Ok(Some(note)) => (
            StatusCode::OK,
            Json(note_json(&state.db, state.lyrics.as_deref(), user.user_id, &note, true).await),
        )
            .into_response(),
        Ok(None) => err(StatusCode::NOT_FOUND, "No such note"),
        Err(e) => server_error(e),
    }
}

// DELETE /api/v1/notes/:id — drops the revisions with it.
/// Delete a note.
///
/// Scope: `write` *(since v0.39)*. Revisions go with it.
#[utoipa::path(
    delete,
    path = "/api/v1/notes/{id}",
    tag = "Notes",
    security(("sessionCookie" = []), ("apiToken" = ["write"])),
    params(("id" = i64, Path, description = "The note.")),
    responses(
        (status = 200, description = "Deleted, with its revisions. `status` is `deleted`.", body = OkResponse),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
        (status = 404, response = NotFound),
    )
)]
async fn delete_note(
    State(state): State<Arc<AppState>>,
    WriteAuth { user }: WriteAuth,
    Path(id): Path<i64>,
) -> impl IntoResponse {
    match state.db.delete_note(user.user_id, id).await {
        Ok(true) => (StatusCode::OK, OkResponse::new("deleted")).into_response(),
        Ok(false) => err(StatusCode::NOT_FOUND, "No such note"),
        Err(e) => server_error(e),
    }
}

// GET /api/v1/notes/:id/revisions — earlier bodies, newest first.
/// A note's history.
///
/// Scope: `read` *(since v0.39)*. Opt-in — the read path serves only the
/// current body. Notes are meant to be kept, and a rewrite five years on
/// should not erase what you thought at the time.
#[utoipa::path(
    get,
    path = "/api/v1/notes/{id}/revisions",
    tag = "Notes",
    security(("sessionCookie" = []), ("apiToken" = ["read"])),
    params(("id" = i64, Path, description = "The note.")),
    responses(
        (status = 200, description = "OK.", body = Revisions),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
        (status = 404, response = NotFound),
    )
)]
async fn note_revisions(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
    Path(id): Path<i64>,
) -> impl IntoResponse {
    match state.db.get_note(user.user_id, id).await {
        Ok(Some(_)) => {}
        Ok(None) => return err(StatusCode::NOT_FOUND, "No such note"),
        Err(e) => return server_error(e),
    }
    match state.db.note_revisions(user.user_id, id).await {
        Ok(rows) => {
            let out: Vec<_> = rows
                .iter()
                .map(|r| Revision {
                    id: r.id,
                    body_md: r.body_md.clone(),
                    excerpt: notes::excerpt(&r.body_md, 140),
                    created_at: r.created_at,
                })
                .collect();
            (StatusCode::OK, Json(Revisions { revisions: out })).into_response()
        }
        Err(e) => server_error(e),
    }
}

/// Earlier versions of a note, newest first.
#[derive(Serialize, ToSchema)]
pub struct Revisions {
    pub revisions: Vec<Revision>,
}

#[derive(Serialize, ToSchema)]
pub struct Revision {
    pub id: i64,
    pub body_md: String,
    pub excerpt: String,
    /// When this version was replaced.
    pub created_at: i64,
}

/// A rendered body.
#[derive(Serialize, ToSchema)]
pub struct Preview {
    pub body_html: String,
}

/// Every pinned line.
#[derive(Serialize, ToSchema)]
pub struct PinnedLines {
    pub lines: Vec<PinnedLine>,
}

#[derive(Serialize, ToSchema)]
pub struct PinnedLine {
    pub note_id: i64,
    pub line: LinePos,
    /// The first 120 characters, as text.
    pub excerpt: String,
    pub updated_at: i64,
}

/// The note for a target, or `null` — "no note here" is the normal case, and
/// the caller still needs the resolved target to open an editor on it.
#[derive(Serialize, ToSchema)]
pub struct NoteFor {
    pub note: Option<NoteView>,
    pub target: TargetView,
    pub loved: bool,
}

/// What a target resolved to. One key, named for its kind.
#[derive(Serialize, ToSchema)]
#[serde(untagged)]
pub enum TargetView {
    // `required` on both, or a `{"entity": …}` matched the listen branch too
    // and the `oneOf` was ambiguous (Schemathesis, v0.140.0).
    Entity {
        #[schema(required = true)]
        entity: Option<EntityRow>,
    },
    Listen {
        #[schema(required = true)]
        listen: Option<NoteListen>,
    },
    Period {
        period: NotePeriod,
    },
    Line {
        line: LinePos,
    },
}

#[derive(Deserialize, ToSchema)]
struct PreviewRequest {
    #[serde(flatten)]
    target: TargetSpec,
    body_md: String,
}

// POST /api/v1/notes/preview — render without saving, so the editor can show
// what a shortcode will actually resolve to before you commit to it.
/// Render Markdown and resolve shortcodes, without saving.
///
/// Scope: `write` *(since v0.39)*. A POST that does not save, but **not** a
/// pure read: resolving a shortcode can create the entity it points at, the
/// same write-on-read trade `/api/v1/resolve` makes.
#[utoipa::path(
    post,
    path = "/api/v1/notes/preview",
    tag = "Notes",
    security(("sessionCookie" = []), ("apiToken" = ["write"])),
    request_body = PreviewRequest,
    responses(
        (status = 200, description = "Rendered.", body = Preview),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
        (status = 422, description = "The body is not a note — `body_md` missing or not a string."),
    )
)]
async fn preview(
    State(state): State<Arc<AppState>>,
    WriteAuth { user }: WriteAuth,
    JsonObject(body): JsonObject<PreviewRequest>,
) -> impl IntoResponse {
    if let Err(e) = check_words(&body.target) {
        return (StatusCode::BAD_REQUEST, Json(ErrorResponse { code: 400, error: e }))
            .into_response();
    }
    // The target only supplies context here; a preview never creates a note,
    // and an unresolvable target just means no album/artist in scope.
    let ctx = match resolve_target(&state.db, user.user_id, &body.target).await {
        Ok(NoteTarget::Entity(id)) => {
            let stub = NoteRow {
                id: 0,
                user_id: user.user_id,
                entity_id: Some(id),
                scrobble_id: None,
                period_key: None,
                line_key: None,
                line_label: None,
                body_md: String::new(),
                visibility: "private".into(),
                created_at: 0,
                updated_at: 0,
            };
            note_context(&state.db, user.user_id, &stub).await
        }
        Ok(NoteTarget::Listen(id)) => {
            let stub = NoteRow {
                id: 0,
                user_id: user.user_id,
                entity_id: None,
                scrobble_id: Some(id),
                period_key: None,
                line_key: None,
                line_label: None,
                body_md: String::new(),
                visibility: "private".into(),
                created_at: 0,
                updated_at: 0,
            };
            note_context(&state.db, user.user_id, &stub).await
        }
        // A period has no record in scope, so a bare `[[album:…]]` in it has
        // nothing to be relative *to* — which is right: a month is not about
        // one record. Named shortcodes still resolve; only the positional
        // `[[track:3]]` loses its meaning, and it renders as plain text.
        // A pin is previewed against the track it is pinned to, so a
        // `[[line:12]]` written *inside* a pin still resolves — which is what
        // makes "see line 11 too" work in a footnote.
        Ok(NoteTarget::Line { ref label, .. }) => match NoteTarget::line_names(label) {
            Some((artist, title)) => NoteCtx {
                artist: Some(artist.to_string()),
                album: None,
                track: Some(title.to_string()),
            },
            None => NoteCtx::default(),
        },
        Ok(NoteTarget::Period(_)) | Err(_) => NoteCtx::default(),
    };

    let html = render(&state.db, state.lyrics.as_deref(), user.user_id, &body.body_md, &ctx).await;
    (StatusCode::OK, Json(Preview { body_html: html })).into_response()
}

// GET /api/v1/lines — every line this user has pinned, newest edit first.
//
// The design's "Lines you've written about", beside the annotate-lines mode.
// **Across everything** rather than per record on purpose: that is what makes
// it a way back into writing you had forgotten, rather than a second copy of
// the margin you are already looking at.
//
// `line.text` carries the words when this instance still holds them and is
// simply absent when it does not — a pin outlives the lyric it points at, the
// same way a note outlives the entity that resolved it, and that is not an
// error.
/// Every lyric line this user has pinned.
///
/// Scope: `read`.
///
/// A **pin** is a note whose target *is* the line, rather than prose that
/// quotes one. It is the one form of lyric reference that can ever
/// federate, because nothing of the provider's text is written into the
/// note — a reader elsewhere sees your words and a stub.
///
/// Across everything rather than per record on purpose: that is what makes
/// it a way back into writing you had forgotten rather than a second copy
/// of the margin you are already looking at.
///
/// `line.text` carries the words when this instance still holds them and is
/// simply absent when it does not. A pin outlives the lyric it points at,
/// the same way a note outlives the entity that resolved it, and that is
/// not an error.
#[utoipa::path(
    get,
    path = "/api/v1/lines",
    tag = "Notes",
    security(("sessionCookie" = []), ("apiToken" = ["read"])),
    responses(
        (status = 200, description = "OK.", body = PinnedLines),
    )
)]
async fn list_lines(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
) -> impl IntoResponse {
    match state.db.line_notes(user.user_id, 200).await {
        Ok(rows) => {
            let mut out = Vec::with_capacity(rows.len());
            for note in &rows {
                let (Some(key), Some(label)) =
                    (note.line_key.as_deref(), note.line_label.as_deref())
                else {
                    continue;
                };
                let text = match (NoteTarget::line_names(label), NoteTarget::line_number(key)) {
                    (Some((artist, title)), Some(n)) => {
                        line_text(state.lyrics.as_deref(), artist, title, n).await
                    }
                    _ => None,
                };
                out.push(PinnedLine {
                    note_id: note.id,
                    line: line_json(key, label, text.as_deref()),
                    excerpt: notes::excerpt(&note.body_md, 120),
                    updated_at: note.updated_at,
                });
            }
            (StatusCode::OK, Json(PinnedLines { lines: out })).into_response()
        }
        Err(e) => server_error(e),
    }
}

/// The target, named the ways `TargetSpec` allows.
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
struct ForQuery {
    entity_id: Option<i64>,
    scrobble_id: Option<i64>,
    period_unit: Option<String>,
    period_key: Option<String>,
    line: Option<usize>,
    from_scrobble: Option<i64>,
    kind: Option<String>,
    name: Option<String>,
    artist: Option<String>,
}

// GET /api/v1/notes/for?… — the note for a target, if there is one.
//
// Answers `{ note: null, target: {…} }` rather than 404 when nothing has been
// written yet: "no note here" is the normal case, and the caller still needs
// the resolved target to open an editor on it.
/// The note for a given target, if any.
///
/// Scope: `read` *(since v0.39)*.
#[utoipa::path(
    get,
    path = "/api/v1/notes/for",
    tag = "Notes",
    security(("sessionCookie" = []), ("apiToken" = ["read"])),
    params(ForQuery),
    responses(
        (status = 200, description = "OK. `note` is null when nothing is written yet.", body = NoteFor),
        (status = 400, description = "The query names no target, or one that does not resolve.", body = ErrorResponse),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
        (status = 404, description = "No such entity or listen.", body = ErrorResponse),
    )
)]
async fn note_for(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
    Query(q): Query<ForQuery>,
) -> impl IntoResponse {
    let spec = TargetSpec {
        entity_id: q.entity_id,
        scrobble_id: q.scrobble_id,
        period_unit: q.period_unit,
        period_key: q.period_key,
        line: q.line,
        from_scrobble: q.from_scrobble,
        kind: q.kind,
        name: q.name,
        artist: q.artist,
        mbid: None,
    };
    let target = match resolve_target(&state.db, user.user_id, &spec).await {
        Ok(t) => t,
        Err(msg) => return target_refused(msg),
    };

    let (note, target_json, loved) = match target {
        NoteTarget::Entity(id) => {
            let entity = state.db.get_entity(id).await.or_warn("note_for: get_entity").flatten();
            let loved = state
                .db
                .is_loved(user.user_id, id)
                .await
                .or_warn("note_for: is_loved")
                .unwrap_or(false);
            (state.db.note_for_entity(user.user_id, id).await, TargetView::Entity { entity }, loved)
        }
        NoteTarget::Listen(id) => {
            let listen = state
                .db
                .get_scrobble(user.user_id, id)
                .await
                .or_warn("note_for: get_scrobble")
                .flatten()
                .map(|s| NoteListen {
                    id: s.id,
                    title: s.title,
                    artist: s.artist,
                    album: s.album,
                    timestamp: s.timestamp,
                });
            (
                state.db.note_for_scrobble(user.user_id, id).await,
                TargetView::Listen { listen },
                false,
            )
        }
        NoteTarget::Period(ref key) => {
            // The key is echoed back split rather than raw, because that is how
            // the caller asked for it and how Reports names its own periods.
            let (unit, k) = key.split_once(':').unwrap_or(("", key.as_str()));
            (
                state.db.note_for_period(user.user_id, key).await,
                TargetView::Period {
                    period: NotePeriod { unit: unit.to_string(), key: k.to_string() },
                },
                false,
            )
        }
        NoteTarget::Line { ref key, ref label } => (
            state.db.note_for_line_key(user.user_id, key).await,
            TargetView::Line { line: line_json(key, label, None) },
            false,
        ),
    };

    match note {
        Ok(Some(note)) => {
            let body =
                note_json(&state.db, state.lyrics.as_deref(), user.user_id, &note, true).await;
            (StatusCode::OK, Json(NoteFor { note: Some(body), target: target_json, loved }))
                .into_response()
        }
        Ok(None) => (StatusCode::OK, Json(NoteFor { note: None, target: target_json, loved }))
            .into_response(),
        Err(e) => server_error(e),
    }
}

/// What to love, named the ways `TargetSpec` allows — a track, an album or an
/// artist; not a listen, a period or a line.
#[derive(Deserialize, ToSchema)]
pub struct LoveRequest {
    #[serde(flatten)]
    pub target: TargetSpec,
    /// Omitted means "love it"; pass `false` to un-love.
    pub loved: Option<bool>,
}

/// A love, set or withdrawn.
#[derive(Serialize, ToSchema)]
pub struct LoveSet {
    pub entity: Option<EntityRow>,
    pub loved: bool,
}

/// Every loved entity as its identity key.
#[derive(Serialize, ToSchema)]
pub struct LoveKeys {
    /// `kind|artist|name`, lowercased — `recording|aphex twin|xtal`. Derive a
    /// row's key the same way and match locally.
    pub keys: Vec<String>,
}

/// The Loved page.
#[derive(Serialize, ToSchema)]
pub struct Loves {
    pub loves: Vec<LovedRow>,
}

/// A loved entity, and what your history says about it.
#[derive(Serialize, ToSchema)]
pub struct LovedRow {
    pub entity: LovedEntityRef,
    /// Unix seconds.
    pub loved_at: i64,
    pub plays: i64,
    pub last_played: Option<i64>,
    /// Absent for an artist.
    pub album: Option<String>,
    pub artwork_url: Option<String>,
    pub caa_id: Option<i64>,
    pub caa_release_mbid: Option<String>,
    pub note_id: Option<i64>,
    pub note_excerpt: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct LovedEntityRef {
    pub id: i64,
    /// `recording`, `release` or `artist`.
    pub kind: String,
    pub name: String,
    pub artist_name: String,
    pub mbid: Option<String>,
}

/// What has been written or loved around one listen.
#[derive(Serialize, ToSchema)]
pub struct Annotations {
    /// The note on this playing itself.
    pub listen_note_id: Option<i64>,
    /// Null when the listen has no title.
    pub track: Option<AnnotationTarget>,
    /// Null when the listen has no album.
    pub album: Option<AnnotationTarget>,
    pub artist: Option<AnnotationTarget>,
}

/// A track, album or artist around a listen. `entity_id` is null until
/// someone actually writes about it or loves it — inspecting a listen mints
/// nothing.
#[derive(Serialize, ToSchema)]
pub struct AnnotationTarget {
    pub name: String,
    pub entity_id: Option<i64>,
    pub note_id: Option<i64>,
    pub loved: bool,
}

/// One entity, and your note on it.
#[derive(Serialize, ToSchema)]
pub struct EntityView {
    pub entity: EntityRow,
    pub loved: bool,
    pub note: Option<NoteView>,
}

// POST /api/v1/loves — love or un-love an entity.
/// Love or un-love.
///
/// Scope: `write` *(since v0.39)*.
///
/// Loves attach to **entities, never to a listen** — loving one *playing*
/// of a track is a category error and is rejected.
///
/// A love of a **recording** is mirrored outward (Last.fm `track.love`,
/// ListenBrainz `recording-feedback`); albums and artists stay local
/// because neither service has the concept. ListenBrainz needs a recording
/// MBID, so an un-enriched track is skipped rather than guessed at. The
/// forward is spawned, not awaited — the love is already stored and the UI
/// should not wait on Last.fm.
#[utoipa::path(
    post,
    path = "/api/v1/loves",
    tag = "Loves",
    security(("sessionCookie" = []), ("apiToken" = ["write"])),
    request_body = LoveRequest,
    responses(
        (status = 200, description = "Stored.", body = LoveSet),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
        (status = 404, description = "No such entity or listen.", body = ErrorResponse),
    )
)]
pub async fn set_love(
    State(state): State<Arc<AppState>>,
    WriteAuth { user }: WriteAuth,
    JsonObject(body): JsonObject<LoveRequest>,
) -> impl IntoResponse {
    let entity_id = match resolve_target(&state.db, user.user_id, &body.target).await {
        Ok(NoteTarget::Entity(id)) => id,
        // A love is about the record, not about one playing of it — pointing at
        // a listen is a category error rather than something to guess through.
        Ok(NoteTarget::Listen(_)) => {
            return err(
                StatusCode::BAD_REQUEST,
                "Love a track, album or artist — not a single listen",
            )
        }
        // A line is a position in somebody else's text. There is no entity to
        // love, which is the same reason it never creates one.
        Ok(NoteTarget::Line { .. }) => {
            return err(
                StatusCode::BAD_REQUEST,
                "Love a track, album or artist — a lyric line is not something to love",
            )
        }
        // Same category error one step further out: a love points at a thing,
        // and a month is not a thing you own.
        Ok(NoteTarget::Period(_)) => {
            return err(
                StatusCode::BAD_REQUEST,
                "Love a track, album or artist — not a period of listening",
            )
        }
        Err(msg) => return target_refused(msg),
    };

    let loved = body.loved.unwrap_or(true);
    match state.db.set_love(user.user_id, entity_id, loved).await {
        Ok(()) => {
            let entity =
                state.db.get_entity(entity_id).await.or_warn("set_love: get_entity").flatten();

            // Mirror it outward, but only for recordings — see `set_loved` on
            // the sink trait. Spawned rather than awaited: the love is already
            // stored, and the UI shouldn't wait on Last.fm to fill a heart.
            if let Some(e) = entity.as_ref().filter(|e| e.kind == "recording") {
                let (db, url) = (state.db.clone(), state.listenbrainz_url.clone());
                let (artist, title, mbid, uid) =
                    (e.artist_name.clone(), e.name.clone(), e.mbid.clone(), user.user_id);
                tokio::spawn(async move {
                    // Tolerating a failed read here is deliberate and stated:
                    // the love is already stored, and unlike a scrobble it is
                    // idempotent and re-assertable, so a missed mirror is fixed
                    // by the next toggle. Only the scrobble flush may not
                    // treat this as an empty answer.
                    let sinks = crate::sinks::sinks_for_user(&db, uid, &url)
                        .await
                        .or_warn("set_love: sinks_for_user")
                        .unwrap_or_default();
                    crate::sinks::submit_love(&sinks, &artist, &title, mbid.as_deref(), loved)
                        .await;
                });
            }

            (StatusCode::OK, Json(LoveSet { entity, loved })).into_response()
        }
        Err(e) => server_error(e),
    }
}

// GET /api/v1/loves/keys — every loved entity as its identity key.
//
// The history and dashboard put a heart on every row, and asking per row would
// be one request per listen. The key is deterministic (`kind|artist|name`,
// lowercased — `Database::entity_key`), so the client fetches this once and
// matches locally. Entities are only created when something is annotated or
// loved, so this stays small even on a large library.
/// Every loved entity key, as a flat set.
///
/// Scope: `read` *(since v0.39)*. One request instead of one per history
/// row.
///
/// Since v0.69 a love is published in **up to three forms**, and a row is
/// loved if *any* key it can derive is in the set. Two players rarely spell
/// one song identically — Plex files a listen under the record's artist
/// while a scrobble client reports what the player displayed — so an exact
/// match alone left the heart empty on the same track from another source.
///
/// * `kind|artist|name` — trimmed and lowercased, an artist's `artist` half
///   empty. The exact key, as before.
/// * `kind|artist|name` **folded** — accents, ligatures and all punctuation
///   removed, and the primary taken from an explicit `feat.` credit. Note a
///   trailing title qualifier is *not* removed: "Archangel" and "Archangel
///   (Remastered)" stay apart.
/// * `mbid:<kind>:<mbid>` — present when the entity has a MusicBrainz id.
///   The strongest of the three; a listen row carries a recording id.
///
/// **If your derivation drifts from the server's, hearts silently stop
/// filling — nothing errors.** The folded form is pinned character for
/// character by `the_folded_key_is_exactly_what_the_client_must_reproduce`.
#[utoipa::path(
    get,
    path = "/api/v1/loves/keys",
    tag = "Loves",
    security(("sessionCookie" = []), ("apiToken" = ["read"])),
    responses(
        (status = 200, description = "OK.", body = LoveKeys),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
    )
)]
async fn love_keys(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
) -> impl IntoResponse {
    match state.db.loved_keys(user.user_id).await {
        Ok(keys) => (StatusCode::OK, Json(LoveKeys { keys })).into_response(),
        Err(e) => server_error(e),
    }
}

/// Loved entities.
///
/// Scope: `read` *(since v0.39)*.
///
/// Since v0.43 each row carries what the Loved page needs to render it —
/// plays, last played, artwork and the liner note — rather than the bare
/// entity. Four queries regardless of how many loves there are.
#[utoipa::path(
    get,
    path = "/api/v1/loves",
    tag = "Loves",
    security(("sessionCookie" = []), ("apiToken" = ["read"])),
    responses(
        (status = 200, description = "OK.", body = Loves),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
    )
)]
pub async fn list_loves(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
) -> impl IntoResponse {
    // `entity` is kept alongside the flattened fields so the shape stays
    // backwards-compatible for anything already reading it — the Loved page
    // wants plays, artwork and the note, which the entity row has never had.
    match state.db.loves_detailed(user.user_id).await {
        Ok(rows) => {
            let out: Vec<_> = rows
                .into_iter()
                .map(|r| LovedRow {
                    entity: LovedEntityRef {
                        id: r.id,
                        kind: r.kind,
                        name: r.name,
                        artist_name: r.artist_name,
                        mbid: r.mbid,
                    },
                    loved_at: r.loved_at,
                    plays: r.plays,
                    last_played: r.last_played,
                    album: r.album,
                    artwork_url: r.artwork_url,
                    caa_id: r.caa_id,
                    caa_release_mbid: r.caa_release_mbid,
                    note_id: r.note_id,
                    note_excerpt: r.note_excerpt,
                })
                .collect();
            (StatusCode::OK, Json(Loves { loves: out })).into_response()
        }
        Err(e) => server_error(e),
    }
}

// What's already been written or loved around one listen: the note on the
// playing itself, and — for its track, album and artist — the entity **only if
// it already exists**. Deliberately read-only: inspecting a listen shouldn't
// mint three entity rows, so the ids come back null until someone actually
// writes or loves something.
/// Notes and loves attached to one listen.
///
/// Scope: `read` *(since v0.39)*.
#[utoipa::path(
    get,
    path = "/api/v1/scrobbles/{id}/annotations",
    tag = "Listens",
    security(("sessionCookie" = []), ("apiToken" = ["read"])),
    params(("id" = i64, Path, description = "The listen.")),
    responses(
        (status = 200, description = "OK.", body = Annotations),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
        (status = 404, response = NotFound),
    )
)]
async fn listen_annotations(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
    Path(id): Path<i64>,
) -> impl IntoResponse {
    let Ok(Some(listen)) = state.db.get_scrobble(user.user_id, id).await else {
        return err(StatusCode::NOT_FOUND, "No such listen");
    };

    let mut out = Annotations {
        listen_note_id: state
            .db
            .note_for_scrobble(user.user_id, id)
            .await
            .or_warn("listen_annotations: note_for_scrobble")
            .flatten()
            .map(|n| n.id),
        track: None,
        album: None,
        artist: None,
    };

    let album = listen.album.clone().unwrap_or_default();
    let targets: [(&str, &str, &str); 3] = [
        ("track", "recording", &listen.title),
        ("album", "release", &album),
        ("artist", "artist", &listen.artist),
    ];
    for (label, kind, name) in targets {
        let found = if name.trim().is_empty() {
            None
        } else {
            let artist = if kind == "artist" { None } else { Some(listen.artist.as_str()) };
            let entity = state
                .db
                .find_entity(kind, name, artist)
                .await
                .or_warn("listen_annotations: find_entity")
                .flatten();
            Some(match entity {
                Some(e) => AnnotationTarget {
                    name: name.to_string(),
                    entity_id: Some(e.id),
                    note_id: state
                        .db
                        .note_for_entity(user.user_id, e.id)
                        .await
                        .or_warn("listen_annotations: note_for_entity")
                        .flatten()
                        .map(|n| n.id),
                    loved: state
                        .db
                        .is_loved(user.user_id, e.id)
                        .await
                        .or_warn("listen_annotations: is_loved")
                        .unwrap_or(false),
                },
                None => AnnotationTarget {
                    name: name.to_string(),
                    entity_id: None,
                    note_id: None,
                    loved: false,
                },
            })
        };
        match label {
            "track" => out.track = found,
            "album" => out.album = found,
            _ => out.artist = found,
        }
    }
    (StatusCode::OK, Json(out)).into_response()
}

/// One entity.
///
/// Scope: `read` *(since v0.39)*. Needed to render a note's target.
#[utoipa::path(
    get,
    path = "/api/v1/entities/{id}",
    tag = "Library",
    security(("sessionCookie" = []), ("apiToken" = ["read"])),
    params(("id" = i64, Path, description = "The entity.")),
    responses(
        (status = 200, description = "OK.", body = EntityView),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
        (status = 404, response = NotFound),
    )
)]
async fn get_entity(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
    Path(id): Path<i64>,
) -> impl IntoResponse {
    match state.db.get_entity(id).await {
        Ok(Some(entity)) => {
            let loved = state
                .db
                .is_loved(user.user_id, id)
                .await
                .or_warn("get_entity: is_loved")
                .unwrap_or(false);
            let note = state
                .db
                .note_for_entity(user.user_id, id)
                .await
                .or_warn("get_entity: note_for_entity")
                .flatten();
            let note = match note {
                Some(n) => Some(
                    note_json(&state.db, state.lyrics.as_deref(), user.user_id, &n, true).await,
                ),
                None => None,
            };
            (StatusCode::OK, Json(EntityView { entity, loved, note })).into_response()
        }
        Ok(None) => err(StatusCode::NOT_FOUND, "No such entity"),
        Err(e) => server_error(e),
    }
}

// ── Export ──

/// Resolutions for an *export*, where the label has to be the exported file's
/// title rather than the entity's bare name.
///
/// `render` can use the short label because it emits an `href` alongside it and
/// the browser follows that. A wikilink has no href — it resolves by filename —
/// so "Xtal" would point at a file that does not exist while `Xtal — Aphex
/// Twin.md` sits beside it. Hence the extra `get_entity` per distinct
/// shortcode: cheap in an export, and the difference between a vault that links
/// up and one full of dead ends.
async fn export_resolutions(
    db: &Database,
    user_id: i64,
    body_md: &str,
    ctx_artist: Option<&str>,
    ctx_album: Option<&str>,
) -> HashMap<(RefKind, String), Resolved> {
    let mut resolved: HashMap<(RefKind, String), Resolved> = HashMap::new();
    for code in notes::scan(body_md) {
        let key = code.key();
        if resolved.contains_key(&key) {
            continue;
        }
        // **A lyric line is never resolved into an export**, and that is the
        // fourth of the design's rules holding rather than an omission: the
        // words are the provider's text, and a resolved reference would put
        // them into a file that leaves this instance. Left exactly as typed,
        // which is what the renderer does with any reference it cannot resolve
        // — and what the writer wrote.
        if code.kind.is_line() {
            continue;
        }
        let Some(entity_kind) = code.kind.entity_kind() else {
            // Gear has no note file of its own, so the link is to a page named
            // after the equipment. Dangling until the writer makes one, which is
            // ordinary in a wiki and better than dropping the reference.
            if let Ok(Some((_, label))) = db.find_equipment_by_name(user_id, &code.target).await {
                resolved.insert(key, Resolved::link(label, ""));
            }
            continue;
        };
        let hit = db
            .resolve_reference(
                user_id,
                entity_kind,
                &code.target,
                code.position(),
                ctx_artist,
                ctx_album,
            )
            .await;
        if let Ok(Some((entity_id, label))) = hit {
            let title = match db.get_entity(entity_id).await {
                Ok(Some(e)) => entity_title(&e),
                _ => label,
            };
            resolved.insert(key, Resolved::link(title, ""));
        }
    }
    resolved
}

/// YAML frontmatter, which is what Obsidian and Logseq both read.
///
/// Quoted and escaped throughout: a record called `Untitled: "Live"` would
/// otherwise break the block and take the whole file's metadata with it, and
/// exactly that sort of title is what a liner-notes feature attracts.
fn yaml(key: &str, value: &str) -> String {
    format!("{key}: \"{}\"\n", value.replace('\\', "\\\\").replace('"', "\\\""))
}

/// A period note's human title — "August 2026", "Week 2026-W32", "2026".
///
/// A month is spelled out because "2026-08" reads as a code rather than a
/// title, and this ends up as a filename in somebody's vault. A week keeps its
/// ISO key: turning it into a date range here would be a second implementation
/// of `reports::period_of`'s label, free to disagree with the one the Reports
/// page shows above the very note being exported.
pub(super) fn period_title(period_key: &str) -> String {
    let (unit, key) = period_key.split_once(':').unwrap_or(("", period_key));
    match unit {
        "month" => match key.split_once('-') {
            Some((y, m)) => {
                let name = match m.parse::<u32>() {
                    Ok(1) => "January",
                    Ok(2) => "February",
                    Ok(3) => "March",
                    Ok(4) => "April",
                    Ok(5) => "May",
                    Ok(6) => "June",
                    Ok(7) => "July",
                    Ok(8) => "August",
                    Ok(9) => "September",
                    Ok(10) => "October",
                    Ok(11) => "November",
                    Ok(12) => "December",
                    _ => return key.to_string(),
                };
                format!("{name} {y}")
            }
            None => key.to_string(),
        },
        "week" => format!("Week {key}"),
        _ => key.to_string(),
    }
}

fn iso(ts: i64) -> String {
    chrono::DateTime::from_timestamp(ts, 0)
        .map(|d| d.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
        .unwrap_or_default()
}

/// One note as a standalone Markdown document: frontmatter, then the body with
/// its shortcodes turned into wikilinks.
async fn note_document(db: &Database, user_id: i64, note: &NoteRow, title: &str) -> String {
    let ctx = note_context(db, user_id, note).await;
    let resolutions =
        export_resolutions(db, user_id, &note.body_md, ctx.artist.as_deref(), ctx.album.as_deref())
            .await;

    let entity = match note.entity_id {
        Some(id) => db.get_entity(id).await.or_warn("note_document: get_entity").flatten(),
        None => None,
    };

    let mut out = String::from("---\n");
    out.push_str(&yaml("title", title));
    match entity.as_ref() {
        Some(e) => {
            // The shortcode spelling, not the stored one: someone reading this
            // in a vault has met `track`/`album`, not `recording`/`release`.
            let kind = match e.kind.as_str() {
                "recording" => "track",
                "release" => "album",
                other => other,
            };
            out.push_str(&yaml("kind", kind));
            out.push_str(&yaml("name", &e.name));
            if !e.artist_name.trim().is_empty() {
                out.push_str(&yaml("artist", &e.artist_name));
            }
            if let Some(mbid) = e.mbid.as_deref().filter(|m| !m.trim().is_empty()) {
                out.push_str(&yaml("mbid", mbid));
            }
            out.push_str(&format!(
                "loved: {}\n",
                db.is_loved(user_id, e.id).await.unwrap_or(false)
            ));
            out.push_str(&format!("tags: [tapedeck, liner-note, {kind}]\n"));
        }
        // A note about a period, which has no entity and no listen. Checked
        // before the listen branch's assumption that `None` means one — that
        // assumption was true when there were only two kinds of target.
        None if note.period_key.is_some() => {
            let key = note.period_key.as_deref().unwrap_or_default();
            let (unit, k) = key.split_once(':').unwrap_or(("period", key));
            out.push_str(&yaml("kind", unit));
            out.push_str(&yaml("period", k));
            out.push_str(&format!("tags: [tapedeck, liner-note, {unit}]\n"));
        }
        None => {
            out.push_str(&yaml("kind", "listen"));
            if let Some(sid) = note.scrobble_id {
                if let Ok(Some(s)) = db.get_scrobble(user_id, sid).await {
                    out.push_str(&yaml("name", &s.title));
                    out.push_str(&yaml("artist", &s.artist));
                    if let Some(album) = s.album.as_deref().filter(|a| !a.trim().is_empty()) {
                        out.push_str(&yaml("album", album));
                    }
                    out.push_str(&yaml("played", &iso(s.timestamp)));
                }
            }
            out.push_str("tags: [tapedeck, liner-note, listen]\n");
        }
    }
    out.push_str(&yaml("visibility", &note.visibility));
    out.push_str(&yaml("created", &iso(note.created_at)));
    out.push_str(&yaml("updated", &iso(note.updated_at)));
    out.push_str("---\n\n");
    out.push_str(&notes::export_markdown(&note.body_md, &resolutions));
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

/// What is true of both export shapes. The sentence describing the *shape* is
/// not in here on purpose — the single-file form claiming "one file per note"
/// would be a lie printed at the top of the thing it describes.
const EXPORT_NOTES: &str = "\
`[[Wikilinks]]` in the text were `[[track:…]]`, `[[album:…]]`, `[[artist:…]]` or
`[[gear:…]]` shortcodes in Tapedeck, and point at the file for whatever they
resolved to. A reference that matched nothing is left exactly as it was written
— it is what you typed, and rewriting it into something else would be a worse
answer than a dangling link.

Nothing here is a live link back to Tapedeck: this is a copy of your writing,
readable on its own in ten years' time with no server running.
";

const ZIP_README_HEAD: &str = "\
# Liner notes

Exported from Tapedeck. One file per note, with YAML frontmatter that Obsidian
and Logseq both read.

";

const SINGLE_HEAD: &str = "\
# Liner notes

Exported from Tapedeck. Every note in one document, a section each. The
per-note metadata — artist, kind, MBID, dates — is in the folder export
instead; a dozen frontmatter blocks down one file is noise, and only the first
would be read as metadata anywhere.

";

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
struct ExportQuery {
    /// `zip` (default) — one file per note. `md` — everything in one document.
    format: Option<String>,
}

// GET /api/v1/notes/export — every note as Markdown.
//
// Session-only, deliberately. This is the whole of the user's own writing in
// one request; `read` on a token is meant for an app showing a note, not for
// draining the lot.
//
// Held in memory rather than streamed like `/api/v1/export`: notes are a few
// hundred short documents where listens are hundreds of thousands of rows, and
// a zip's central directory has to be written after the entries anyway.
/// Every note as Markdown, for Obsidian / Logseq / a folder of files.
///
/// **Session-only**, unlike the rest of `/notes`. This is the whole of the
/// user's own writing in one request; `read` on a token is meant for an app
/// showing a note, not for draining the lot.
///
/// `format=zip` (default) gives one file per note with YAML frontmatter —
/// `title`, `kind`, `name`, `artist`, `mbid`, `loved`, `visibility`,
/// `created`, `updated`, `tags` — plus a `README.md`. `format=md` gives one
/// document with a section per note.
///
/// **Shortcodes become wikilinks, and only where they resolve.** `[[…]]` is
/// Tapedeck's reference syntax *and* the wikilink syntax of every tool this
/// is aimed at, so `[[track:Xtal]]` left as-is would point at a page called
/// `track:Xtal` that will never exist. A resolved reference becomes
/// `[[Xtal — Aphex Twin]]`, matching that note's own filename by
/// construction. An **unresolved** one is left exactly as written: it is
/// what the writer typed, and the same judgement the HTML renderer makes.
///
/// Filenames are de-duplicated (`Untitled (2)`), so a wikilink can never
/// land on whichever of two files the vault happened to see first.
#[utoipa::path(
    get,
    path = "/api/v1/notes/export",
    tag = "Notes",
    params(ExportQuery),
    responses(
        (status = 200, description = "An attachment: `tapedeck-liner-notes.zip`, or `.md` with `format=md`.", content(
            (Bytes = "application/zip"),
            (String = "text/markdown"),
        )),
        (status = 401, response = Unauthorized),
    )
)]
async fn export_notes(
    State(state): State<Arc<AppState>>,
    user: super::auth::AuthUser,
    Query(q): Query<ExportQuery>,
) -> impl IntoResponse {
    let single = q.format.as_deref() == Some("md");

    let rows = match state.db.list_notes(user.user_id).await {
        Ok(r) => r,
        Err(e) => return server_error(e),
    };

    // Titles first, and all of them, because a filename has to be unique before
    // any body is written — a wikilink pointing at "Untitled" when two files
    // want that name resolves to whichever one the vault saw first.
    let mut used: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut titled: Vec<(&NoteRow, String, String)> = Vec::with_capacity(rows.len());
    for note in &rows {
        let title = match note.entity_id {
            Some(id) => match state.db.get_entity(id).await {
                Ok(Some(e)) => entity_title(&e),
                _ => "Untitled".to_string(),
            },
            None => match (&note.scrobble_id, &note.period_key) {
                (Some(sid), _) => match state.db.get_scrobble(user.user_id, *sid).await {
                    Ok(Some(s)) => format!("{} — {} (listen)", s.title, s.artist),
                    _ => "Untitled listen".to_string(),
                },
                (_, Some(key)) => period_title(key),
                // A pin names its own subject in the stored label, so it has
                // a title of its own rather than being one more "Untitled" —
                // which is what every pin in an export was, numbered (2), (3)…
                _ => match (note.line_key.as_deref(), note.line_label.as_deref()) {
                    (Some(key), Some(label)) => {
                        match (NoteTarget::line_names(label), NoteTarget::line_number(key)) {
                            (Some((artist, title)), Some(n)) => {
                                format!("{title} — {artist}, line {n}")
                            }
                            _ => "Untitled line".to_string(),
                        }
                    }
                    _ => "Untitled".to_string(),
                },
            },
        };
        let base = notes::export_filename(&title);
        let mut file = base.clone();
        let mut n = 2;
        while !used.insert(file.clone()) {
            file = format!("{base} ({n})");
            n += 1;
        }
        titled.push((note, title, file));
    }

    if single {
        let mut doc = String::from(SINGLE_HEAD);
        doc.push_str(EXPORT_NOTES);
        for (note, title, _) in &titled {
            doc.push_str(&format!("\n\n---\n\n## {title}\n\n"));
            let body = note_document(&state.db, user.user_id, note, title).await;
            // The per-file frontmatter would be noise repeated N times inside
            // one document; only the first block in a Markdown file is metadata
            // anywhere that reads it.
            doc.push_str(body.split_once("---\n\n").map(|(_, rest)| rest).unwrap_or(&body));
        }
        return (
            StatusCode::OK,
            [
                (axum::http::header::CONTENT_TYPE, "text/markdown; charset=utf-8"),
                (
                    axum::http::header::CONTENT_DISPOSITION,
                    "attachment; filename=\"tapedeck-liner-notes.md\"",
                ),
            ],
            doc,
        )
            .into_response();
    }

    let mut buf = std::io::Cursor::new(Vec::<u8>::new());
    {
        use std::io::Write;
        let mut zip = zip::ZipWriter::new(&mut buf);
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);

        if zip.start_file("README.md", opts).is_err()
            || zip.write_all(ZIP_README_HEAD.as_bytes()).is_err()
            || zip.write_all(EXPORT_NOTES.as_bytes()).is_err()
        {
            return err(StatusCode::INTERNAL_SERVER_ERROR, "Could not write the export");
        }
        for (note, title, file) in &titled {
            let doc = note_document(&state.db, user.user_id, note, title).await;
            if zip.start_file(format!("{file}.md"), opts).is_err()
                || zip.write_all(doc.as_bytes()).is_err()
            {
                return err(StatusCode::INTERNAL_SERVER_ERROR, "Could not write the export");
            }
        }
        if zip.finish().is_err() {
            return err(StatusCode::INTERNAL_SERVER_ERROR, "Could not close the export");
        }
    }

    (
        StatusCode::OK,
        [
            (axum::http::header::CONTENT_TYPE, "application/zip"),
            (
                axum::http::header::CONTENT_DISPOSITION,
                "attachment; filename=\"tapedeck-liner-notes.zip\"",
            ),
        ],
        buf.into_inner(),
    )
        .into_response()
}

#[derive(utoipa::OpenApi)]
#[openapi(paths(
    list_notes,
    save_note,
    get_note,
    delete_note,
    note_revisions,
    preview,
    note_for,
    export_notes,
    list_lines,
    list_loves,
    set_love,
    love_keys,
    get_entity,
    listen_annotations,
))]
pub struct Api;

pub fn create_notes_router() -> Router<Arc<AppState>> {
    Router::new()
        // Literal segments first, so none is read as an `:id`.
        .route("/api/v1/notes/preview", post(preview))
        .route("/api/v1/notes/for", get(note_for))
        .route("/api/v1/notes/export", get(export_notes))
        .route("/api/v1/notes", get(list_notes).post(save_note))
        .route("/api/v1/notes/:id", get(get_note).delete(delete_note))
        .route("/api/v1/notes/:id/revisions", get(note_revisions))
        .route("/api/v1/lines", get(list_lines))
        .route("/api/v1/loves", get(list_loves).post(set_love))
        .route("/api/v1/loves/keys", get(love_keys))
        .route("/api/v1/entities/:id", get(get_entity))
        .route("/api/v1/scrobbles/:id/annotations", get(listen_annotations))
}
