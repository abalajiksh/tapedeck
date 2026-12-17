//! Recording feedback (#153): ListenBrainz's `recording-feedback`, and the
//! deck's love / hate buttons. The rules live in `db::feedback`: 1 is a love,
//! -1 a hate that is stored and nothing else, 0 clears both.

use axum::{
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Json, Response},
    routing::post,
    Router,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use utoipa::ToSchema;

use super::auth::{ReadAuth, WriteAuth};
use super::models::{ErrorResponse, OkResponse};
use super::AppState;
use crate::logging::OrWarn;
use crate::server::JsonObject;

fn err(code: StatusCode, msg: impl Into<String>) -> Response {
    (code, Json(ErrorResponse { code: code.as_u16(), error: msg.into() })).into_response()
}

/// Mirror a love outward the way a heart does: recordings only, spawned.
fn mirror_love(state: &AppState, user_id: i64, entity_id: i64, loved: bool) {
    let (db, url) = (state.db.clone(), state.listenbrainz_url.clone());
    tokio::spawn(async move {
        let Some(e) = db.get_entity(entity_id).await.or_warn("feedback: get_entity").flatten()
        else {
            return;
        };
        if e.kind != "recording" {
            return;
        }
        let sinks = crate::sinks::sinks_for_user(&db, user_id, &url)
            .await
            .or_warn("feedback: sinks_for_user")
            .unwrap_or_default();
        crate::sinks::submit_love(&sinks, &e.artist_name, &e.name, e.mbid.as_deref(), loved).await;
    });
}

fn score_of(raw: i64) -> Option<i8> {
    matches!(raw, -1..=1).then_some(raw as i8)
}

/// ListenBrainz's recording feedback.
#[derive(Deserialize, ToSchema)]
pub struct RecordingFeedback {
    /// The recording, by MusicBrainz id.
    pub recording_mbid: Option<String>,
    /// ListenBrainz's own id for a submitted recording. Accepted and stored,
    /// but Tapedeck has no MSIDs, so feedback by MSID alone never attaches to
    /// anything here.
    pub recording_msid: Option<String>,
    /// 1 love, 0 clear, -1 hate.
    #[schema(minimum = -1, maximum = 1)]
    pub score: i64,
}

// The ListenBrainz Core API's POST /1/feedback/recording-feedback. The GET
// feedback endpoints are not implemented and fall through to the JSON 404.
/// Love, hate or clear a recording, ListenBrainz-style.
///
/// Scope: `write` — a `submit` token is not enough, since this changes what
/// is stored about you rather than adding a listen.
///
/// `score` 1 is a **love**, the same love a heart sets: it shows in Loved and
/// is mirrored to Last.fm and ListenBrainz. -1 is a **hate**, which is stored
/// and does nothing else. 0 clears either.
///
/// Give `recording_mbid`, `recording_msid` or both. A recording no listen of
/// yours carries yet is kept and attached once one does. An MSID alone never
/// attaches: Tapedeck has no equivalent.
#[utoipa::path(
    post,
    path = "/1/feedback/recording-feedback",
    tag = "ListenBrainz",
    security(("apiToken" = ["write"]), ("sessionCookie" = [])),
    request_body = RecordingFeedback,
    responses(
        (status = 200, description = "Stored.", body = OkResponse),
        (status = 400, response = crate::openapi::BadRequest),
        (status = 401, response = crate::openapi::Unauthorized),
        (status = 403, response = crate::openapi::Forbidden),
    )
)]
pub async fn recording_feedback(
    State(state): State<Arc<AppState>>,
    WriteAuth { user }: WriteAuth,
    JsonObject(body): JsonObject<RecordingFeedback>,
) -> Response {
    let Some(score) = score_of(body.score) else {
        return err(StatusCode::BAD_REQUEST, "score must be 1, 0 or -1");
    };
    let blank = |s: &Option<String>| {
        s.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
    };
    let (mbid, msid) = (blank(&body.recording_mbid), blank(&body.recording_msid));
    if mbid.is_none() && msid.is_none() {
        return err(StatusCode::BAD_REQUEST, "recording_mbid or recording_msid is required");
    }
    for (name, v) in [("recording_mbid", &mbid), ("recording_msid", &msid)] {
        if v.as_deref().is_some_and(|v| !crate::musicbrainz::is_mbid(v)) {
            return err(StatusCode::BAD_REQUEST, format!("{name} must be a UUID"));
        }
    }
    match state
        .db
        .apply_feedback(user.user_id, None, mbid.as_deref(), msid.as_deref(), score, "listenbrainz")
        .await
    {
        Ok(applied) => {
            if let (Some(e), Some(loved)) = (applied.entity_id, applied.love_changed) {
                mirror_love(&state, user.user_id, e, loved);
            }
            (StatusCode::OK, OkResponse::new("ok")).into_response()
        }
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

/// The deck's feedback, as it stands.
#[derive(Serialize, ToSchema)]
pub struct DeckFeedback {
    /// Something is playing.
    pub playing: bool,
    /// 1 loved, -1 hated, 0 neither. 0 when nothing is playing.
    pub score: i8,
    /// The recording, once anything has been said about it.
    pub entity_id: Option<i64>,
    pub title: Option<String>,
    pub artist: Option<String>,
}

/// A score for what is playing.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct DeckScore {
    /// 1 love, 0 clear, -1 hate.
    #[schema(minimum = -1, maximum = 1)]
    pub score: i64,
}

/// What you have said about the track on the deck.
///
/// Scope: `read`. Reading creates nothing.
#[utoipa::path(
    get,
    path = "/api/v1/now-playing/feedback",
    tag = "Listens",
    security(("apiToken" = ["read"]), ("sessionCookie" = [])),
    responses(
        (status = 200, description = "OK — `playing: false` when the deck is empty.", body = DeckFeedback),
        (status = 401, response = crate::openapi::Unauthorized),
        (status = 403, response = crate::openapi::Forbidden),
    )
)]
pub async fn deck_feedback(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
) -> Response {
    let Some((np, _)) = state.now_playing.get(user.user_id) else {
        return Json(DeckFeedback {
            playing: false,
            score: 0,
            entity_id: None,
            title: None,
            artist: None,
        })
        .into_response();
    };
    let entity = state
        .db
        .find_entity("recording", &np.title, Some(&np.artist))
        .await
        .or_warn("deck_feedback: find_entity")
        .flatten()
        // `find_entity` falls back to the name alone; that is someone else's song.
        .filter(|e| e.artist_name.eq_ignore_ascii_case(np.artist.trim()));
    // The answer is this score: a failed read is a 500, never "neither".
    let score = match &entity {
        Some(e) => match state.db.feedback_score(user.user_id, e.id).await {
            Ok(s) => s,
            Err(e) => return super::read_failed("your feedback", &e).into_response(),
        },
        None => 0,
    };
    Json(DeckFeedback {
        playing: true,
        score,
        entity_id: entity.map(|e| e.id),
        title: Some(np.title),
        artist: Some(np.artist),
    })
    .into_response()
}

/// Love, hate or clear the track on the deck.
///
/// Scope: `write`. The same love a heart sets, mirrored outward the same
/// way; a hate is stored and does nothing else. The deck knows names, not
/// MusicBrainz ids: the feedback is tied to the recording's MBID once the
/// listen is enriched. **409** when nothing is playing.
#[utoipa::path(
    post,
    path = "/api/v1/now-playing/feedback",
    tag = "Listens",
    security(("apiToken" = ["write"]), ("sessionCookie" = [])),
    request_body = DeckScore,
    responses(
        (status = 200, description = "Stored.", body = DeckFeedback),
        (status = 400, response = crate::openapi::BadRequest),
        (status = 401, response = crate::openapi::Unauthorized),
        (status = 403, response = crate::openapi::Forbidden),
        (status = 409, description = "Nothing is playing.", body = ErrorResponse),
    )
)]
pub async fn set_deck_feedback(
    State(state): State<Arc<AppState>>,
    WriteAuth { user }: WriteAuth,
    JsonObject(body): JsonObject<DeckScore>,
) -> Response {
    let Some(score) = score_of(body.score) else {
        return err(StatusCode::BAD_REQUEST, "score must be 1, 0 or -1");
    };
    let Some((np, _)) = state.now_playing.get(user.user_id) else {
        return err(StatusCode::CONFLICT, "Nothing is playing");
    };
    let entity = match state.db.upsert_entity("recording", &np.title, &np.artist, None).await {
        Ok(id) => id,
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    match state
        .db
        .apply_feedback(user.user_id, Some(entity), None, None, score, "now-playing")
        .await
    {
        Ok(applied) => {
            if let Some(loved) = applied.love_changed {
                mirror_love(&state, user.user_id, entity, loved);
            }
            Json(DeckFeedback {
                playing: true,
                score,
                entity_id: Some(entity),
                title: Some(np.title),
                artist: Some(np.artist),
            })
            .into_response()
        }
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

/// The tracks and albums marked "not for me".
#[derive(Serialize, ToSchema)]
pub struct NotForMeList {
    pub items: Vec<crate::db::NotForMe>,
}

/// Mark a track or an album "not for me", or take the mark back.
#[derive(Deserialize, ToSchema)]
pub struct NotForMeRequest {
    #[serde(flatten)]
    pub target: super::notes::TargetSpec,
    /// Omitted means "mark it"; `false` takes the mark back.
    pub not_for_me: Option<bool>,
}

/// What a mark did.
#[derive(Serialize, ToSchema)]
pub struct NotForMeSet {
    pub entity_id: i64,
    pub not_for_me: bool,
    /// The love it took back, when there was one.
    pub unloved: bool,
}

/// Every track and album marked "not for me".
///
/// Scope: `read` *(since v0.140)*. Newest first. A mark is stored and does
/// nothing else: nothing is hidden, ranked down or forwarded.
#[utoipa::path(
    get,
    path = "/api/v1/not-for-me",
    tag = "Loves",
    security(("sessionCookie" = []), ("apiToken" = ["read"])),
    responses(
        (status = 200, description = "OK.", body = NotForMeList),
        (status = 401, response = crate::openapi::Unauthorized),
        (status = 403, response = crate::openapi::Forbidden),
    )
)]
pub async fn list_not_for_me(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
) -> Response {
    match state.db.not_for_me(user.user_id).await {
        Ok(items) => Json(NotForMeList { items }).into_response(),
        Err(e) => super::read_failed("what you marked not for me", &e).into_response(),
    }
}

/// Mark a track or an album "not for me", or take the mark back.
///
/// Scope: `write` *(since v0.140)*. The same mark as the deck's thumbs-down,
/// for an album as well as a track. One standing answer: marking something
/// takes back its love (mirrored outward for a track, as un-loving is), and
/// loving it later takes the mark back. Artists can't be marked.
#[utoipa::path(
    post,
    path = "/api/v1/not-for-me",
    tag = "Loves",
    security(("sessionCookie" = []), ("apiToken" = ["write"])),
    request_body = NotForMeRequest,
    responses(
        (status = 200, description = "Stored.", body = NotForMeSet),
        (status = 400, response = crate::openapi::BadRequest),
        (status = 401, response = crate::openapi::Unauthorized),
        (status = 403, response = crate::openapi::Forbidden),
        (status = 404, description = "No such entity.", body = ErrorResponse),
    )
)]
pub async fn set_not_for_me(
    State(state): State<Arc<AppState>>,
    WriteAuth { user }: WriteAuth,
    JsonObject(body): JsonObject<NotForMeRequest>,
) -> Response {
    let entity_id = match super::notes::resolve_target(&state.db, user.user_id, &body.target).await
    {
        Ok(crate::db::NoteTarget::Entity(id)) => id,
        Ok(_) => return err(StatusCode::BAD_REQUEST, "Mark a track or an album"),
        Err(msg) => return super::notes::target_refused(msg),
    };
    let kind = match state.db.get_entity(entity_id).await {
        Ok(Some(e)) => e.kind,
        Ok(None) => return err(StatusCode::NOT_FOUND, "No such entity"),
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    if kind != "recording" && kind != "release" {
        return err(StatusCode::BAD_REQUEST, "Only a track or an album can be not for you");
    }
    let mark = body.not_for_me.unwrap_or(true);
    // Taking a mark back must not take a love with it: 0 clears both, so
    // clear only when it is the mark that stands.
    if !mark {
        match state.db.feedback_score(user.user_id, entity_id).await {
            Ok(-1) => {}
            Ok(_) => {
                return Json(NotForMeSet { entity_id, not_for_me: false, unloved: false })
                    .into_response()
            }
            Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        }
    }
    match state
        .db
        .apply_feedback(user.user_id, Some(entity_id), None, None, if mark { -1 } else { 0 }, "web")
        .await
    {
        Ok(applied) => {
            let unloved = applied.love_changed == Some(false);
            if unloved {
                mirror_love(&state, user.user_id, entity_id, false);
            }
            Json(NotForMeSet { entity_id, not_for_me: mark, unloved }).into_response()
        }
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

#[derive(utoipa::OpenApi)]
#[openapi(paths(
    recording_feedback,
    deck_feedback,
    set_deck_feedback,
    list_not_for_me,
    set_not_for_me
))]
pub struct Api;

pub fn create_feedback_router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/1/feedback/recording-feedback", post(recording_feedback))
        .route(
            "/api/v1/now-playing/feedback",
            axum::routing::get(deck_feedback).post(set_deck_feedback),
        )
        .route("/api/v1/not-for-me", axum::routing::get(list_not_for_me).post(set_not_for_me))
}
