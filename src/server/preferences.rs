use crate::logging::OrWarn;
use crate::server::JsonObject;
use axum::{
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Json},
    routing::get,
    Router,
};
use std::sync::Arc;

use super::auth::{AuthUser, IngestAuth};
use super::models::ErrorResponse;
use super::AppState;
use crate::models::ScrobbleThreshold;
use crate::openapi::{BadRequest, Unauthorized};
use serde::Serialize;
use utoipa::openapi::schema::{
    AdditionalProperties, ArrayBuilder, KnownFormat, ObjectBuilder, Schema, SchemaFormat, Type,
};
use utoipa::openapi::RefOr;
use utoipa::ToSchema;

/// Your stored settings: a free-form object the web UI keeps its choices in.
///
/// `{pinned, hidden}`, each a list of `H1`–`H14`, and nothing else.
fn headlines(b: ObjectBuilder) -> ObjectBuilder {
    let ids = || {
        ArrayBuilder::new().items(
            ObjectBuilder::new()
                .schema_type(Type::String)
                .pattern(Some("^H([1-9]|1[0-4])$"))
                .build(),
        )
    };
    b.property("pinned", ids())
        .property("hidden", ids())
        .additional_properties(Some(AdditionalProperties::FreeForm(false)))
}

fn scoring(b: ObjectBuilder) -> ObjectBuilder {
    let multiplier =
        || ObjectBuilder::new().schema_type(Type::Number).minimum(Some(0.5)).maximum(Some(1.0));
    b.property("count_analog", ObjectBuilder::new().schema_type(Type::Boolean))
        .property("vinyl", multiplier())
        .property("cassette", multiplier())
        .additional_properties(Some(AdditionalProperties::FreeForm(false)))
}

/// Genuinely schemaless storage, so this is described by hand rather than
/// derived — these are the keys the **server** reads; anything else is the
/// UI's own and is kept verbatim.
pub struct Preferences;

impl utoipa::PartialSchema for Preferences {
    fn schema() -> RefOr<Schema> {
        let prop = |t: Type, d: &str| {
            let whole = matches!(t, Type::Integer);
            let b = ObjectBuilder::new().schema_type(t).description(Some(d));
            // `mistyped_key` refuses a number too large to be one.
            if whole {
                b.format(Some(SchemaFormat::KnownFormat(KnownFormat::Int64)))
            } else {
                b
            }
        };
        ObjectBuilder::new()
            .schema_type(Type::Object)
            .description(Some(
                "Free-form. The keys below are the ones the server reads; any other key \
                 is the web UI's own and is stored verbatim.",
            ))
            .property(
                "timezone",
                prop(
                    Type::String,
                    "An IANA region, e.g. `Europe/Berlin` — never a fixed abbreviation like `CET`. \
                     Decides \"today\", the heatmap and every calendar bucket. UTC when unset.",
                ),
            )
            .property(
                "credit_primary",
                prop(
                    Type::String,
                    "Who a classical listen is filed under when MusicBrainz names both the \
                     performers and the work's composer: `performer` (the default) or \
                     `composer`. Only reorders who is credited; changing it re-files the \
                     MusicBrainz-credited listens in the background.",
                )
                .pattern(Some("^(performer|composer)$")),
            )
            .property(
                "artist_names",
                prop(
                    Type::String,
                    "Which name an artist known by several is shown under (#154): `english` \
                     (the default — MusicBrainz's English name, else the spelling you played \
                     most) or `original` (MusicBrainz's own name, e.g. 이문세). Changing it \
                     re-files those credits in the background.",
                )
                .pattern(Some("^(english|original)$")),
            )
            .property(
                "split_classical",
                prop(
                    Type::Boolean,
                    "Keep classical out of Top Charts and rank it in the Classical tab instead. \
                     `true` when unset. Statistics, Dashboard and Reports always count everything.",
                ),
            )
            .property(
                "split_scores",
                prop(
                    Type::Boolean,
                    "Keep film, game and TV score, and ambient, out of Top Charts and in the Scores & \
                     Ambient tab. `true` when unset. Songs from soundtracks always stay in Top Charts.",
                ),
            )
            .property(
                "week_start",
                prop(Type::Integer, "First day of the week, 0 = Sunday … 6 = Saturday. Monday (1) when unset."),
            )
            .property(
                "scrobble_threshold_percent",
                prop(Type::Number, "When a listen counts: this share of the track, 5–100. Read the clamped value from `GET /api/v1/scrobble-settings`."),
            )
            .property(
                "scrobble_threshold_secs",
                prop(Type::Integer, "…or this many seconds, whichever comes first, 10–3600."),
            )
            .property(
                "forward_short_tracks",
                prop(
                    Type::Boolean,
                    "Forward listens of tracks 30 seconds or shorter to Last.fm, ListenBrainz \
                     and Libre.fm. `false` when unset: such a listen is counted here but stored \
                     only, as Last.fm scrobbles a track only when it is longer than 30 seconds.",
                ),
            )
            .property(
                "rating_scale",
                prop(Type::String, "The scale `rating_love_threshold` is written on. Set by `POST /api/v1/ratings/apply`."),
            )
            .property(
                "rating_love_threshold",
                prop(Type::Number, "The media-server rating at or above which a track counts as loved, on `rating_scale`."),
            )
            .property(
                "rating_love_starred",
                prop(Type::Boolean, "Whether a starred (favourited) item counts as loved whatever its rating. True when unset."),
            )
            .property(
                "lyrics_indic_style",
                prop(Type::String, "How Indian scripts are romanized in the lyrics reader: `readable` (lyric-site spelling, the default) or `iso` (ISO 15919)."),
            )
            .property(
                "lyrics_cyrillic_style",
                prop(Type::String, "How Russian is romanized in the lyrics reader: `readable` (Wikipedia's spelling, the default) or `iso` (ISO 9)."),
            )
            .property(
                "lyrics_macrons",
                prop(Type::Boolean, "Romanized Japanese with macrons (Tōkyō) rather than spelled out (toukyou). False when unset."),
            )
            .property(
                "lyrics_view",
                prop(Type::String, "`original`, `romanized` or `both` — what the reader, deck strip and notes show for a lyric that is romanized. The web UI's."),
            )
            .property(
                "session_gap_secs",
                prop(
                    Type::Integer,
                    "Seconds of silence that start a new listening session, 300–14400. 1800 (30 \
                     minutes) when unset. Changing it regroups your history in the background; \
                     merges, splits, names and notes are kept. Preview a value first with \
                     `GET /api/v1/sessions/gap-preview`.",
                )
                .minimum(Some(300))
                .maximum(Some(14_400)),
            )
            .property(
                "session_baseline_days",
                prop(
                    Type::Integer,
                    "Days of history before a session that its statistics compare it with \
                     (the trailing window), 7–365. 30 when unset. Changing it recomputes every \
                     session's statistics in the background.",
                )
                .minimum(Some(7))
                .maximum(Some(365)),
            )
            .property(
                "session_baseline_joint",
                prop(
                    Type::Boolean,
                    "Whether listens from a Shared Spool count in the baselines later \
                     sessions are compared with. False when unset: a friend's picks are not \
                     your own drift. Changing it recomputes every session's statistics in \
                     the background.",
                ),
            )
            .property(
                "scoring",
                scoring(prop(
                    Type::Object,
                    "How analog listens are scored (#162): `{\"count_analog\": false, \
                     \"vinyl\": 0.9, \"cassette\": 0.75}`. With `count_analog` off (the \
                     default) vinyl and cassette listens have no score and sit in their own \
                     Analog bucket; on, they score 100 × their multiplier (0.5–1.0). \
                     Changing it re-scores your history in the background.",
                )),
            )
            .property(
                "session_headlines",
                headlines(prop(
                    Type::Object,
                    "Session headline templates to pin or hide: `{\"pinned\": [\"H4\"], \
                     \"hidden\": [\"H6\"]}`, ids `H1`–`H14`. Pinned ones come first in the \
                     order given, hidden ones never show; both apply before the five-headline \
                     cut. Unset shows the default order.",
                )),
            )
            .property(
                "theme",
                prop(Type::String, "`light`, `dark` or `system`. The web UI's."),
            )
            .additional_properties(Some(AdditionalProperties::FreeForm(true)))
            .into()
    }
}

impl ToSchema for Preferences {}

/// The first key of a preferences patch whose value is not the JSON type the
/// published schema gives it, with that type's name.
///
/// The blob is free-form and merged as sent, so without this
/// `"credit_primary": {}` was stored and every later `GET` served a value the
/// spec says cannot be there (#114). The types are read from
/// [`Preferences::schema`] itself, so a key added there is checked too. Keys
/// the schema does not list are the UI's own and stay free-form.
fn mistyped_key(
    patch: &serde_json::Map<String, serde_json::Value>,
) -> Option<(String, &'static str)> {
    use utoipa::openapi::schema::SchemaType;
    use utoipa::PartialSchema;
    let RefOr::T(Schema::Object(schema)) = Preferences::schema() else { return None };
    for (key, value) in patch {
        let Some(RefOr::T(Schema::Object(prop))) = schema.properties.get(key) else { continue };
        let SchemaType::Type(want) = &prop.schema_type else { continue };
        let (fits, name) = match want {
            Type::String => (value.is_string(), "a string"),
            Type::Boolean => (value.is_boolean(), "true or false"),
            Type::Integer => (value.is_i64(), "a whole number"),
            Type::Number => (value.is_number(), "a number"),
            _ => continue,
        };
        if !fits {
            return Some((key.clone(), name));
        }
    }
    None
}

/// When a listen counts, as the server applies it.
#[derive(Serialize, ToSchema)]
pub struct ScrobbleSettings {
    /// Share of the track that must have played, 0.05–1.0. This is the number
    /// the server multiplies the duration by.
    pub fraction: f64,
    /// `fraction` as a percentage, which is how the setting is worded.
    pub percent: f64,
    /// Seconds after which it counts regardless of the fraction.
    pub after_secs: u64,
    /// Always `either` — **whichever comes first.** Stated rather than implied:
    /// a client reading the two as an AND scrobbles a long track hours late
    /// and a short one never.
    #[schema(example = "either")]
    pub rule: &'static str,
    /// What applies when the track's length is unknown — the fraction is
    /// unanswerable, so the flat number is the only rule left. Equal to
    /// `after_secs`; named separately so a client does not invent its own
    /// answer for that case.
    pub no_duration_after_secs: u64,
    /// `user` or `default`: whether the listener chose these numbers or
    /// inherited them, so a settings screen can say which.
    pub source: &'static str,
    /// The instance default, for showing what "standard" is.
    pub default_percent: f64,
    /// The instance default, for showing what "standard" is.
    pub default_after_secs: u64,
}

// GET /api/v1/preferences → the session user's stored settings object.
/// User preferences.
///
/// Session-only.
#[utoipa::path(
    get,
    path = "/api/v1/preferences",
    tag = "Settings",
    responses(
        (status = 200, description = "OK.", body = Preferences),
        (status = 401, response = Unauthorized),
    )
)]
async fn get_preferences(State(state): State<Arc<AppState>>, user: AuthUser) -> impl IntoResponse {
    match state.db.get_preferences(user.user_id).await {
        Ok(prefs) => (StatusCode::OK, Json(prefs)).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { code: 500, error: e.to_string() }),
        )
            .into_response(),
    }
}

// PUT /api/v1/preferences — shallow-merges the body into stored settings
// (e.g. `{ "theme": "dark" }`). Returns the merged object.
/// Update preferences.
///
/// Session-only. A **shallow merge**: the keys sent replace the stored ones,
/// omitted keys are left alone, and the merged object comes back.
///
/// `timezone` must be an **IANA region**, not a fixed abbreviation. The
/// region carries the DST rules — `Europe/Berlin` *is* CET in winter and
/// CEST in summer, switching on the right dates by itself, and a region
/// with no summer time never shifts. Storing `CET` would freeze the offset
/// and put half a European year an hour out, silently: listens would still
/// store correctly and only "today", the hour-of-day heatmap and the
/// trajectory buckets would be wrong.
#[utoipa::path(
    put,
    path = "/api/v1/preferences",
    tag = "Settings",
    request_body = Preferences,
    responses(
        (status = 200, description = "Saved. The whole merged object.", body = Preferences),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
    )
)]
async fn put_preferences(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    JsonObject(body): JsonObject<serde_json::Value>,
) -> impl IntoResponse {
    if let Some((key, want)) = body.as_object().and_then(mistyped_key) {
        return (
            StatusCode::BAD_REQUEST,
            Json(ErrorResponse { code: 400, error: format!("{key} must be {want}") }),
        )
            .into_response();
    }
    // The one preference the credits backfill reads per listen lives on
    // `users` as well, and changing it requeues what it decided.
    if let Some(v) = body.get("credit_primary").and_then(|v| v.as_str()) {
        if v != "performer" && v != "composer" {
            return (
                StatusCode::BAD_REQUEST,
                Json(ErrorResponse {
                    code: 400,
                    error: "credit_primary is `performer` or `composer`".into(),
                }),
            )
                .into_response();
        }
        let current = state
            .db
            .credit_primary(user.user_id)
            .await
            .or_warn("put_preferences: credit_primary")
            .unwrap_or_default();
        if current != v {
            if let Err(e) = state.db.set_credit_primary(user.user_id, v).await {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(ErrorResponse { code: 500, error: e.to_string() }),
                )
                    .into_response();
            }
        }
    }
    // The name an artist with several is shown under (#154): a change
    // re-files those credits, in the background (a whole history can be
    // many statements).
    let mut rename = false;
    if let Some(v) = body.get(crate::db::aliases::ARTIST_NAMES_PREF) {
        let Some(v) = v.as_str().filter(|v| *v == "english" || *v == "original") else {
            return (
                StatusCode::BAD_REQUEST,
                Json(ErrorResponse {
                    code: 400,
                    error: "artist_names is `english` or `original`".into(),
                }),
            )
                .into_response();
        };
        rename = state.db.artist_name_pref(user.user_id).await != v;
    }
    // The session gap groups the whole history: in range, and a change marks
    // every hour for the settler to regroup in the background (#102).
    let mut regroup = false;
    if let Some(v) = body.get("session_gap_secs") {
        use crate::sittings::{MAX_GAP_SECS, MIN_GAP_SECS};
        let Some(g) = v.as_i64().filter(|g| (MIN_GAP_SECS..=MAX_GAP_SECS).contains(g)) else {
            return (
                StatusCode::BAD_REQUEST,
                Json(ErrorResponse {
                    code: 400,
                    error: format!(
                        "session_gap_secs is a whole number of seconds from {MIN_GAP_SECS} to {MAX_GAP_SECS}"
                    ),
                }),
            )
                .into_response();
        };
        let current = state
            .db
            .session_gap(user.user_id)
            .await
            .or_warn("put_preferences: session_gap")
            .unwrap_or(crate::sittings::DEFAULT_GAP_SECS);
        regroup = current != g;
    }
    let mut restat = false;
    if let Some(v) = body.get(crate::db::BASELINE_DAYS_PREF) {
        let Some(d) = v.as_i64().filter(|d| (7..=365).contains(d)) else {
            return (
                StatusCode::BAD_REQUEST,
                Json(ErrorResponse {
                    code: 400,
                    error: "session_baseline_days is a whole number of days from 7 to 365".into(),
                }),
            )
                .into_response();
        };
        restat = state.db.session_baseline_days(user.user_id).await != d;
    }
    if let Some(v) = body.get(crate::db::BASELINE_JOINT_PREF) {
        let Some(keep) = v.as_bool() else {
            return (
                StatusCode::BAD_REQUEST,
                Json(ErrorResponse {
                    code: 400,
                    error: "session_baseline_joint is true or false".into(),
                }),
            )
                .into_response();
        };
        restat |= state.db.session_baseline_joint(user.user_id).await != keep;
    }
    let mut rescore = false;
    if let Some(v) = body.get(crate::db::SCORING_PREF) {
        let ok = v.as_object().is_some_and(|o| {
            o.iter().all(|(k, v)| match k.as_str() {
                "count_analog" => v.is_boolean(),
                "vinyl" | "cassette" => v.as_f64().is_some_and(|w| (0.5..=1.0).contains(&w)),
                _ => false,
            })
        });
        if !ok {
            return (
                StatusCode::BAD_REQUEST,
                Json(ErrorResponse {
                    code: 400,
                    error: "scoring is {\"count_analog\": true|false, \"vinyl\": 0.5–1.0, \"cassette\": 0.5–1.0}".into(),
                }),
            )
                .into_response();
        }
        rescore =
            state.db.scoring_prefs(user.user_id).await != crate::db::scoring_prefs_from(Some(v));
    }
    if let Some(v) = body.get(crate::db::HEADLINES_PREF) {
        let ok = serde_json::from_value::<crate::session_stats::HeadlinePrefs>(v.clone())
            .ok()
            .filter(|p| {
                v.as_object().is_some_and(|o| o.keys().all(|k| k == "pinned" || k == "hidden"))
                    && p.pinned
                        .iter()
                        .chain(&p.hidden)
                        .all(|id| crate::session_stats::PRIORITY.contains(&id.as_str()))
            })
            .is_some();
        if !ok {
            return (
                StatusCode::BAD_REQUEST,
                Json(ErrorResponse {
                    code: 400,
                    error: "session_headlines is {\"pinned\": [...], \"hidden\": [...]} with ids H1–H14".into(),
                }),
            )
                .into_response();
        }
    }
    match state.db.merge_preferences(user.user_id, &body).await {
        Ok(prefs) => {
            if rescore {
                // The re-scorer picks it up on its next tick.
                state.db.mark_scoring_stale(user.user_id).await.or_warn("scoring: mark stale");
            }
            if restat {
                state
                    .db
                    .mark_session_stats_stale(user.user_id)
                    .await
                    .or_warn("session_baseline_days: mark stale");
            }
            if rename {
                let db = state.db.clone();
                let uid = user.user_id;
                tokio::spawn(async move {
                    use crate::logging::OrWarn;
                    db.group_artist_names(Some(uid)).await.or_warn("artist_names: regroup");
                    db.apply_artist_aliases(Some(uid)).await.or_warn("artist_names: apply");
                });
            }
            if regroup {
                state
                    .db
                    .mark_all_sessions(user.user_id)
                    .await
                    .or_warn("put_preferences: regroup sessions");
            }
            (StatusCode::OK, Json(prefs)).into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { code: 500, error: e.to_string() }),
        )
            .into_response(),
    }
}

// GET /api/v1/scrobble-settings — when a listen counts, for the caller.
//
// Exists so a scrobble client can *follow the same rule as the server*
// instead of hardcoding Last.fm's convention. Half the track or four minutes
// is only the default here; it is a per-user setting, because that convention
// fits a three-minute pop song far better than a forty-minute raga or a
// ninety-second hardcore track. A client that hardcodes it disagrees with the
// listener's own choice, silently, and nothing anywhere errors.
//
// It is not cosmetic agreement. The same threshold decides whether an ingest
// track that was announced as now-playing and never scrobbled is written off
// as a **skip** (`ScrobbleEngine::resolve_pending_skips`), so a client
// submitting later than this rule banks the listen *and* leaves a skip behind
// it; one submitting earlier puts a listen on a permanent public record that
// the listener's own setting says had not been heard.
//
// **Reported as the server computes it, never as stored.** `from_prefs`
// clamps, so a preferences object holding a fraction of zero is 5% here and
// 5% in every source — reading the raw settings blob (which
// `GET /api/v1/preferences` serves, session-only) would give a client a number
// the server does not use.
//
// **Its own endpoint rather than more keys on `/1/validate-token`**, which is
// the opposite call from the introspection there and for a specific reason:
// those keys describe the *token*, are asked once at setup, and a client that
// caches them stays correct. This is a *setting*, changed from a settings
// screen at any time — cached from a setup handshake it would go quietly
// stale, which is the failure this endpoint exists to prevent.
//
// **`IngestAuth`, so a plain `submit` token can ask.** Putting it behind
// `read` would make every scrobble client on the instance carry read access to
// the whole listening history in order to learn one number it is obliged to
// obey — the grant should match what the read is *for*, and this read exists
// only to decide a submission.
/// When a listen counts — follow the same rule the server does.
///
/// Half the track **or** four minutes, whichever comes first, is only the
/// *default*: it is a per-user setting, because that convention fits a
/// three-minute pop song far better than a forty-minute raga or a
/// ninety-second hardcore track. A client that hardcodes it disagrees with
/// the listener's own choice, silently, and nothing anywhere errors.
///
/// Following it is not cosmetic agreement. The same threshold decides
/// whether a track this client announced as now-playing and never
/// scrobbled is written off as a **skip** — so submitting later than this
/// rule banks the listen *and* leaves a skip behind it, and submitting
/// earlier puts a listen on a permanent public record that the listener's
/// own setting says had not been heard.
///
/// Reported **as the server computes it, never as stored**: the values are
/// clamped (fraction 0.05–1.0, seconds 10–3600), so a preferences object
/// holding nonsense reads as the number every source here actually uses.
/// `GET /api/v1/preferences` serves the raw blob and is session-only.
///
/// Accepts a plain **`submit`** token, not `read`: this read exists only to
/// decide a submission, and putting it behind `read` would make every
/// scrobble client carry read access to the whole listening history to
/// learn one number it is obliged to obey.
///
/// It is its own endpoint rather than more keys on `/1/validate-token` —
/// the opposite call from the introspection there, and deliberately. Those
/// keys describe the *token*, are asked once at setup, and stay correct
/// when cached. This is a setting, changed from a settings screen at any
/// time; cached from a setup handshake it would go quietly stale, which is
/// the failure this endpoint exists to prevent. Re-read it when a session
/// starts.
#[utoipa::path(
    get,
    path = "/api/v1/scrobble-settings",
    tag = "Settings",
    security(("apiToken" = []), ("sessionCookie" = [])),
    responses(
        (status = 200, description = "OK.", body = ScrobbleSettings),
        (status = 401, response = Unauthorized),
        (status = 500, description = "The settings could not be read. **Never answered as \"they have not set one\"** — the default is an answer, and giving it here would have a client follow a rule the server is not applying.", body = ErrorResponse),
    )
)]
async fn get_scrobble_settings(
    State(state): State<Arc<AppState>>,
    auth: IngestAuth,
) -> impl IntoResponse {
    let prefs = match state.db.get_preferences(auth.user.user_id).await {
        Ok(prefs) => prefs,
        // Never report a failed read as "they have not set one": the default is
        // an answer, and answering it here would have a client follow a rule
        // that is not the one the server is applying.
        Err(e) => {
            tracing::error!("Scrobble settings read failed: {}", e);
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse {
                    code: 500,
                    error: "Could not read your scrobble settings".into(),
                }),
            )
                .into_response();
        }
    };

    let t = ScrobbleThreshold::from_prefs(&prefs);
    (
        StatusCode::OK,
        Json(ScrobbleSettings {
            fraction: t.fraction,
            percent: t.percent(),
            after_secs: t.after_secs,
            // Whichever comes first — stated rather than implied, because a
            // client that reads these as an AND scrobbles a long track hours
            // late and a short one never.
            rule: "either",
            // With no duration the fraction is unanswerable, so `after_secs` is
            // the only rule left. Every source here already behaves this way;
            // saying so stops a client inventing its own answer.
            no_duration_after_secs: t.after_secs,
            source: if ScrobbleThreshold::is_configured(&prefs) { "user" } else { "default" },
            default_percent: ScrobbleThreshold::DEFAULT_FRACTION * 100.0,
            default_after_secs: ScrobbleThreshold::DEFAULT_AFTER_SECS,
        }),
    )
        .into_response()
}

#[derive(utoipa::OpenApi)]
#[openapi(paths(get_preferences, put_preferences, get_scrobble_settings))]
pub struct Api;

pub fn create_preferences_router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/v1/preferences", get(get_preferences).put(put_preferences))
        .route("/api/v1/scrobble-settings", get(get_scrobble_settings))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    fn check(v: serde_json::Value) -> Option<(String, &'static str)> {
        super::mistyped_key(v.as_object().unwrap())
    }

    /// One wrongly typed value was stored and then served back against the
    /// spec on every read (#114).
    #[test]
    fn a_preference_must_be_the_type_the_spec_gives_it() {
        assert_eq!(
            check(json!({ "credit_primary": {} })),
            Some(("credit_primary".into(), "a string"))
        );
        assert_eq!(check(json!({ "timezone": null })).map(|k| k.0), Some("timezone".into()));
        assert_eq!(check(json!({ "week_start": 1.5 })).map(|k| k.1), Some("a whole number"));
        assert!(check(json!({ "scrobble_threshold_secs": i64::MAX as u64 + 1 })).is_some());
        assert!(check(json!({ "scrobble_threshold_secs": -3 })).is_none());
        assert_eq!(check(json!({ "split_classical": "yes" })).map(|k| k.1), Some("true or false"));
        assert_eq!(
            check(json!({ "scrobble_threshold_percent": 50 })),
            None,
            "a whole number is a number"
        );
        assert_eq!(
            check(
                json!({ "credit_primary": "composer", "week_start": 0, "theme": "dark", "lyrics_macrons": true })
            ),
            None
        );
        assert_eq!(
            check(json!({ "show_artwork": { "any": "thing" } })),
            None,
            "the UI's own keys stay free-form"
        );
    }
}
