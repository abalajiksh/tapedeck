//! Password hashing, login, and browser sessions.
//!
//! The activity stamp is throttled, not written per request — see `users.rs`.

use super::*;

/// Argon2 computations allowed at once (#71).
///
/// Each one is CPU-bound for tens of milliseconds on a laptop and far longer on
/// the Pi, and holds Argon2's 19 MiB while it runs. They go to the blocking
/// pool so they never stall a runtime worker (the deck, ingest and the poll
/// engine share those), and two at a time so a burst of sign-ins can't take
/// the blocking pool, or a 512 MB host's memory, with it.
static ARGON2_PERMITS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

/// Run one Argon2 computation off the runtime, waiting for a permit first.
async fn off_the_runtime<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let _permit = ARGON2_PERMITS.acquire().await.ok()?;
    tokio::task::spawn_blocking(work).await.ok()
}

/// What an unknown username is checked against, so it costs what a real one
/// does (#76).
///
/// Without it a wrong guess at a real account took one Argon2 verify and a
/// guess at a missing one took a single indexed SELECT, and the difference —
/// tens to hundreds of milliseconds — said which usernames exist. Argon2id
/// with the crate's default parameters, the ones `hash_password` uses, of a
/// random secret nobody kept: it matches nothing, and is never consulted for
/// an account that exists.
const TIMING_DUMMY_HASH: &str =
    "$argon2id$v=19$m=19456,t=2,p=1$87JSkzuUDuK9+YUJ4VsmRA$iNGFv3Vi4cL8RzQ15/l3llmx0Z1mvYZjtb1CnV+iZ8Y";

impl Database {
    pub async fn hash_password(password: &str) -> Result<String, String> {
        let password = password.to_owned();
        off_the_runtime(move || {
            let salt = SaltString::generate(&mut OsRng);
            Argon2::default()
                .hash_password(password.as_bytes(), &salt)
                .map(|h| h.to_string())
                .map_err(|e| format!("Password hashing failed: {}", e))
        })
        .await
        .unwrap_or_else(|| Err("Password hashing failed: the worker stopped".into()))
    }
    pub async fn verify_password(password: &str, hash: &str) -> bool {
        if hash == "not-used-yet" {
            return false;
        }
        let (password, hash) = (password.to_owned(), hash.to_owned());
        off_the_runtime(move || {
            let Ok(parsed) = PasswordHash::new(&hash) else {
                return false;
            };
            Argon2::default().verify_password(password.as_bytes(), &parsed).is_ok()
        })
        .await
        .unwrap_or(false)
    }
    /// Returns true if nobody can sign in yet (first-run or pre-auth upgrade).
    ///
    /// An account that signs in through a provider counts: without it, deleting
    /// the last account with a password would reopen the setup screen, which
    /// makes whoever finds it first the admin.
    pub async fn needs_setup(&self) -> Result<bool, sqlx::Error> {
        let count: (i64,) = sqlx::query_as(&crate::sql!(
            "SELECT COUNT(*) FROM users WHERE password_hash != 'not-used-yet'
                OR id IN (SELECT user_id FROM user_identities)",
        ))
        .fetch_one(&self.pool)
        .await?;
        Ok(count.0 == 0)
    }
    /// Verify username + password, return user info if valid.
    pub async fn authenticate(
        &self,
        username: &str,
        password: &str,
    ) -> Result<Option<AuthUser>, sqlx::Error> {
        let row: Option<(i64, String, String, String)> = sqlx::query_as(&crate::sql!("SELECT id, username, password_hash, role FROM users WHERE username = ? AND disabled = 0")).bind(username).fetch_optional(&self.pool).await?;

        // One Argon2 verify on every path: an unknown or disabled username, and
        // an account with no password yet, check the dummy instead (#76).
        match row {
            Some((user_id, uname, hash, role)) if PasswordHash::new(&hash).is_ok() => {
                if Self::verify_password(password, &hash).await {
                    return Ok(Some(AuthUser {
                        user_id,
                        username: uname,
                        is_admin: role == "admin",
                    }));
                }
            }
            _ => {
                Self::verify_password(password, TIMING_DUMMY_HASH).await;
            }
        }
        Ok(None)
    }
    /// Look up a user id by username (case-insensitive). Used to map a polled
    /// Plex account to the matching Tapedeck user.
    pub async fn get_user_id_by_username(
        &self,
        username: &str,
    ) -> Result<Option<i64>, sqlx::Error> {
        let row: Option<(i64,)> =
            sqlx::query_as(&crate::sql!("SELECT id FROM users WHERE LOWER(username) = LOWER(?)"))
                .bind(username)
                .fetch_optional(&self.pool)
                .await?;
        Ok(row.map(|(id,)| id))
    }
    /// Resolve a username to a *published* deck, or nothing.
    ///
    /// **An unknown username and a user who has not published are the same
    /// answer, deliberately.** This is the one unauthenticated read path in the
    /// application, so anything that distinguishes the two turns it into a
    /// membership oracle for a private, invite-only instance — type names at it
    /// and learn who has an account here. It is the rule
    /// `server::pairing` already follows for expired versus unknown device
    /// codes, arriving in the one other place it matters.
    ///
    /// A disabled account never publishes, whatever its switch says.
    pub async fn public_np_target(
        &self,
        username: &str,
    ) -> Result<Option<(i64, Option<String>, PublicNpFields)>, sqlx::Error> {
        let row: Option<(i64, Option<String>, Option<String>)> = sqlx::query_as(&crate::sql!(
            "SELECT id, display_name, public_np_fields
               FROM users
              WHERE LOWER(username) = LOWER(?)
                AND public_now_playing = 1
                AND disabled = 0"
        ))
        .bind(username)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|(id, name, fields)| (id, name, PublicNpFields::from_json(fields.as_deref()))))
    }
    /// The owner's own view of their publish switch.
    pub async fn get_public_np_settings(
        &self,
        user_id: i64,
    ) -> Result<(bool, PublicNpFields), sqlx::Error> {
        let row: Option<(i64, Option<String>)> = sqlx::query_as(&crate::sql!(
            "SELECT public_now_playing, public_np_fields FROM users WHERE id = ?",
        ))
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(match row {
            Some((on, fields)) => (on != 0, PublicNpFields::from_json(fields.as_deref())),
            None => (false, PublicNpFields::default()),
        })
    }
    /// Write the publish switch. Both halves always move together: a request
    /// that turns publishing on without saying which fields it wants gets the
    /// base payload, never the last set somebody ticked and turned off.
    pub async fn set_public_np_settings(
        &self,
        user_id: i64,
        enabled: bool,
        fields: PublicNpFields,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(&crate::sql!(
            "UPDATE users SET public_now_playing = ?, public_np_fields = ? WHERE id = ?",
        ))
        .bind(i64::from(enabled))
        .bind(fields.to_json())
        .bind(user_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
    /// Update the password for user_id=1 during setup.
    pub async fn setup_admin(
        &self,
        username: &str,
        display_name: Option<&str>,
        password_hash: &str,
    ) -> Result<i64, sqlx::Error> {
        let has_users = self.has_users().await?;

        if has_users {
            // Update existing user_id=1
            sqlx::query(&crate::sql!("UPDATE users SET username = ?, display_name = ?, password_hash = ?, role = 'admin' WHERE id = 1"))
            .bind(username).bind(display_name).bind(password_hash)
            .execute(&self.pool).await?;
            Ok(1)
        } else {
            // Create new admin
            self.create_user(username, display_name, password_hash, "admin").await
        }
    }
    fn hash_session(token: &str) -> String {
        Self::hash_token(token)
    }
    /// Create a new web session. Returns the raw session token (for the cookie).
    pub async fn create_web_session(&self, user_id: i64) -> Result<String, sqlx::Error> {
        self.create_web_session_with(user_id, None).await
    }
    /// A session that remembers the ID token it was opened with, for signing
    /// out at the provider too.
    pub async fn create_web_session_with(
        &self,
        user_id: i64,
        id_token: Option<&str>,
    ) -> Result<String, sqlx::Error> {
        // Unsealed is never an option; without it only the hint is lost.
        let id_token = id_token.and_then(|t| self.secrets.encrypt(t).ok());
        use rand::Rng;
        let raw: [u8; 32] = rand::rng().random();
        let session_token = hex::encode(raw);
        let session_hash = Self::hash_session(&session_token);
        let now = Self::now_secs();
        let expires_at = now + 7 * 86400; // 7 days

        sqlx::query(&crate::sql!("INSERT INTO web_sessions (user_id, session_hash, created_at, expires_at, last_active_at, id_token)
             VALUES (?, ?, ?, ?, ?, ?)"))
        .bind(user_id).bind(&session_hash).bind(now).bind(expires_at).bind(now).bind(id_token)
        .execute(&self.pool).await?;

        Ok(session_token)
    }
    pub async fn validate_session(
        &self,
        session_token: &str,
    ) -> Result<Option<AuthUser>, sqlx::Error> {
        let session_hash = Self::hash_session(session_token);
        let now = Self::now_secs();

        // The stamp comes back with the row it lives on, so deciding whether
        // to write costs nothing.
        let row: Option<(i64, i64, String, String, i64)> = sqlx::query_as(&crate::sql!(
            "SELECT ws.id, u.id, u.username, u.role, ws.last_active_at FROM web_sessions ws
             JOIN users u ON ws.user_id = u.id
             WHERE ws.session_hash = ? AND ws.expires_at > ? AND u.disabled = 0",
        ))
        .bind(&session_hash)
        .bind(now)
        .fetch_optional(&self.pool)
        .await?;

        if let Some((session_id, user_id, username, role, last_active)) = row {
            // Skipped entirely rather than made conditional in SQL: an `UPDATE`
            // that matches no rows still opens a write transaction, so the only
            // way not to pay for it is not to issue it.
            if now - last_active >= Self::ACTIVITY_STAMP_INTERVAL_SECS {
                let _ = sqlx::query(&crate::sql!(
                    "UPDATE web_sessions SET last_active_at = ? WHERE id = ?"
                ))
                .bind(now)
                .bind(session_id)
                .execute(&self.pool)
                .await;
            }
            Ok(Some(AuthUser { user_id, username, is_admin: role == "admin" }))
        } else {
            Ok(None)
        }
    }
    /// Delete a session by its raw token (logout). Hands back the ID token it
    /// was opened with, if one was kept.
    pub async fn delete_web_session(
        &self,
        session_token: &str,
    ) -> Result<Option<String>, sqlx::Error> {
        let session_hash = Self::hash_session(session_token);
        let rows: Vec<(Option<String>,)> = sqlx::query_as(&crate::sql!(
            "DELETE FROM web_sessions WHERE session_hash = ? RETURNING id_token"
        ))
        .bind(&session_hash)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().next().and_then(|r| r.0).and_then(|t| self.secrets.decrypt(&t).ok()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::Arc;

    /// A sign-in must not stall the runtime (#71). On a one-thread runtime,
    /// where an inline Argon2 would stop everything else, another task keeps
    /// ticking while a hash and a verify run.
    #[tokio::test(flavor = "current_thread")]
    async fn argon2_never_holds_the_runtime() {
        let ticks = Arc::new(AtomicU32::new(0));
        let t = ticks.clone();
        let ticker = tokio::spawn(async move {
            loop {
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
                t.fetch_add(1, Ordering::Relaxed);
            }
        });
        tokio::task::yield_now().await;

        let before = ticks.load(Ordering::Relaxed);
        let started = std::time::Instant::now();
        let hash = Database::hash_password("a passphrase").await.unwrap();
        assert!(Database::verify_password("a passphrase", &hash).await);
        assert!(!Database::verify_password("not it", &hash).await);
        let took = started.elapsed();
        let ticked = ticks.load(Ordering::Relaxed) - before;
        ticker.abort();
        // Three Argon2 runs take tens of milliseconds at the least; a runtime
        // they blocked would have ticked at most once or twice.
        assert!(
            ticked >= 5,
            "the runtime ticked {ticked} times in {took:?} of Argon2 — it was blocked"
        );
    }

    /// The dummy is a hash `verify_password` really computes with the same
    /// parameters as `hash_password`'s: a placeholder that failed to parse
    /// would return at once and put the timing difference back.
    #[tokio::test]
    async fn the_timing_dummy_costs_what_a_real_hash_does() {
        let real = Database::hash_password("x").await.unwrap();
        let params = |h: &str| h.split('$').nth(3).map(str::to_owned);
        assert_eq!(params(TIMING_DUMMY_HASH), params(&real));
        assert!(PasswordHash::new(TIMING_DUMMY_HASH).is_ok());
        assert!(!Database::verify_password("", TIMING_DUMMY_HASH).await);
    }

    #[tokio::test]
    async fn the_placeholder_and_a_malformed_hash_never_verify() {
        assert!(!Database::verify_password("anything", "not-used-yet").await);
        assert!(!Database::verify_password("anything", "$argon2id$garbage").await);
    }

    /// The permits bound the work, they don't lose it: more callers than
    /// permits all finish, each with the right answer.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn more_sign_ins_than_permits_all_complete() {
        let hash = Database::hash_password("pw").await.unwrap();
        let checks: Vec<_> = (0..6)
            .map(|i| {
                let hash = hash.clone();
                tokio::spawn(async move {
                    Database::verify_password(if i % 2 == 0 { "pw" } else { "no" }, &hash).await
                })
            })
            .collect();
        for (i, c) in checks.into_iter().enumerate() {
            assert_eq!(c.await.unwrap(), i % 2 == 0, "check {i}");
        }
    }
}
