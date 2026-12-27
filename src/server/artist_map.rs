//! The Artist Map and similar artists (#160), read from the per-user cache
//! `artist_map::spawn_worker` keeps. Nothing here computes similarity: a
//! request only reads.
//
// Similarity is from genres alone for now (`crate::artist_map`). "New to you"
// names are Every Noise exemplars: never the reader's history, flagged
// `in_history: false` on every node and card, and only there after the deep
// scrape (`genre_artists`).

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Json},
    routing::get,
    Router,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::auth::ReadAuth;
use super::models::ErrorResponse;
use super::AppState;
use crate::db::{Database, MapNodeRow, SimilarRow};
use crate::logging::OrWarn;
use crate::openapi::Unauthorized;
use utoipa::{IntoParams, ToSchema};

/// An edge is drawn only at or above this score.
const EDGE_MIN: f64 = 0.4;
/// Edges drawn per artist on the full map.
const EDGES_PER_NODE: usize = 4;
/// The default and the most artists the full map draws from your history.
const DEFAULT_LIMIT: i64 = 300;
const MAX_LIMIT: i64 = 600;

fn err(code: StatusCode, msg: &str) -> axum::response::Response {
    (code, Json(ErrorResponse { code: code.as_u16(), error: msg.to_string() })).into_response()
}

/// Where the map stands, so the page can say why it is empty.
#[derive(Serialize, ToSchema, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum MapStatus {
    /// Drawn.
    Ready,
    /// No Every Noise genre map on this instance yet; an admin fetches it in
    /// Settings → Genre Map.
    NoMap,
    /// The background pass hasn't reached this history yet (a few minutes
    /// after start, or after the first scrape).
    Pending,
    /// None of your listens carry a genre that is on the map yet.
    NoGenres,
    /// The artist asked for has no genre on the map.
    Unplaced,
}

/// One artist on the map.
#[derive(Serialize, ToSchema, Debug)]
pub struct ArtistMapNode {
    /// `a:<artist key>` for your artists, `x:<name key>` for an Every Noise
    /// exemplar.
    pub id: String,
    pub name: String,
    /// Your counted plays; 0 for an exemplar.
    pub plays: i64,
    /// True Every Noise coordinates (1500 × ~22,648). Artist-level: the
    /// play-weighted centroid of their genres, plus a small fixed jitter.
    pub x: f64,
    pub y: f64,
    /// False for "New to you": music that isn't in your history.
    pub in_history: bool,
    /// For a node reached from `center`: the genres they share.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub shared: Vec<String>,
    /// On the neighbourhood view: 0 the centre, 1 or 2 hops out.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hop: Option<u8>,
    /// The portrait you see for this artist, as on the artist page. Left out
    /// when there is none, and always for "New to you" *(since v0.141)*.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image_url: Option<String>,
    /// Already in your Crate, and not dismissed. Only ever true for "New to
    /// you" *(since v0.144)*.
    pub in_crate: bool,
}

#[derive(Serialize, ToSchema, Debug)]
pub struct ArtistMapEdge {
    pub from: String,
    pub to: String,
    pub score: f64,
}

/// The Artist Map, or a neighbourhood of it.
#[derive(Serialize, ToSchema, Debug)]
pub struct ArtistMap {
    pub status: MapStatus,
    pub nodes: Vec<ArtistMapNode>,
    pub edges: Vec<ArtistMapEdge>,
    /// The node `center` named, when it is on the map.
    pub center: Option<String>,
    /// The genre map's extent, in true coordinates.
    pub width: f64,
    pub height: f64,
    /// Artists in your history, and how many of them have a place.
    pub artists: i64,
    pub placed: i64,
    /// "New to you" needs the deep scrape; false until it has run.
    pub exemplars_available: bool,
    /// When the cache was last computed, Unix seconds.
    pub computed_at: Option<i64>,
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ArtistMapQuery {
    /// `mine` (your artists, the default), `near` (plus up to two unplayed
    /// neighbours each), or `all` (plus your 2-hop neighbours and more
    /// unplayed ones).
    #[param(pattern = "^(mine|near|all)$")]
    pub scope: Option<String>,
    /// An artist's name, to select (full map) or centre on (with `hops`).
    pub center: Option<String>,
    /// 1 or 2: the neighbourhood of `center` only, as the artist page embeds.
    #[param(minimum = 1, maximum = 2)]
    pub hops: Option<u8>,
    /// How many of your most-played artists the full map starts from:
    /// default 300, at most 600.
    pub limit: Option<i64>,
}

struct Prelude {
    status: MapStatus,
    width: f64,
    height: f64,
    artists: i64,
    placed: i64,
    exemplars: bool,
    computed_at: Option<i64>,
}

/// The parts every answer needs, and whether there is anything to draw.
async fn prelude(state: &AppState, user_id: i64) -> Result<Prelude, axum::response::Response> {
    let held = state
        .everynoise
        .summary()
        .await
        .map_err(|e| super::read_failed("the genre map", &e).into_response())?;
    let (width, height) = state.everynoise.extent().await.unwrap_or((1500.0, 22648.0));
    let cached = state
        .db
        .artist_map_state(user_id)
        .await
        .map_err(|e| super::read_failed("the artist map", &e).into_response())?;
    let status = if held.genres == 0 {
        MapStatus::NoMap
    } else {
        match &cached {
            None => MapStatus::Pending,
            Some(c) if c.placed == 0 => MapStatus::NoGenres,
            Some(_) => MapStatus::Ready,
        }
    };
    Ok(Prelude {
        status,
        width,
        height,
        artists: cached.as_ref().map_or(0, |c| c.artists),
        placed: cached.as_ref().map_or(0, |c| c.placed),
        exemplars: held.artists > 0,
        computed_at: cached.map(|c| c.computed_at),
    })
}

fn history_node(n: &MapNodeRow) -> ArtistMapNode {
    ArtistMapNode {
        id: format!("a:{}", n.artist_key),
        name: n.name.clone(),
        plays: n.plays,
        x: n.x,
        y: n.y,
        in_history: true,
        shared: Vec::new(),
        hop: None,
        image_url: None,
        in_crate: false,
    }
}

fn link_id(l: &SimilarRow) -> String {
    if l.in_history {
        format!("a:{}", l.other_key)
    } else {
        // Exemplar keys are stored with their `x:` already.
        l.other_key.clone()
    }
}

fn shared_of(l: &SimilarRow) -> Vec<String> {
    serde_json::from_str(&l.shared).unwrap_or_default()
}

/// Group links by the artist they leave, best first (as read).
fn by_artist(links: Vec<SimilarRow>) -> HashMap<String, Vec<SimilarRow>> {
    let mut out: HashMap<String, Vec<SimilarRow>> = HashMap::new();
    for l in links {
        out.entry(l.artist_key.clone()).or_default().push(l);
    }
    out
}

/// Every edge once, whichever way round it was found.
struct Edges {
    seen: HashSet<(String, String)>,
    out: Vec<ArtistMapEdge>,
}

impl Edges {
    fn new() -> Self {
        Self { seen: HashSet::new(), out: Vec::new() }
    }
    fn add(&mut self, a: &str, b: &str, score: f64) {
        let k = if a < b { (a.to_string(), b.to_string()) } else { (b.to_string(), a.to_string()) };
        if self.seen.insert(k) {
            self.out.push(ArtistMapEdge { from: a.to_string(), to: b.to_string(), score });
        }
    }
}

/// The full map: your most-played artists, their links among themselves,
/// and for the wider scopes their neighbours.
async fn full_map(
    db: &Database,
    user_id: i64,
    scope: &str,
    center: Option<&str>,
    limit: i64,
) -> Result<(Vec<ArtistMapNode>, Vec<ArtistMapEdge>, Option<String>), sqlx::Error> {
    let mut rows = db.artist_map_top(user_id, limit).await?;
    let mut keys: HashSet<String> = rows.iter().map(|r| r.artist_key.clone()).collect();
    let mut center_id = None;
    if let Some(c) = center {
        let key = Database::artist_key(c);
        if !keys.contains(&key) {
            rows.extend(db.artist_map_nodes(user_id, std::slice::from_ref(&key)).await?);
        }
        if rows.iter().any(|r| r.artist_key == key) {
            keys.insert(key.clone());
            center_id = Some(format!("a:{key}"));
        }
    }
    let wanted: Vec<String> = keys.iter().cloned().collect();
    let links = by_artist(db.artist_similar_from(user_id, &wanted).await?);

    let mut nodes: Vec<ArtistMapNode> = rows.iter().map(history_node).collect();
    let mut ids: HashSet<String> = nodes.iter().map(|n| n.id.clone()).collect();
    let mut edges = Edges::new();
    let (exemplars_each, outer_each) = match scope {
        "near" => (2, 0),
        "all" => (4, 2),
        _ => (0, 0),
    };
    let mut outer: Vec<(String, String, f64)> = Vec::new();
    // Your artists, in a stable order, so the caps cut the same way each time.
    let mut order: Vec<&MapNodeRow> = rows.iter().collect();
    order.sort_by(|a, b| b.plays.cmp(&a.plays).then_with(|| a.artist_key.cmp(&b.artist_key)));
    for r in order {
        let from = format!("a:{}", r.artist_key);
        let Some(ls) = links.get(&r.artist_key) else { continue };
        let mut drawn = 0;
        let mut ex = 0;
        let mut out_n = 0;
        for l in ls.iter().filter(|l| l.score >= EDGE_MIN) {
            let to = link_id(l);
            if l.in_history {
                if keys.contains(&l.other_key) {
                    if drawn < EDGES_PER_NODE {
                        edges.add(&from, &to, l.score);
                        drawn += 1;
                    }
                } else if out_n < outer_each {
                    outer.push((from.clone(), l.other_key.clone(), l.score));
                    out_n += 1;
                }
            } else if ex < exemplars_each {
                if ids.insert(to.clone()) {
                    nodes.push(ArtistMapNode {
                        id: to.clone(),
                        name: l.other_name.clone(),
                        plays: 0,
                        x: l.x,
                        y: l.y,
                        in_history: false,
                        shared: shared_of(l),
                        hop: None,
                        image_url: None,
                        in_crate: false,
                    });
                }
                edges.add(&from, &to, l.score);
                ex += 1;
            }
        }
    }
    if !outer.is_empty() {
        let outer_keys: Vec<String> = {
            let mut s: Vec<String> = outer.iter().map(|o| o.1.clone()).collect();
            s.sort();
            s.dedup();
            s.truncate(150);
            s
        };
        let found = db.artist_map_nodes(user_id, &outer_keys).await?;
        for n in &found {
            let node = history_node(n);
            ids.insert(node.id.clone());
            nodes.push(node);
        }
        for (from, key, score) in outer {
            let to = format!("a:{key}");
            if ids.contains(&to) {
                edges.add(&from, &to, score);
            }
        }
    }
    Ok((nodes, edges.out, center_id))
}

/// The neighbourhood of one artist, for the embedded map: their similar
/// artists, and with two hops those artists' own.
async fn neighbourhood(
    db: &Database,
    user_id: i64,
    center: &str,
    hops: u8,
) -> Result<Option<(Vec<ArtistMapNode>, Vec<ArtistMapEdge>, String)>, sqlx::Error> {
    let key = Database::artist_key(center);
    let Some(me) = db.artist_map_nodes(user_id, std::slice::from_ref(&key)).await?.pop() else {
        return Ok(None);
    };
    let centre_id = format!("a:{key}");
    let mut root = history_node(&me);
    root.hop = Some(0);
    let mut nodes = vec![root];
    let mut ids: HashSet<String> = [centre_id.clone()].into();
    let mut edges = Edges::new();
    let first = db.artist_similar_from(user_id, std::slice::from_ref(&key)).await?;
    let mut ring: Vec<String> = Vec::new();
    let (mut played, mut unplayed) = (0, 0);
    for l in &first {
        let cap = if l.in_history { &mut played } else { &mut unplayed };
        if *cap >= if l.in_history { 8 } else { 4 } {
            continue;
        }
        *cap += 1;
        let id = link_id(l);
        let plays = if l.in_history { None } else { Some(0) };
        nodes.push(ArtistMapNode {
            id: id.clone(),
            name: l.other_name.clone(),
            plays: plays.unwrap_or(0),
            x: l.x,
            y: l.y,
            in_history: l.in_history,
            shared: shared_of(l),
            hop: Some(1),
            image_url: None,
            in_crate: false,
        });
        ids.insert(id.clone());
        edges.add(&centre_id, &id, l.score);
        if l.in_history {
            ring.push(l.other_key.clone());
        }
    }
    // Plays for the first ring, which the links don't carry.
    let ring_rows = db.artist_map_nodes(user_id, &ring).await?;
    for r in &ring_rows {
        if let Some(n) = nodes.iter_mut().find(|n| n.id == format!("a:{}", r.artist_key)) {
            n.plays = r.plays;
        }
    }
    if hops >= 2 && !ring.is_empty() {
        let second = by_artist(db.artist_similar_from(user_id, &ring).await?);
        let mut far_keys = Vec::new();
        for k in &ring {
            let from = format!("a:{k}");
            let mut taken = 0;
            for l in second.get(k).map(Vec::as_slice).unwrap_or_default() {
                if taken >= 3 {
                    break;
                }
                let id = link_id(l);
                if l.score < EDGE_MIN {
                    continue;
                }
                if ids.contains(&id) {
                    edges.add(&from, &id, l.score);
                    continue;
                }
                ids.insert(id.clone());
                nodes.push(ArtistMapNode {
                    id: id.clone(),
                    name: l.other_name.clone(),
                    plays: 0,
                    x: l.x,
                    y: l.y,
                    in_history: l.in_history,
                    shared: shared_of(l),
                    hop: Some(2),
                    image_url: None,
                    in_crate: false,
                });
                if l.in_history {
                    far_keys.push(l.other_key.clone());
                }
                edges.add(&from, &id, l.score);
                taken += 1;
            }
        }
        for r in db.artist_map_nodes(user_id, &far_keys).await? {
            if let Some(n) = nodes.iter_mut().find(|n| n.id == format!("a:{}", r.artist_key)) {
                n.plays = r.plays;
            }
        }
    }
    Ok(Some((nodes, edges.out, centre_id)))
}

/// Portraits for the artists on the map that are theirs (#184). A failed read
/// costs the pictures, never the map.
/// Which of the "New to you" names are in the crate already, so the button
/// that files one doesn't come back with the next page load (#228).
async fn crated(db: &Database, user_id: i64) -> HashSet<String> {
    db.crated_artists(user_id).await.or_warn("artist map crate").unwrap_or_default()
}

async fn add_crated(db: &Database, user_id: i64, nodes: &mut [ArtistMapNode]) {
    if nodes.iter().all(|n| n.in_history) {
        return;
    }
    let held = crated(db, user_id).await;
    for n in nodes.iter_mut().filter(|n| !n.in_history) {
        n.in_crate = held.contains(&Database::artist_key(&n.name));
    }
}

async fn add_pictures(db: &Database, user_id: i64, nodes: &mut [ArtistMapNode]) {
    let names: Vec<String> =
        nodes.iter().filter(|n| n.in_history).map(|n| n.name.clone()).collect();
    let images =
        db.artist_images(user_id, &names).await.or_warn("artist map pictures").unwrap_or_default();
    for n in nodes.iter_mut().filter(|n| n.in_history) {
        n.image_url = images.get(&Database::artist_key(&n.name)).cloned();
    }
}

// GET /api/v1/artist-map
/// Your artists on a map of genres, and who is similar to whom.
///
/// Scope: `read` *(since v0.140.0)*. Each of your artists sits at the
/// play-weighted centroid of their genres in Every Noise space, so a position
/// is **artist-level**, never finer. Similarity is
/// `0.6 · jaccard(genres) + 0.4 · (1 − min(1, d / 1500))`; edges are the top
/// four links of 0.4 or more per artist.
///
/// Nodes with `in_history: false` are Every Noise exemplars, music that
/// isn't yours ("New to you"); they appear only for `scope=near|all` and only
/// once an admin has run the deep scrape. With `center` and `hops`, the
/// answer is that artist's neighbourhood instead, as artist pages embed it.
///
/// Computed in the background from your history: `status` says why a map is
/// empty (`no_map`, `pending`, `no_genres`, `unplaced`).
#[utoipa::path(
    get,
    path = "/api/v1/artist-map",
    tag = "Genre map",
    security(("apiToken" = ["read"]), ("sessionCookie" = [])),
    params(ArtistMapQuery),
    responses(
        (status = 200, description = "OK.", body = ArtistMap),
        (status = 400, description = "An unknown scope, or hops other than 1 or 2.", body = ErrorResponse),
        (status = 401, response = Unauthorized),
        (status = 403, response = crate::openapi::Forbidden),
    )
)]
pub async fn artist_map(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
    Query(q): Query<ArtistMapQuery>,
) -> impl IntoResponse {
    let scope = q.scope.as_deref().unwrap_or("mine");
    if !matches!(scope, "mine" | "near" | "all") {
        return err(StatusCode::BAD_REQUEST, "scope is mine, near or all");
    }
    if let Some(h) = q.hops {
        if !(1..=2).contains(&h) {
            return err(StatusCode::BAD_REQUEST, "hops is 1 or 2");
        }
    }
    let p = match prelude(&state, user.user_id).await {
        Ok(p) => p,
        Err(r) => return r,
    };
    let mut answer = ArtistMap {
        status: p.status,
        nodes: Vec::new(),
        edges: Vec::new(),
        center: None,
        width: p.width,
        height: p.height,
        artists: p.artists,
        placed: p.placed,
        exemplars_available: p.exemplars,
        computed_at: p.computed_at,
    };
    if p.status != MapStatus::Ready {
        return (StatusCode::OK, Json(answer)).into_response();
    }
    let center = q.center.as_deref().map(str::trim).filter(|c| !c.is_empty());
    let read = match (center, q.hops) {
        (Some(c), Some(h)) => neighbourhood(&state.db, user.user_id, c, h)
            .await
            .map(|o| o.map(|(n, e, id)| (n, e, Some(id)))),
        _ => {
            let limit = q.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
            full_map(&state.db, user.user_id, scope, center, limit).await.map(Some)
        }
    };
    match read {
        Ok(Some((mut nodes, edges, centre))) => {
            add_pictures(&state.db, user.user_id, &mut nodes).await;
            add_crated(&state.db, user.user_id, &mut nodes).await;
            answer.nodes = nodes;
            answer.edges = edges;
            answer.center = centre;
        }
        Ok(None) => answer.status = MapStatus::Unplaced,
        Err(e) => return super::read_failed("the artist map", &e).into_response(),
    }
    (StatusCode::OK, Json(answer)).into_response()
}

/// One similar artist, for the artist page.
#[derive(Serialize, ToSchema, Debug)]
pub struct SimilarArtist {
    pub name: String,
    /// Your plays; 0 for "New to you".
    pub plays: i64,
    /// False for an Every Noise exemplar: music that isn't in your history,
    /// shown as "New to you" and never as part of it.
    pub in_history: bool,
    /// Up to three genres the two share.
    pub shared: Vec<String>,
    pub score: f64,
    /// The portrait you see for this artist, as on the artist page; null for
    /// the lettered tile. Only ever set for your own artists — a "New to you"
    /// exemplar has none *(since v0.140.1)*.
    pub image_url: Option<String>,
    /// Already in your Crate, and not dismissed. Only ever true for "New to
    /// you" *(since v0.144)*.
    pub in_crate: bool,
}

#[derive(Serialize, ToSchema, Debug)]
pub struct SimilarArtists {
    pub status: MapStatus,
    /// Your artists first, by similarity then your plays; then up to four
    /// "New to you".
    pub similar: Vec<SimilarArtist>,
    pub exemplars_available: bool,
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct SimilarQuery {
    /// How many of your own artists.
    #[param(minimum = 1, maximum = 24, default = 12)]
    pub limit: Option<i64>,
}

// GET /api/v1/artists/:id/similar
/// Artists similar to this one, by genre.
///
/// Scope: `read` *(since v0.140.0)*. Your artists first, by similarity and
/// then your plays, then up to four Every Noise exemplars with
/// `in_history: false` — music that isn't yours, to be shown as such. Same
/// measure and the same background cache as `GET /api/v1/artist-map`.
#[utoipa::path(
    get,
    path = "/api/v1/artists/{id}/similar",
    tag = "Genre map",
    security(("apiToken" = ["read"]), ("sessionCookie" = [])),
    params(("id" = i64, Path, description = "The artist's entity id, from `GET /api/v1/resolve`."), SimilarQuery),
    responses(
        (status = 200, description = "OK.", body = SimilarArtists),
        (status = 400, response = crate::openapi::BadRequest),
        (status = 401, response = Unauthorized),
        (status = 403, response = crate::openapi::Forbidden),
        (status = 404, description = "No such entity, or it is not an artist.", body = ErrorResponse),
    )
)]
pub async fn similar_artists(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
    Path(id): Path<i64>,
    Query(q): Query<SimilarQuery>,
) -> impl IntoResponse {
    let limit = match super::bounded("limit", q.limit, 12, 1..=24) {
        Ok(n) => n as usize,
        Err(e) => return super::bad_input(e),
    };
    let entity = match state.db.get_entity(id).await {
        Ok(Some(e)) if e.kind == "artist" => e,
        Ok(_) => return err(StatusCode::NOT_FOUND, "No such artist"),
        Err(e) => return super::read_failed("the artist", &e).into_response(),
    };
    let p = match prelude(&state, user.user_id).await {
        Ok(p) => p,
        Err(r) => return r,
    };
    let mut answer =
        SimilarArtists { status: p.status, similar: Vec::new(), exemplars_available: p.exemplars };
    if p.status != MapStatus::Ready {
        return (StatusCode::OK, Json(answer)).into_response();
    }
    let key = Database::artist_key(&entity.name);
    let links = match state.db.artist_similar_from(user.user_id, std::slice::from_ref(&key)).await {
        Ok(l) => l,
        Err(e) => return super::read_failed("similar artists", &e).into_response(),
    };
    if links.is_empty() {
        let placed = state
            .db
            .artist_map_nodes(user.user_id, std::slice::from_ref(&key))
            .await
            .unwrap_or_default();
        if placed.is_empty() {
            answer.status = MapStatus::Unplaced;
        }
        return (StatusCode::OK, Json(answer)).into_response();
    }
    let mine: Vec<String> =
        links.iter().filter(|l| l.in_history).map(|l| l.other_key.clone()).collect();
    let plays: HashMap<String, i64> = state
        .db
        .artist_map_nodes(user.user_id, &mine)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|n| (n.artist_key, n.plays))
        .collect();
    let mut yours: Vec<SimilarArtist> = links
        .iter()
        .filter(|l| l.in_history)
        .map(|l| SimilarArtist {
            name: l.other_name.clone(),
            plays: plays.get(&l.other_key).copied().unwrap_or(0),
            in_history: true,
            shared: shared_of(l),
            score: l.score,
            image_url: None,
            in_crate: false,
        })
        .collect();
    // By similarity, then your plays — scores within a hair of each other
    // are a tie, and the artist you know better comes first.
    yours.sort_by(|a, b| {
        let (sa, sb) = ((a.score * 50.0).round(), (b.score * 50.0).round());
        sb.total_cmp(&sa).then_with(|| b.plays.cmp(&a.plays)).then_with(|| a.name.cmp(&b.name))
    });
    yours.truncate(limit);
    // Portraits for the cards (#184), only for the artists shown and only
    // your own.
    let names: Vec<String> = yours.iter().map(|s| s.name.clone()).collect();
    let images = state
        .db
        .artist_images(user.user_id, &names)
        .await
        .or_warn("similar_artists: artist_images")
        .unwrap_or_default();
    for s in &mut yours {
        s.image_url = images.get(&Database::artist_key(&s.name)).cloned();
    }
    answer.similar = yours;
    let held = crated(&state.db, user.user_id).await;
    answer.similar.extend(links.iter().filter(|l| !l.in_history).take(4).map(|l| SimilarArtist {
        name: l.other_name.clone(),
        plays: 0,
        in_history: false,
        shared: shared_of(l),
        score: l.score,
        image_url: None,
        in_crate: held.contains(&Database::artist_key(&l.other_name)),
    }));
    (StatusCode::OK, Json(answer)).into_response()
}

#[derive(utoipa::OpenApi)]
#[openapi(paths(artist_map, similar_artists))]
pub struct Api;

pub fn create_artist_map_router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/v1/artist-map", get(artist_map))
        .route("/api/v1/artists/:id/similar", get(similar_artists))
}

#[cfg(all(test, not(feature = "postgres")))]
mod tests {
    use super::*;

    /// #184: your artists carry the portrait you see; an exemplar never does,
    /// even one whose name happens to have a picture here.
    #[tokio::test]
    async fn only_your_own_artists_carry_a_picture() {
        let path = std::env::temp_dir().join(format!(
            "td-artist-map-{}-{}.db",
            std::process::id(),
            rand::random::<u32>()
        ));
        let db = Database::new(
            &format!("sqlite:{}", path.display()),
            Arc::new(crate::crypto::SecretBox::test_key()),
        )
        .await
        .unwrap();
        let uid = db.setup_admin("tester", None, "x").await.unwrap();
        for name in ["Low Water", "Fen Lantern"] {
            let id = db.artist_row_id(name).await.unwrap().unwrap();
            db.set_artist_image(id, Some("https://img.example/x.jpg")).await.unwrap();
        }
        let node = |name: &str, in_history| ArtistMapNode {
            id: name.into(),
            name: name.into(),
            plays: 1,
            x: 0.0,
            y: 0.0,
            in_history,
            shared: Vec::new(),
            hop: None,
            image_url: None,
            in_crate: false,
        };
        let mut nodes =
            vec![node("Low Water", true), node("Fen Lantern", false), node("Ilse Varga", true)];
        add_pictures(&db, uid, &mut nodes).await;
        let got: Vec<bool> = nodes.iter().map(|n| n.image_url.is_some()).collect();
        assert_eq!(got, [true, false, false]);

        // #228: a name filed in the Crate is still filed on the next read, by
        // any spelling of its case; one since dismissed can be added again.
        let rec = |artist: &str| crate::db::NewRecommendation {
            kind: "artist".into(),
            artist: artist.into(),
            name: None,
            mbid: None,
            reason: None,
            because: Some("Similar to Low Water".into()),
        };
        let (id, _) = db.add_recommendation(uid, &rec("fen lantern"), "you", None).await.unwrap();
        add_crated(&db, uid, &mut nodes).await;
        assert_eq!(nodes.iter().map(|n| n.in_crate).collect::<Vec<_>>(), [false, true, false]);
        db.set_recommendation_status(uid, id, "dismissed").await.unwrap();
        add_crated(&db, uid, &mut nodes).await;
        assert!(nodes.iter().all(|n| !n.in_crate));
        db.reopen_recommendation(uid, id).await.unwrap();
        add_crated(&db, uid, &mut nodes).await;
        assert!(nodes[1].in_crate);
    }
}
