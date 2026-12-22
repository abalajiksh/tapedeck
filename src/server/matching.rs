//! Matching by hand: the review queue, Fix IDs, pasted release MBIDs, undo.
//!
//! The backfill applies a MusicBrainz match only when `crate::matcher` is
//! sure of it; everything closer than a miss but short of sure waits here for
//! a person (v0.139.0). Fix IDs (#163) and a pasted release MBID or link
//! (item 9 of v0.139.0) are the same act started by a person instead: choose
//! a release, see what it would do to each title, confirm. Everything
//! written is journaled per batch and can be put back
//! (`/api/v1/mbid-edits/{batch}/undo`).

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Json, Response},
    routing::{get, post},
    Router,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use utoipa::{IntoParams, ToSchema};

use super::auth::AuthUser;
use super::models::ErrorResponse;
use super::AppState;
use crate::db::mbid_edits::{EditBatch, Undone};
use crate::db::reviews::{MatchReview, ReviewCandidate, TrackPlan};
use crate::openapi::{BadRequest, NotFound, Unauthorized};
use crate::server::JsonObject;

const PAGE: i64 = 25;

fn err(status: StatusCode, msg: impl Into<String>) -> Response {
    (status, Json(ErrorResponse { code: status.as_u16(), error: msg.into() })).into_response()
}
fn server_error(e: impl std::fmt::Display) -> Response {
    err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
}
fn mb_unreachable(e: impl std::fmt::Display) -> Response {
    err(StatusCode::BAD_GATEWAY, format!("MusicBrainz could not be asked: {e}"))
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct Page {
    /// The `next_after` of the previous page; absent for the first.
    pub after: Option<i64>,
    /// Reviews per page, 1–100. Default 25.
    pub limit: Option<i64>,
}

/// One page of the matches waiting for you.
#[derive(Debug, Serialize, ToSchema)]
pub struct MatchReviews {
    pub reviews: Vec<MatchReview>,
    /// Pass as `after` for the next page; absent on the last.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_after: Option<i64>,
}

// GET /api/v1/sanitize/match-reviews
/// Matches waiting for you.
///
/// MusicBrainz answers the lookup was not sure enough to apply: an album
/// whose closest edition holds too few of your titles, a track whose closest
/// recording has another length or a slightly different title. Nothing here
/// has touched a listen. Oldest first, a page at a time.
#[utoipa::path(
    get,
    path = "/api/v1/sanitize/match-reviews",
    tag = "Maintenance",
    params(Page),
    responses(
        (status = 200, description = "A page of reviews.", body = MatchReviews),
        (status = 401, response = Unauthorized),
    )
)]
async fn list_reviews(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Query(page): Query<Page>,
) -> Response {
    let limit = page.limit.unwrap_or(PAGE).clamp(1, 100);
    match state.db.match_reviews(user.user_id, page.after.unwrap_or(0), limit + 1).await {
        Ok(mut reviews) => {
            let next_after = (reviews.len() as i64 > limit).then(|| {
                reviews.truncate(limit as usize);
                reviews.last().map(|r| r.id).unwrap_or(0)
            });
            Json(MatchReviews { reviews, next_after }).into_response()
        }
        Err(e) => server_error(e),
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct Accept {
    /// The release (an album review) or recording (a track review) to use:
    /// one of the candidates' `mbid`, or any MusicBrainz id or musicbrainz.org
    /// link of that kind.
    #[schema(example = "https://musicbrainz.org/release/79457e73-1ea6-4dc4-bdf5-3a0f2bcd6f1e")]
    pub mbid: String,
}

/// What a hand fix wrote.
#[derive(Debug, Serialize, ToSchema)]
pub struct IdsSet {
    /// Undo it with `POST /api/v1/mbid-edits/{batch}/undo`.
    pub batch: String,
    /// Listens that got the IDs.
    pub set: u64,
    /// Listens whose title is not on the chosen release, left as they were.
    pub left: u64,
}

// POST /api/v1/sanitize/match-reviews/:id/accept
/// Use a candidate.
///
/// Writes the chosen release or recording onto your listens waiting on this
/// review, and nobody else's; their credits follow on the next pass. Undoable.
#[utoipa::path(
    post,
    path = "/api/v1/sanitize/match-reviews/{id}/accept",
    tag = "Maintenance",
    params(("id" = i64, Path)),
    request_body = Accept,
    responses(
        (status = 200, description = "Written.", body = IdsSet),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 404, response = NotFound),
        (status = 502, description = "MusicBrainz could not be asked for the release's tracklist.", body = ErrorResponse),
    )
)]
async fn accept_review(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<i64>,
    JsonObject(body): JsonObject<Accept>,
) -> Response {
    let review = match state.db.match_review(id).await {
        Ok(Some(r)) => r,
        Ok(None) => return err(StatusCode::NOT_FOUND, "No such review"),
        Err(e) => return server_error(e),
    };
    let mbid = match crate::matcher::mbid_from_input(&body.mbid, &review.kind) {
        Ok(m) => m,
        Err(why) => return err(StatusCode::BAD_REQUEST, why),
    };
    let label = format!(
        "Review: {}",
        review.album.as_deref().or(review.title.as_deref()).unwrap_or(&review.artist)
    );
    if review.kind == "release" {
        let release = match state.mb_client.fetch_release_tracks(&mbid).await {
            Ok(r) if !r.tracks.is_empty() => r,
            Ok(_) => {
                return err(
                    StatusCode::BAD_REQUEST,
                    "MusicBrainz has no tracklist for that release",
                )
            }
            Err(e) => return mb_unreachable(e),
        };
        let album = review.album.as_deref().unwrap_or_default();
        return match state
            .db
            .set_album_ids(user.user_id, &review.artist, album, &release, &label, true, &[])
            .await
        {
            Ok((batch, set, left)) => Json(IdsSet { batch, set, left }).into_response(),
            Err(e) => server_error(e),
        };
    }
    let release =
        review.candidates.iter().find(|c| c.mbid == mbid).and_then(|c| c.release_mbid.clone());
    match state
        .db
        .set_track_ids(
            user.user_id,
            &review.artist,
            review.title.as_deref().unwrap_or_default(),
            &mbid,
            release.as_deref(),
            &label,
        )
        .await
    {
        Ok((batch, set)) => Json(IdsSet { batch, set, left: 0 }).into_response(),
        Err(e) => server_error(e),
    }
}

/// What "none of these" did.
#[derive(Debug, Serialize, ToSchema)]
pub struct Dismissed {
    /// Album listens moved to "Not on MusicBrainz"; 0 for a track, which is
    /// only hidden from you.
    pub listens: u64,
}

// POST /api/v1/sanitize/match-reviews/:id/dismiss
/// None of these.
///
/// An album goes to "Not on MusicBrainz", where it can be added and looked up
/// again; a track's review is hidden from you. Your listens keep what your
/// sources sent.
#[utoipa::path(
    post,
    path = "/api/v1/sanitize/match-reviews/{id}/dismiss",
    tag = "Maintenance",
    params(("id" = i64, Path)),
    responses(
        (status = 200, description = "Dismissed.", body = Dismissed),
        (status = 401, response = Unauthorized),
        (status = 404, response = NotFound),
    )
)]
async fn dismiss_review(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<i64>,
) -> Response {
    let review = match state.db.match_review(id).await {
        Ok(Some(r)) => r,
        Ok(None) => return err(StatusCode::NOT_FOUND, "No such review"),
        Err(e) => return server_error(e),
    };
    match state.db.dismiss_match_review(user.user_id, &review).await {
        Ok(listens) => Json(Dismissed { listens }).into_response(),
        Err(e) => server_error(e),
    }
}

/// How widely a Look up searches (#163). Each stage is one MusicBrainz
/// search, run only when asked for; nothing found is applied without a pick.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LookupStage {
    /// The album and artist exactly as named.
    #[default]
    AsSent,
    /// The album without its edition tail ("(Deluxe Version)",
    /// "(Original Motion Picture Soundtrack)", "- Remastered 2011"): finds
    /// other editions, which may have other tracks.
    NoEdition,
    /// The album under its first credited artist alone.
    OneArtist,
    /// The album title with no artist at all.
    TitleOnly,
}

impl LookupStage {
    const ALL: [LookupStage; 4] = [
        LookupStage::AsSent,
        LookupStage::NoEdition,
        LookupStage::OneArtist,
        LookupStage::TitleOnly,
    ];
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct AlbumQuery {
    /// The album's artist as the Sanitiser lists it.
    #[param(example = "Victorious Cast", pattern = "\\S")]
    pub artist: String,
    #[param(example = "Victorious: Music from the Hit TV Show", pattern = "\\S")]
    pub album: String,
    /// Which search to run: `as_sent` (the default), `no_edition`,
    /// `one_artist` or `title_only`.
    #[param(inline)]
    pub stage: Option<LookupStage>,
}

/// Releases MusicBrainz offers for an album, best first.
#[derive(Debug, Serialize, ToSchema)]
pub struct ReleaseCandidates {
    /// The stage these came from.
    pub stage: LookupStage,
    pub candidates: Vec<ReviewCandidate>,
    /// Stages that would search differently for these names, widest last.
    /// A stage that would repeat this one's search is left out.
    pub next_stages: Vec<LookupStage>,
}

// GET /api/v1/sanitize/release-candidates
/// Look up an album's releases.
///
/// One MusicBrainz search per call, at the `stage` asked for: the album as
/// named (the default), then without its edition tail, then under its first
/// credited artist alone, then by title only. A wider stage runs only when
/// asked for, so other editions — which can have other tracks — are never
/// offered unasked; each candidate says how it differs ("another edition",
/// "credited to …"). Each carries what tells editions apart — date, country,
/// format, track count — and a score. Nothing is written.
#[utoipa::path(
    get,
    path = "/api/v1/sanitize/release-candidates",
    tag = "Maintenance",
    params(AlbumQuery),
    responses(
        (status = 200, description = "Candidates, best first; may be empty.", body = ReleaseCandidates),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 502, description = "MusicBrainz could not be asked.", body = ErrorResponse),
    )
)]
async fn release_candidates(
    State(state): State<Arc<AppState>>,
    _user: AuthUser,
    Query(q): Query<AlbumQuery>,
) -> Response {
    use crate::matcher::{credited, key, name_similarity, strip_decorations, SHOW};
    if q.artist.trim().is_empty() || q.album.trim().is_empty() {
        return err(StatusCode::BAD_REQUEST, "artist and album are required");
    }
    let stage = q.stage.unwrap_or_default();
    let core = strip_decorations(&q.album).0;
    let (album, artist) = stage_search(stage, &q.album, &q.artist);
    let next_stages = stages_after(stage, &q.album, &q.artist);
    let hits = match state.mb_client.search_releases(&album, &artist).await {
        Ok(h) => h,
        Err(e) => return mb_unreachable(e),
    };
    let mut candidates: Vec<ReviewCandidate> = hits
        .into_iter()
        .map(|h| {
            let title = name_similarity(&q.album, &h.title);
            let artist = credited(&q.artist)
                .iter()
                .map(|a| name_similarity(a, &h.artist))
                .fold(name_similarity(&q.artist, &h.artist), f64::max);
            let mut why = Vec::new();
            if key(&q.album) != key(&h.title) && key(&core) == key(&strip_decorations(&h.title).0) {
                why.push("another edition".to_string());
            } else if title < 0.97 {
                why.push("title differs".to_string());
            }
            if artist < 0.8 {
                why.push(format!("credited to {}", h.artist));
            }
            ReviewCandidate {
                mbid: h.id,
                title: h.title,
                artist: h.artist,
                album: None,
                release_mbid: None,
                date: h.date,
                country: h.country,
                format: h.format,
                track_count: h.track_count,
                length_secs: None,
                score: 0.6 * title + 0.4 * artist,
                why,
            }
        })
        .filter(|c| c.score >= SHOW || stage != LookupStage::AsSent)
        .collect();
    candidates.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
    candidates.truncate(12);
    Json(ReleaseCandidates { stage, candidates, next_stages }).into_response()
}

/// The album and artist one stage searches for.
fn stage_search(stage: LookupStage, album: &str, artist: &str) -> (String, String) {
    use crate::matcher::{credited, strip_decorations};
    match stage {
        LookupStage::AsSent => (album.into(), artist.into()),
        LookupStage::NoEdition => (strip_decorations(album).0, artist.into()),
        LookupStage::OneArtist => {
            (album.into(), credited(artist).into_iter().next().unwrap_or_else(|| artist.into()))
        }
        LookupStage::TitleOnly => (album.into(), String::new()),
    }
}

/// The wider stages still worth offering after `stage`: one whose search
/// would repeat an earlier one (no edition tail to drop, a single credited
/// artist) is left out.
fn stages_after(stage: LookupStage, album: &str, artist: &str) -> Vec<LookupStage> {
    use crate::matcher::key;
    let k = |s| {
        let (a, b) = stage_search(s, album, artist);
        (key(&a), key(&b))
    };
    let mut seen: Vec<(String, String)> =
        LookupStage::ALL.into_iter().take_while(|s| *s != stage).map(k).collect();
    seen.push(k(stage));
    LookupStage::ALL
        .into_iter()
        .skip_while(|s| *s != stage)
        .skip(1)
        .filter(|s| {
            let x = k(*s);
            let new = !seen.contains(&x);
            seen.push(x);
            new
        })
        .collect()
}

#[cfg(test)]
mod stage_tests {
    use super::*;

    #[test]
    fn each_stage_searches_once_and_repeats_are_left_out() {
        use LookupStage::*;
        let (a, b) = ("Planet Pit (Deluxe Version)", "Pitbull feat. Ne-Yo");
        assert_eq!(stages_after(AsSent, a, b), vec![NoEdition, OneArtist, TitleOnly]);
        assert_eq!(stage_search(NoEdition, a, b).0, "Planet Pit");
        assert_eq!(stage_search(OneArtist, a, b).1, "Pitbull");
        assert_eq!(stage_search(TitleOnly, a, b).1, "");
        // No tail to drop and one artist: only the title-only stage is new.
        assert_eq!(stages_after(AsSent, "Abbey Road", "The Beatles"), vec![TitleOnly]);
        assert_eq!(stages_after(TitleOnly, a, b), Vec::<LookupStage>::new());
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct AlbumIds {
    /// The album's artist as the Sanitiser lists it (its filed-under artist).
    pub artist: String,
    pub album: String,
    /// The release: a MusicBrainz id, or a musicbrainz.org release link. A
    /// link to a recording, release group or artist is refused.
    #[schema(
        example = "https://musicbrainz.org/release/79457e73-1ea6-4dc4-bdf5-3a0f2bcd6f1e",
        pattern = "^([0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}|(https?://)?([a-z]+\\.)?musicbrainz\\.org/release/[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}([/?#].*)?)$"
    )]
    pub release: String,
    /// Titles paired with a track of the release by hand, for a title the
    /// match can't place ("(From …)" tails, translations). Each `recording`
    /// must be one of the release's tracks, or the request is refused.
    #[serde(default)]
    pub pairs: Vec<TrackPair>,
}

/// One title paired with one of the release's tracks.
#[derive(Debug, Deserialize, ToSchema)]
pub struct TrackPair {
    pub title: String,
    /// The recording MBID of the release track it is.
    pub recording: String,
}

/// One track of the chosen release, for pairing by hand.
#[derive(Debug, Serialize, ToSchema)]
pub struct ReleaseTrackChoice {
    pub title: String,
    pub recording: String,
}

/// The pairs as the database takes them, every recording checked against
/// the release: a pairing can't put a recording the release doesn't have.
fn hand_pairs(
    pairs: &[TrackPair],
    release: &crate::musicbrainz::ReleaseTracks,
) -> Result<Vec<(String, String)>, String> {
    pairs
        .iter()
        .map(|p| {
            if p.title.trim().is_empty() {
                return Err("pairs: a title is empty".to_string());
            }
            if !release.tracks.iter().any(|t| t.recording == p.recording) {
                return Err(format!("pairs: {} is not a track of this release", p.recording));
            }
            Ok((p.title.clone(), p.recording.clone()))
        })
        .collect()
}

/// The release as MusicBrainz names it.
#[derive(Debug, Serialize, ToSchema)]
pub struct ReleaseSummary {
    pub mbid: String,
    pub title: String,
    pub artist: String,
    pub tracks: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release_group: Option<String>,
}

/// What Fix IDs would do. Nothing has changed yet.
#[derive(Debug, Serialize, ToSchema)]
pub struct AlbumIdsPreview {
    pub release: ReleaseSummary,
    /// Each title of the album, most played first, with the recording it
    /// would get (absent: not on this release, left alone).
    pub tracks: Vec<TrackPlan>,
    /// The release's own tracklist, for pairing a title by hand.
    pub release_tracks: Vec<ReleaseTrackChoice>,
    /// Listens that would get IDs.
    pub would_set: i64,
    /// Listens left as they are.
    pub would_leave: i64,
}

async fn release_for(
    state: &AppState,
    sent: &str,
) -> Result<crate::musicbrainz::ReleaseTracks, Response> {
    let mbid = crate::matcher::mbid_from_input(sent, "release")
        .map_err(|why| err(StatusCode::BAD_REQUEST, format!("release: {why}")))?;
    match state.mb_client.fetch_release_tracks(&mbid).await {
        Ok(r) if !r.tracks.is_empty() => Ok(r),
        Ok(_) => Err(err(StatusCode::BAD_REQUEST, "MusicBrainz has no tracklist for that release")),
        Err(e) => Err(mb_unreachable(e)),
    }
}

// POST /api/v1/sanitize/album-ids/preview
/// Preview Fix IDs.
///
/// Reads the release's tracklist and shows, title by title, which of your
/// listens of this album would get which recording. Writes nothing.
#[utoipa::path(
    post,
    path = "/api/v1/sanitize/album-ids/preview",
    tag = "Maintenance",
    request_body = AlbumIds,
    responses(
        (status = 200, description = "What would change.", body = AlbumIdsPreview),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 502, description = "MusicBrainz could not be asked.", body = ErrorResponse),
    )
)]
async fn preview_album_ids(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    JsonObject(body): JsonObject<AlbumIds>,
) -> Response {
    let release = match release_for(&state, &body.release).await {
        Ok(r) => r,
        Err(resp) => return resp,
    };
    let pairs = match hand_pairs(&body.pairs, &release) {
        Ok(p) => p,
        Err(why) => return err(StatusCode::BAD_REQUEST, why),
    };
    let tracks = match state
        .db
        .plan_album_ids(user.user_id, &body.artist, &body.album, &release, &pairs)
        .await
    {
        Ok(t) => t,
        Err(e) => return server_error(e),
    };
    let would_set = tracks.iter().filter(|t| t.recording.is_some()).map(|t| t.plays).sum();
    let would_leave = tracks.iter().filter(|t| t.recording.is_none()).map(|t| t.plays).sum();
    Json(AlbumIdsPreview {
        release: ReleaseSummary {
            mbid: release.id.clone(),
            title: release.info.title.clone(),
            artist: release.info.display(),
            tracks: release.tracks.len(),
            release_group: release.info.release_group.clone(),
        },
        tracks,
        release_tracks: release
            .tracks
            .iter()
            .map(|t| ReleaseTrackChoice { title: t.title.clone(), recording: t.recording.clone() })
            .collect(),
        would_set,
        would_leave,
    })
    .into_response()
}

// POST /api/v1/sanitize/album-ids
/// Fix IDs.
///
/// Puts the release on your listens of this album: each listen whose title is
/// on its tracklist gets the release, its release group and the recording,
/// replacing what it had; credits and the album artist follow on the next
/// pass. Titles not on the release are left alone. Preview first with
/// `/api/v1/sanitize/album-ids/preview`; undo with the returned batch.
#[utoipa::path(
    post,
    path = "/api/v1/sanitize/album-ids",
    tag = "Maintenance",
    request_body = AlbumIds,
    responses(
        (status = 200, description = "Written.", body = IdsSet),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 502, description = "MusicBrainz could not be asked.", body = ErrorResponse),
    )
)]
async fn set_album_ids(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    JsonObject(body): JsonObject<AlbumIds>,
) -> Response {
    let release = match release_for(&state, &body.release).await {
        Ok(r) => r,
        Err(resp) => return resp,
    };
    let pairs = match hand_pairs(&body.pairs, &release) {
        Ok(p) => p,
        Err(why) => return err(StatusCode::BAD_REQUEST, why),
    };
    let label = format!("Fix IDs: {}", body.album.trim());
    match state
        .db
        .set_album_ids(user.user_id, &body.artist, &body.album, &release, &label, false, &pairs)
        .await
    {
        Ok((batch, set, left)) => Json(IdsSet { batch, set, left }).into_response(),
        Err(e) => server_error(e),
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct EditBatches {
    pub batches: Vec<EditBatch>,
}

// GET /api/v1/mbid-edits
/// Recent ID fixes.
///
/// Every Fix IDs, pasted release and accepted review, newest first, with how
/// many listens each touched. The last 50.
#[utoipa::path(
    get,
    path = "/api/v1/mbid-edits",
    tag = "Maintenance",
    responses(
        (status = 200, description = "Batches, newest first.", body = EditBatches),
        (status = 401, response = Unauthorized),
    )
)]
async fn list_batches(State(state): State<Arc<AppState>>, user: AuthUser) -> Response {
    match state.db.mbid_edit_batches(user.user_id, 50).await {
        Ok(batches) => Json(EditBatches { batches }).into_response(),
        Err(e) => server_error(e),
    }
}

// POST /api/v1/mbid-edits/:batch/undo
/// Undo an ID fix.
///
/// Puts every listen of the batch back exactly as it was — IDs, credits,
/// album artist and artist rows, including what a credit pass filed from the
/// new IDs since. A listen whose IDs changed again after the fix is left
/// alone and counted in `changed_since`.
#[utoipa::path(
    post,
    path = "/api/v1/mbid-edits/{batch}/undo",
    tag = "Maintenance",
    params(("batch" = String, Path)),
    responses(
        (status = 200, description = "Undone.", body = Undone),
        (status = 401, response = Unauthorized),
        (status = 404, description = "No such batch of yours, or it was already undone.", body = ErrorResponse),
    )
)]
async fn undo_batch(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(batch): Path<String>,
) -> Response {
    match state.db.undo_mbid_batch(user.user_id, &batch).await {
        Ok(Some(u)) => Json(u).into_response(),
        Ok(None) => err(StatusCode::NOT_FOUND, "No such fix, or it was already undone"),
        Err(e) => server_error(e),
    }
}

#[derive(utoipa::OpenApi)]
#[openapi(paths(
    list_reviews,
    accept_review,
    dismiss_review,
    release_candidates,
    preview_album_ids,
    set_album_ids,
    list_batches,
    undo_batch
))]
pub struct Api;

pub fn create_matching_router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/v1/sanitize/match-reviews", get(list_reviews))
        .route("/api/v1/sanitize/match-reviews/:id/accept", post(accept_review))
        .route("/api/v1/sanitize/match-reviews/:id/dismiss", post(dismiss_review))
        .route("/api/v1/sanitize/release-candidates", get(release_candidates))
        .route("/api/v1/sanitize/album-ids/preview", post(preview_album_ids))
        .route("/api/v1/sanitize/album-ids", post(set_album_ids))
        .route("/api/v1/mbid-edits", get(list_batches))
        .route("/api/v1/mbid-edits/:batch/undo", post(undo_batch))
}
