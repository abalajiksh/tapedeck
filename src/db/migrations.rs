//! Data migrations that run once at startup, after the schema is current.
//!
//! Not `migrate.rs`: that file brings the *schema* of an existing database up
//! to date and is SQLite-only. What lives here moves *data* from an old shape
//! to a new one through ordinary `Database` methods, on both backends, and is
//! run by `app::build` before the server accepts a request.

use tracing::{info, warn};

use super::{Database, PlexSettings};

/// Move the old server-wide Plex row onto the admin as a personal source.
///
/// Plex used to be one instance-wide config: one token, polling every session on
/// the server and attributing listens by matching the Plex account name against
/// Tapedeck usernames. That let the operator's token see everyone's listening and
/// broke whenever the names didn't line up. Sources are per-user now.
///
/// The old row becomes the *admin's* source, because that's whose token it was.
/// Anyone who was previously being name-matched is no longer ingested until they
/// connect their own Plex — which the warning below says out loud, since it's a
/// silent behaviour change otherwise.
pub(crate) async fn migrate_global_plex(
    db: &Database,
    plex: &crate::config::PlexConfig,
) -> Result<(), Box<dyn std::error::Error>> {
    // Seed the legacy row from config on a first run so an existing
    // docker-compose keeps working long enough to be migrated below.
    if db.get_plex_settings().await?.is_none() {
        let seeded = PlexSettings {
            enabled: plex.enabled,
            url: plex.url.clone(),
            token: plex.token.clone(),
            users_allow: plex.users_allow.join(","),
            users_block: plex.users_block.join(","),
            devices_allow: plex.devices_allow.join(","),
            devices_block: plex.devices_block.join(","),
            libraries_allow: plex.libraries_allow.join(","),
            libraries_block: plex.libraries_block.join(","),
            updated_at: 0,
        };
        db.save_plex_settings(&seeded).await?;
    }

    let Some(legacy) = db.get_plex_settings().await? else {
        return Ok(());
    };
    if !legacy.is_usable() {
        return Ok(());
    }

    let Some(admin_id) = db.first_admin_id().await? else {
        return Ok(());
    };
    // Already migrated if the admin has any Plex source at all.
    if db.list_sources_for_user(admin_id).await?.iter().any(|s| s.kind == "plex") {
        return Ok(());
    }

    // Resolve the token to its Plex account so the new source can filter to it.
    // If plex.tv is unreachable we still migrate, disabled, and let the user
    // finish in the UI — better than dropping their config on the floor.
    let account =
        match crate::sources::PlexSource::resolve_account(&legacy.url, &legacy.token).await {
            Ok(name) => Some(name),
            Err(e) => {
                warn!("⚠️ Could not resolve the Plex account for the existing token: {e}");
                None
            }
        };

    let credentials = serde_json::json!({ "token": legacy.token }).to_string();
    // Carry the library/device filters over. Dropping them would silently start
    // scrobbling whatever they were excluding — podcasts and audiobooks, usually.
    let options = serde_json::json!({
        "libraries_allow": PlexSettings::list(&legacy.libraries_allow),
        "libraries_block": PlexSettings::list(&legacy.libraries_block),
        "devices_allow": PlexSettings::list(&legacy.devices_allow),
        "devices_block": PlexSettings::list(&legacy.devices_block),
    })
    .to_string();
    db.create_source(
        admin_id,
        "plex",
        "Plex",
        account.is_some(),
        &legacy.url,
        &credentials,
        account.as_deref(),
        None,
        &options,
    )
    .await?;

    info!("⚙️ Migrated the server-wide Plex config to a personal source for the admin");
    if let Some(name) = &account {
        info!("   Plex account: {name} — only that account's sessions are ingested now");
    } else {
        info!("   Left disabled: open Settings → Sources and reconnect to finish");
    }
    warn!(
        "⚠️ Plex is per-user now. Anyone previously matched by Plex account name \
           will not be ingested until they connect their own Plex in Settings → Sources."
    );
    Ok(())
}
