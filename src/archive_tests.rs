use super::*;
use crate::db::Database;

/// An instance's files in a folder of their own.
struct Home {
    dir: PathBuf,
    place: Place,
    uploads: PathBuf,
}

impl Home {
    async fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("td-archive-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self {
            place: Place {
                url: crate::db::testing::empty_url().await,
                cache: dir.join("tapedeck.db"),
                genres: dir.join("everynoise.db"),
            },
            uploads: dir.join("uploads"),
            dir,
        }
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

async fn listens(db: &Database, uid: i64) -> i64 {
    db.history_count(uid, &Default::default()).await.unwrap()
}

fn key(n: u8) -> Arc<SecretBox> {
    use base64::Engine;
    let encoded = base64::engine::general_purpose::STANDARD.encode([n; 32]);
    Arc::new(SecretBox::from_base64(&encoded).unwrap())
}

/// A listener with a listen, a connection, two pictures and an awkward name.
async fn lived_in(home: &Home, key: Arc<SecretBox>) -> i64 {
    // Through `Target` once, so the side files exist too.
    Target::open(&home.place, key.clone(), 10).await.unwrap().commit().await.unwrap();
    let db = Database::new(&home.place.url, key).await.unwrap();
    let uid =
        db.create_user("ada", Some("Ada \u{1F3A7} \"L\"\n"), "a-hash", "admin").await.unwrap();
    let play = crate::models::Play::new(
        "Xtal".into(),
        "Aphex Twin".into(),
        1_700_000_000,
        "one".into(),
        "test".into(),
    );
    let d = crate::models::ListenDisposition::default();
    db.save_scrobble(uid, &play, None, None, None, None, None, None, None, d).await.unwrap();
    db.set_connection(uid, "lastfm", "the-session-key", Some("ada")).await.unwrap();
    db.set_app_setting("discogs_token", "a-discogs-token").await.unwrap();
    db.set_app_setting("some_step_done", "1").await.unwrap();
    std::fs::create_dir_all(home.uploads.join("shelf/1/2")).unwrap();
    std::fs::write(home.uploads.join("shelf/1/2/front.jpg"), [0xFF, 0xD8, 0, 1, 2]).unwrap();
    std::fs::write(home.uploads.join("cover.png"), b"png").unwrap();
    std::fs::create_dir_all(home.uploads.join("tickets/1")).unwrap();
    std::fs::write(home.uploads.join("tickets/1/a.pdf"), b"%PDF- Row 14").unwrap();
    uid
}

fn files(home: &Home, secrets: Option<u8>) -> Files {
    use base64::Engine;
    let config = match secrets {
        Some(n) => vec![(
            "tapedeck.key".to_string(),
            base64::engine::general_purpose::STANDARD.encode([n; 32]).into_bytes(),
        )],
        None => vec![("tapedeck.kdl.redacted".to_string(), b"port 8080\n".to_vec())],
    };
    Files { uploads: home.uploads.clone(), tickets: false, config }
}

fn restore_to<'a>(input: &'a Path, to: &'a Home, key: Arc<SecretBox>) -> Restore<'a> {
    Restore { input, to: &to.place, uploads: &to.uploads, secrets: key, force_empty: false }
}

/// The archive as it is, with one file's bytes or name changed.
fn tampered(input: &Path, name: &str, change: impl Fn(&mut String, &mut Vec<u8>)) -> PathBuf {
    let out = input.with_extension(name);
    let mut from = tar::Archive::new(zstd::Decoder::new(File::open(input).unwrap()).unwrap());
    let mut raw = Vec::new();
    for e in from.entries().unwrap() {
        let mut e = e.unwrap();
        let mut path = String::from_utf8(e.path_bytes().to_vec()).unwrap();
        let mut bytes = Vec::new();
        e.read_to_end(&mut bytes).unwrap();
        change(&mut path, &mut bytes);
        // By hand: the builder refuses the names this needs to write.
        let mut h = tar::Header::new_gnu();
        h.as_gnu_mut().unwrap().name[..path.len()].copy_from_slice(path.as_bytes());
        h.set_size(bytes.len() as u64);
        h.set_mode(0o600);
        h.set_entry_type(tar::EntryType::Regular);
        h.set_cksum();
        raw.extend_from_slice(h.as_bytes());
        raw.extend_from_slice(&bytes);
        raw.resize(raw.len().div_ceil(512) * 512, 0);
    }
    raw.resize(raw.len() + 1024, 0);
    std::fs::write(&out, zstd::encode_all(raw.as_slice(), 0).unwrap()).unwrap();
    out
}

async fn export_of(home: &Home, k: u8, secrets: bool) -> PathBuf {
    let out = home.dir.join("backup.tar.zst");
    export(&home.place, &files(home, secrets.then_some(k)), &key(k), &out, secrets).await.unwrap();
    out
}

#[tokio::test]
#[cfg_attr(feature = "postgres", ignore = "needs TAPEDECK_TEST_POSTGRES_URL")]
async fn an_archive_without_secrets_holds_none_and_restores_the_rest() {
    let old = Home::new("plain-old").await;
    let uid = lived_in(&old, key(7)).await;
    let archive = export_of(&old, 7, false).await;
    assert!(export(&old.place, &files(&old, None), &key(7), &archive, false)
        .await
        .unwrap_err()
        .contains("already exists"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&archive).unwrap().permissions().mode() & 0o777, 0o600);
    }
    let raw = zstd::decode_all(File::open(&archive).unwrap()).unwrap();
    let holds = |s: &str| raw.windows(s.len()).any(|w| w == s.as_bytes());
    for secret in ["tdenc:v1:", "the-session-key", "a-discogs-token", "Row 14"] {
        assert!(!holds(secret), "{secret} is in the archive");
    }
    assert!(holds("Xtal"));

    let new = Home::new("plain-new").await;
    let (m, _) = restore(&restore_to(&archive, &new, key(9))).await.unwrap();
    assert!(!m.secrets);
    let db = Database::new(&new.place.url, key(9)).await.unwrap();
    assert_eq!(listens(&db, uid).await, 1);
    assert_eq!(db.get_app_setting("some_step_done").await.unwrap().as_deref(), Some("1"));
    assert_eq!(db.get_app_setting("discogs_token").await.unwrap(), None);
    assert!(db.get_connections_for_forwarding(uid).await.unwrap().is_empty());
    for f in ["shelf/1/2/front.jpg", "cover.png"] {
        assert_eq!(
            std::fs::read(old.uploads.join(f)).unwrap(),
            std::fs::read(new.uploads.join(f)).unwrap()
        );
    }
    let left: Vec<_> = std::fs::read_dir(&new.uploads).unwrap().map(|e| e.unwrap()).collect();
    assert_eq!(left.len(), 2, "the restore left its own folder behind: {left:?}");

    // Full now, so a second restore is refused and changes nothing.
    let again = restore(&restore_to(&archive, &new, key(9))).await.unwrap_err();
    assert!(again.contains("already holds data"), "{again}");
    // Unless told to; what was there is set aside, not deleted.
    std::fs::write(new.uploads.join("cover.png"), b"newer").unwrap();
    restore(&Restore { force_empty: true, ..restore_to(&archive, &new, key(9)) }).await.unwrap();
    assert_eq!(std::fs::read(new.uploads.join("cover.png")).unwrap(), b"png");
    let aside = std::fs::read_dir(&new.uploads)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.file_name().unwrap().to_string_lossy().starts_with(".before-restore-"))
        .unwrap();
    assert_eq!(std::fs::read(aside.join("cover.png")).unwrap(), b"newer");
    assert_eq!(listens(&db, uid).await, 1);
}

#[tokio::test]
#[cfg_attr(feature = "postgres", ignore = "needs TAPEDECK_TEST_POSTGRES_URL")]
async fn credentials_open_with_the_new_servers_key() {
    let old = Home::new("sealed-old").await;
    let uid = lived_in(&old, key(7)).await;
    let archive = export_of(&old, 7, true).await;
    let new = Home::new("sealed-new").await;
    restore(&restore_to(&archive, &new, key(9))).await.unwrap();
    let db = Database::new(&new.place.url, key(9)).await.unwrap();
    assert_eq!(
        db.get_connections_for_forwarding(uid).await.unwrap(),
        [("lastfm".to_string(), "the-session-key".to_string())]
    );
    assert_eq!(
        db.get_app_setting("discogs_token").await.unwrap().as_deref(),
        Some("a-discogs-token")
    );
}

#[tokio::test]
#[cfg_attr(feature = "postgres", ignore = "needs TAPEDECK_TEST_POSTGRES_URL")]
async fn a_damaged_or_hostile_archive_writes_nothing() {
    let old = Home::new("hostile-old").await;
    lived_in(&old, key(7)).await;
    let archive = export_of(&old, 7, false).await;
    let rename = |to: &'static str| {
        move |path: &mut String, bytes: &mut Vec<u8>| {
            if path == MANIFEST {
                let text = String::from_utf8(std::mem::take(bytes)).unwrap();
                *bytes = text.replace("assets/cover.png", to).into_bytes();
            } else if path == "assets/cover.png" {
                *path = to.into();
            }
        }
    };
    let cases = [
        (
            tampered(&archive, "flipped", |p, b| {
                if p == "assets/cover.png" {
                    b[0] ^= 1;
                }
            }),
            "damaged",
        ),
        (
            tampered(&archive, "listen", |p, b| {
                if p == "db/scrobbles.ndjson" {
                    let text = String::from_utf8(std::mem::take(b)).unwrap();
                    *b = text.replace("Xtal", "Ytal").into_bytes();
                }
            }),
            "damaged",
        ),
        (tampered(&archive, "up", rename("assets/../../out.png")), "unsafe path"),
        (tampered(&archive, "root", rename("/tmp/out.png")), "unsafe path"),
        (tampered(&archive, "other", rename("elsewhere/out.png")), "unsafe path"),
        (
            tampered(&archive, "unnamed", |p, _| {
                if p == "assets/cover.png" {
                    *p = "assets/other.png".into();
                }
            }),
            "where its manifest says",
        ),
        (
            tampered(&archive, "version", |p, b| {
                if p == MANIFEST {
                    let text = String::from_utf8(std::mem::take(b)).unwrap();
                    *b = text.replace(&transfer::fingerprint(), "0123456789abcdef").into_bytes();
                }
            }),
            "whose tables differ",
        ),
    ];
    for (input, why) in cases {
        let new = Home::new("hostile-new").await;
        let e = restore(&restore_to(&input, &new, key(9))).await.unwrap_err();
        assert!(e.contains(why), "{}: {e}", input.display());
        assert_eq!(std::fs::read_dir(&new.dir).unwrap().count(), 0, "{} wrote", input.display());
    }
    std::fs::write(old.dir.join("not"), b"hello").unwrap();
    assert!(verify(&old.dir.join("not")).unwrap_err().contains("not a Tapedeck archive"));
}
