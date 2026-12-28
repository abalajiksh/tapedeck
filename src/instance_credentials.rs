//! The instance's own applications, contact and sidecars (#194): the Discogs
//! and TIDAL registrations, the genre-map contact, AudioMuse-AI and
//! Vafthrudnir.
//!
//! They are settings like any other, so they live in `tapedeck.kdl` and the
//! environment (`config::fields`). Before v0.141.0 (the two sidecars: v0.143.0)
//! they were rows in `app_settings`, and that row is still read last: **environment >
//! `tapedeck.kdl` > the stored row**. At start a stored value is copied into a
//! `tapedeck.kdl` that already exists, once. The row is never deleted.
//
// No file is created for it: an instance without a `tapedeck.kdl` may be a
// container whose working directory goes with it, and the database is the copy
// that survives. A `carried_*` row says "the file has the say now", so a
// value cleared in Settings, or by hand in the file, does not come back from
// the old row. It counts only while the file exists, for the same reason.

use crate::config::fields::field;
use crate::config::file::{self, Change, SaveError};
use crate::config::layers::{writable, Layers, Origin, Sources, Val};
use crate::db::Database;

pub const DISCOGS_TOKEN: &str = "discogs.token";
pub const DISCOGS_KEY: &str = "discogs.key";
pub const DISCOGS_SECRET: &str = "discogs.secret";
pub const TIDAL_CLIENT_ID: &str = "tidal.client-id";
pub const TIDAL_CLIENT_SECRET: &str = "tidal.client-secret";
pub const EVERYNOISE_CONTACT: &str = "everynoise.contact";
pub const AMAI_URL: &str = "amai.url";
pub const AMAI_TOKEN: &str = "amai.token";
pub const AMAI_SERVER: &str = "amai.server";
pub const VAFTHRUDNIR_URL: &str = "vafthrudnir.url";
pub const VAFTHRUDNIR_TOKEN: &str = "vafthrudnir.token";

/// Each setting and the `app_settings` row it used to be.
pub const ROWS: &[(&str, &str)] = &[
    (DISCOGS_TOKEN, "discogs_token"),
    (DISCOGS_KEY, "discogs_key"),
    (DISCOGS_SECRET, "discogs_secret"),
    (TIDAL_CLIENT_ID, "tidal_client_id"),
    (TIDAL_CLIENT_SECRET, "tidal_client_secret"),
    (EVERYNOISE_CONTACT, "everynoise_contact"),
    (AMAI_URL, crate::amai::URL_KEY),
    (AMAI_TOKEN, "amai_token"),
    (AMAI_SERVER, crate::amai::SERVER_KEY),
    (VAFTHRUDNIR_URL, "vafthrudnir_url"),
    (VAFTHRUDNIR_TOKEN, "vafthrudnir_token"),
];

/// Where a value came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum From {
    Setting(Origin),
    Database,
}

impl From {
    pub fn is_environment(&self) -> bool {
        matches!(self, From::Setting(Origin::Environment(_) | Origin::DotEnv(_)))
    }
}

#[derive(Debug, Clone)]
pub struct Found {
    pub value: String,
    pub from: From,
}

/// Why a value could not be saved.
#[derive(Debug)]
pub enum PutError {
    /// Something else decides it, in words: a 409.
    Locked(String),
    Failed(String),
}

fn row_of(key: &str) -> &'static str {
    ROWS.iter().find(|(k, _)| *k == key).map(|(_, r)| *r).expect("a key from ROWS")
}

fn carried(row: &str) -> String {
    format!("carried_{row}")
}

/// The value in force and where it is from.
pub async fn get(
    db: &Database,
    sources: &Sources,
    key: &str,
) -> Result<Option<Found>, sqlx::Error> {
    let (layers, _) = Layers::read_lenient(sources);
    let set = field(key).and_then(|f| layers.get(f));
    if let Some((v, origin)) = set {
        let value = v.text().trim().to_string();
        if !value.is_empty() {
            return Ok(Some(Found { value, from: From::Setting(origin) }));
        }
    }
    let row = row_of(key);
    if layers.kdl_exists && db.get_app_setting(&carried(row)).await?.is_some() {
        return Ok(None);
    }
    Ok(db
        .get_app_setting(row)
        .await?
        .map(|v| Found { value: v.trim().to_string(), from: From::Database }))
}

/// The value alone; a failed read is logged and reads as unset.
pub async fn value(db: &Database, sources: &Sources, key: &str) -> Option<String> {
    use crate::logging::OrWarn;
    get(db, sources, key).await.or_warn("instance credential").flatten().map(|f| f.value)
}

/// Save values (an empty one clears) where they will be read from: the file
/// when there is one, the database when there isn't.
pub async fn put(
    db: &Database,
    sources: &Sources,
    values: &[(&'static str, String)],
) -> Result<(), PutError> {
    let failed = |e: sqlx::Error| PutError::Failed(e.to_string());
    let (layers, parse_error) = Layers::read_lenient(sources);
    if let Some(e) = parse_error {
        return Err(PutError::Locked(format!("{e}. Fix the file first; nothing was saved.")));
    }
    let can_write = writable(&sources.kdl_path);
    let mut changes = Vec::new();
    for (key, v) in values {
        let f = field(key).expect("a setting in config::fields");
        match layers.get(f).map(|(_, o)| o) {
            Some(Origin::Environment(var) | Origin::DotEnv(var)) => {
                return Err(PutError::Locked(format!(
                    "{} is set by {var} in the environment, which wins. Change it there; nothing \
                     was saved.",
                    f.label
                )))
            }
            Some(_) => {
                if let Err(why) = &can_write {
                    return Err(PutError::Locked(why.clone()));
                }
            }
            None => {}
        }
        let v = v.trim();
        changes.push((
            f,
            if v.is_empty() { Change::Clear } else { Change::Set(Val::One(v.to_string())) },
        ));
    }
    if layers.kdl_exists && can_write.is_ok() {
        let path = sources.kdl_path.clone();
        tokio::task::spawn_blocking(move || file::save(&path, &changes))
            .await
            .map_err(|e| PutError::Failed(format!("the save stopped: {e}")))?
            .map_err(|e| match e {
                SaveError::ReadOnly(w) | SaveError::Invalid(w) => PutError::Locked(w),
                SaveError::Io(w) => PutError::Failed(w),
            })?;
        let keys: Vec<&str> = values.iter().map(|(k, _)| *k).collect();
        return mark_carried(db, &keys).await.map_err(failed);
    }
    for (key, v) in values {
        let row = row_of(key);
        db.set_app_setting(row, v).await.map_err(failed)?;
        db.set_app_setting(&carried(row), "").await.map_err(failed)?;
    }
    Ok(())
}

/// The file has the say for these from now on. Keys that never were rows are
/// ignored, so a save of any settings can pass all of its keys.
pub async fn mark_carried(db: &Database, keys: &[&str]) -> Result<(), sqlx::Error> {
    for key in keys {
        if let Some((_, row)) = ROWS.iter().find(|(k, _)| k == key) {
            db.set_app_setting(&carried(row), "1").await?;
        }
    }
    Ok(())
}

/// At start: copy stored values into an existing `tapedeck.kdl`, once.
/// Returns the settings written. Nothing here stops a start; a file that can't
/// be written leaves the stored rows in use.
pub async fn carry_over(db: &Database, sources: &Sources) -> Vec<&'static str> {
    let (layers, parse_error) = Layers::read_lenient(sources);
    if !layers.kdl_exists || parse_error.is_some() || writable(&sources.kdl_path).is_err() {
        return Vec::new();
    }
    let mut changes = Vec::new();
    let mut keys = Vec::new();
    for (key, _) in ROWS {
        match get(db, sources, key).await {
            Ok(Some(Found { value, from: From::Database })) => {
                changes.push((field(key).expect("a setting"), Change::Set(Val::One(value))));
                keys.push(*key);
            }
            Ok(_) => {}
            Err(e) => {
                tracing::warn!("⚙️ {key} could not be read from the database: {e}");
                return Vec::new();
            }
        }
    }
    if keys.is_empty() {
        return keys;
    }
    let path = sources.kdl_path.clone();
    let saved = tokio::task::spawn_blocking(move || file::save(&path, &changes)).await;
    if !matches!(saved, Ok(Ok(()))) {
        tracing::warn!("⚙️ {} stay in the database: the file was not saved", keys.join(", "));
        return Vec::new();
    }
    if let Err(e) = mark_carried(db, &keys).await {
        // The file already has them and wins; the next start tries again.
        tracing::warn!("⚙️ carried settings were not marked: {e}");
    }
    tracing::info!(
        "⚙️ Copied {} from the database into {}",
        keys.join(", "),
        sources.kdl_path.display()
    );
    keys
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::path::PathBuf;

    struct Dir(PathBuf);
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    async fn fixture(name: &str, env: &[(&str, &str)]) -> (Dir, Database, Sources) {
        let dir =
            std::env::temp_dir().join(format!("td-credentials-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = crate::db::testing::testdb().await;
        let env: HashMap<_, _> = env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        let sources = Sources { kdl_path: dir.join("tapedeck.kdl"), env, ..Default::default() };
        (Dir(dir), db, sources)
    }

    async fn at(db: &Database, s: &Sources, key: &str) -> Option<String> {
        get(db, s, key).await.unwrap().map(|f| f.value)
    }

    /// Environment, then the file, then the row.
    #[tokio::test]
    #[cfg_attr(feature = "postgres", ignore = "needs TAPEDECK_TEST_POSTGRES_URL")]
    async fn the_environment_wins_then_the_file_then_the_row() {
        let (_d, db, mut s) = fixture("order", &[("TIDAL_CLIENTID", "env")]).await;
        db.set_app_setting("tidal_client_id", "row").await.unwrap();
        std::fs::write(&s.kdl_path, "tidal {\n    client-id \"file\"\n}\n").unwrap();
        assert_eq!(at(&db, &s, TIDAL_CLIENT_ID).await.as_deref(), Some("env"));
        let refused = put(&db, &s, &[(TIDAL_CLIENT_ID, "new".into())]).await;
        assert!(matches!(refused, Err(PutError::Locked(w)) if w.contains("TIDAL_CLIENTID")));
        s.env.clear();
        assert_eq!(at(&db, &s, TIDAL_CLIENT_ID).await.as_deref(), Some("file"));
        std::fs::write(&s.kdl_path, "").unwrap();
        assert_eq!(at(&db, &s, TIDAL_CLIENT_ID).await.as_deref(), Some("row"));
    }

    /// Copied once, the row kept, and a value cleared afterwards stays cleared.
    #[tokio::test]
    #[cfg_attr(feature = "postgres", ignore = "needs TAPEDECK_TEST_POSTGRES_URL")]
    async fn stored_values_are_carried_once_and_do_not_come_back() {
        let (_d, db, s) = fixture("carry", &[]).await;
        db.set_app_setting("discogs_key", "k").await.unwrap();
        db.set_app_setting("discogs_secret", "s").await.unwrap();
        assert!(carry_over(&db, &s).await.is_empty(), "no file is created for it");
        assert!(!s.kdl_path.exists());

        std::fs::write(&s.kdl_path, "// mine\nserver {\n    port 8080\n}\n").unwrap();
        assert_eq!(carry_over(&db, &s).await, [DISCOGS_KEY, DISCOGS_SECRET]);
        let text = std::fs::read_to_string(&s.kdl_path).unwrap();
        assert!(text.contains("// mine") && text.contains("discogs"), "{text}");
        assert_eq!(db.get_app_setting("discogs_key").await.unwrap().as_deref(), Some("k"));
        assert!(carry_over(&db, &s).await.is_empty());

        put(&db, &s, &[(DISCOGS_KEY, String::new())]).await.unwrap();
        assert_eq!(at(&db, &s, DISCOGS_KEY).await, None);
        assert!(carry_over(&db, &s).await.is_empty());
        assert_eq!(at(&db, &s, DISCOGS_SECRET).await.as_deref(), Some("s"));

        // The file went away with its container: the row is the copy left.
        std::fs::remove_file(&s.kdl_path).unwrap();
        assert_eq!(at(&db, &s, DISCOGS_KEY).await.as_deref(), Some("k"));
    }

    /// Without a file a save goes where it always went.
    #[tokio::test]
    #[cfg_attr(feature = "postgres", ignore = "needs TAPEDECK_TEST_POSTGRES_URL")]
    async fn without_a_file_a_save_stays_in_the_database() {
        let (_d, db, s) = fixture("nofile", &[]).await;
        put(&db, &s, &[(EVERYNOISE_CONTACT, " me@example.com ".into())]).await.unwrap();
        assert!(!s.kdl_path.exists());
        let found = get(&db, &s, EVERYNOISE_CONTACT).await.unwrap().unwrap();
        assert_eq!((found.value.as_str(), found.from), ("me@example.com", From::Database));
        put(&db, &s, &[(EVERYNOISE_CONTACT, String::new())]).await.unwrap();
        assert_eq!(at(&db, &s, EVERYNOISE_CONTACT).await, None);
    }

    /// The sidecars moved in v0.143.0. Their rows are carried like the rest,
    /// and a variable now beats a stored value.
    #[tokio::test]
    #[cfg_attr(feature = "postgres", ignore = "needs TAPEDECK_TEST_POSTGRES_URL")]
    async fn the_sidecars_rows_are_carried_and_the_environment_wins() {
        let (_d, db, mut s) = fixture("sidecars", &[]).await;
        db.set_app_setting("amai_url", "http://10.0.0.1:8000").await.unwrap();
        db.set_app_setting("vafthrudnir_token", "v").await.unwrap();
        std::fs::write(&s.kdl_path, "").unwrap();
        assert_eq!(carry_over(&db, &s).await, [AMAI_URL, VAFTHRUDNIR_TOKEN]);
        assert_eq!(at(&db, &s, AMAI_URL).await.as_deref(), Some("http://10.0.0.1:8000"));
        assert_eq!(at(&db, &s, VAFTHRUDNIR_TOKEN).await.as_deref(), Some("v"));
        s.env.insert("TAPEDECK_AMAI_URL".into(), "http://10.0.0.2:8000".into());
        assert_eq!(at(&db, &s, AMAI_URL).await.as_deref(), Some("http://10.0.0.2:8000"));
    }
}
