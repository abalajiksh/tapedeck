//! Per-user polling sources (`user_sources`).
//!
//! Every user configures their own — there is no admin-managed server-wide
//! source any more. For Plex that means a user supplies *their own* token, which
//! we resolve to a Plex account and pin the source to; other people's sessions on
//! the same server never become their listens.
//!
//! A user may configure **several servers of the same kind** — two Plex boxes, a
//! Navidrome and a Jellyfin — so sources are addressed by id rather than by kind,
//! and each carries a `label` to tell them apart. Every listen records which
//! source produced it (`scrobbles.source_ref`), which is what lets the artwork
//! proxy know which of two Plex servers to ask.
//!
//! Stored credentials are never returned to the browser (`has_token` instead),
//! matching how API tokens and scrobble connections already behave. An omitted
//! secret on update leaves the stored one alone, so a user can change the URL or
//! poll interval without re-pasting it.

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
use tracing::info;
use utoipa::ToSchema;

use super::auth::AuthUser;
use super::models::ErrorResponse;
use super::playlists::{build_target, has_libraries, library_named, DEFAULT_LIBRARY};
use super::AppState;
use crate::db::UserSource;
use crate::openapi::{BadRequest, NotFound, Unauthorized};
use crate::sources::egress::Egress;
use crate::sources::mediabrowser::MediaBrowserAccount;
use crate::sources::plex::PlexAccount;
use crate::sources::zones::{live_status, PlayerChoice, SourceLive};
use crate::sources::{lyrion, mpd, music_assistant, upnp};
use crate::sources::{Flavour, MediaBrowserSource, NavidromeSource, PlexFilters, PlexSource};

/// A configured source, without its credentials.
#[derive(Serialize, ToSchema)]
pub struct Source {
    pub id: i64,
    /// `plex`, `navidrome`, `jellyfin`, `emby`, `roon`, `mpd`, `lyrion`,
    /// `music_assistant` or `upnp`.
    pub kind: String,
    /// Your name for it, so two servers of the same kind are tellable apart.
    pub label: String,
    pub enabled: bool,
    pub url: String,
    /// A credential is stored. It is never returned.
    pub has_token: bool,
    /// The account on the server whose plays are scrobbled, resolved on save.
    /// For a UPnP renderer, its UDN.
    pub remote_account: Option<String>,
    /// Navidrome's login name.
    pub username: Option<String>,
    /// Null means the engine's default.
    pub poll_interval_secs: Option<i64>,
    pub libraries_allow: Vec<String>,
    pub libraries_block: Vec<String>,
    pub devices_allow: Vec<String>,
    pub devices_block: Vec<String>,
    /// Plex, Jellyfin and Emby: concerts with named chapters and music videos
    /// count as listens.
    pub music_videos: bool,
    /// Plex, Navidrome, Jellyfin and Emby: the library a playlist sent there is
    /// limited to when the push names none. Null means the whole server.
    pub playlist_library: Option<String>,
    /// The players whose listens are yours: Lyrion and Music Assistant player
    /// ids, or MPD partitions (none means the default one).
    pub players: Vec<String>,
    /// How a watched player is doing right now. Only for `mpd`, `lyrion`,
    /// `music_assistant` and `upnp`, while enabled.
    pub live: Option<SourceLive>,
    pub last_polled_at: Option<i64>,
    pub last_error: Option<String>,
    pub updated_at: i64,
    /// Navidrome only: the plugin token made on this source, if there is one.
    /// While there is, the source is in plugin mode — not polled, and listens
    /// arrive from the Tapedeck plugin inside Navidrome instead. Filled in by
    /// the list only.
    pub plugin: Option<PluginLink>,
}

/// A source's plugin token, without the token.
#[derive(Serialize, ToSchema)]
pub struct PluginLink {
    /// The token has `write`, so the plugin also sends lyrics from your files.
    pub lyrics: bool,
    pub created_at: i64,
    /// When the plugin last used it, to within five minutes. Null means it
    /// never has: the token is not pasted into the plugin yet.
    pub last_used_at: Option<i64>,
}

#[derive(Serialize, ToSchema)]
pub struct SourceList {
    pub sources: Vec<Source>,
    /// The kinds a source can be created as.
    pub kinds: Vec<&'static str>,
}

/// Every account on the server, for the "scrobble as" picker. Plex numbers
/// its accounts; Jellyfin and Emby use string ids.
#[derive(Serialize, ToSchema)]
#[serde(untagged)]
pub enum SourceAccounts {
    Plex(Vec<PlexAccount>),
    MediaBrowser(Vec<MediaBrowserAccount>),
}

/// Whether the credentials work. A failed check is a 200 with `ok: false`.
#[derive(Serialize, ToSchema)]
pub struct SourceCheck {
    pub ok: bool,
    /// The account the credential belongs to, where the server can say.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    /// The server was reached but could not name the account — recoverable
    /// by picking one from `accounts`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_error: Option<String>,
    /// Empty or absent when the credential may not list them; the picker is
    /// then not offered. Jellyfin needs this more than Plex: a dashboard API
    /// key belongs to no user.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accounts: Option<SourceAccounts>,
    /// Plex's music libraries.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub libraries: Option<Vec<String>>,
    /// The server's players, to pick `players` from: Lyrion and Music
    /// Assistant players, MPD partitions, or the one renderer at the address.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub players: Option<Vec<PlayerChoice>>,
    /// Why it failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl SourceCheck {
    fn failed(e: impl ToString) -> Json<Self> {
        Json(Self {
            ok: false,
            account: None,
            account_error: None,
            accounts: None,
            libraries: None,
            players: None,
            error: Some(e.to_string()),
        })
    }

    fn found(players: Vec<PlayerChoice>) -> Json<Self> {
        Json(Self {
            ok: true,
            account: None,
            account_error: None,
            accounts: None,
            libraries: None,
            players: Some(players),
            error: None,
        })
    }
}

/// Jellyfin and Emby are one protocol with a prefix on it, so the two kinds
/// share every code path here and differ only by this.
fn media_browser_flavour(kind: &str) -> Option<Flavour> {
    match kind {
        "jellyfin" => Some(Flavour::Jellyfin),
        "emby" => Some(Flavour::Emby),
        _ => None,
    }
}

/// Kinds we can actually build. Kept explicit so a typo'd path can't create a
/// row the engine will never poll.
const KINDS: [&str; 9] =
    ["plex", "navidrome", "jellyfin", "emby", "roon", "mpd", "lyrion", "music_assistant", "upnp"];

/// More players than a household has; a bound on what is stored and polled.
const MAX_PLAYERS: usize = 64;

fn err(code: u16, msg: impl Into<String>) -> axum::response::Response {
    let status = StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (status, Json(ErrorResponse { code, error: msg.into() })).into_response()
}

fn public_view(s: &UserSource) -> Source {
    Source {
        id: s.id,
        kind: s.kind.clone(),
        label: s.label.clone(),
        enabled: s.enabled,
        url: s.url.clone(),
        has_token: !s.credentials.is_empty(),
        remote_account: s.remote_account.clone(),
        username: s.credential("username"),
        poll_interval_secs: s.poll_interval_secs,
        libraries_allow: s.option_list("libraries_allow"),
        libraries_block: s.option_list("libraries_block"),
        devices_allow: s.option_list("devices_allow"),
        devices_block: s.option_list("devices_block"),
        music_videos: s.option_bool("music_videos"),
        playlist_library: s.option_text(DEFAULT_LIBRARY),
        players: s.option_names("players"),
        live: live_status(s.id).filter(|_| s.enabled),
        last_polled_at: s.last_polled_at,
        last_error: s.last_error.clone(),
        updated_at: s.updated_at,
        plugin: None,
    }
}

// GET /api/v1/sources — the caller's own sources.
/// Your configured sources.
///
/// **Session-only, permanently** — these rows hold credentials. The stored
/// token or password is never returned; `has_token` says whether one is
/// set.
#[utoipa::path(
    get,
    path = "/api/v1/sources",
    tag = "Sources",
    responses(
        (status = 200, description = "OK.", body = SourceList),
        (status = 401, response = Unauthorized),
    )
)]
async fn list_sources(State(state): State<Arc<AppState>>, user: AuthUser) -> impl IntoResponse {
    let rows = match state.db.list_sources_for_user(user.user_id).await {
        Ok(rows) => rows,
        Err(e) => return err(500, e.to_string()),
    };
    let mut sources = Vec::with_capacity(rows.len());
    for s in &rows {
        let mut view = public_view(s);
        if s.kind == "navidrome" {
            view.plugin = match state.db.source_token(user.user_id, s.id).await {
                Ok(t) => t.map(|(scopes, created_at, last_used_at)| PluginLink {
                    lyrics: scopes.split([' ', ',']).any(|g| g == "write"),
                    created_at,
                    last_used_at,
                }),
                Err(e) => return err(500, e.to_string()),
            };
        }
        sources.push(view);
    }
    (StatusCode::OK, Json(SourceList { sources, kinds: KINDS.to_vec() })).into_response()
}

/// A source to save. On update every field is optional, and an omitted or
/// empty credential **keeps the stored one** — it is never sent back, so a
/// client could not echo it anyway.
#[derive(Deserialize, ToSchema)]
#[schema(as = SourceSettings)]
struct SourceUpdate {
    /// `plex`, `navidrome`, `jellyfin`, `emby`, `roon`, `mpd`, `lyrion`,
    /// `music_assistant` or `upnp`. Required on create and ignored
    /// afterwards; a source cannot change kind. Not a published pattern: this
    /// body is also the `PUT`'s, which reads no kind at all.
    kind: Option<String>,
    label: Option<String>,
    /// Enabling needs a complete set of credentials for the kind — a 400
    /// otherwise. Defaults to off on create.
    enabled: Option<bool>,
    /// The server's address. `host[:port]` for Roon and MPD; for a UPnP
    /// renderer, the address of its device description.
    url: Option<String>,
    /// Plex and Music Assistant.
    token: Option<String>,
    /// Navidrome logs in as a user. Lyrion may ask for a login too, and MPD
    /// for a password alone.
    //
    // Subsonic hashes password+salt per request, which is why the password
    // itself is stored (encrypted) rather than a token.
    username: Option<String>,
    password: Option<String>,
    /// Jellyfin and Emby.
    api_key: Option<String>,
    poll_interval_secs: Option<i64>,
    libraries_allow: Option<Vec<String>>,
    libraries_block: Option<Vec<String>>,
    devices_allow: Option<Vec<String>>,
    devices_block: Option<Vec<String>>,
    /// Plex, Jellyfin and Emby: count concerts (one listen per named chapter)
    /// and music videos.
    /// Omitted keeps what is stored; off on create.
    music_videos: Option<bool>,
    /// Plex, Navidrome, Jellyfin and Emby: the library a playlist sent there is
    /// limited to when the push names none, by its id in
    /// `/api/v1/playlist-targets`. A new one is checked with the server. Null
    /// means the whole server; omitted keeps what is stored.
    #[serde(default, deserialize_with = "double_option_str")]
    #[schema(value_type = Option<String>)]
    playlist_library: Option<Option<String>>,
    /// Whose listens to take: Lyrion and Music Assistant player ids, at least
    /// one to enable the source, or MPD partitions. Omitted keeps what is
    /// stored.
    #[schema(max_items = 64)]
    players: Option<Vec<String>>,
    /// Which Plex account's sessions this source should scrobble. Omitted
    /// means whoever the token belongs to. Validated against the server's
    /// accounts on save.
    //
    // It matters on a household server, where one admin holds the token:
    // without this, every source resolved to the server owner and a second
    // user could not be set up at all. A name that isn't on the server would
    // match no session and scrobble nothing, silently.
    plex_account: Option<String>,
    /// Which Jellyfin or Emby account's sessions to scrobble. Needed whenever
    /// the key is a dashboard API key, which belongs to no user.
    //
    // `/Users/Me` answers 400 for such a key and there is nothing to infer
    // from. Only a token minted by a user login resolves on its own.
    jellyfin_account: Option<String>,
}

/// Everything a save needs, resolved from the body and whatever is stored.
struct Resolved {
    url: String,
    credentials: String,
    remote_account: Option<String>,
    options: String,
    complete: bool,
}

/// Work out the final credential set and confirm which remote account it
/// belongs to. Shared by create and update so both validate identically.
async fn resolve_save(
    kind: &str,
    body: &mut SourceUpdate,
    current: Option<&UserSource>,
    enabled: bool,
    egress: Egress,
) -> Result<Resolved, axum::response::Response> {
    let url = body
        .url
        .take()
        .map(|u| u.trim().trim_end_matches('/').to_string())
        .or_else(|| current.map(|c| c.url.clone()))
        .unwrap_or_default();
    // Before anything below dials it. A stored URL is re-checked too, so a
    // row saved before the rule cannot be re-saved past it.
    if !url.is_empty() {
        if let Err(e) = egress.check_source(kind, &url).await {
            return Err(err(400, e.to_string()));
        }
    }

    let keep = |incoming: Option<String>, key: &str| -> String {
        incoming
            .filter(|v| !v.trim().is_empty())
            .map(|v| v.trim().to_string())
            .or_else(|| current.and_then(|c| c.credential(key)))
            .unwrap_or_default()
    };
    let token = keep(body.token.take(), "token");
    let nd_user = keep(body.username.take(), "username");
    let nd_pass = keep(body.password.take(), "password");
    let jf_key = keep(body.api_key.take(), "api_key");

    let players: Vec<String> = match body.players.take() {
        Some(p) => {
            let sent = p.len();
            let mut p: Vec<String> =
                p.into_iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
            p.sort();
            p.dedup();
            if sent > MAX_PLAYERS || p.iter().any(|s| s.len() > 200) {
                return Err(err(400, format!("At most {MAX_PLAYERS} players")));
            }
            p
        }
        None => current.map(|c| c.option_names("players")).unwrap_or_default(),
    };

    let complete = match kind {
        "plex" => !url.is_empty() && !token.is_empty(),
        "navidrome" => !url.is_empty() && !nd_user.is_empty() && !nd_pass.is_empty(),
        "jellyfin" | "emby" => !url.is_empty() && !jf_key.is_empty(),
        "roon" | "mpd" | "upnp" => !url.is_empty(),
        "lyrion" => !url.is_empty() && !players.is_empty(),
        "music_assistant" => !url.is_empty() && !token.is_empty() && !players.is_empty(),
        _ => false,
    };
    // Enabling a source whose parts are missing. On an update the missing
    // parts are the stored ones (a request cannot blank a stored value), so
    // it conflicts with what is stored: 409. On create nothing is stored and
    // the request itself is incomplete: 400 (#139).
    if enabled && !complete {
        return Err(err(
            if current.is_some() { 409 } else { 400 },
            match kind {
                "navidrome" => {
                    "A server URL, username and password are required to enable Navidrome"
                }
                "jellyfin" => "A server URL and API key are required to enable Jellyfin",
                "emby" => "A server URL and API key are required to enable Emby",
                "roon" => "The address of your Roon Core is required to enable Roon",
                "mpd" => "The address of your MPD is required to enable it",
                "lyrion" => "A server URL and at least one player are required to enable Lyrion",
                "music_assistant" => {
                    "A server URL, a token and at least one player are required to enable \
                     Music Assistant"
                }
                "upnp" => "The address of the renderer's description is required to enable it",
                _ => "A server URL and token are required to enable Plex",
            },
        ));
    }

    // Establishing *which account* the credentials belong to is what keeps one
    // user's listens out of another's. Done on save so a bad credential fails
    // here rather than as an unexplained empty history later.
    let mut remote_account = current.and_then(|c| c.remote_account.clone());
    let credentials = match kind {
        "plex" => {
            let changed = current.map(|c| c.url != url).unwrap_or(true)
                || current.and_then(|c| c.credential("token")).as_deref() != Some(token.as_str())
                || remote_account.is_none();
            // An explicitly chosen account wins, but only after checking it is
            // real. Accepting it unverified would produce a source that looks
            // saved and never scrobbles, which is the least debuggable outcome:
            // no error anywhere, just an empty history.
            let chosen = body.plex_account.take().filter(|a| !a.trim().is_empty());
            if let Some(chosen) = chosen {
                if complete {
                    match PlexSource::list_accounts(&url, &token, egress).await {
                        Ok(accounts) => {
                            match accounts
                                .iter()
                                .find(|a| a.name.eq_ignore_ascii_case(chosen.trim()))
                            {
                                // Store the server's spelling, not the caller's:
                                // session matching is on this string.
                                Some(found) => remote_account = Some(found.name.clone()),
                                None => {
                                    return Err(err(
                                        400,
                                        format!(
                                            "No Plex account called \"{}\" on that server. \
                                             Tapedeck would scrobble nothing.",
                                            chosen.trim()
                                        ),
                                    ))
                                }
                            }
                        }
                        Err(e) => {
                            return Err(err(400, format!("Could not list Plex accounts: {e}")))
                        }
                    }
                }
            } else if complete && changed {
                match PlexSource::resolve_account(&url, &token).await {
                    Ok(name) => remote_account = Some(name),
                    Err(e) => {
                        return Err(err(
                            400,
                            format!(
                                "Could not confirm which Plex account that token belongs to: {e}. \
                         Tapedeck needs this to keep other people's sessions out of your history."
                            ),
                        ))
                    }
                }
            }
            if token.is_empty() {
                String::new()
            } else {
                serde_json::json!({ "token": token }).to_string()
            }
        }
        k @ ("jellyfin" | "emby") => {
            // Unwrap is safe: the arm pattern is the same set the helper knows.
            let flavour = media_browser_flavour(k).expect("arm matches the flavour map");
            let label = flavour.label();
            let changed = current.map(|c| c.url != url).unwrap_or(true)
                || current.and_then(|c| c.credential("api_key")).as_deref()
                    != Some(jf_key.as_str())
                || remote_account.is_none();
            let chosen = body.jellyfin_account.take().filter(|a| !a.trim().is_empty());
            if let Some(chosen) = chosen {
                if complete {
                    match MediaBrowserSource::list_accounts(flavour, &url, &jf_key, egress).await {
                        Ok(accounts) => match accounts
                            .iter()
                            .find(|a| a.name.eq_ignore_ascii_case(chosen.trim()))
                        {
                            // Store the server's spelling — sessions match on it.
                            Some(found) => remote_account = Some(found.name.clone()),
                            None => {
                                return Err(err(
                                    400,
                                    format!(
                                        "No {label} account called \"{}\" on that server. \
                                         Tapedeck would scrobble nothing.",
                                        chosen.trim()
                                    ),
                                ))
                            }
                        },
                        Err(e) => {
                            return Err(err(400, format!("Could not list {label} accounts: {e}")))
                        }
                    }
                }
            } else if complete && changed {
                match MediaBrowserSource::resolve_account(flavour, &url, &jf_key, egress).await {
                    Ok(name) => remote_account = Some(name),
                    Err(e) => {
                        return Err(err(
                            400,
                            format!(
                                "Could not confirm which {label} account that key belongs to: {e}"
                            ),
                        ))
                    }
                }
            }
            if jf_key.is_empty() {
                String::new()
            } else {
                serde_json::json!({ "api_key": jf_key }).to_string()
            }
        }
        // Roon issues its own credential, and only after the user approves
        // the extension in Roon Settings → Extensions. So there is nothing to
        // validate here and nothing to store yet: the engine writes the pairing
        // token back itself once the handshake succeeds. Whatever is already
        // stored is preserved — clearing it would un-pair a working source.
        "roon" => current.map(|c| c.credentials.clone()).unwrap_or_default(),
        // The four players. Asked once when what they are reached by changes,
        // so that a wrong address fails here; a player that is merely off
        // later can still be renamed.
        "mpd" | "lyrion" | "music_assistant" | "upnp" => {
            let credentials = match kind {
                "mpd" if !nd_pass.is_empty() => {
                    serde_json::json!({ "password": nd_pass }).to_string()
                }
                "lyrion" if !nd_user.is_empty() => {
                    serde_json::json!({ "username": nd_user, "password": nd_pass }).to_string()
                }
                "music_assistant" if !token.is_empty() => {
                    serde_json::json!({ "token": token }).to_string()
                }
                _ => String::new(),
            };
            let changed = current.is_none_or(|c| {
                c.url != url || c.credentials != credentials || (enabled && !c.enabled)
            });
            if changed && !url.is_empty() && (enabled || kind == "upnp") {
                match ask_player(kind, &url, &credentials, &players, egress).await {
                    Ok(found) if kind == "upnp" => {
                        remote_account = found.first().map(|r| r.id.clone());
                        if body.label.as_deref().unwrap_or_default().trim().is_empty() {
                            body.label = found.into_iter().next().map(|r| r.name);
                        }
                    }
                    Ok(_) => {}
                    Err(e) => return Err(err(400, format!("Could not connect: {e}"))),
                }
            }
            credentials
        }
        _ => {
            if complete && enabled {
                let mut probe =
                    NavidromeSource::new(url.clone(), nd_user.clone(), nd_pass.clone(), egress);
                if let Err(e) = probe.initialize().await {
                    return Err(err(400, format!("Could not sign in to Navidrome: {e}")));
                }
            }
            remote_account = (!nd_user.is_empty()).then(|| nd_user.clone());
            if nd_user.is_empty() {
                String::new()
            } else {
                serde_json::json!({ "username": nd_user, "password": nd_pass }).to_string()
            }
        }
    };

    // A list the body omits keeps its stored value, so saving a URL doesn't wipe
    // someone's podcast exclusions.
    let keep_list = |incoming: Option<Vec<String>>, key: &str| -> Vec<String> {
        incoming
            .map(|v| {
                v.into_iter().map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty()).collect()
            })
            .unwrap_or_else(|| current.map(|c| c.option_list(key)).unwrap_or_default())
    };
    let stored_library = current.and_then(|c| c.option_text(DEFAULT_LIBRARY));
    let library = match body.playlist_library.take() {
        None => stored_library,
        Some(asked) => {
            let asked = asked.map(|l| l.trim().to_string()).filter(|l| !l.is_empty());
            // Checked only when it is new: a server that is off must not stop
            // somebody renaming the source.
            if let Some(id) = asked.as_deref().filter(|id| stored_library.as_deref() != Some(id)) {
                if !has_libraries(kind) {
                    return Err(err(
                        400,
                        format!("A {kind} source has no libraries for playlists"),
                    ));
                }
                let as_saved = UserSource {
                    id: 0,
                    user_id: 0,
                    kind: kind.to_string(),
                    label: String::new(),
                    enabled,
                    url: url.clone(),
                    credentials: credentials.clone(),
                    remote_account: remote_account.clone(),
                    poll_interval_secs: None,
                    options: String::new(),
                    last_polled_at: None,
                    last_error: None,
                    updated_at: 0,
                    owner_is_admin: egress == Egress::Open,
                };
                let target = build_target(&as_saved).map_err(|e| err(400, e))?;
                library_named(target.as_ref(), "server", id)
                    .await
                    .map_err(|e| err(400, e.message))?;
            }
            asked
        }
    };
    let options = serde_json::json!({
        DEFAULT_LIBRARY: library,
        "libraries_allow": keep_list(body.libraries_allow.take(), "libraries_allow"),
        "libraries_block": keep_list(body.libraries_block.take(), "libraries_block"),
        "devices_allow": keep_list(body.devices_allow.take(), "devices_allow"),
        "devices_block": keep_list(body.devices_block.take(), "devices_block"),
        "music_videos": body
            .music_videos
            .unwrap_or_else(|| current.is_some_and(|c| c.option_bool("music_videos"))),
        "players": players,
    })
    .to_string();

    Ok(Resolved { url, credentials, remote_account, options, complete })
}

/// Ask a watched player's server which players it has, with what is about to be
/// saved or tested. Each is refused by the same egress rule as when it runs.
async fn ask_player(
    kind: &str,
    url: &str,
    credentials: &str,
    players: &[String],
    egress: Egress,
) -> Result<Vec<PlayerChoice>, String> {
    let creds: serde_json::Value = serde_json::from_str(credentials).unwrap_or_default();
    let cred = |k: &str| creds.get(k).and_then(|v| v.as_str()).map(str::to_string);
    let (url, players) = (url.to_string(), players.to_vec());
    match kind {
        "mpd" => {
            let cfg = mpd::Config {
                address: url,
                password: cred("password"),
                partitions: players.clone(),
                egress,
            };
            let found = mpd::partitions(&cfg).await?;
            if let Some(p) = players.iter().find(|p| !found.contains(p) && *p != "default") {
                return Err(format!("This MPD has no partition called \"{p}\""));
            }
            Ok(found
                .into_iter()
                .map(|p| PlayerChoice { id: p.clone(), name: p, model: None })
                .collect())
        }
        "lyrion" => {
            let login = cred("username").zip(cred("password"));
            lyrion::players(&lyrion::Config { url, login, players, egress }).await
        }
        "music_assistant" => {
            let token = cred("token").unwrap_or_default();
            music_assistant::players(&music_assistant::Config { url, token, players, egress }).await
        }
        _ => {
            let r = upnp::describe(&url, egress).await?;
            Ok(vec![PlayerChoice { id: r.udn, name: r.name, model: r.model }])
        }
    }
}

fn double_option_str<'de, D>(de: D) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<String>::deserialize(de).map(Some)
}

// POST /api/v1/sources — add another server.
/// Add a source.
///
/// Session-only. Sources are per user, and one user can have several of a
/// kind, told apart by `label`. For Plex
/// the token is resolved to a Plex account via plex.tv and the source is
/// filtered to that account, so there is no name-matching — which means
/// saving needs outbound internet even for a LAN Plex.
///
/// **A member's** source must point at the public internet, or at a private
/// network the operator lists in `TAPEDECK_SOURCE_NETWORKS`; this server,
/// loopback and link-local addresses are always refused (400). An admin's
/// may point anywhere.
#[utoipa::path(
    post,
    path = "/api/v1/sources",
    tag = "Sources",
    request_body = SourceUpdate,
    responses(
        (status = 201, description = "Created.", body = Source),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 409, description = "That UPnP renderer is already one of your sources.", body = ErrorResponse),
    )
)]
async fn create_source(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    JsonObject(mut body): JsonObject<SourceUpdate>,
) -> impl IntoResponse {
    let kind = body.kind.clone().unwrap_or_default();
    if !KINDS.contains(&kind.as_str()) {
        return err(400, format!("Unknown source kind: {kind}"));
    }
    let enabled = body.enabled.unwrap_or(false);
    let interval = body.poll_interval_secs;

    let egress = Egress::for_owner(user.is_admin);
    let resolved = match resolve_save(&kind, &mut body, None, enabled, egress).await {
        Ok(r) => r,
        Err(resp) => return resp,
    };
    // Read after resolving: a renderer brings its own name.
    let label = body.label.clone().unwrap_or_default().trim().to_string();
    if kind == "upnp" {
        let mine = match state.db.list_sources_for_user(user.user_id).await {
            Ok(rows) => rows,
            Err(e) => return err(500, e.to_string()),
        };
        let same = |s: &UserSource| {
            s.kind == "upnp"
                && s.remote_account == resolved.remote_account
                && s.remote_account.is_some()
        };
        if mine.iter().any(same) {
            return err(409, "You have already added this player");
        }
    }

    match state
        .db
        .create_source(
            user.user_id,
            &kind,
            &label,
            enabled && resolved.complete,
            &resolved.url,
            &resolved.credentials,
            resolved.remote_account.as_deref(),
            interval,
            &resolved.options,
        )
        .await
    {
        Ok(id) => {
            info!("⚙️ {} source added by {}", kind, user.username);
            match state.db.get_source(user.user_id, id).await {
                Ok(Some(s)) => (StatusCode::CREATED, Json(public_view(&s))).into_response(),
                _ => err(500, "source vanished after write"),
            }
        }
        Err(e) => err(500, e.to_string()),
    }
}

/// Update a source.
///
/// Session-only. **An omitted token keeps the stored one** — it is not cleared.
#[utoipa::path(
    put,
    path = "/api/v1/sources/{id}",
    tag = "Sources",
    params(("id" = i64, Path)),
    request_body = SourceUpdate,
    responses(
        (status = 200, description = "Updated.", body = Source),
        (status = 400, response = BadRequest),
        (status = 401, response = Unauthorized),
        (status = 404, response = NotFound),
        (status = 409, description = "Enabling it needs credentials the stored source does not have.", body = ErrorResponse),
    )
)]
async fn update_source(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<i64>,
    JsonObject(mut body): JsonObject<SourceUpdate>,
) -> impl IntoResponse {
    let current = match state.db.get_source(user.user_id, id).await {
        Ok(Some(c)) => c,
        Ok(None) => return err(404, "No such source"),
        Err(e) => return err(500, e.to_string()),
    };

    let enabled = body.enabled.unwrap_or(current.enabled);
    let label = body.label.clone().unwrap_or_else(|| current.label.clone()).trim().to_string();
    let interval = body.poll_interval_secs.or(current.poll_interval_secs);

    let egress = Egress::for_owner(user.is_admin);
    let resolved =
        match resolve_save(&current.kind, &mut body, Some(&current), enabled, egress).await {
            Ok(r) => r,
            Err(resp) => return resp,
        };

    match state
        .db
        .update_source(
            user.user_id,
            id,
            &label,
            enabled,
            &resolved.url,
            &resolved.credentials,
            resolved.remote_account.as_deref(),
            interval,
            &resolved.options,
        )
        .await
    {
        Ok(true) => {
            info!("⚙️ {} source updated by {} (enabled: {})", current.kind, user.username, enabled);
            match state.db.get_source(user.user_id, id).await {
                Ok(Some(s)) => (StatusCode::OK, Json(public_view(&s))).into_response(),
                _ => err(500, "source vanished after write"),
            }
        }
        Ok(false) => err(404, "No such source"),
        Err(e) => err(500, e.to_string()),
    }
}

/// Delete a source.
#[utoipa::path(
    delete,
    path = "/api/v1/sources/{id}",
    tag = "Sources",
    params(("id" = i64, Path)),
    responses(
        (status = 204, description = "Deleted."),
        (status = 401, response = Unauthorized),
        (status = 404, response = NotFound),
    )
)]
async fn delete_source(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<i64>,
) -> impl IntoResponse {
    match state.db.delete_source(user.user_id, id).await {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => err(404, "No such source"),
        Err(e) => err(500, e.to_string()),
    }
}

#[derive(Deserialize, ToSchema)]
struct PluginTokenRequest {
    /// Also grant `write`, so the plugin sends the lyrics in your files. A
    /// `write` token can edit and delete your Tapedeck data, and whoever runs
    /// the Navidrome server sees it. Default false.
    lyrics: Option<bool>,
}

#[derive(Serialize, ToSchema)]
struct PluginToken {
    /// Shown once. Paste it into the Tapedeck plugin's settings in Navidrome.
    token: String,
    scopes: String,
}

// POST /api/v1/sources/:id/plugin-token — put a Navidrome source in plugin mode.
/// Make a token for the Tapedeck plugin in Navidrome.
///
/// Session-only. Puts the source in **plugin mode**: the engine stops polling
/// it, and listens submitted with this token that name a Navidrome song are
/// stored as this server's, so cover art and the rest of the library features
/// work for them. The login is still used for those. Calling again replaces
/// the token; the old one stops working.
#[utoipa::path(
    post,
    path = "/api/v1/sources/{id}/plugin-token",
    tag = "Sources",
    params(("id" = i64, Path)),
    request_body = PluginTokenRequest,
    responses(
        (status = 201, description = "Created.", body = PluginToken),
        (status = 400, description = "Not a Navidrome source.", body = ErrorResponse),
        (status = 401, response = Unauthorized),
        (status = 404, response = NotFound),
    )
)]
async fn create_plugin_token(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<i64>,
    JsonObject(body): JsonObject<PluginTokenRequest>,
) -> impl IntoResponse {
    let source = match state.db.get_source(user.user_id, id).await {
        Ok(Some(s)) => s,
        Ok(None) => return err(404, "No such source"),
        Err(e) => return err(500, e.to_string()),
    };
    if source.kind != "navidrome" {
        return err(400, "Only a Navidrome source has a plugin");
    }
    let scopes = if body.lyrics.unwrap_or(false) { "submit write" } else { "submit" };
    let label = if source.label.is_empty() { "Navidrome" } else { source.label.as_str() };
    let name = format!("Navidrome plugin · {label}");
    match state.db.create_source_token(user.user_id, id, &name, scopes).await {
        Ok(token) => {
            info!("⚙️ Navidrome source {} in plugin mode for {}", id, user.username);
            (StatusCode::CREATED, Json(PluginToken { token, scopes: scopes.into() }))
                .into_response()
        }
        Err(e) => err(500, e.to_string()),
    }
}

// DELETE /api/v1/sources/:id/plugin-token — back to polling.
/// Remove the plugin token, and poll the source again.
///
/// Session-only. The plugin's listens are refused from now on. Polling picks
/// up from where it last stopped, and plays the plugin already sent are
/// recognised as duplicates.
#[utoipa::path(
    delete,
    path = "/api/v1/sources/{id}/plugin-token",
    tag = "Sources",
    params(("id" = i64, Path)),
    responses(
        (status = 204, description = "Removed."),
        (status = 401, response = Unauthorized),
        (status = 404, response = NotFound),
    )
)]
async fn delete_plugin_token(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<i64>,
) -> impl IntoResponse {
    match state.db.delete_source_tokens(user.user_id, id).await {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => err(404, "That source has no plugin token"),
        Err(e) => err(500, e.to_string()),
    }
}

/// Credentials to try. Anything omitted falls back to the stored source named
/// by `id`.
#[derive(Deserialize, ToSchema)]
#[schema(as = SourceCredentials)]
struct SourceTest {
    /// Required unless `id` is given.
    #[schema(pattern = "^(plex|navidrome|jellyfin|emby|roon|mpd|lyrion|music_assistant|upnp)$")]
    kind: Option<String>,
    /// Test an existing source, reusing its stored secret.
    id: Option<i64>,
    url: Option<String>,
    token: Option<String>,
    username: Option<String>,
    password: Option<String>,
    api_key: Option<String>,
}

// POST /api/v1/sources/test — verify credentials before or after saving.
//
// Takes `kind` in the body rather than the path so it can be called while
// adding a server that doesn't exist yet; pass `id` instead to re-test one
// that does, reusing its stored secret.
/// Test a source's credentials without saving.
///
/// Session-only. `kind` rides in the body rather than the path so a server
/// can be tested before it is saved; pass `id` instead to re-test one that
/// is, reusing its stored secret. The address is held to the same rule as a
/// save — a 400, before anything connects.
#[utoipa::path(
    post,
    path = "/api/v1/sources/test",
    tag = "Sources",
    request_body = SourceTest,
    responses(
        (status = 200, description = "Result. A failed check is still a 200, with `ok: false`.", body = SourceCheck),
        (status = 400, description = "Unknown kind, or not enough to test with.", body = ErrorResponse),
        (status = 401, response = Unauthorized),
        (status = 404, response = NotFound),
    )
)]
async fn test_source(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    JsonObject(body): JsonObject<SourceTest>,
) -> impl IntoResponse {
    let stored = match body.id {
        Some(id) => match state.db.get_source(user.user_id, id).await {
            Ok(Some(s)) => Some(s),
            Ok(None) => return err(404, "No such source"),
            Err(e) => return err(500, e.to_string()),
        },
        None => None,
    };

    let kind =
        body.kind.clone().or_else(|| stored.as_ref().map(|s| s.kind.clone())).unwrap_or_default();
    if !KINDS.contains(&kind.as_str()) {
        return err(400, format!("Unknown source kind: {kind}"));
    }

    let url = body
        .url
        .clone()
        .map(|u| u.trim().trim_end_matches('/').to_string())
        .filter(|u| !u.is_empty())
        .or_else(|| stored.as_ref().map(|s| s.url.clone()))
        .unwrap_or_default();
    // The cheapest place to probe the instance's own network — it fetches the
    // URL and reports how that went — so it is checked like a save.
    let egress = Egress::for_owner(user.is_admin);
    if !url.is_empty() {
        if let Err(e) = egress.check_source(&kind, &url).await {
            return err(400, e.to_string());
        }
    }
    let cred = |incoming: Option<String>, key: &str| -> String {
        incoming
            .filter(|v| !v.trim().is_empty())
            .map(|v| v.trim().to_string())
            .or_else(|| stored.as_ref().and_then(|s| s.credential(key)))
            .unwrap_or_default()
    };

    match kind.as_str() {
        k @ ("jellyfin" | "emby") => {
            let flavour = media_browser_flavour(k).expect("arm matches the flavour map");
            let key = cred(body.api_key.clone(), "api_key");
            if url.is_empty() || key.is_empty() {
                return err(400, "Enter a server URL and API key first");
            }
            // Listed first: with a dashboard API key `resolve_account` cannot
            // answer on its own, and the list is what the picker needs anyway.
            let accounts = MediaBrowserSource::list_accounts(flavour, &url, &key, egress)
                .await
                .unwrap_or_default();
            match MediaBrowserSource::resolve_account(flavour, &url, &key, egress).await {
                Ok(name) => (
                    StatusCode::OK,
                    Json(SourceCheck {
                        ok: true,
                        account: Some(name),
                        account_error: None,
                        accounts: Some(SourceAccounts::MediaBrowser(accounts)),
                        libraries: None,
                        players: None,
                        error: None,
                    }),
                )
                    .into_response(),
                // Reaching the server but not being able to name the account is
                // a different thing from an unreachable server, and with a list
                // in hand it is recoverable — the caller picks. Reported as a
                // successful connection with an account error, the same shape
                // Plex uses.
                Err(e) if !accounts.is_empty() => (
                    StatusCode::OK,
                    Json(SourceCheck {
                        ok: true,
                        account: None,
                        account_error: Some(e.to_string()),
                        accounts: Some(SourceAccounts::MediaBrowser(accounts)),
                        libraries: None,
                        players: None,
                        error: None,
                    }),
                )
                    .into_response(),
                Err(e) => (StatusCode::OK, SourceCheck::failed(e)).into_response(),
            }
        }
        k @ ("mpd" | "lyrion" | "music_assistant" | "upnp") => {
            if url.is_empty() {
                return err(400, "Enter an address first");
            }
            let creds = serde_json::json!({
                "username": cred(body.username.clone(), "username"),
                "password": cred(body.password.clone(), "password"),
                "token": cred(body.token.clone(), "token"),
            });
            if k == "music_assistant" && creds["token"] == "" {
                return err(400, "Enter a server URL and token first");
            }
            let got = ask_player(k, &url, &creds.to_string(), &[], egress).await;
            match got {
                Ok(players) => (StatusCode::OK, SourceCheck::found(players)).into_response(),
                Err(e) => (StatusCode::OK, SourceCheck::failed(e)).into_response(),
            }
        }
        // Pairing is approved inside Roon, so all a test can say is where to.
        "roon" => (
            StatusCode::OK,
            SourceCheck::failed("Save it, then approve Tapedeck in Roon → Settings → Extensions"),
        )
            .into_response(),
        "navidrome" => {
            let (u, p) =
                (cred(body.username.clone(), "username"), cred(body.password.clone(), "password"));
            if url.is_empty() || u.is_empty() || p.is_empty() {
                return err(400, "Enter a server URL, username and password first");
            }
            let mut probe = NavidromeSource::new(url, u.clone(), p, egress);
            match probe.initialize().await {
                Ok(()) => (
                    StatusCode::OK,
                    Json(SourceCheck {
                        ok: true,
                        account: Some(u),
                        account_error: None,
                        accounts: None,
                        libraries: None,
                        players: None,
                        error: None,
                    }),
                )
                    .into_response(),
                Err(e) => (StatusCode::OK, SourceCheck::failed(e)).into_response(),
            }
        }
        _ => {
            let token = cred(body.token.clone(), "token");
            if url.is_empty() || token.is_empty() {
                return err(400, "Enter a server URL and token first");
            }
            // Reaching the server but failing to identify the account is a
            // different problem from an unreachable server, so report both.
            // Flattened immediately — `Box<dyn Error>` isn't `Send`, so holding
            // it across the next await would make this un-handler-able.
            let (account, account_error) = match PlexSource::resolve_account(&url, &token).await {
                Ok(name) => (Some(name), None),
                Err(e) => (None, Some(e.to_string())),
            };
            // Every account on the server, so the UI can offer a picker instead
            // of silently assuming the token holder. Best-effort: a shared token
            // may not be allowed to read /accounts, and that is not a reason to
            // fail the connection test — the caller just gets no picker and the
            // token's own account as before.
            let accounts =
                PlexSource::list_accounts(&url, &token, egress).await.unwrap_or_default();
            let mut probe = PlexSource::with_filters(url, token, PlexFilters::default(), egress);
            match probe.initialize().await {
                Ok(()) => (
                    StatusCode::OK,
                    Json(SourceCheck {
                        ok: true,
                        libraries: Some(probe.library_names()),
                        players: None,
                        account,
                        account_error,
                        accounts: Some(SourceAccounts::Plex(accounts)),
                        error: None,
                    }),
                )
                    .into_response(),
                Err(e) => (StatusCode::OK, SourceCheck::failed(e)).into_response(),
            }
        }
    }
}

/// A UPnP/DLNA renderer found on the network.
#[derive(Serialize, ToSchema)]
struct FoundRenderer {
    /// The address of its description: the `url` to add it with.
    url: String,
    udn: String,
    name: String,
    manufacturer: Option<String>,
    model: Option<String>,
    /// It is one of your sources already.
    added: bool,
}

#[derive(Serialize, ToSchema)]
struct FoundRenderers {
    renderers: Vec<FoundRenderer>,
}

// POST /api/v1/sources/discover — look for UPnP renderers.
/// Search the network for UPnP/DLNA renderers.
///
/// Session-only. Takes about three seconds. Finds only what is on the same
/// network as this server, so nothing in a container without host networking;
/// add a player there by the address of its description. Nothing is added by
/// searching. A member sees only players on networks their sources may reach.
#[utoipa::path(
    post,
    path = "/api/v1/sources/discover",
    tag = "Sources",
    responses(
        (status = 200, description = "What answered.", body = FoundRenderers),
        (status = 401, response = Unauthorized),
        (status = 409, description = "Searching is switched off on this instance (`upnp.discovery`).", body = ErrorResponse),
        (status = 503, description = "This server cannot search its network.", body = ErrorResponse),
    )
)]
async fn discover_renderers(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
) -> impl IntoResponse {
    if !upnp::discovery::enabled() {
        return err(409, "Searching for players is switched off on this instance");
    }
    let mine = match state.db.list_sources_for_user(user.user_id).await {
        Ok(rows) => rows,
        Err(e) => return err(500, e.to_string()),
    };
    let found = match upnp::discovery::scan(Egress::for_owner(user.is_admin)).await {
        Ok(f) => f,
        Err(e) => return err(503, e),
    };
    let renderers = found
        .into_iter()
        .map(|r| FoundRenderer {
            added: mine
                .iter()
                .any(|s| s.kind == "upnp" && s.remote_account.as_deref() == Some(r.udn.as_str())),
            url: r.location.to_string(),
            udn: r.udn,
            name: r.name,
            manufacturer: r.manufacturer,
            model: r.model,
        })
        .collect();
    (StatusCode::OK, Json(FoundRenderers { renderers })).into_response()
}

/// A renderer reporting that something changed. Not part of the published API:
/// `NOTIFY` is no method OpenAPI knows, and only renderers call it. Nothing in
/// the body is read; an unknown token is refused, which makes a renderer that
/// was forgotten stop calling.
async fn renderer_event(method: axum::http::Method, Path(token): Path<String>) -> StatusCode {
    if method.as_str() != "NOTIFY" {
        return StatusCode::METHOD_NOT_ALLOWED;
    }
    if upnp::events::ring(&token) {
        StatusCode::OK
    } else {
        StatusCode::PRECONDITION_FAILED
    }
}

#[derive(utoipa::OpenApi)]
#[openapi(paths(
    test_source,
    discover_renderers,
    list_sources,
    create_source,
    update_source,
    delete_source,
    create_plugin_token,
    delete_plugin_token
))]
pub struct Api;

pub fn create_sources_router() -> Router<Arc<AppState>> {
    Router::new()
        // `/test` is registered before `/:id` so it isn't swallowed by the
        // parameterised route.
        .route("/api/v1/sources/test", post(test_source))
        .route("/api/v1/sources/discover", post(discover_renderers))
        .route("/api/v1/sources/upnp/events/:token", axum::routing::any(renderer_event))
        .route("/api/v1/sources", get(list_sources).post(create_source))
        .route("/api/v1/sources/:id", axum::routing::put(update_source).delete(delete_source))
        .route(
            "/api/v1/sources/:id/plugin-token",
            post(create_plugin_token).delete(delete_plugin_token),
        )
}
