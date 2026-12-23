use crate::server::JsonObject;
use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Json},
    routing::{get, post},
    Router,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use utoipa::ToSchema;

use super::auth::{AuthUser, ReadAuth, WriteAuth};
use super::models::{ErrorResponse, OkResponse};
use super::AppState;
use crate::db::listen_rules::{ListenRule, ListeningProfile};
use crate::db::{
    BindingRow, ChainVariant, DeviceBindingRow, DeviceRow, EquipmentRow, FitOutcome, FitRefusal,
    FoldOutcome, FoldSuggestion, FoldTarget, InboxQuestion, MoodsRetired, Room, RoomRefusal,
    RouteSaved, WhatsOn, WhereAnswered,
};
use crate::formats::{Format, FormatPreset};
use crate::models::*;
use crate::openapi::{BadRequest, Forbidden, NotFound, Unauthorized};

/// A row that was just created.
#[derive(Serialize, ToSchema)]
#[schema(as = RowCreated)]
pub struct Created {
    pub id: i64,
    /// `created`.
    pub status: &'static str,
}

/// A row that was just updated.
#[derive(Serialize, ToSchema)]
#[schema(as = RowUpdated)]
pub struct Updated {
    pub id: i64,
    /// `updated`.
    pub status: &'static str,
}

/// A new variant's id.
#[derive(Serialize, ToSchema)]
pub struct VariantId {
    pub id: i64,
}

#[derive(Serialize, ToSchema)]
pub struct ChainList {
    pub chains: Vec<SignalChain>,
    /// When each chain last carried a listen, unix seconds, keyed by chain id.
    /// A chain nothing has played through is absent. Skips do not count.
    //
    // A map beside the list rather than a field on `SignalChain`: it is a
    // fact about listens, not about the chain, and one grouped query here is
    // one scan where a correlated subquery in `CHAIN_COLUMNS` would be one per
    // chain on every read of a chain anywhere.
    #[schema(value_type = std::collections::BTreeMap<String, i64>)]
    pub last_used: std::collections::BTreeMap<i64, i64>,
    /// What is on now at each slot, for chains with slots: chain id →
    /// (step position → equipment id). See `GET /api/v1/chains/{id}/whats-on`.
    #[schema(value_type = Object)]
    pub on_now: std::collections::BTreeMap<i64, crate::db::Picks>,
    /// The built-in At a friend's chain, where Shared Spool plays land, once
    /// it exists. It has no steps.
    pub friend_chain_id: Option<i64>,
    /// The chain Shared Spool plays land on instead, when one was named the
    /// old way (`PUT /api/v1/profile/spool-chain`).
    pub spool_chain_id: Option<i64>,
}

#[derive(Serialize, ToSchema)]
pub struct VariantList {
    pub variants: Vec<ChainVariant>,
}

#[derive(Serialize, ToSchema)]
pub struct DeviceList {
    pub devices: Vec<DeviceRow>,
}

#[derive(Serialize, ToSchema)]
pub struct EquipmentList {
    pub equipment: Vec<EquipmentRow>,
}

#[derive(Serialize, ToSchema)]
pub struct BindingList {
    /// Outputs by name, from anything not tied to a box: rung 3.
    pub bindings: Vec<BindingRow>,
    /// Outputs learned per box, from devices and tokens tied to one: rung 2.
    pub device_bindings: Vec<DeviceBindingRow>,
}

/// Pairs of chains that look like the same rig. Nothing has been changed.
#[derive(Serialize, ToSchema)]
pub struct Duplicates {
    pub duplicates: Vec<FoldSuggestion>,
}

/// An option promoted to be the chain.
#[derive(Serialize, ToSchema)]
pub struct Promoted {
    /// The option that is now the chain.
    pub promoted: i64,
    /// The variant the old chain became.
    pub old_base_variant_id: i64,
}

// ── Chain variants ──
//
// A chain with one step swapped. Two cartridges on one turntable, or the same
// commute with different IEMs, are one chain and a choice — not two chains.
// Modelling them as separate chains is what makes a gear collection produce a
// page of near-duplicates, and it is also what stops per-component wear from
// being answerable: "which chain was it" does not tell you what was fitted.

#[derive(Deserialize, ToSchema)]
pub struct CreateVariantRequest {
    pub chain_id: i64,
    /// Not blank.
    #[schema(pattern = "\\S")]
    pub name: String,
    #[serde(default)]
    pub overrides: Vec<VariantOverride>,
}

#[derive(Deserialize, ToSchema)]
pub struct UpdateVariantRequest {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub overrides: Option<Vec<VariantOverride>>,
}

/// GET /api/v1/chains/variants — every variant the caller owns.
///
/// Flat rather than nested under each chain: the page needs them keyed by
#[derive(Deserialize, ToSchema)]
struct PromoteVariant {
    /// What to call the option the chain is being demoted to. The old base has
    /// no name of its own — it *was* the chain — so one has to be supplied.
    name: Option<String>,
}

// POST /api/v1/chains/variants/:id/promote — make this setup the chain, and
// the chain a setup.
//
// **A relabelling, not a change.** What was fitted for any given listen is
// identical afterwards and so is every piece of gear's hours; the work is in
// re-expressing the *other* variants, whose overrides are relative to a base
// that is about to move under them. See `Database::promote_variant`.
/// Make this option the chain, and the chain an option.
///
/// For the common case where the variant is the one you actually use — the
/// other cartridge is in the headshell most of the time, so it should be
/// what the chain *is*.
///
/// **A relabelling, not a change.** What was fitted for any given listen is
/// identical afterwards, and so is every piece of gear's hours.
///
/// That is harder than it looks, and it is the whole of this endpoint. An
/// override is `{position, equipment_id}` **relative to the base**, so
/// another variant that swaps position 2 means "the base, but with X at 2"
/// — change the base and that sentence names different gear at position 1,
/// silently, with hours landing on a box that was never fitted. So every
/// variant is resolved to an absolute list of steps first and re-expressed
/// against the new base afterwards. Listens follow: those on the chain move
/// to the new option that restores it, and those on the promoted option move
/// to the chain.
///
/// `name` is what to call the option the chain is demoted to — the old base
/// has no name of its own, because it *was* the chain. Defaults to
/// "Previous wiring".
///
/// **Refuses an option that removes a step** (400): removal shifts every
/// later position, so promoting one would change what every other option's
/// overrides point at. Nothing in the UI creates such an option.
#[utoipa::path(
    post,
    path = "/api/v1/chains/variants/{id}/promote",
    tag = "Chains",
    security(("sessionCookie" = [])),
    params(("id" = i64, Path, description = "The variant to promote.")),
    request_body = PromoteVariant,
    responses(
        (status = 200, description = "The promoted option, and the id of the one the chain became.", body = Promoted),
        (status = 400, description = "That option removes a step, or has none.", body = ErrorResponse),
        (status = 401, response = Unauthorized),
        (status = 404, description = "No such option.", body = ErrorResponse),
        (status = 409, description = "That chain already has a variant of this name.", body = ErrorResponse),
    )
)]
async fn promote_variant(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<i64>,
    JsonObject(body): JsonObject<PromoteVariant>,
) -> impl IntoResponse {
    let name = body.name.as_deref().map(str::trim).filter(|s| !s.is_empty());

    match state.db.promote_variant(user.user_id, id, name).await {
        Ok(old_id) => {
            (StatusCode::OK, Json(Promoted { promoted: id, old_base_variant_id: old_id }))
                .into_response()
        }
        Err(sqlx::Error::RowNotFound) => (
            StatusCode::NOT_FOUND,
            Json(ErrorResponse { code: 404, error: "No such option".into() }),
        )
            .into_response(),
        // The one refusal worth its own message: a variant that *removes* a
        // step cannot become the chain, because every later position would
        // shift under every other variant.
        Err(sqlx::Error::Protocol(msg)) => {
            (StatusCode::BAD_REQUEST, Json(ErrorResponse { code: 400, error: msg })).into_response()
        }
        Err(e) if name_taken(&e) => conflict("That chain already has a variant of this name"),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { code: 500, error: e.to_string() }),
        )
            .into_response(),
    }
}

// chain, and one list it can group beats N requests.
/// Every chain variant the caller owns.
///
/// Session or a token carrying `read`. A variant is a chain with one step
/// swapped — two cartridges on one turntable, or the same commute on
/// different IEMs. They are one chain and a choice, not two chains.
///
/// Flat rather than nested under each chain, because the page groups them
/// itself and one list beats a request per chain.
///
/// `total_hours` here is the listening that went through *this variant*.
/// A chain's own `total_hours` includes every variant of it, since they all
/// ran through that chain.
#[utoipa::path(
    get,
    path = "/api/v1/chains/variants",
    security(("apiToken" = ["read"]), ("sessionCookie" = [])),
    tag = "Chains",
    responses(
        (status = 200, description = "OK.", body = VariantList),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
    )
)]
async fn list_variants(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
) -> impl IntoResponse {
    match state.db.list_variants(user.user_id).await {
        Ok(variants) => (StatusCode::OK, Json(VariantList { variants })).into_response(),
        Err(e) => internal(e),
    }
}

/// Create a variant.
///
/// Session-only. Only the steps that *differ* are stored, which is what
/// makes this an override rather than a copy: editing the shared part of a
/// chain updates every variant of it.
///
/// The chain and every piece of gear named must be the caller's.
#[utoipa::path(
    post,
    path = "/api/v1/chains/variants",
    tag = "Chains",
    request_body = CreateVariantRequest,
    responses(
        (status = 200, description = "Created.", body = VariantId),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 404, description = "The chain, or gear an override names, is not yours.", body = ErrorResponse),
        (status = 409, description = "That chain already has a variant of this name.", body = ErrorResponse),
    )
)]
async fn create_variant(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    JsonObject(body): JsonObject<CreateVariantRequest>,
) -> impl IntoResponse {
    if body.name.trim().is_empty() {
        return bad("A variant needs a name");
    }
    // The chain must be the caller's — same rule ingest follows for a token's
    // default chain, and the only id in this body that names something owned.
    match state.db.get_chain(user.user_id, body.chain_id).await {
        Ok(Some(_)) => {}
        Ok(None) => return not_found("No such signal chain"),
        Err(e) => return internal(e),
    }
    if let Err(e) = check_gear(&state, user.user_id, &body.overrides).await {
        return e;
    }

    match state
        .db
        .create_variant(user.user_id, body.chain_id, body.name.trim(), &body.overrides)
        .await
    {
        Ok(id) => (StatusCode::OK, Json(VariantId { id })).into_response(),
        // `(chain_id, name)` is unique: a taken name was a 500 (Schemathesis,
        // v0.140.0).
        Err(e) if name_taken(&e) => conflict("That chain already has a variant of this name"),
        Err(e) => internal(e),
    }
}

/// Rename a variant or change what it swaps.
///
/// Session-only. An omitted field is left alone.
#[utoipa::path(
    patch,
    path = "/api/v1/chains/variants/{id}",
    tag = "Chains",
    params(("id" = i64, Path, description = "The variant.")),
    request_body = UpdateVariantRequest,
    responses(
        (status = 200, description = "Saved. `status` is `ok`.", body = OkResponse),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 404, response = NotFound),
        (status = 409, description = "That chain already has a variant of this name.", body = ErrorResponse),
    )
)]
async fn update_variant(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<i64>,
    JsonObject(body): JsonObject<UpdateVariantRequest>,
) -> impl IntoResponse {
    if let Some(ref o) = body.overrides {
        if let Err(e) = check_gear(&state, user.user_id, o).await {
            return e;
        }
    }
    match state
        .db
        .update_variant(user.user_id, id, body.name.as_deref(), body.overrides.as_deref())
        .await
    {
        Ok(true) => (StatusCode::OK, OkResponse::new("ok")).into_response(),
        Ok(false) => not_found("No such variant"),
        Err(e) if name_taken(&e) => conflict("That chain already has a variant of this name"),
        Err(e) => internal(e),
    }
}

// The listens that went through it keep their chain and fall back to its base
// components — which is what a null variant means everywhere else — rather
// than being deleted along with it.
/// Delete a variant.
///
/// Session-only. The listens that went through it **keep their chain** and
/// fall back to its base components, which is what a null variant means
/// everywhere else — they are not deleted along with it.
#[utoipa::path(
    delete,
    path = "/api/v1/chains/variants/{id}",
    tag = "Chains",
    params(("id" = i64, Path, description = "The variant.")),
    responses(
        (status = 200, description = "Deleted. `status` is `deleted`.", body = OkResponse),
        (status = 401, response = Unauthorized),
        (status = 404, response = NotFound),
    )
)]
async fn delete_variant(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<i64>,
) -> impl IntoResponse {
    match state.db.delete_variant(user.user_id, id).await {
        Ok(true) => (StatusCode::OK, OkResponse::new("deleted")).into_response(),
        Ok(false) => not_found("No such variant"),
        Err(e) => internal(e),
    }
}

/// What a fold request has to say. Deliberately not one nullable field.
///
/// `variant_id` (land on one that exists) and `variant_name` (derive a new one
/// from the two chains) are different intents, and a single nullable field
/// would make "use the variant I built" and "make me another one" the same
/// request with a typo between them — on an endpoint that is not reversible.
#[derive(Deserialize, ToSchema)]
pub struct FoldRequest {
    pub into_chain_id: i64,
    #[serde(default)]
    pub variant_id: Option<i64>,
    #[serde(default)]
    pub variant_name: Option<String>,
}

// GET /api/v1/chains/duplicates — chains that look like the same rig.
//
// The discovery half of the fold and the same shape the metadata sanitiser
// uses: it reports what it would do and changes nothing. A fold is not
// reversible, so the operator sees the pair, the distance and what the variant
// would override before agreeing to any of it.
/// Chains that look like the same rig, and what folding one would do.
///
/// Session-only. The discovery half of the fold below, and the same
/// preview-then-apply shape the metadata sanitiser uses: this reports, it
/// never acts.
///
/// A pair is reported when the two chains disagree on at most two steps.
/// `distance` is how many — `0` is the same wiring under two names, `1` is
/// the swapped-box case (the same commute on different IEMs) that variants
/// exist for. Past two they are simply different rigs, and a variant
/// overriding half a chain is a copy wearing an override's clothes.
///
/// The chain with **more listening** is reported as the base, since it
/// keeps its id and fewer rows move — but the fold takes an explicit
/// direction, so this is a suggestion rather than the decision.
#[utoipa::path(
    get,
    path = "/api/v1/chains/duplicates",
    tag = "Chains",
    responses(
        (status = 200, description = "OK.", body = Duplicates),
        (status = 401, response = Unauthorized),
    )
)]
async fn list_duplicates(State(state): State<Arc<AppState>>, user: AuthUser) -> impl IntoResponse {
    match state.db.near_duplicate_chains(user.user_id).await {
        Ok(pairs) => (StatusCode::OK, Json(Duplicates { duplicates: pairs })).into_response(),
        Err(e) => internal(e),
    }
}

// POST /api/v1/chains/:id/fold — fold this chain into another as a variant.
//
// The listening moves with it and this chain is deleted, so the hours that
// were split across two near-duplicate rows add up on one — and, because
// `equipment_seconds` resolves overrides per `(chain, variant)` pair, they land
// on the gear that was actually fitted rather than on the base chain's.
//
// Session-only, like every other write here. Not reversible; the UI says so.
/// Fold this chain into another as a variant of it.
///
/// Session-only. **Not reversible.**
///
/// Every listen, side, session, binding, device default and token default
/// of this chain is repointed at `into_chain_id` carrying the variant, and
/// this chain is then deleted. Because gear hours resolve per
/// `(chain, variant)` pair, the moved listening lands on the gear that was
/// actually fitted — which is what makes two near-duplicate chains' hours
/// add up instead of sitting in two rows that cannot be compared.
///
/// Send **either** `variant_id` (a variant of the target chain you already
/// built) **or** `variant_name` (derive a new one from the difference
/// between the two chains). Sending both, or neither, is a 400: on an
/// endpoint that cannot be undone, "use the one I built" and "make me
/// another" must not be the same request with a typo between them.
///
/// Refused with a 400 naming the reason when: the chain is folded into
/// itself, the variant belongs to a different chain (it would resolve to
/// components never fitted together), the name is already taken on the
/// target, or **this chain carries variants of its own** — their positions
/// index into components the fold replaces, and re-deriving them would be a
/// guess about which box was fitted.
#[utoipa::path(
    post,
    path = "/api/v1/chains/{id}/fold",
    tag = "Chains",
    params(("id" = i64, Path, description = "The chain to fold away.")),
    request_body = FoldRequest,
    responses(
        (status = 200, description = "Folded. The counts are what actually moved.", body = FoldOutcome),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 404, response = NotFound),
    )
)]
async fn fold_chain(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<i64>,
    JsonObject(body): JsonObject<FoldRequest>,
) -> impl IntoResponse {
    let target = match (body.variant_id, body.variant_name.as_deref()) {
        (Some(_), Some(_)) => {
            return bad("Send variant_id or variant_name, not both — one picks a variant you already built, the other derives a new one")
        }
        (Some(v), None) => FoldTarget::Existing(v),
        (None, Some(n)) => FoldTarget::New(n),
        (None, None) => {
            return bad("Which variant should this chain become? Send variant_id to use one you already built, or variant_name to derive a new one")
        }
    };

    match state.db.fold_chain_into_variant(user.user_id, id, body.into_chain_id, target).await {
        // The refusals are all things the operator can act on — a variant of
        // the wrong chain, a name already taken, a chain carrying variants of
        // its own — so they are 400s naming the reason rather than a 500.
        Ok(Err(why)) => db_refused(&why),
        Ok(Ok(out)) => (StatusCode::OK, Json::<FoldOutcome>(out)).into_response(),
        Err(e) => internal(e),
    }
}

/// Every piece of gear named in an override has to be the caller's.
async fn check_gear(
    state: &Arc<AppState>,
    user_id: i64,
    overrides: &[VariantOverride],
) -> Result<(), axum::response::Response> {
    let wanted: Vec<i64> = overrides.iter().filter_map(|o| o.equipment_id).collect();
    if wanted.is_empty() {
        return Ok(());
    }
    match state.db.get_equipment(user_id).await {
        Ok(gear) => {
            if wanted.iter().all(|w| gear.iter().any(|g| g.id == *w)) {
                Ok(())
            } else {
                Err(not_found("A variant names equipment that isn't yours"))
            }
        }
        Err(e) => Err(internal(e)),
    }
}

fn bad(msg: &str) -> axum::response::Response {
    (StatusCode::BAD_REQUEST, Json(ErrorResponse { code: 400, error: msg.into() })).into_response()
}
fn not_found(msg: &str) -> axum::response::Response {
    (StatusCode::NOT_FOUND, Json(ErrorResponse { code: 404, error: msg.into() })).into_response()
}
fn conflict(msg: &str) -> axum::response::Response {
    (StatusCode::CONFLICT, Json(ErrorResponse { code: 409, error: msg.into() })).into_response()
}

/// A refusal the database layer worded (`Ok(Err(why))`). Most are about the
/// request itself and stay 400; a chain or gear that is not the caller's is a
/// 404, and a chain that cannot take this change as it stands is a 409. Decided
/// here, once, because the status is what a client branches on and the db
/// functions answer in words.
fn db_refused(why: &str) -> axum::response::Response {
    if why == "No such chain" || why.ends_with("isn't yours") {
        not_found(why)
    } else if why.starts_with("Those two chains differ")
        || why.starts_with("That chain is wired the same")
        || why.starts_with("At a friend's has no route")
    {
        conflict(why)
    } else {
        bad(why)
    }
}
fn internal(e: sqlx::Error) -> axum::response::Response {
    (StatusCode::INTERNAL_SERVER_ERROR, Json(ErrorResponse { code: 500, error: e.to_string() }))
        .into_response()
}

// ── Signal Chain endpoints ──

#[derive(Deserialize, ToSchema)]
pub struct CreateChainRequest {
    pub name: String,
    pub description: Option<String>,
    pub components: Vec<ChainComponent>,
    #[serde(default)]
    pub listening_context: ListeningContext,
    /// A glyph name from the UI's set. Not validated here — an unknown value
    /// falls back to a generic mark on render, which is a better failure than
    /// rejecting a save because the front end learned a new icon first.
    #[serde(default)]
    pub icon: Option<String>,
}

/// Create a chain.
///
/// Session-only.
///
/// **There is no `is_default`**, and until v0.115.1 this said there was —
/// sending it got a 201 and no effect, because unknown fields are ignored.
/// A chain is made the default *by* a device binding or an API token; see
/// the `Chain` schema.
///
/// A new chain is never `shared`. Sharing is switched on deliberately, from
/// the chain drawer or Patch → Decks, and never as a side effect of
/// creating something.
#[utoipa::path(
    post,
    path = "/api/v1/chains",
    tag = "Chains",
    request_body = CreateChainRequest,
    responses(
        (status = 201, description = "Created.", body = Created),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 409, description = "A chain of that name already exists for this user.", body = ErrorResponse),
    )
)]
async fn create_chain(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    JsonObject(body): JsonObject<CreateChainRequest>,
) -> impl IntoResponse {
    let chain = SignalChain {
        id: None,
        user_id: user.user_id,
        name: body.name,
        description: body.description,
        components: body.components,
        listening_context: body.listening_context,
        icon: body.icon.clone(),
        is_active: true,
        // A new chain publishes nothing. Sharing is switched on deliberately,
        // from the chain drawer or Patch → Decks, and never as a side effect of
        // creating something.
        shared: false,
        total_hours: 0.0,
        created_at: 0, // set by db
    };

    match state.db.create_chain(&chain).await {
        Ok(id) => (StatusCode::CREATED, Json(Created { id, status: "created" })).into_response(),
        Err(e) if name_taken(&e) => chain_name_taken(&chain.name),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { code: 500, error: e.to_string() }),
        )
            .into_response(),
    }
}

/// Signal chains.
///
/// Scope: `read` *(since v0.37)*. This is what lets a client offer a chain
/// **picker** instead of taking unvalidatable free text for a field that
/// has to match a name exactly.
#[utoipa::path(
    get,
    path = "/api/v1/chains",
    tag = "Chains",
    security(("sessionCookie" = []), ("apiToken" = ["read"])),
    responses(
        (status = 200, description = "OK.", body = ChainList),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
    )
)]
pub async fn list_chains(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
) -> impl IntoResponse {
    // Named setups that swap gear become slot options the first time the
    // list is read after an upgrade (and after one made through the old
    // variants API). Idempotent, and nothing to do on almost every read.
    if let Err(e) = state.db.adopt_setups(user.user_id).await {
        return internal(e);
    }
    let on_now = match state.db.current_picks(user.user_id).await {
        Ok(m) => m.into_iter().collect(),
        Err(e) => return internal(e),
    };
    let (friend_chain_id, spool_chain_id) = match (
        state.db.friend_chain(user.user_id).await,
        state.db.spool_chain_id(user.user_id).await,
    ) {
        (Ok(f), Ok(s)) => (f, s),
        (Err(e), _) | (_, Err(e)) => return internal(e),
    };
    let last_used = match state.db.chain_last_used(user.user_id).await {
        Ok(m) => m,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse { code: 500, error: e.to_string() }),
            )
                .into_response();
        }
    };
    match state.db.get_chains(user.user_id).await {
        Ok(chains) => (
            StatusCode::OK,
            Json(ChainList { chains, last_used, on_now, friend_chain_id, spool_chain_id }),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { code: 500, error: e.to_string() }),
        )
            .into_response(),
    }
}

// `read`, like the list it is one row of. It was session-only while the list
// took a token and the published document said both did — so a client that
// had the list could not ask for one chain out of it.
/// One chain.
///
/// Scope: `read` *(since v0.37)*.
#[utoipa::path(
    get,
    path = "/api/v1/chains/{id}",
    tag = "Chains",
    security(("sessionCookie" = []), ("apiToken" = ["read"])),
    params(("id" = i64, Path, description = "The chain.")),
    responses(
        (status = 200, description = "OK.", body = SignalChain),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
        (status = 404, response = NotFound),
    )
)]
async fn get_chain(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
    Path(id): Path<i64>,
) -> impl IntoResponse {
    match state.db.get_chain(user.user_id, id).await {
        Ok(Some(chain)) => (StatusCode::OK, Json(chain)).into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(ErrorResponse { code: 404, error: "Chain not found".into() }),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { code: 500, error: e.to_string() }),
        )
            .into_response(),
    }
}

/// Update a chain.
///
/// Session-only, and a **whole-record replace** despite the verb — it takes
/// the same body as the create. Every field the editor owns is written, so
/// an omitted `icon`, `description` or `listening_context` is *cleared*.
/// Send the full record back.
///
/// Two fields it deliberately does **not** touch: `shared`, which is
/// switched from the chain drawer or Patch → Decks — writing it here would
/// un-publish a chain as a side effect of renaming it — and `total_hours`,
/// which is derived from the listens.
///
/// A component naming gear the chain did not name before is stamped with
/// `since` at the moment of the save. That is what stops a box added to a
/// chain with history being credited with all of it; send your own `since`
/// to correct the date, which is usually a few days before anybody got
/// round to recording it.
#[utoipa::path(
    patch,
    path = "/api/v1/chains/{id}",
    tag = "Chains",
    params(("id" = i64, Path, description = "The chain.")),
    request_body = CreateChainRequest,
    responses(
        (status = 200, description = "Updated.", body = Updated),
        (status = 401, response = Unauthorized),
        (status = 404, response = NotFound),
        (status = 409, description = "You already have another chain of that name.", body = ErrorResponse),
    )
)]
async fn update_chain(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<i64>,
    JsonObject(body): JsonObject<CreateChainRequest>,
) -> impl IntoResponse {
    let ctx: &str = body.listening_context.as_str();
    match state
        .db
        .update_chain(
            user.user_id,
            id,
            &body.name,
            body.description.as_deref(),
            &body.components,
            ctx,
            body.icon.as_deref(),
        )
        .await
    {
        Ok(true) => (StatusCode::OK, Json(Updated { id, status: "updated" })).into_response(),
        Ok(false) => (
            StatusCode::NOT_FOUND,
            Json(ErrorResponse { code: 404, error: "Chain not found".into() }),
        )
            .into_response(),
        Err(e) if name_taken(&e) => chain_name_taken(&body.name),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { code: 500, error: e.to_string() }),
        )
            .into_response(),
    }
}

/// Delete a chain.
///
/// Session-only. Clears referencing rows first — foreign keys are on.
#[utoipa::path(
    delete,
    path = "/api/v1/chains/{id}",
    tag = "Chains",
    params(("id" = i64, Path, description = "The chain.")),
    responses(
        (status = 204, description = "Deleted."),
        (status = 401, response = Unauthorized),
        (status = 404, response = NotFound),
    )
)]
async fn delete_chain(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<i64>,
) -> impl IntoResponse {
    match state.db.delete_chain(user.user_id, id).await {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => (
            StatusCode::NOT_FOUND,
            Json(ErrorResponse { code: 404, error: "Chain not found".into() }),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { code: 500, error: e.to_string() }),
        )
            .into_response(),
    }
}

// ── Device endpoints ──

/// Devices that have reported listens.
///
/// Scope: `read` *(since v0.37)*.
#[utoipa::path(
    get,
    path = "/api/v1/devices",
    tag = "Chains",
    security(("sessionCookie" = []), ("apiToken" = ["read"])),
    responses(
        (status = 200, description = "OK.", body = DeviceList),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
    )
)]
async fn list_devices(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
) -> impl IntoResponse {
    match state.db.get_devices(user.user_id).await {
        Ok(devices) => (StatusCode::OK, Json(DeviceList { devices })).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { code: 500, error: e.to_string() }),
        )
            .into_response(),
    }
}

#[derive(Deserialize, ToSchema)]
pub struct SetDeviceChainRequest {
    /// The chain this device's listens default to — rung 4 of the ladder.
    /// **Required: `null` clears it; absent is a 400.** Must be one of your
    /// chains.
    // Doubly wrapped for the reason `bulk-chain`'s `signal_chain_id` is: a
    // plain `Option` reads a misspelled key as "clear", and this overwrites.
    #[serde(default, deserialize_with = "deserialize_some")]
    #[schema(value_type = Option<i64>, required = true)]
    pub chain_id: Option<Option<i64>>,
}

/// Distinguish an absent field from an explicit `null` — see `bulk-chain`.
fn deserialize_some<'de, T, D>(deserializer: D) -> Result<Option<T>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    T::deserialize(deserializer).map(Some)
}

// Point a submitting device at a chain. The lowest rung of the resolution
// ladder in `ingest.rs`, and until now the only one with no UI to set it.
/// Set a device's default chain.
///
/// Session-only. Rung 4 of the chain ladder — the coarsest fallback.
#[utoipa::path(
    patch,
    path = "/api/v1/devices/{id}",
    tag = "Chains",
    params(("id" = i64, Path, description = "The device.")),
    request_body = SetDeviceChainRequest,
    responses(
        (status = 200, description = "Updated. `status` is `ok`.", body = OkResponse),
        (status = 400, description = "`chain_id` absent.", body = ErrorResponse),
        (status = 401, response = Unauthorized),
        (status = 404, response = NotFound),
    )
)]
async fn set_device_chain(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<i64>,
    JsonObject(body): JsonObject<SetDeviceChainRequest>,
) -> impl IntoResponse {
    let Some(chain_id) = body.chain_id else {
        return bad("chain_id is required — send a chain id, or an explicit null to clear it");
    };
    if let Some(cid) = chain_id {
        match state.db.get_chain(user.user_id, cid).await {
            Ok(Some(_)) => {}
            _ => return not_found("Unknown signal chain"),
        }
    }
    match state.db.set_device_default_chain(user.user_id, id, chain_id).await {
        Ok(true) => (StatusCode::OK, OkResponse::new("ok")).into_response(),
        Ok(false) => (
            StatusCode::NOT_FOUND,
            Json(ErrorResponse { code: 404, error: "Device not found".into() }),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { code: 500, error: e.to_string() }),
        )
            .into_response(),
    }
}

#[derive(Deserialize, ToSchema)]
pub struct NameDeviceRequest {
    /// What to call it, at most 100 characters. **Required: `null` or an empty
    /// name goes back to what the player calls itself; absent is a 400.**
    #[serde(default, deserialize_with = "deserialize_some")]
    #[schema(value_type = Option<String>, required = true, max_length = 100)]
    pub name: Option<Option<String>>,
}

// Its own route rather than a second field on the PATCH above: that one's
// contract is that an absent `chain_id` is a 400, and clients rely on it.
/// Name a machine.
///
/// Session-only. The name is yours and no listen changes it; what the player
/// calls itself stays in `name`, and `machine_id` stays the key.
#[utoipa::path(
    put,
    path = "/api/v1/devices/{id}/name",
    tag = "Chains",
    params(("id" = i64, Path, description = "The device.")),
    request_body = NameDeviceRequest,
    responses(
        (status = 200, description = "Named. `status` is `ok`.", body = OkResponse),
        (status = 400, description = "`name` absent or too long.", body = ErrorResponse),
        (status = 401, response = Unauthorized),
        (status = 404, response = NotFound),
    )
)]
async fn name_device(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<i64>,
    JsonObject(body): JsonObject<NameDeviceRequest>,
) -> impl IntoResponse {
    let Some(name) = body.name else {
        return bad("name is required — send a name, or an explicit null to clear it");
    };
    let name = name.map(|n| n.trim().to_string()).filter(|n| !n.is_empty());
    if name.as_deref().is_some_and(|n| n.chars().count() > 100) {
        return bad("name is at most 100 characters");
    }
    match state.db.set_device_custom_name(user.user_id, id, name.as_deref()).await {
        Ok(true) => OkResponse::new("ok").into_response(),
        Ok(false) => not_found("Device not found"),
        Err(e) => internal(e),
    }
}

// ── Equipment endpoints ──

#[derive(Deserialize, ToSchema)]
pub struct CreateEquipmentRequest {
    pub name: String,
    #[serde(rename = "type")]
    pub equipment_type: String,
    pub brand: Option<String>,
    pub model: Option<String>,
    pub notes: Option<String>,
    /// When it was bought, unix seconds. Distinct from `first_used`, which is
    /// when Tapedeck first saw it — gear is usually owned for a while before
    /// anyone gets round to cataloguing it, and burn-in hours are counted from
    /// the purchase.
    pub purchased_at: Option<i64>,
}

/// Add gear.
///
/// Session-only. The type field is **`type`** here and comes back as
/// `equipment_type` — see the `Equipment` schema.
#[utoipa::path(
    post,
    path = "/api/v1/equipment",
    tag = "Chains",
    request_body = CreateEquipmentRequest,
    responses(
        (status = 201, description = "Created — **or matched**. Gear is keyed on `(user, name)`: posting a name you already own returns that row's id and stamps `last_used`, and every other field you sent is **ignored** rather than applied. Use `PATCH /api/v1/equipment/{id}` to change one. Always 201, even when nothing was created.", body = Created),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
    )
)]
async fn create_equipment(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    JsonObject(body): JsonObject<CreateEquipmentRequest>,
) -> impl IntoResponse {
    match state
        .db
        .upsert_equipment(
            user.user_id,
            &body.name,
            &body.equipment_type,
            body.brand.as_deref(),
            body.model.as_deref(),
            0.0,
            body.purchased_at,
        )
        .await
    {
        Ok(id) => (StatusCode::CREATED, Json(Created { id, status: "created" })).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { code: 500, error: e.to_string() }),
        )
            .into_response(),
    }
}

/// Your gear.
///
/// Scope: `read` *(since v0.37)*. Hours are derived from the chains that use each piece.
#[utoipa::path(
    get,
    path = "/api/v1/equipment",
    tag = "Chains",
    security(("sessionCookie" = []), ("apiToken" = ["read"])),
    responses(
        (status = 200, description = "OK.", body = EquipmentList),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
    )
)]
pub async fn list_equipment(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
) -> impl IntoResponse {
    match state.db.get_equipment(user.user_id).await {
        Ok(gear) => (StatusCode::OK, Json(EquipmentList { equipment: gear })).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { code: 500, error: e.to_string() }),
        )
            .into_response(),
    }
}

/// The update body is deliberately its own type rather than a reuse of
/// `CreateEquipmentRequest`: `status` is settable here and not at creation
/// (gear is tagged from the "Not in a chain yet" table, once it exists), and a
/// shared struct would mean POST accepting a field it silently threw away.
///
/// Every field is written unconditionally — this endpoint is a whole-record
/// replace, not a partial patch, which is why an omitted `brand` has always
/// cleared the brand. Clients must send the full record back.
#[derive(Deserialize, ToSchema)]
pub struct UpdateEquipmentRequest {
    pub name: String,
    #[serde(rename = "type")]
    pub equipment_type: String,
    pub brand: Option<String>,
    pub model: Option<String>,
    pub notes: Option<String>,
    pub purchased_at: Option<i64>,
    /// Where it stands: `new`, `spare`, `lent` (ours, with someone else),
    /// `on_loan` (borrowed), or gone for good — `sold`, `returned`,
    /// `retired`. Absent clears it.
    #[schema(pattern = "^(new|spare|lent|on_loan|sold|returned|retired)$")]
    pub status: Option<String>,
    /// When it left, unix seconds. Kept only with a gone status; **absent
    /// leaves the stored date alone**, null clears it.
    #[serde(default, deserialize_with = "double_option")]
    #[schema(value_type = Option<i64>)]
    pub left_at: Option<Option<i64>>,
    /// When the loan ends, unix seconds. Kept only with `on_loan` or `lent`;
    /// absent leaves it alone, null clears it.
    #[serde(default, deserialize_with = "double_option")]
    #[schema(value_type = Option<i64>)]
    pub due_back: Option<Option<i64>>,
    /// Other names this box reports as. **The one field absent leaves alone**
    /// rather than clearing: gear editors that predate it send the record
    /// without it, and must not wipe what the inbox remembered.
    #[serde(default)]
    pub aliases: Option<Vec<String>>,
}

/// Update gear.
///
/// Session-only. A **whole-record replace**, not a partial patch — every
/// field is written, so an omitted `brand` clears the brand. Send the full
/// record back.
#[utoipa::path(
    patch,
    path = "/api/v1/equipment/{id}",
    tag = "Chains",
    params(("id" = i64, Path, description = "The gear.")),
    request_body = UpdateEquipmentRequest,
    responses(
        (status = 200, description = "Updated.", body = Updated),
        (status = 401, response = Unauthorized),
        (status = 404, response = NotFound),
        (status = 409, description = "You already have other gear of that name.", body = ErrorResponse),
    )
)]
async fn update_equipment(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<i64>,
    JsonObject(body): JsonObject<UpdateEquipmentRequest>,
) -> impl IntoResponse {
    use crate::db::gear::{GearDates, GEAR_STATUSES};
    if let Some(st) = body.status.as_deref() {
        if !GEAR_STATUSES.contains(&st) {
            return super::bad_input(format!(
                "status must be one of: {}",
                GEAR_STATUSES.join(", ")
            ));
        }
    }
    let dates = GearDates { left_at: body.left_at, due_back: body.due_back };
    match state
        .db
        .update_equipment(
            user.user_id,
            id,
            &body.name,
            &body.equipment_type,
            body.brand.as_deref(),
            body.model.as_deref(),
            body.notes.as_deref(),
            body.purchased_at,
            body.status.as_deref(),
            dates,
        )
        .await
    {
        Ok(true) => {
            if let Some(aliases) = &body.aliases {
                if let Err(e) = state.db.set_aliases(user.user_id, id, aliases).await {
                    return internal(e);
                }
            }
            (StatusCode::OK, Json(Updated { id, status: "updated" })).into_response()
        }
        Ok(false) => (
            StatusCode::NOT_FOUND,
            Json(ErrorResponse { code: 404, error: "Equipment not found".into() }),
        )
            .into_response(),
        Err(e) if name_taken(&e) => (
            StatusCode::CONFLICT,
            Json(ErrorResponse {
                code: 409,
                error: format!("You already have gear called '{}'", body.name),
            }),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { code: 500, error: e.to_string() }),
        )
            .into_response(),
    }
}

/// Delete gear.
///
/// Session-only. Chains referencing it stay readable — every component
/// keeps a name snapshot alongside its optional `equipment_id`.
#[utoipa::path(
    delete,
    path = "/api/v1/equipment/{id}",
    tag = "Chains",
    params(("id" = i64, Path, description = "The gear.")),
    responses(
        (status = 204, description = "Deleted."),
        (status = 401, response = Unauthorized),
        (status = 404, response = NotFound),
    )
)]
async fn delete_equipment(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<i64>,
) -> impl IntoResponse {
    match state.db.delete_equipment(user.user_id, id).await {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => (
            StatusCode::NOT_FOUND,
            Json(ErrorResponse { code: 404, error: "Equipment not found".into() }),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { code: 500, error: e.to_string() }),
        )
            .into_response(),
    }
}

// ── Output-device → chain bindings (Phase B) ──

/// Output-device bindings.
///
/// Scope: `read` *(since v0.37)*. Rung 2 of the chain ladder.
#[utoipa::path(
    get,
    path = "/api/v1/bindings",
    tag = "Chains",
    security(("sessionCookie" = []), ("apiToken" = ["read"])),
    responses(
        (status = 200, description = "OK.", body = BindingList),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
    )
)]
async fn list_bindings(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
) -> impl IntoResponse {
    let device_bindings = match state.db.list_device_bindings(user.user_id).await {
        Ok(rows) => rows,
        Err(e) => return internal(e),
    };
    match state.db.list_bindings(user.user_id).await {
        Ok(bindings) => {
            (StatusCode::OK, Json(BindingList { bindings, device_bindings })).into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { code: 500, error: e.to_string() }),
        )
            .into_response(),
    }
}

#[derive(Deserialize, ToSchema)]
pub struct SetBindingRequest {
    /// The output device, as a client reports it in
    /// `tapedeck_device.output_device`.
    pub identifier: String,
    /// The chain it maps to. **Required: `null` clears the mapping; absent is
    /// a 400.** Must be one of your chains.
    #[serde(default, deserialize_with = "deserialize_some")]
    #[schema(value_type = Option<i64>, required = true)]
    pub chain_id: Option<Option<i64>>,
    /// Which option (variant) of that chain this output carries. Absent or
    /// `null` is the chain as wired. Must be a variant of `chain_id`.
    // A plain `Option` on purpose, unlike `chain_id`: the variant is always
    // rewritten along with the chain — a variant left over from the previous
    // chain would pair listens with gear never fitted together — so absent and
    // null mean the same thing here, as they do on a session.
    #[serde(default)]
    pub chain_variant_id: Option<i64>,
    /// The box this output belongs to, for an output learned per box (see
    /// `device_bindings` in the list). Absent maps the output by name, from
    /// anything — the rung below.
    #[serde(default)]
    pub equipment_id: Option<i64>,
}

/// Bind an output device name to a chain, and to an option of it.
///
/// Session-only. Rung 2 of the chain ladder, and the only rung that also
/// names an option: listens through this output are saved with
/// `chain_variant_id`, so their hours land on the gear that option fits.
/// Sending a chain always rewrites the option.
#[utoipa::path(
    put,
    path = "/api/v1/bindings",
    tag = "Chains",
    request_body = SetBindingRequest,
    responses(
        (status = 200, description = "Saved. `status` is `ok`.", body = OkResponse),
        (status = 400, description = "`chain_id` absent, or an option (`variant_id`) sent without its chain.", body = ErrorResponse),
        (status = 401, response = Unauthorized),
        (status = 404, description = "The chain or gear named is not yours, or the option is not one of that chain's.", body = ErrorResponse),
    )
)]
async fn set_binding(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    JsonObject(body): JsonObject<SetBindingRequest>,
) -> impl IntoResponse {
    let Some(chain_id) = body.chain_id else {
        return bad("chain_id is required — send a chain id, or an explicit null to clear it");
    };
    // A chain id from a request body is user input — check it is the caller's,
    // as the device setter does. Without this a binding could point at another
    // household member's chain, and every listen through that output would be
    // attributed to gear that is not the listener's.
    if let Some(cid) = chain_id {
        match state.db.get_chain(user.user_id, cid).await {
            Ok(Some(_)) => {}
            Ok(None) => return not_found("Unknown signal chain"),
            Err(e) => return internal(e),
        }
    }
    // A setup only means anything on its own chain — `variant_fits_chain`
    // checks both that and ownership. A setup with no chain is refused rather
    // than quietly dropped, since it is a request that cannot be what was meant.
    if let Some(vid) = body.chain_variant_id {
        let Some(cid) = chain_id else {
            return bad("An option needs its chain — send chain_id too");
        };
        match state.db.variant_fits_chain(user.user_id, vid, cid).await {
            Ok(true) => {}
            // A 404, not a 400: the request is well formed, and that setup
            // does not exist *for that chain* (#139).
            Ok(false) => return not_found("That option isn't one of that chain's"),
            Err(e) => return internal(e),
        }
    }
    let saved = match body.equipment_id {
        Some(eq) => {
            match state.db.owns_equipment(user.user_id, eq).await {
                Ok(true) => {}
                Ok(false) => return not_found("Unknown gear"),
                Err(e) => return internal(e),
            }
            state
                .db
                .set_device_binding(
                    user.user_id,
                    eq,
                    &body.identifier,
                    chain_id,
                    body.chain_variant_id,
                )
                .await
        }
        None => {
            state
                .db
                .set_binding(user.user_id, &body.identifier, chain_id, body.chain_variant_id)
                .await
        }
    };
    match saved {
        Ok(()) => (StatusCode::OK, OkResponse::new("ok")).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { code: 500, error: e.to_string() }),
        )
            .into_response(),
    }
}

/// Remove a binding.
///
/// Session-only.
#[utoipa::path(
    delete,
    path = "/api/v1/bindings/{id}",
    tag = "Chains",
    params(("id" = i64, Path, description = "The binding.")),
    responses(
        (status = 204, description = "Deleted."),
        (status = 401, response = Unauthorized),
        (status = 404, response = NotFound),
    )
)]
async fn delete_binding(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<i64>,
) -> impl IntoResponse {
    match state.db.delete_binding(user.user_id, id).await {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => (
            StatusCode::NOT_FOUND,
            Json(ErrorResponse { code: 404, error: "Binding not found".into() }),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse { code: 500, error: e.to_string() }),
        )
            .into_response(),
    }
}

// ── Rules by player and service (#155) ──

/// Every rule of yours.
#[derive(Serialize, ToSchema)]
pub struct ListenRules {
    pub rules: Vec<ListenRule>,
}

/// What a listen's player and service decide. Name a player, a service or
/// both; give a chain, a format or both.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PutListenRule {
    /// The player as listens name it (History's facets list them). Matched
    /// case-insensitively. At most 200 characters.
    #[schema(max_length = 200)]
    pub media_player: Option<String>,
    /// The service: the name the client sent, or its domain.
    #[schema(max_length = 200)]
    pub music_service: Option<String>,
    /// One of your chains.
    pub chain_id: Option<i64>,
    /// A format preset's id, from `GET /api/v1/formats/presets`.
    #[schema(example = "opus-128")]
    pub preset: Option<String>,
}

/// Your rules for listens by player and service.
///
/// Session-only. A rule files new listens from a player, through a service,
/// or both at once under one of your chains, declares their format, or does
/// both. A rule naming both beats a player's, which beats a service's; the
/// chain and the format are chosen separately. For the chain it is a rung of
/// the ladder below the output bindings and above the submitting token's
/// default chain. A format is only declared for a listen whose client sent
/// none, and never counted as a measured one.
#[utoipa::path(
    get,
    path = "/api/v1/chains/rules",
    tag = "Chains",
    responses(
        (status = 200, description = "OK.", body = ListenRules),
        (status = 401, response = Unauthorized),
    )
)]
async fn list_listen_rules(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
) -> impl IntoResponse {
    match state.db.listen_rules(user.user_id).await {
        Ok(rules) => Json(ListenRules { rules }).into_response(),
        Err(e) => internal(e),
    }
}

/// Add a rule, or change an existing one.
///
/// Session-only. One rule per pair of player and service: sending the same
/// pair again replaces its chain and format. **400** without a player or a
/// service, or without a chain or a format.
#[utoipa::path(
    post,
    path = "/api/v1/chains/rules",
    tag = "Chains",
    request_body(content = PutListenRule, example = json!({
        "media_player": "Sonora", "music_service": "YouTube Music", "preset": "opus-128"
    })),
    responses(
        (status = 200, description = "Saved; the rule's id.", body = IdResponse),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 404, description = "No such chain or preset.", body = ErrorResponse),
    )
)]
async fn put_listen_rule(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    JsonObject(body): JsonObject<PutListenRule>,
) -> impl IntoResponse {
    let named = |v: &Option<String>| v.as_deref().unwrap_or_default().trim().to_string();
    let (player, service) = (named(&body.media_player), named(&body.music_service));
    if player.is_empty() && service.is_empty() {
        return bad("Name a media_player, a music_service or both");
    }
    if player.chars().count() > 200 || service.chars().count() > 200 {
        return bad("A player or service is at most 200 characters");
    }
    if body.chain_id.is_none() && body.preset.is_none() {
        return bad("Give a chain_id, a preset or both");
    }
    if let Some(chain) = body.chain_id {
        match state.db.get_chain(user.user_id, chain).await {
            Ok(Some(_)) => {}
            Ok(None) => return not_found("No such chain"),
            Err(e) => return internal(e),
        }
    }
    if let Some(preset) = &body.preset {
        match state.db.format_preset(user.user_id, preset).await {
            Ok(Some(_)) => {}
            Ok(None) => return not_found("No such format preset"),
            Err(e) => return internal(e),
        }
    }
    let saved = state
        .db
        .put_listen_rule(user.user_id, &player, &service, body.chain_id, body.preset.as_deref())
        .await;
    match saved {
        Ok(id) => Json(IdResponse { id }).into_response(),
        Err(e) => internal(e),
    }
}

/// Remove a rule.
///
/// Session-only. Listens it already filed keep their chain and format.
#[utoipa::path(
    delete,
    path = "/api/v1/chains/rules/{id}",
    tag = "Chains",
    params(("id" = i64, Path)),
    responses(
        (status = 204, description = "Removed."),
        (status = 401, response = Unauthorized),
        (status = 404, response = NotFound),
    )
)]
async fn delete_listen_rule(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<i64>,
) -> impl IntoResponse {
    match state.db.delete_listen_rule(user.user_id, id).await {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => not_found("No such rule"),
        Err(e) => internal(e),
    }
}

/// What to do about the listens already here.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RuleFormats {
    /// `apply` declares the rule's format for every listen it matches that
    /// has none. `clear` takes back every format this rule declared.
    #[schema(pattern = "^(apply|clear)$", example = "apply")]
    pub action: String,
    /// With `apply`: count the listens and change nothing.
    #[serde(default)]
    pub dry_run: bool,
}

/// How many listens.
#[derive(Serialize, ToSchema)]
pub struct RuleFormatsDone {
    pub listens: i64,
}

/// Declare a rule's format for listens already here, or take it back.
///
/// Session-only. Listens with a format, reported or declared, are never
/// touched by `apply`, and `clear` only undoes what this rule declared.
#[utoipa::path(
    post,
    path = "/api/v1/chains/rules/{id}/formats",
    tag = "Chains",
    params(("id" = i64, Path)),
    request_body = RuleFormats,
    responses(
        (status = 200, description = "Done, or counted.", body = RuleFormatsDone),
        (status = 400, description = "An unknown action, or the rule names no format.",
            body = ErrorResponse),
        (status = 401, response = Unauthorized),
        (status = 404, response = NotFound),
    )
)]
async fn rule_formats(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<i64>,
    JsonObject(body): JsonObject<RuleFormats>,
) -> impl IntoResponse {
    if !matches!(body.action.as_str(), "apply" | "clear") {
        return bad("action must be apply or clear");
    }
    let rule = match state.db.listen_rules(user.user_id).await {
        Ok(rules) => match rules.into_iter().find(|r| r.id == id) {
            Some(r) => r,
            None => return not_found("No such rule"),
        },
        Err(e) => return internal(e),
    };
    let done = if body.action == "clear" {
        state.db.clear_rule_formats(user.user_id, id).await
    } else {
        let Some(preset) = &rule.preset else { return bad("This rule names no format") };
        match state.db.format_preset(user.user_id, preset).await {
            Ok(Some(p)) => {
                state.db.apply_rule_format(user.user_id, &rule, &p.format, body.dry_run).await
            }
            Ok(None) => return bad("This rule names no format"),
            Err(e) => return internal(e),
        }
    };
    match done {
        Ok(listens) => Json(RuleFormatsDone { listens }).into_response(),
        Err(e) => internal(e),
    }
}

// ── Format presets and listening profiles (#155) ──

/// Every format preset you can use.
#[derive(Serialize, ToSchema)]
pub struct FormatPresets {
    /// The built-in ones, then yours.
    pub presets: Vec<FormatPreset>,
}

/// A preset of your own.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewFormatPreset {
    /// Empty or absent: named after the format, such as "Opus 510 kbps".
    #[schema(max_length = 100)]
    pub name: Option<String>,
    #[schema(example = "opus", pattern = "\\S", max_length = 32)]
    pub codec: String,
    /// kbps.
    #[schema(minimum = 8, maximum = 50000)]
    pub bitrate: Option<i32>,
    /// Hz.
    #[schema(minimum = 8000, maximum = 50000000)]
    pub sample_rate: Option<i32>,
    #[schema(minimum = 1, maximum = 64)]
    pub bit_depth: Option<i32>,
}

/// The id a new preset got.
#[derive(Serialize, ToSchema)]
pub struct FormatPresetId {
    pub id: String,
}

/// The format presets.
///
/// Session-only. The usual bitrates of MP3, AAC, Opus and Ogg Vorbis, the
/// usual depths and rates of FLAC, ALAC, WAV and AIFF, and your own.
#[utoipa::path(
    get,
    path = "/api/v1/formats/presets",
    tag = "Chains",
    responses(
        (status = 200, description = "OK.", body = FormatPresets),
        (status = 401, response = Unauthorized),
    )
)]
async fn list_format_presets(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
) -> impl IntoResponse {
    match state.db.format_presets(user.user_id).await {
        Ok(presets) => Json(FormatPresets { presets }).into_response(),
        Err(e) => internal(e),
    }
}

/// Add a format preset of your own.
///
/// Session-only.
#[utoipa::path(
    post,
    path = "/api/v1/formats/presets",
    tag = "Chains",
    request_body = NewFormatPreset,
    responses(
        (status = 200, description = "Saved.", body = FormatPresetId),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
    )
)]
async fn add_format_preset(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    JsonObject(body): JsonObject<NewFormatPreset>,
) -> impl IntoResponse {
    let format = Format {
        codec: body.codec,
        bitrate: body.bitrate,
        sample_rate: body.sample_rate,
        bit_depth: body.bit_depth,
    };
    let format = match format.check() {
        Ok(f) => f,
        Err(why) => return bad(why),
    };
    let name = body.name.as_deref().map(str::trim).filter(|n| !n.is_empty());
    let name = name.map(str::to_string).unwrap_or_else(|| format.label());
    if name.chars().count() > 100 {
        return bad("name is at most 100 characters");
    }
    match state.db.add_format_preset(user.user_id, &name, &format).await {
        Ok(id) => Json(FormatPresetId { id }).into_response(),
        Err(e) => internal(e),
    }
}

/// Remove one of your format presets.
///
/// Session-only. Formats already declared with it stay. **409** while a rule
/// or a listening profile uses it.
#[utoipa::path(
    delete,
    path = "/api/v1/formats/presets/{id}",
    tag = "Chains",
    params(("id" = String, Path, description = "Such as `own-7`. A built-in one can't be removed.")),
    responses(
        (status = 204, description = "Removed."),
        (status = 401, response = Unauthorized),
        (status = 404, response = NotFound),
        (status = 409, description = "In use.", body = ErrorResponse),
    )
)]
async fn delete_format_preset(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match state.db.delete_format_preset(user.user_id, &id).await {
        Ok(Some(0)) => StatusCode::NO_CONTENT.into_response(),
        Ok(Some(n)) => (
            StatusCode::CONFLICT,
            Json(ErrorResponse {
                code: 409,
                error: format!("{n} rule(s) or listening profile(s) use this preset"),
            }),
        )
            .into_response(),
        Ok(None) => not_found("No such preset of yours"),
        Err(e) => internal(e),
    }
}

/// Your listening profiles.
#[derive(Serialize, ToSchema)]
pub struct ListeningProfiles {
    pub profiles: Vec<ListeningProfile>,
}

/// A new listening profile.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewListeningProfile {
    #[schema(example = "Tidal on the kitchen player", pattern = "\\S", max_length = 100)]
    pub name: String,
    /// A format preset's id.
    #[schema(example = "flac-16-44100")]
    pub preset: String,
}

/// The profile to switch to.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SwitchProfile {
    /// A profile's id, or `null` to switch the current one off. Required.
    #[serde(default, deserialize_with = "double_option")]
    #[schema(value_type = Option<i64>, required = true)]
    pub profile_id: Option<Option<i64>>,
}

/// Your listening profiles, and which one is on.
///
/// Scope: `read`. While a profile is on, every listen played then whose
/// client sent no format gets the profile's, declared rather than measured.
#[utoipa::path(
    get,
    path = "/api/v1/now-playing/profile",
    tag = "Listens",
    security(("apiToken" = ["read"]), ("sessionCookie" = [])),
    responses(
        (status = 200, description = "OK.", body = ListeningProfiles),
        (status = 401, response = Unauthorized),
        (status = 403, response = crate::openapi::Forbidden),
    )
)]
async fn listening_profiles(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
) -> impl IntoResponse {
    match state.db.listening_profiles(user.user_id).await {
        Ok(profiles) => Json(ListeningProfiles { profiles }).into_response(),
        Err(e) => internal(e),
    }
}

/// Switch to a listening profile, or switch the current one off.
///
/// Scope: `write`. It stays on until you switch it off or to another. It beats
/// a rule's format, and never replaces one the player reported.
#[utoipa::path(
    post,
    path = "/api/v1/now-playing/profile",
    tag = "Listens",
    security(("apiToken" = ["write"]), ("sessionCookie" = [])),
    request_body(content = SwitchProfile, example = json!({ "profile_id": null })),
    responses(
        (status = 200, description = "Switched.", body = ListeningProfiles),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 403, response = crate::openapi::Forbidden),
        (status = 404, response = NotFound),
    )
)]
async fn switch_listening_profile(
    State(state): State<Arc<AppState>>,
    WriteAuth { user }: WriteAuth,
    JsonObject(body): JsonObject<SwitchProfile>,
) -> impl IntoResponse {
    let Some(profile) = body.profile_id else {
        return bad("profile_id is required: a profile's id, or null to switch it off");
    };
    let now = crate::db::Database::now_secs();
    match state.db.switch_listening_profile(user.user_id, profile, now).await {
        Ok(true) => {}
        Ok(false) => return not_found("No such profile"),
        Err(e) => return internal(e),
    }
    match state.db.listening_profiles(user.user_id).await {
        Ok(profiles) => Json(ListeningProfiles { profiles }).into_response(),
        Err(e) => internal(e),
    }
}

/// Add a listening profile.
///
/// Session-only. It starts switched off.
#[utoipa::path(
    post,
    path = "/api/v1/formats/profiles",
    tag = "Chains",
    request_body = NewListeningProfile,
    responses(
        (status = 200, description = "Saved; the profile's id.", body = IdResponse),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 404, description = "No such preset.", body = ErrorResponse),
    )
)]
async fn add_listening_profile(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    JsonObject(body): JsonObject<NewListeningProfile>,
) -> impl IntoResponse {
    let name = body.name.trim();
    if name.is_empty() || name.chars().count() > 100 {
        return bad("name must be 1 to 100 characters");
    }
    match state.db.format_preset(user.user_id, &body.preset).await {
        Ok(Some(_)) => {}
        Ok(None) => return not_found("No such format preset"),
        Err(e) => return internal(e),
    }
    match state.db.add_listening_profile(user.user_id, name, &body.preset).await {
        Ok(id) => Json(IdResponse { id }).into_response(),
        Err(e) => internal(e),
    }
}

/// Remove a listening profile.
///
/// Session-only. Switches it off if it is on; formats it declared stay.
#[utoipa::path(
    delete,
    path = "/api/v1/formats/profiles/{id}",
    tag = "Chains",
    params(("id" = i64, Path)),
    responses(
        (status = 204, description = "Removed."),
        (status = 401, response = Unauthorized),
        (status = 404, response = NotFound),
    )
)]
async fn delete_listening_profile(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<i64>,
) -> impl IntoResponse {
    match state.db.delete_listening_profile(user.user_id, id).await {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => not_found("No such profile"),
        Err(e) => internal(e),
    }
}

#[derive(Serialize, ToSchema)]
#[schema(as = ChainRuleId)]
pub struct IdResponse {
    pub id: i64,
}

#[derive(utoipa::OpenApi)]
#[openapi(paths(
    list_listen_rules,
    put_listen_rule,
    delete_listen_rule,
    rule_formats,
    list_format_presets,
    add_format_preset,
    delete_format_preset,
    add_listening_profile,
    delete_listening_profile,
    listening_profiles,
    switch_listening_profile,
    create_chain,
    list_chains,
    get_chain,
    update_chain,
    delete_chain,
    list_variants,
    create_variant,
    update_variant,
    delete_variant,
    promote_variant,
    list_duplicates,
    fold_chain,
    list_devices,
    set_device_chain,
    name_device,
    create_equipment,
    list_equipment,
    update_equipment,
    delete_equipment,
    list_bindings,
    set_binding,
    delete_binding,
    chain_inbox,
    answer_inbox_where,
    answer_inbox_box,
    dismiss_inbox,
    delete_device_binding,
    list_rooms,
    create_room,
    update_room,
    delete_room,
    set_chain_rooms,
    whats_on,
    fit_slot,
    merge_chain,
    retire_moods,
    save_route,
    file_spool,
))]
pub struct Api;

#[derive(Deserialize, ToSchema)]
pub struct FileSpoolRequest {
    /// The chain to file them under; absent or null is At a friend's (made
    /// if it does not exist yet).
    #[serde(default)]
    pub chain_id: Option<i64>,
}

/// What filing Shared Spool plays did.
#[derive(Serialize, ToSchema)]
pub struct SpoolFiled {
    /// Plays filed, skips excluded.
    pub moved: i64,
    /// The chain they went to.
    pub chain_id: i64,
}

/// File accepted Shared Spool plays that landed on no chain.
///
/// Session-only. Every such play goes to the chain given, or to At a
/// friend's. They were accepted before At a friend's existed; new ones land
/// there on their own.
#[utoipa::path(
    post,
    path = "/api/v1/chains/inbox/spool",
    tag = "Chains",
    request_body = FileSpoolRequest,
    responses(
        (status = 200, description = "Filed.", body = SpoolFiled),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 404, description = "The chain is not yours.", body = ErrorResponse),
    )
)]
async fn file_spool(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    JsonObject(body): JsonObject<FileSpoolRequest>,
) -> impl IntoResponse {
    match state.db.file_spool_plays(user.user_id, body.chain_id).await {
        Ok(Ok((moved, chain_id))) => {
            (StatusCode::OK, Json(SpoolFiled { moved, chain_id })).into_response()
        }
        Ok(Err(why)) => db_refused(&why),
        Err(e) => internal(e),
    }
}

// ── The route editor ──

#[derive(Deserialize, ToSchema)]
pub struct SaveRouteRequest {
    /// The steps in order, as the editor wired them. Slot `options` travel
    /// on the steps; leaving them out keeps the ones a step had. At least one
    /// step has a name.
    #[schema(min_items = 1)]
    pub components: Vec<ChainComponent>,
    /// `keep`: plays already logged keep the route they had (from now on).
    /// `rewrite`: every play ever logged here is read through the new route.
    /// Required: on an endpoint that can move every hour of a chain, "which
    /// one" must never be a default.
    #[schema(pattern = "^(keep|rewrite)$")]
    pub past: String,
}

/// Save a chain's route from the route editor.
///
/// Session-only. With `past: keep` the old route is kept as hidden history:
/// past plays stay on it, every other variant keeps naming the gear it did,
/// and a switch now starts the new route with whatever was on at its slots
/// (outputs that pick gear by themselves keep picking it). With `past:
/// rewrite` the steps are replaced and every past play is read through them.
/// Name, icon and the rest stay with `PATCH /api/v1/chains/{id}`.
#[utoipa::path(
    put,
    path = "/api/v1/chains/{id}/route",
    tag = "Chains",
    params(("id" = i64, Path, description = "The chain.")),
    request_body = SaveRouteRequest,
    responses(
        (status = 200, description = "Saved.", body = RouteSaved),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 404, description = "No such chain, or the route names gear that isn't yours.", body = ErrorResponse),
        (status = 409, description = "At a friend's has no route.", body = ErrorResponse),
    )
)]
async fn save_route(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<i64>,
    JsonObject(body): JsonObject<SaveRouteRequest>,
) -> impl IntoResponse {
    let keep = match body.past.as_str() {
        "keep" => true,
        "rewrite" => false,
        _ => return bad("past must be keep or rewrite"),
    };
    match state.db.save_route(user.user_id, id, &body.components, keep).await {
        Ok(Ok(out)) => (StatusCode::OK, Json(out)).into_response(),
        Ok(Err(why)) => db_refused(&why),
        Err(e) => internal(e),
    }
}

// ── What's on now ──
//
// A slot is a chain step with options; a switch is recorded with when it
// happened and files plays with the pick. See `db::fittings`.

/// What is on at each slot of a chain, and what the picker offers.
///
/// Scope: `read`. Each option carries its purchase date and first play ("in
/// use since"), and the outputs that pick it by themselves. `last_play_end`
/// is when the chain's last play ended, for "right after the last play here".
#[utoipa::path(
    get,
    path = "/api/v1/chains/{id}/whats-on",
    tag = "Chains",
    params(("id" = i64, Path, description = "The chain.")),
    security(("sessionCookie" = []), ("apiToken" = ["read"])),
    responses(
        (status = 200, description = "OK.", body = WhatsOn),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
        (status = 404, response = NotFound),
    )
)]
async fn whats_on(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
    Path(id): Path<i64>,
) -> impl IntoResponse {
    match state.db.whats_on(user.user_id, id).await {
        Ok(Some(w)) => (StatusCode::OK, Json(w)).into_response(),
        Ok(None) => not_found("No such chain"),
        Err(e) => internal(e),
    }
}

#[derive(Deserialize, ToSchema)]
pub struct FitRequest {
    /// The slot: the step's position in the chain.
    pub position: i64,
    /// The gear to put on, one of the slot's options.
    pub equipment_id: i64,
    /// From when, unix seconds. Absent is now. Earlier is a backdate: the
    /// plays from then up to the next recorded switch of this step move to
    /// the new pick, and later switches stay as they are.
    #[serde(default)]
    pub since: Option<i64>,
    /// `true` counts what would move and writes nothing. Required, so a
    /// preview can never be sent as the real thing by leaving it out.
    pub dry_run: bool,
}

/// Switch what is on at a slot, now or since a moment.
///
/// Session-only. Only plays filed with the pick in effect at their time
/// move, so a play an output picked by itself stays where it is. Other
/// slots' picks are never changed. `moved` counts plays, skips excluded.
#[utoipa::path(
    post,
    path = "/api/v1/chains/{id}/fit",
    tag = "Chains",
    params(("id" = i64, Path, description = "The chain.")),
    request_body = FitRequest,
    responses(
        (status = 200, description = "Switched, or what a switch would move.", body = FitOutcome),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 404, response = NotFound),
        (status = 409, description = "That step has no options to pick from.", body = ErrorResponse),
    )
)]
async fn fit_slot(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<i64>,
    JsonObject(body): JsonObject<FitRequest>,
) -> impl IntoResponse {
    match state
        .db
        .fit(user.user_id, id, body.position, body.equipment_id, body.since, body.dry_run)
        .await
    {
        Ok(Ok(out)) => (StatusCode::OK, Json(out)).into_response(),
        Ok(Err(FitRefusal::NoChain)) => not_found("No such chain"),
        // The chain as stored has no choice at that step: a conflict with
        // what is there, not a malformed request (#139).
        Ok(Err(FitRefusal::NotASlot)) => conflict("That step has no options to pick from"),
        Ok(Err(FitRefusal::NotAnOption)) => bad("That gear is not one of this step's options"),
        Ok(Err(FitRefusal::InFuture)) => bad("A switch cannot start in the future"),
        Ok(Err(FitRefusal::BeforeRouteChange)) => {
            bad("That is before the route last changed; pick a time after it")
        }
        Err(e) => internal(e),
    }
}

#[derive(Deserialize, ToSchema)]
#[schema(as = MergeChainRequest)]
pub struct MergeRequest {
    /// The chain that becomes an option on this one, and is then deleted.
    pub from_chain_id: i64,
}

/// Merge a chain that differs at one box into this one, as an option there.
///
/// Session-only, and not reversible. The two must differ at exactly one
/// step past the player (a different player is a different chain). The
/// other chain's listens, outputs, defaults and rooms move here, filed with
/// that option, and the other chain is deleted.
#[utoipa::path(
    post,
    path = "/api/v1/chains/{id}/merge",
    tag = "Chains",
    params(("id" = i64, Path, description = "The chain kept.")),
    request_body = MergeRequest,
    responses(
        (status = 200, description = "Merged. The counts are what moved.", body = FoldOutcome),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 404, description = "Either chain is not yours.", body = ErrorResponse),
        (status = 409, description = "The two chains differ at more than one step, or are wired the same.", body = ErrorResponse),
    )
)]
async fn merge_chain(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<i64>,
    JsonObject(body): JsonObject<MergeRequest>,
) -> impl IntoResponse {
    match state.db.merge_as_option(user.user_id, id, body.from_chain_id).await {
        Ok(Ok(out)) => (StatusCode::OK, Json::<FoldOutcome>(out)).into_response(),
        Ok(Err(why)) => db_refused(&why),
        Err(e) => internal(e),
    }
}

#[derive(Deserialize, ToSchema)]
pub struct RetireMoodsRequest {
    /// The options to retire, from the `moods` question.
    pub variant_ids: Vec<i64>,
}

/// Turn named options that change no gear into session titles.
///
/// Session-only. Each one's name becomes the title of the sittings its plays
/// are in, where a sitting has no title yet, and the option is removed. The
/// plays keep their chain; the gear was the same, so no hour moves. Ids that
/// are not such an option of yours are ignored.
#[utoipa::path(
    post,
    path = "/api/v1/chains/inbox/moods",
    tag = "Chains",
    request_body = RetireMoodsRequest,
    responses(
        (status = 200, description = "What changed.", body = MoodsRetired),
        (status = 401, response = Unauthorized),
    )
)]
async fn retire_moods(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    JsonObject(body): JsonObject<RetireMoodsRequest>,
) -> impl IntoResponse {
    match state.db.retire_mood_setups(user.user_id, &body.variant_ids).await {
        Ok(out) => (StatusCode::OK, Json(out)).into_response(),
        Err(e) => internal(e),
    }
}

// ── The Signal Chains inbox ──
//
// Asks about plays that landed in no chain, once each, and remembers the
// answer as a rule so future plays find the chain. Computed on read; only
// "not now" is stored. Nothing is assigned without an answer.

#[derive(Serialize, ToSchema)]
pub struct InboxList {
    pub questions: Vec<InboxQuestion>,
    /// How far back the questions look, in days.
    pub window_days: i64,
}

#[derive(Deserialize, ToSchema)]
pub struct AnswerWhereRequest {
    /// Echo the question's `device`, `token`, `output` and `source_name`: they
    /// identify the plays and decide which rule is written.
    #[serde(default)]
    pub device_id: Option<i64>,
    #[serde(default)]
    pub token_id: Option<i64>,
    #[serde(default)]
    pub output: Option<String>,
    pub source_name: String,
    /// The question's `since`, so "also file them" moves exactly the plays it
    /// counted.
    pub since: i64,
    /// Where they should have gone. One of your chains.
    pub chain_id: i64,
    /// An option of that chain; only remembered on an output rule.
    #[serde(default)]
    pub chain_variant_id: Option<i64>,
    /// Also file the counted plays. **Required**, because it changes history.
    #[schema(value_type = bool, required = true)]
    pub backfill: Option<bool>,
}

#[derive(Deserialize, ToSchema)]
pub struct AnswerBoxRequest {
    /// The box they are. One of your gear.
    pub equipment_id: i64,
    #[serde(default)]
    pub device_ids: Vec<i64>,
    #[serde(default)]
    pub token_ids: Vec<i64>,
    /// Remember this as another name the box reports as (a model number), so
    /// the next reporter carrying it is suggested. Optional.
    #[serde(default)]
    pub alias: Option<String>,
}

#[derive(Deserialize, ToSchema)]
pub struct DismissRequest {
    /// The question's `key`.
    pub key: String,
}

/// The questions about plays that landed in no chain, and about slots.
///
/// Session-only. From the last 30 days, grouped by where the plays came from:
/// first which box a device or token is (`same_box`, `which_box`), then where
/// unfiled plays should have gone (`where`), most plays first. Then chains
/// that differ at one box and could be one chain with an option (`merge`),
/// and named options that change no gear (`moods`). Questions put off with
/// "not now" are left out for 30 days.
#[utoipa::path(
    get,
    path = "/api/v1/chains/inbox",
    tag = "Chains",
    responses(
        (status = 200, description = "OK.", body = InboxList),
        (status = 401, response = Unauthorized),
    )
)]
async fn chain_inbox(State(state): State<Arc<AppState>>, user: AuthUser) -> impl IntoResponse {
    if let Err(e) = state.db.adopt_setups(user.user_id).await {
        return internal(e);
    }
    let slots = match state.db.slot_questions(user.user_id).await {
        Ok(q) => q,
        Err(e) => return internal(e),
    };
    match state.db.chain_inbox(user.user_id).await.map(|mut q| {
        q.extend(slots);
        q
    }) {
        Ok(questions) => (
            StatusCode::OK,
            Json(InboxList { questions, window_days: crate::db::INBOX_WINDOW_SECS / 86_400 }),
        )
            .into_response(),
        Err(e) => internal(e),
    }
}

/// Answer "where were you?" for plays that landed in no chain.
///
/// Session-only. Writes the most specific rule the plays allow, so future
/// ones find the chain: an output (of the box when the reporter is tied to
/// one), else the token's default chain, else the device's. With none of
/// those (`rule: none`) nothing can be remembered and only the counted plays
/// can be filed. `backfill` files the plays the question counted, no others.
#[utoipa::path(
    post,
    path = "/api/v1/chains/inbox/where",
    tag = "Chains",
    request_body = AnswerWhereRequest,
    responses(
        (status = 200, description = "The rule written and the plays filed.", body = WhereAnswered),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 404, description = "The chain is not yours, or the option is not one of that chain's.", body = ErrorResponse),
    )
)]
async fn answer_inbox_where(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    JsonObject(body): JsonObject<AnswerWhereRequest>,
) -> impl IntoResponse {
    let Some(backfill) = body.backfill else {
        return bad("backfill is required — say whether to file the counted plays too");
    };
    match state.db.get_chain(user.user_id, body.chain_id).await {
        Ok(Some(_)) => {}
        Ok(None) => return not_found("Unknown signal chain"),
        Err(e) => return internal(e),
    }
    if let Some(vid) = body.chain_variant_id {
        match state.db.variant_fits_chain(user.user_id, vid, body.chain_id).await {
            Ok(true) => {}
            // A 404, not a 400: the request is well formed, and that setup
            // does not exist *for that chain* (#139).
            Ok(false) => return not_found("That option isn't one of that chain's"),
            Err(e) => return internal(e),
        }
    }
    let output = body.output.as_deref().map(str::trim).filter(|s| !s.is_empty());
    match state
        .db
        .answer_where(
            user.user_id,
            body.device_id,
            body.token_id,
            output,
            &body.source_name,
            body.since,
            body.chain_id,
            body.chain_variant_id,
            backfill,
        )
        .await
    {
        Ok(done) => (StatusCode::OK, Json(done)).into_response(),
        Err(e) => internal(e),
    }
}

/// Tie devices and tokens to the box they are.
///
/// Session-only. Answers "are these your Xperia?" and "which box is this?".
/// Hours never move: grouping changes how reporters are drawn and which
/// outputs are learned per box, not where any listen was attributed. Ids that
/// are not yours are ignored. `alias` is remembered on the box.
#[utoipa::path(
    post,
    path = "/api/v1/chains/inbox/box",
    tag = "Chains",
    request_body = AnswerBoxRequest,
    responses(
        (status = 200, description = "Tied. `status` is `ok`.", body = OkResponse),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 404, description = "The gear is not yours.", body = ErrorResponse),
    )
)]
async fn answer_inbox_box(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    JsonObject(body): JsonObject<AnswerBoxRequest>,
) -> impl IntoResponse {
    match state.db.owns_equipment(user.user_id, body.equipment_id).await {
        Ok(true) => {}
        Ok(false) => return not_found("Unknown gear"),
        Err(e) => return internal(e),
    }
    if let Err(e) = state
        .db
        .tie_reporters(user.user_id, Some(body.equipment_id), &body.device_ids, &body.token_ids)
        .await
    {
        return internal(e);
    }
    if let Some(alias) = body.alias.as_deref() {
        if let Err(e) = state.db.add_alias(user.user_id, body.equipment_id, alias).await {
            return internal(e);
        }
    }
    (StatusCode::OK, OkResponse::new("ok")).into_response()
}

/// Put an inbox question off for 30 days.
///
/// Session-only.
#[utoipa::path(
    post,
    path = "/api/v1/chains/inbox/dismiss",
    tag = "Chains",
    request_body = DismissRequest,
    responses(
        (status = 200, description = "Put off. `status` is `ok`.", body = OkResponse),
        (status = 401, response = Unauthorized),
    )
)]
async fn dismiss_inbox(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    JsonObject(body): JsonObject<DismissRequest>,
) -> impl IntoResponse {
    match state.db.dismiss_inbox(user.user_id, &body.key).await {
        Ok(()) => (StatusCode::OK, OkResponse::new("ok")).into_response(),
        Err(e) => internal(e),
    }
}

/// Remove an output learned per box.
///
/// Session-only.
#[utoipa::path(
    delete,
    path = "/api/v1/device-bindings/{id}",
    tag = "Chains",
    params(("id" = i64, Path, description = "The output.")),
    responses(
        (status = 204, description = "Deleted."),
        (status = 401, response = Unauthorized),
        (status = 404, response = NotFound),
    )
)]
async fn delete_device_binding(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<i64>,
) -> impl IntoResponse {
    match state.db.delete_device_binding(user.user_id, id).await {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => (
            StatusCode::NOT_FOUND,
            Json(ErrorResponse { code: 404, error: "Output not found".into() }),
        )
            .into_response(),
        Err(e) => internal(e),
    }
}

// ── Rooms ──
//
// Where chains live. Rooms group chains on the Signal Chains page and nothing
// else: no rung of the attribution ladder reads them, so nothing here can move
// a listen or an hour.

#[derive(Serialize, ToSchema)]
pub struct RoomList {
    pub rooms: Vec<Room>,
}

#[derive(Deserialize, ToSchema)]
pub struct CreateRoomRequest {
    /// Up to 60 characters; whitespace is collapsed. Not blank.
    #[schema(pattern = "\\S", max_length = 60)]
    pub name: String,
    /// A glyph name from the UI's set. Not validated, like a chain's icon.
    #[serde(default)]
    pub icon: Option<String>,
}

#[derive(Deserialize, ToSchema)]
pub struct UpdateRoomRequest {
    /// A new name, as for a new room. Absent leaves it; a built-in room
    /// cannot be renamed.
    #[serde(default)]
    #[schema(pattern = "\\S", max_length = 60)]
    pub name: Option<String>,
    /// A new icon, or `null` to clear it. Absent leaves it alone.
    #[serde(default, deserialize_with = "deserialize_some")]
    #[schema(value_type = Option<String>)]
    pub icon: Option<Option<String>>,
    /// Position in the order; lower comes first.
    #[serde(default)]
    pub sort: Option<i64>,
}

#[derive(Deserialize, ToSchema)]
pub struct SetChainRoomsRequest {
    /// Every room the chain is in. **Required:** `[]` takes it out of every
    /// room; an absent field is a 400, because this replaces what was there.
    #[schema(value_type = Vec<i64>, required = true)]
    pub room_ids: Option<Vec<i64>>,
}

fn room_refused(r: RoomRefusal) -> axum::response::Response {
    let (status, error) = match r {
        RoomRefusal::NotFound => (StatusCode::NOT_FOUND, "No such room or chain of yours"),
        RoomRefusal::BuiltIn => {
            (StatusCode::CONFLICT, "A built-in room cannot be renamed or deleted")
        }
        RoomRefusal::Duplicate => (StatusCode::CONFLICT, "You already have a room with that name"),
        RoomRefusal::BadName => {
            (StatusCode::BAD_REQUEST, "A room needs a name of 1 to 60 characters")
        }
    };
    (status, Json(ErrorResponse { code: status.as_u16(), error: error.into() })).into_response()
}

fn db_failed(e: sqlx::Error) -> axum::response::Response {
    (StatusCode::INTERNAL_SERVER_ERROR, Json(ErrorResponse { code: 500, error: e.to_string() }))
        .into_response()
}

/// Your rooms, in order, with the chains in each.
///
/// Scope: `read`. The built-in "On the go" room is created the first time this
/// is asked, so it is always there to pick. A chain may appear in several
/// rooms' `chain_ids`.
#[utoipa::path(
    get,
    path = "/api/v1/rooms",
    tag = "Chains",
    security(("sessionCookie" = []), ("apiToken" = ["read"])),
    responses(
        (status = 200, description = "OK.", body = RoomList),
        (status = 401, response = Unauthorized),
        (status = 403, response = Forbidden),
    )
)]
pub async fn list_rooms(
    State(state): State<Arc<AppState>>,
    ReadAuth { user }: ReadAuth,
) -> impl IntoResponse {
    match state.db.list_rooms(user.user_id).await {
        Ok(rooms) => (StatusCode::OK, Json(RoomList { rooms })).into_response(),
        Err(e) => db_failed(e),
    }
}

/// Make a room of your own.
///
/// Session-only. Names are unique per person, ignoring case.
#[utoipa::path(
    post,
    path = "/api/v1/rooms",
    tag = "Chains",
    request_body = CreateRoomRequest,
    responses(
        (status = 201, description = "Created.", body = Created),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 409, description = "You already have a room with that name.", body = ErrorResponse),
    )
)]
async fn create_room(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    JsonObject(body): JsonObject<CreateRoomRequest>,
) -> impl IntoResponse {
    match state.db.create_room(user.user_id, &body.name, body.icon.as_deref()).await {
        Ok(Ok(id)) => {
            (StatusCode::CREATED, Json(Created { id, status: "created" })).into_response()
        }
        Ok(Err(r)) => room_refused(r),
        Err(e) => db_failed(e),
    }
}

/// Rename a room, change its icon, or move it in the order.
///
/// Session-only. A built-in room can be reordered and given an icon, never
/// renamed.
#[utoipa::path(
    patch,
    path = "/api/v1/rooms/{id}",
    tag = "Chains",
    params(("id" = i64, Path, description = "The room.")),
    request_body = UpdateRoomRequest,
    responses(
        (status = 200, description = "Updated.", body = Updated),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 404, response = NotFound),
        (status = 409, description = "A built-in room, or a name you already use.", body = ErrorResponse),
    )
)]
async fn update_room(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<i64>,
    JsonObject(body): JsonObject<UpdateRoomRequest>,
) -> impl IntoResponse {
    let icon = body.icon.as_ref().map(|i| i.as_deref());
    match state.db.update_room(user.user_id, id, body.name.as_deref(), icon, body.sort).await {
        Ok(Ok(())) => (StatusCode::OK, Json(Updated { id, status: "updated" })).into_response(),
        Ok(Err(r)) => room_refused(r),
        Err(e) => db_failed(e),
    }
}

/// Delete a room of your own.
///
/// Session-only. Its chains leave the room and are otherwise untouched:
/// deleting a room never deletes a chain. Built-in rooms cannot be deleted.
#[utoipa::path(
    delete,
    path = "/api/v1/rooms/{id}",
    tag = "Chains",
    params(("id" = i64, Path, description = "The room.")),
    responses(
        (status = 204, description = "Deleted."),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 404, response = NotFound),
        (status = 409, description = "A built-in room cannot be deleted.", body = ErrorResponse),
    )
)]
async fn delete_room(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<i64>,
) -> impl IntoResponse {
    match state.db.delete_room(user.user_id, id).await {
        Ok(Ok(())) => StatusCode::NO_CONTENT.into_response(),
        Ok(Err(r)) => room_refused(r),
        Err(e) => db_failed(e),
    }
}

/// Put a chain in exactly these rooms.
///
/// Session-only. Replaces the chain's rooms; `[]` takes it out of all of them.
/// Refused whole if the chain or any room is not yours.
#[utoipa::path(
    put,
    path = "/api/v1/chains/{id}/rooms",
    tag = "Chains",
    params(("id" = i64, Path, description = "The chain.")),
    request_body = SetChainRoomsRequest,
    responses(
        (status = 200, description = "Updated.", body = Updated),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 404, response = NotFound),
    )
)]
async fn set_chain_rooms(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<i64>,
    JsonObject(body): JsonObject<SetChainRoomsRequest>,
) -> impl IntoResponse {
    let Some(room_ids) = body.room_ids else {
        return (
            StatusCode::BAD_REQUEST,
            Json(ErrorResponse {
                code: 400,
                error: "`room_ids` is required; send [] to take the chain out of every room".into(),
            }),
        )
            .into_response();
    };
    match state.db.set_chain_rooms(user.user_id, id, &room_ids).await {
        Ok(Ok(())) => (StatusCode::OK, Json(Updated { id, status: "updated" })).into_response(),
        Ok(Err(r)) => room_refused(r),
        Err(e) => db_failed(e),
    }
}

// ── Router ──

pub fn create_gear_router() -> Router<Arc<AppState>> {
    use axum::routing::patch;
    Router::new()
        .route("/api/v1/chains", post(create_chain).get(list_chains))
        .route("/api/v1/chains/:id", get(get_chain).patch(update_chain).delete(delete_chain))
        // Before "/:id" would be wrong here — "variants" is a distinct literal
        // segment under /chains, not a chain id, and matchit prefers literals.
        .route("/api/v1/chains/rules", get(list_listen_rules).post(put_listen_rule))
        .route("/api/v1/chains/rules/:id", axum::routing::delete(delete_listen_rule))
        .route("/api/v1/chains/rules/:id/formats", post(rule_formats))
        .route("/api/v1/formats/presets", get(list_format_presets).post(add_format_preset))
        .route("/api/v1/formats/presets/:id", axum::routing::delete(delete_format_preset))
        .route("/api/v1/formats/profiles", post(add_listening_profile))
        .route("/api/v1/formats/profiles/:id", axum::routing::delete(delete_listening_profile))
        .route(
            "/api/v1/now-playing/profile",
            get(listening_profiles).post(switch_listening_profile),
        )
        .route("/api/v1/chains/variants", get(list_variants).post(create_variant))
        .route(
            "/api/v1/chains/variants/:id",
            axum::routing::patch(update_variant).delete(delete_variant),
        )
        .route("/api/v1/chains/variants/:id/promote", post(promote_variant))
        // Same reasoning as "variants" above: a literal segment under /chains,
        // which matchit prefers over "/:id".
        .route("/api/v1/chains/duplicates", get(list_duplicates))
        // Literal segments under /chains, preferred over "/:id" like the above.
        .route("/api/v1/chains/inbox", get(chain_inbox))
        .route("/api/v1/chains/inbox/where", post(answer_inbox_where))
        .route("/api/v1/chains/inbox/box", post(answer_inbox_box))
        .route("/api/v1/chains/inbox/dismiss", post(dismiss_inbox))
        .route("/api/v1/chains/inbox/moods", post(retire_moods))
        .route("/api/v1/chains/inbox/spool", post(file_spool))
        .route("/api/v1/chains/:id/whats-on", get(whats_on))
        .route("/api/v1/chains/:id/fit", post(fit_slot))
        .route("/api/v1/chains/:id/merge", post(merge_chain))
        .route("/api/v1/chains/:id/route", axum::routing::put(save_route))
        .route("/api/v1/device-bindings/:id", axum::routing::delete(delete_device_binding))
        .route("/api/v1/chains/:id/fold", post(fold_chain))
        .route("/api/v1/chains/:id/rooms", axum::routing::put(set_chain_rooms))
        .route("/api/v1/rooms", get(list_rooms).post(create_room))
        .route("/api/v1/rooms/:id", patch(update_room).delete(delete_room))
        .route("/api/v1/devices", get(list_devices))
        .route("/api/v1/devices/:id", patch(set_device_chain))
        .route("/api/v1/devices/:id/name", axum::routing::put(name_device))
        .route("/api/v1/equipment", post(create_equipment).get(list_equipment))
        .route("/api/v1/equipment/:id", patch(update_equipment).delete(delete_equipment))
        .route("/api/v1/bindings", get(list_bindings).put(set_binding))
        .route("/api/v1/bindings/:id", axum::routing::delete(delete_binding))
}

/// Whether a write on a chain or gear failed because the name is taken:
/// `(user_id, name)` is the only unique constraint a request can hit there.
/// Matching "UNIQUE" in the message missed Postgres, and a rename onto a
/// taken name was a 500 with the database's own words (#115).
fn name_taken(e: &sqlx::Error) -> bool {
    crate::db::is_unique_violation(e)
}

fn chain_name_taken(name: &str) -> axum::response::Response {
    (
        StatusCode::CONFLICT,
        Json(ErrorResponse { code: 409, error: format!("Chain '{name}' already exists") }),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Both setters overwrite, so a misspelled key must not read as "clear".
    #[test]
    fn a_chain_setter_tells_absent_from_null_from_a_value() {
        let dev = |s: &str| serde_json::from_str::<SetDeviceChainRequest>(s).unwrap().chain_id;
        assert_eq!(dev(r#"{"chain_id":7}"#), Some(Some(7)));
        assert_eq!(dev(r#"{"chain_id":null}"#), Some(None));
        assert_eq!(dev(r#"{"chainId":7}"#), None);

        let bind = |s: &str| serde_json::from_str::<SetBindingRequest>(s).unwrap().chain_id;
        assert_eq!(bind(r#"{"identifier":"DAC","chain_id":7}"#), Some(Some(7)));
        assert_eq!(bind(r#"{"identifier":"DAC","chain_id":null}"#), Some(None));
        assert_eq!(bind(r#"{"identifier":"DAC"}"#), None);
    }
}

fn double_option<'de, D>(de: D) -> Result<Option<Option<i64>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<i64>::deserialize(de).map(Some)
}
