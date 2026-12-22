//! Feeds of what a person publishes, and the private address of their own.
//!
//! A public read path in Tapedeck, held to the first one's rules
//! (`public_np`): every feed is off until its owner turns it on, a name nobody
//! has answers exactly as one that publishes nothing, and what may appear is
//! decided in the query (`db::feeds`), not here.
//!
//! Two things a page of the app shows are left out of every feed. The words of
//! a quoted lyric are somebody else's, so a line is named and not printed. And
//! a public feed's links into the app are plain text: the app is behind a
//! sign-in, and an address in it says how many notes there are.
//!
//! A private address is a capability: whoever has it reads the feed. It
//! carries private notes only when its owner says so separately.

use axum::{
    extract::{ConnectInfo, Path, Query, State},
    http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode},
    response::{IntoResponse, Json, Response},
    routing::{get, post},
    Router,
};
use rand::Rng;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::net::SocketAddr;
use std::sync::Arc;

use super::auth::AuthUser;
use super::models::ErrorResponse;
use super::radar::{RadarConcert, RadarRelease};
use super::AppState;
use crate::db::feeds::{FeedNote, FeedOwner, FeedRelease, FeedShow, STREAMS};
use crate::db::{NoteRow, NoteTarget};
use crate::feeds::{http_date, About, FeedDocument, FeedEntry, Format};
use crate::logging::OrWarn;
use crate::notes;
use crate::openapi::{BadRequest, Unauthorized};
use crate::server::JsonObject;

/// Asks from one address in the limiter's window. A reader polls every few
/// minutes at most; an aggregator fetches each feed once for all its readers.
pub const ASKS: u32 = 120;

fn no_feed() -> Response {
    let body = ErrorResponse { code: 404, error: "No feed here.".into() };
    (StatusCode::NOT_FOUND, Json(body)).into_response()
}

fn err(code: StatusCode, msg: impl Into<String>) -> Response {
    (code, Json(ErrorResponse { code: code.as_u16(), error: msg.into() })).into_response()
}

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct FeedQuery {
    #[param(minimum = 1, maximum = 100, default = 30)]
    pub limit: Option<i64>,
}

/// Who is reading, which decides what a link may say.
#[derive(Clone, Copy, PartialEq)]
enum Reader {
    Public,
    Owner,
}

/// One entry before the work of rendering it.
#[derive(Hash)]
enum Item {
    Note(FeedNote),
    Release(FeedRelease),
    Show(FeedShow),
    Record(super::radar::RadarRelease),
    Concert(super::radar::RadarConcert),
}

impl Item {
    fn updated(&self) -> i64 {
        match self {
            Item::Note(n) => n.updated_at,
            Item::Release(r) => r.added_at,
            Item::Show(c) => c.updated_at,
            Item::Record(r) => r.found_at,
            Item::Concert(c) => c.found_at,
        }
    }
}

/// What is new on the owner's radar. At their private address only, and not
/// part of the journal: it is news for them, not something they wrote.
const RADAR: &str = "radar";

/// `journal.atom` → its stream and format.
fn parse_file(file: &str) -> Option<(&str, Format)> {
    let (stream, format) = file.rsplit_once('.')?;
    (stream == "journal" || stream == RADAR || STREAMS.contains(&stream)).then_some(())?;
    Some((stream, Format::parse(format)?))
}

async fn items(
    state: &AppState,
    owner: &FeedOwner,
    streams: &[&str],
    everything: bool,
    limit: i64,
) -> Result<Vec<Item>, sqlx::Error> {
    let db = &state.db;
    let mut out = Vec::new();
    // Reviews are notes, so asking for both is asking for notes.
    if streams.contains(&"notes") || streams.contains(&"reviews") {
        let reviews_only = !streams.contains(&"notes");
        let rows = db.feed_notes(owner.user_id, everything, reviews_only, limit).await?;
        out.extend(rows.into_iter().map(Item::Note));
    }
    if streams.contains(&"shelf") {
        out.extend(db.feed_shelf(owner.user_id, limit).await?.into_iter().map(Item::Release));
    }
    if streams.contains(&"concerts") {
        out.extend(db.feed_shows(owner.user_id, limit).await?.into_iter().map(Item::Show));
    }
    if streams.contains(&RADAR) {
        let r = super::radar::on_radar(state, owner.user_id).await?;
        out.extend(r.releases.into_iter().filter(|x| x.state == "open").map(Item::Record));
        out.extend(r.concerts.into_iter().filter(|x| x.state == "open").map(Item::Concert));
    }
    out.sort_by_key(|i| std::cmp::Reverse(i.updated()));
    out.truncate(limit as usize);
    Ok(out)
}

fn urn(uuid: Option<&str>, kind: &str, id: i64) -> String {
    match uuid {
        Some(u) => format!("urn:uuid:{u}"),
        None => format!("urn:tapedeck:{kind}:{id}"),
    }
}

fn web_image(url: Option<String>) -> Option<String> {
    // An uploaded scan's address needs the owner's session.
    url.filter(|u| u.starts_with("https://") || u.starts_with("http://"))
}

async fn note_entry(
    state: &AppState,
    owner: &FeedOwner,
    row: &FeedNote,
    note: &NoteRow,
    reader: Reader,
    base: &str,
) -> FeedEntry {
    let (db, uid) = (&state.db, owner.user_id);
    let ctx = super::notes::note_context(db, uid, note).await;
    let entity = match note.entity_id {
        Some(id) => db.get_entity(id).await.or_warn("feed: get_entity").flatten(),
        None => None,
    };
    let mut about = About { kind: "note".into(), ..About::default() };
    let mut image = None;
    let mut link = None;
    let title = if let Some(e) = &entity {
        about.kind = match e.kind.as_str() {
            "release" => "album",
            "recording" => "track",
            other => other,
        }
        .into();
        about.title = Some(e.name.clone());
        about.artist = Some(e.artist_name.clone()).filter(|a| !a.trim().is_empty());
        about.mbid = e.mbid.clone();
        about.rating = row.rating.map(|r| (r as f64 / 100.0).round() / 2.0);
        link = Some(format!("{base}/notes?entity={}", e.id));
        super::notes::entity_title(e)
    } else if let Some(key) = &note.period_key {
        about.kind = "period".into();
        super::notes::period_title(key)
    } else if let (Some(key), Some(label)) = (&note.line_key, &note.line_label) {
        about.kind = "line".into();
        let (artist, title) = NoteTarget::line_names(label).unwrap_or(("", label));
        about.artist = Some(artist.to_string());
        about.title = Some(title.to_string());
        let n = NoteTarget::line_number(key).unwrap_or(0);
        format!("{title}, line {n} — {artist}")
    } else {
        about.kind = "listen".into();
        about.artist = ctx.artist.clone();
        about.title = ctx.track.clone();
        match (&ctx.track, &ctx.artist) {
            (Some(t), Some(a)) => format!("{t} — {a}"),
            _ => "A listen".to_string(),
        }
    };
    if let (Some(artist), Some(album)) = (&ctx.artist, &ctx.album) {
        let cover = db.album_artwork(uid, artist, album).await.or_warn("feed: album_artwork");
        image = web_image(crate::enrich::stored_cover(cover.flatten()));
    }
    let html = super::notes::render(db, None, uid, &note.body_md, &ctx).await;
    let mut tags = vec![about.kind.clone()];
    if let Some(r) = about.rating {
        tags.push(format!("{r}/5"));
    }
    FeedEntry {
        id: urn(row.uuid.as_deref(), "note", note.id),
        title,
        html: notes::for_feed(&html, (reader == Reader::Owner).then_some(base)),
        summary: notes::excerpt(&note.body_md, 280),
        link: link.filter(|_| reader == Reader::Owner),
        image,
        tags,
        published: note.created_at,
        updated: note.updated_at,
        about,
    }
}

fn release_entry(r: FeedRelease, reader: Reader, base: &str) -> FeedEntry {
    let format = match r.kind.as_str() {
        "vinyl" => "Vinyl",
        "cassette" => "Cassette",
        "cd" => "CD",
        "sacd" => "SACD",
        other => other,
    };
    let details: Vec<String> = [
        Some(format.to_string()),
        r.year.map(|y| y.to_string()),
        r.catalog_number.clone().filter(|c| !c.trim().is_empty()),
    ]
    .into_iter()
    .flatten()
    .collect();
    let summary = details.join(" · ");
    FeedEntry {
        id: urn(r.uuid.as_deref(), "shelf", r.id),
        title: format!("{} — {}", r.title, r.artist),
        html: notes::for_feed(&format!("<p>{}</p>", notes::escape_html(&summary)), None),
        summary,
        link: (reader == Reader::Owner).then(|| format!("{base}/shelf")),
        image: web_image(r.artwork_url),
        tags: vec!["shelf".into(), format.to_string()],
        published: r.added_at,
        updated: r.added_at,
        about: About {
            kind: "shelf".into(),
            artist: Some(r.artist),
            title: Some(r.title),
            mbid: r.mbid_release,
            format: Some(r.kind),
            year: r.year,
            ..About::default()
        },
    }
}

fn show_entry(c: FeedShow, reader: Reader, base: &str) -> FeedEntry {
    let first = c.acts.first().map(|(name, _)| name.clone()).unwrap_or_default();
    let name = c.title.clone().filter(|_| c.festival).unwrap_or_else(|| first.clone());
    let place = [c.venue, c.city].into_iter().flatten().collect::<Vec<_>>().join(", ");
    let day = chrono::NaiveDate::parse_from_str(&c.date, "%Y-%m-%d")
        .map(|d| d.format("%-d %B %Y").to_string())
        .unwrap_or(c.date);
    let summary =
        [day, place.clone()].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ");
    let mut html = format!("<p>{}</p>", notes::escape_html(&summary));
    for (act, songs) in &c.acts {
        if c.acts.len() > 1 {
            html += &format!("<p><strong>{}</strong></p>", notes::escape_html(act));
        }
        if !songs.is_empty() {
            let list: String =
                songs.iter().map(|s| format!("<li>{}</li>", notes::escape_html(s))).collect();
            html += &format!("<ol>{list}</ol>");
        }
    }
    FeedEntry {
        id: urn(Some(&c.uuid), "concert", c.id),
        title: if place.is_empty() { name.clone() } else { format!("{name} at {place}") },
        html: notes::for_feed(&html, None),
        summary,
        link: (reader == Reader::Owner).then(|| format!("{base}/concerts/{}", c.id)),
        image: None,
        tags: vec!["concert".into()],
        published: c.created_at,
        updated: c.updated_at,
        about: About {
            kind: "concert".into(),
            artist: Some(first).filter(|a| !a.is_empty()),
            title: c.title,
            ..About::default()
        },
    }
}

fn radar_release_entry(r: RadarRelease, base: &str) -> FeedEntry {
    let kind = match r.kind.as_str() {
        "ep" => "EP",
        "single" => "Single",
        _ => "Album",
    };
    let summary = format!("{kind} · {} {}", if r.upcoming { "out" } else { "released" }, r.date);
    FeedEntry {
        id: format!("urn:mbid:{}", r.mbid),
        title: format!("{} — {}", r.title, r.artist),
        html: notes::for_feed(&format!("<p>{}</p>", notes::escape_html(&summary)), None),
        summary,
        link: Some(format!("{base}/radar")),
        image: None,
        tags: vec!["radar".into(), kind.into()],
        published: r.found_at,
        updated: r.found_at,
        about: About {
            kind: "radar".into(),
            artist: Some(r.artist),
            title: Some(r.title),
            mbid: Some(r.mbid),
            ..About::default()
        },
    }
}

fn radar_concert_entry(c: RadarConcert, base: &str) -> FeedEntry {
    let place = [c.venue, c.area].into_iter().flatten().collect::<Vec<_>>().join(", ");
    let summary = [c.date, place].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>();
    let summary = summary.join(" · ");
    let html = format!(
        "<p>{}</p><p>{}</p>",
        notes::escape_html(&summary),
        notes::escape_html(&c.acts.join(", "))
    );
    FeedEntry {
        id: format!("urn:mbid:{}", c.mbid),
        title: c.name.clone(),
        html: notes::for_feed(&html, None),
        summary,
        link: Some(format!("{base}/radar")),
        image: None,
        tags: vec!["radar".into(), "concert".into()],
        published: c.found_at,
        updated: c.found_at,
        about: About {
            kind: "radar".into(),
            artist: c.because.into_iter().next(),
            title: Some(c.name),
            mbid: Some(c.mbid),
            ..About::default()
        },
    }
}

/// Does the reader already have it? `If-None-Match` decides when it is sent;
/// a date alone cannot say that an entry was taken back.
fn unchanged(headers: &HeaderMap, etag: &str, updated: i64) -> bool {
    if let Some(sent) = headers.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok()) {
        let bare = |t: &str| t.trim().trim_start_matches("W/").to_string();
        return sent.split(',').any(|t| t.trim() == "*" || bare(t) == bare(etag));
    }
    headers
        .get(header::IF_MODIFIED_SINCE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| chrono::DateTime::parse_from_rfc2822(v).ok())
        .is_some_and(|t| updated <= t.timestamp())
}

fn what(stream: &str) -> &'static str {
    match stream {
        "notes" => "liner notes",
        "reviews" => "reviews",
        "shelf" => "new on the shelf",
        "concerts" => "concerts",
        RADAR => "radar",
        _ => "music journal",
    }
}

struct Ask<'a> {
    file: &'a str,
    reader: Reader,
    /// The feed's own address, less its host and query.
    path: String,
    limit: Option<i64>,
}

async fn answer(
    state: &AppState,
    headers: &HeaderMap,
    owner: &FeedOwner,
    ask: Ask<'_>,
) -> Response {
    let Some((stream, format)) = parse_file(ask.file) else { return no_feed() };
    let on: Vec<&str> = match ask.reader {
        Reader::Public => owner.streams(),
        Reader::Owner => STREAMS.to_vec(),
    };
    let streams: Vec<&str> = if stream == RADAR && ask.reader == Reader::Owner {
        vec![RADAR]
    } else if stream == "journal" {
        on
    } else {
        on.into_iter().filter(|s| *s == stream).collect()
    };
    if streams.is_empty() {
        return no_feed();
    }
    let limit = match super::bounded("limit", ask.limit, 30, 1..=100) {
        Ok(n) => n,
        Err(e) => return super::bad_input(e),
    };
    let everything = ask.reader == Reader::Owner && owner.include_private;
    let items = match items(state, owner, &streams, everything, limit).await {
        Ok(i) => i,
        Err(e) => return super::read_failed("a feed", &e).into_response(),
    };

    let base = super::mcp::public_origin(state, headers).trim_end_matches('/').to_string();
    let author = owner.display_name.clone().filter(|n| !n.trim().is_empty());
    let author = author.unwrap_or_else(|| owner.username.clone());
    let updated = items.iter().map(Item::updated).max().unwrap_or(0);
    // Everything the answer is made of that can change on its own, before any
    // of it is rendered: a reader that has it costs one query.
    let etag = {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (&items, &base, &author, &ask.path, everything, env!("CARGO_PKG_VERSION")).hash(&mut h);
        format!("W/\"{:016x}\"", h.finish())
    };
    let mut out = HeaderMap::new();
    let mut set = |k: HeaderName, v: &str| {
        if let Ok(v) = HeaderValue::from_str(v) {
            out.insert(k, v);
        }
    };
    set(header::ETAG, &etag);
    if updated > 0 {
        set(header::LAST_MODIFIED, &http_date(updated));
    }
    if ask.reader == Reader::Public {
        set(header::CACHE_CONTROL, "public, max-age=300");
        // A page on another domain may read it; it is public and asks nothing.
        set(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*");
    } else {
        set(header::CACHE_CONTROL, "private, max-age=300");
        set(HeaderName::from_static("x-robots-tag"), "noindex");
        set(header::REFERRER_POLICY, "no-referrer");
    }
    if unchanged(headers, &etag, updated) {
        return (StatusCode::NOT_MODIFIED, out).into_response();
    }
    set(header::CONTENT_TYPE, format.mime());

    let mut entries = Vec::with_capacity(items.len());
    for i in items {
        match i {
            Item::Release(r) => entries.push(release_entry(r, ask.reader, &base)),
            Item::Show(c) => entries.push(show_entry(c, ask.reader, &base)),
            Item::Record(r) => entries.push(radar_release_entry(r, &base)),
            Item::Concert(c) => entries.push(radar_concert_entry(c, &base)),
            Item::Note(n) => {
                let note = state.db.get_note(owner.user_id, n.id).await.or_warn("feed: get_note");
                // Read again since it was listed: it may have been taken back.
                let Some(note) = note.flatten().filter(|x| everything || x.visibility == "public")
                else {
                    continue;
                };
                entries.push(note_entry(state, owner, &n, &note, ask.reader, &base).await);
            }
        }
    }
    let what = what(stream);
    let doc = FeedDocument {
        id: format!("urn:tapedeck:feed:{}", feed_id(owner, ask.reader, stream)),
        title: format!("{author}: {what}"),
        description: format!("{author}'s {what}, from Tapedeck"),
        author,
        home: format!("{base}/"),
        url: format!("{base}{}", ask.path),
        entries,
    };
    (out, doc.write(format)).into_response()
}

/// A feed's id has to outlive a move to another domain, and must not carry a
/// private address.
fn feed_id(owner: &FeedOwner, reader: Reader, stream: &str) -> String {
    let who = format!("{}:{}", owner.username.to_lowercase(), reader == Reader::Owner);
    hex::encode(&Sha256::digest(format!("{who}:{stream}").as_bytes())[..12])
}

/// `Some` when this address has asked too often.
fn too_many(state: &AppState, headers: &HeaderMap, peer: SocketAddr) -> Option<Response> {
    let key = state.proxy.client_ip(headers, peer.ip());
    if let Some(wait) = state.feed_limiter.blocked_for(&key) {
        let mut r = err(StatusCode::TOO_MANY_REQUESTS, "Too many requests. Ask again later.");
        r.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from(wait));
        return Some(r);
    }
    state.feed_limiter.record_failure(&key);
    None
}

/// A published feed.
///
/// **Unauthenticated.** `journal` is everything its owner publishes; `notes`,
/// `reviews` (notes about an album or a track), `shelf` and `concerts` are one
/// kind each.
/// Only notes marked public appear. RSS 2.0, Atom 1.0 and JSON Feed 1.1 carry
/// the same entries, the last changed first, with ids that never change.
///
/// Sends an `ETag` and `Last-Modified`, and answers 304 to a reader that is up
/// to date. A name that does not exist, one that publishes nothing and a feed
/// that is off are all the same 404.
#[utoipa::path(
    get,
    path = "/u/{username}/feeds/{file}",
    tag = "Feeds",
    security(),
    params(
        ("username" = String, Path),
        ("file" = String, Path, description = "The feed and its format, e.g. `journal.atom`.", pattern = "^(journal|notes|reviews|shelf|concerts)\\.(rss|atom|json)$", example = "journal.atom"),
        FeedQuery,
    ),
    responses(
        (status = 200, description = "The feed, in the format its name ends in.", content(
            (String = "application/rss+xml"),
            (String = "application/atom+xml"),
            (serde_json::Value = "application/feed+json"),
        )),
        (status = 304, description = "Unchanged."),
        (status = 400, response = BadRequest),
        (status = 404, description = "No such feed, or it is not published. Identical answers.", body = ErrorResponse),
        (status = 429, description = "Too many requests; `Retry-After` says when.", body = ErrorResponse),
    )
)]
async fn public_feed(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path((username, file)): Path<(String, String)>,
    Query(q): Query<FeedQuery>,
) -> Response {
    if let Some(r) = too_many(&state, &headers, peer) {
        return r;
    }
    let Ok(Some(owner)) = state.db.public_feed_owner(&username).await else { return no_feed() };
    let path = format!("/u/{}/feeds/{file}", urlencoding::encode(&owner.username));
    let ask = Ask { file: &file, reader: Reader::Public, path, limit: q.limit };
    answer(&state, &headers, &owner, ask).await
}

/// Your own feed, by its private address.
///
/// **No credential but the address itself.** Holds every kind of entry
/// whatever is published, and private notes only when that is switched on.
/// `radar` is what is new on your radar; it is not in `journal`.
/// Making a new address, or removing it, ends the old one at once.
#[utoipa::path(
    get,
    path = "/feeds/private/{token}/{file}",
    tag = "Feeds",
    security(),
    params(
        ("token" = String, Path, description = "From `POST /api/v1/profile/feeds/private`."),
        ("file" = String, Path, description = "The feed and its format, e.g. `journal.atom`.", pattern = "^(journal|notes|reviews|shelf|concerts|radar)\\.(rss|atom|json)$", example = "journal.atom"),
        FeedQuery,
    ),
    responses(
        (status = 200, description = "The feed, in the format its name ends in.", content(
            (String = "application/rss+xml"),
            (String = "application/atom+xml"),
            (serde_json::Value = "application/feed+json"),
        )),
        (status = 304, description = "Unchanged."),
        (status = 400, response = BadRequest),
        (status = 404, description = "No such address, or no longer.", body = ErrorResponse),
        (status = 429, description = "Too many requests; `Retry-After` says when.", body = ErrorResponse),
    )
)]
async fn private_feed(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path((token, file)): Path<(String, String)>,
    Query(q): Query<FeedQuery>,
) -> Response {
    if let Some(r) = too_many(&state, &headers, peer) {
        return r;
    }
    let Ok(Some(owner)) = state.db.private_feed_owner(&token).await else { return no_feed() };
    let path = format!("/feeds/private/{token}/{file}");
    let ask = Ask { file: &file, reader: Reader::Owner, path, limit: q.limit };
    answer(&state, &headers, &owner, ask).await
}

/// `<link>`s a feed reader finds when somebody gives it this page's address.
fn discovery(owner: &FeedOwner) -> String {
    let on = owner.streams();
    // One feed on its own is the journal too; saying it twice helps nobody.
    let all = (on.len() > 1).then_some("journal");
    let name = urlencoding::encode(&owner.username);
    let mut out = String::new();
    for stream in all.into_iter().chain(on) {
        for (ext, format) in [("atom", "Atom"), ("rss", "RSS"), ("json", "JSON Feed")] {
            let mime = Format::parse(ext).map(Format::mime).unwrap_or_default();
            let mime = mime.split(';').next().unwrap_or_default();
            out.push_str(&format!(
                "<link rel=\"alternate\" type=\"{mime}\" title=\"{} ({format})\" \
                 href=\"/u/{name}/feeds/{stream}.{ext}\" data-stream=\"{stream}\">",
                what(stream)
            ));
        }
    }
    out
}

/// A person's page: the feeds they publish.
///
/// **Unauthenticated.** The app's own shell, with a `<link rel="alternate">` in
/// its head for each published feed, so a feed reader given this address finds
/// them. A name nobody has gets the same page as one that publishes nothing.
#[utoipa::path(
    get,
    path = "/u/{username}",
    tag = "Feeds",
    security(),
    params(("username" = String, Path)),
    responses((status = 200, description = "OK.", body = String, content_type = "text/html"))
)]
async fn feeds_page(State(state): State<Arc<AppState>>, Path(username): Path<String>) -> Response {
    let owner = state.db.public_feed_owner(&username).await.or_warn("feeds page").flatten();
    crate::web_assets::serve_index_with(&owner.map(|o| discovery(&o)).unwrap_or_default())
}

// ── The owner's side ──

#[derive(Serialize, utoipa::ToSchema)]
pub struct FeedStream {
    /// `notes`, `reviews`, `shelf` or `concerts`.
    pub name: &'static str,
    pub published: bool,
    /// How many entries publishing it makes public today.
    pub entries: i64,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct FeedSettings {
    pub streams: Vec<FeedStream>,
    /// Where the feeds are, e.g. `https://tapedeck.example/u/ashwin/feeds/`.
    /// Add `journal.atom` and the like.
    pub public_url: String,
    /// When the private address was made. It is shown once, then.
    pub private_since: Option<i64>,
    /// Whether private notes are in the private feed.
    pub include_private: bool,
}

async fn settings(state: &AppState, headers: &HeaderMap, user_id: i64) -> Response {
    let read = async {
        let owner = state.db.feed_settings(user_id).await?;
        Ok::<_, sqlx::Error>((owner, state.db.feed_counts(user_id).await?))
    };
    match read.await {
        Err(e) => super::read_failed("your feed settings", &e).into_response(),
        Ok((owner, counts)) => {
            let on = owner.streams();
            let base = super::mcp::public_origin(state, headers);
            let name = urlencoding::encode(&owner.username);
            Json(FeedSettings {
                streams: STREAMS
                    .iter()
                    .zip(counts)
                    .map(|(name, entries)| FeedStream {
                        name,
                        published: on.contains(name),
                        entries,
                    })
                    .collect(),
                public_url: format!("{}/u/{name}/feeds/", base.trim_end_matches('/')),
                private_since: owner.token_created_at,
                include_private: owner.include_private,
            })
            .into_response()
        }
    }
}

/// Which of your feeds are published.
///
/// **Session-only.** What is public is not a scrobble client's to read or
/// decide.
#[utoipa::path(
    get,
    path = "/api/v1/profile/feeds",
    tag = "Feeds",
    security(("sessionCookie" = [])),
    responses(
        (status = 200, description = "OK.", body = FeedSettings),
        (status = 401, response = Unauthorized),
    )
)]
async fn get_feeds(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    headers: HeaderMap,
) -> Response {
    settings(&state, &headers, user.user_id).await
}

/// One of [`STREAMS`], as the spec publishes it.
struct FeedName;

impl utoipa::PartialSchema for FeedName {
    fn schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
        utoipa::openapi::ObjectBuilder::new()
            .schema_type(utoipa::openapi::schema::Type::String)
            .pattern(Some(format!("^({})$", STREAMS.join("|"))))
            .into()
    }
}

impl utoipa::ToSchema for FeedName {}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct FeedChange {
    /// Every feed to publish, of `notes`, `reviews`, `shelf` and `concerts`;
    /// the others are off. Unknown names are refused.
    #[schema(value_type = Vec<FeedName>, example = json!(["notes"]))]
    pub streams: Vec<String>,
    /// Whether private notes are in the private feed.
    pub include_private: bool,
}

/// Choose which of your feeds are published.
///
/// **Session-only.** Both fields are required: a body that misspelled one must
/// not be read as an answer.
#[utoipa::path(
    put,
    path = "/api/v1/profile/feeds",
    tag = "Feeds",
    security(("sessionCookie" = [])),
    request_body = FeedChange,
    responses(
        (status = 200, description = "OK.", body = FeedSettings),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
    )
)]
async fn put_feeds(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    headers: HeaderMap,
    JsonObject(body): JsonObject<FeedChange>,
) -> Response {
    if let Some(bad) = body.streams.iter().find(|s| !STREAMS.contains(&s.as_str())) {
        return super::bad_input(format!("There is no feed called {bad}"));
    }
    let on: Vec<&str> =
        STREAMS.iter().copied().filter(|s| body.streams.iter().any(|b| b == s)).collect();
    if let Err(e) = state.db.set_feed_settings(user.user_id, &on, body.include_private).await {
        return super::read_failed("your feed settings", &e).into_response();
    }
    settings(&state, &headers, user.user_id).await
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct PrivateFeed {
    /// The whole address up to the feed's name. Only this answer has it.
    pub url: String,
}

/// Make a private address for your feeds.
///
/// **Session-only.** Shown once; only a hash of it is kept. An earlier address
/// stops working at once.
#[utoipa::path(
    post,
    path = "/api/v1/profile/feeds/private",
    tag = "Feeds",
    security(("sessionCookie" = [])),
    responses(
        (status = 201, description = "Made.", body = PrivateFeed),
        (status = 401, response = Unauthorized),
    )
)]
async fn make_private_feed(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    headers: HeaderMap,
) -> Response {
    let token = hex::encode(rand::rng().random::<[u8; 32]>());
    if let Err(e) = state.db.set_feed_token(user.user_id, Some(&token)).await {
        return super::read_failed("your feed settings", &e).into_response();
    }
    let base = super::mcp::public_origin(&state, &headers);
    let url = format!("{}/feeds/private/{token}/", base.trim_end_matches('/'));
    (StatusCode::CREATED, [(header::CACHE_CONTROL, "no-store")], Json(PrivateFeed { url }))
        .into_response()
}

/// Remove your private feed address.
///
/// **Session-only.** It stops answering at once.
#[utoipa::path(
    delete,
    path = "/api/v1/profile/feeds/private",
    tag = "Feeds",
    security(("sessionCookie" = [])),
    responses(
        (status = 204, description = "Removed, or there was none."),
        (status = 401, response = Unauthorized),
    )
)]
async fn remove_private_feed(State(state): State<Arc<AppState>>, user: AuthUser) -> Response {
    match state.db.set_feed_token(user.user_id, None).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => super::read_failed("your feed settings", &e).into_response(),
    }
}

#[derive(utoipa::OpenApi)]
#[openapi(paths(
    public_feed,
    private_feed,
    feeds_page,
    get_feeds,
    put_feeds,
    make_private_feed,
    remove_private_feed
))]
pub struct Api;

pub fn create_feeds_router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/u/:username/feeds/:file", get(public_feed))
        .route("/feeds/private/:token/:file", get(private_feed))
        .route("/u/:username", get(feeds_page))
        .route("/api/v1/profile/feeds", get(get_feeds).put(put_feeds))
        .route("/api/v1/profile/feeds/private", post(make_private_feed).delete(remove_private_feed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_feed_is_its_name_and_format() {
        assert_eq!(parse_file("journal.atom"), Some(("journal", Format::Atom)));
        // What the two routes publish as the shape of a feed's name.
        let re = regex::Regex::new("^(journal|notes|reviews|shelf|concerts)\\.(rss|atom|json)$")
            .unwrap();
        for s in STREAMS.iter().chain(&["journal"]) {
            assert!(re.is_match(&format!("{s}.rss")), "the published pattern has {s}");
        }
        for bad in ["journal", "journal.xml", "loves.rss", ".rss", "journal.rss.json", ""] {
            assert!(parse_file(bad).is_none() && !re.is_match(bad), "{bad}");
        }
    }

    #[test]
    fn a_tag_is_believed_over_a_date() {
        let mut h = HeaderMap::new();
        h.insert(
            header::IF_MODIFIED_SINCE,
            HeaderValue::from_static("Mon, 21 Dec 2026 12:00:00 GMT"),
        );
        let at = chrono::DateTime::parse_from_rfc3339("2026-12-21T12:00:00Z").unwrap().timestamp();
        assert!(unchanged(&h, "W/\"a\"", at) && !unchanged(&h, "W/\"a\"", at + 1));
        // An entry was taken back: nothing in it is newer, and it changed.
        h.insert(header::IF_NONE_MATCH, HeaderValue::from_static("W/\"b\", \"c\""));
        assert!(!unchanged(&h, "W/\"a\"", at));
        assert!(unchanged(&h, "W/\"c\"", at));
    }
}
