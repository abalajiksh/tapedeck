//! Accounts at an identity provider, and sign-ins under way (#96).
//!
//! An identity is found by `(provider_type, provider_id, external_subject)`
//! and by nothing else. Name and email change hands; the subject doesn't.

use super::*;

/// What `password_hash` holds for an account that has no password.
pub const NO_PASSWORD: &str = "not-used-yet";

/// How long somebody has to sign in at the provider.
const STATE_TTL_SECS: i64 = 600;

/// Whom somebody is at a provider, as the provider said it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExternalId {
    /// `oidc` or `ldap`.
    pub provider_type: &'static str,
    /// The issuer, or `ldap`.
    pub provider_id: String,
    pub subject: String,
    pub username: Option<String>,
    pub email: Option<String>,
    pub email_verified: bool,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct IdentityRow {
    pub id: i64,
    pub provider_type: String,
    pub provider_id: String,
    pub external_username: Option<String>,
    pub external_email: Option<String>,
    pub created_at: i64,
    pub last_login_at: Option<i64>,
}

/// A sign-in that has gone to the provider.
#[derive(Debug, Clone)]
pub struct OidcState {
    pub nonce: String,
    pub pkce_verifier: String,
    pub redirect_uri: String,
    /// Where to land afterwards; a path on this site.
    pub redirect_to: String,
    /// Set when a signed-in person is connecting the provider to their account.
    pub link_user_id: Option<i64>,
}

/// How adding an identity went.
#[derive(Debug, PartialEq, Eq)]
pub enum Linked {
    Yes,
    /// Another account has it.
    Taken,
}

impl Database {
    /// The account an identity belongs to, disabled or not.
    pub async fn identity_owner(&self, who: &ExternalId) -> Result<Option<i64>, sqlx::Error> {
        let row: Option<(i64,)> = sqlx::query_as(&crate::sql!(
            "SELECT user_id FROM user_identities
              WHERE provider_type = ? AND provider_id = ? AND external_subject = ?"
        ))
        .bind(who.provider_type)
        .bind(&who.provider_id)
        .bind(&who.subject)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| r.0))
    }

    /// Give `user_id` this identity.
    pub async fn link_identity(
        &self,
        user_id: i64,
        who: &ExternalId,
    ) -> Result<Linked, sqlx::Error> {
        let now = Self::now_secs();
        let made = sqlx::query(&crate::sql!(
            "INSERT INTO user_identities
                (user_id, provider_type, provider_id, external_subject, external_username,
                 external_email, email_verified, created_at, last_login_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT(provider_type, provider_id, external_subject) DO NOTHING"
        ))
        .bind(user_id)
        .bind(who.provider_type)
        .bind(&who.provider_id)
        .bind(&who.subject)
        .bind(&who.username)
        .bind(&who.email)
        .bind(i64::from(who.email_verified))
        .bind(now)
        .bind(now)
        .execute(&self.pool)
        .await?
        .rows_affected();
        if made > 0 || self.identity_owner(who).await? == Some(user_id) {
            return Ok(Linked::Yes);
        }
        Ok(Linked::Taken)
    }

    /// Keep the name and address current, and say when it was last used.
    pub async fn touch_identity(&self, who: &ExternalId) -> Result<(), sqlx::Error> {
        sqlx::query(&crate::sql!(
            "UPDATE user_identities
                SET external_username = ?, external_email = ?, email_verified = ?, last_login_at = ?
              WHERE provider_type = ? AND provider_id = ? AND external_subject = ?"
        ))
        .bind(&who.username)
        .bind(&who.email)
        .bind(i64::from(who.email_verified))
        .bind(Self::now_secs())
        .bind(who.provider_type)
        .bind(&who.provider_id)
        .bind(&who.subject)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// The one account whose verified address this is, at any provider. Two
    /// accounts with it is nobody: guessing would hand one person the other's
    /// history.
    pub async fn user_by_verified_email(&self, email: &str) -> Result<Option<i64>, sqlx::Error> {
        let rows: Vec<(i64,)> = sqlx::query_as(&crate::sql!(
            "SELECT DISTINCT user_id FROM user_identities
              WHERE email_verified = 1 AND LOWER(external_email) = LOWER(?)"
        ))
        .bind(email)
        .fetch_all(&self.pool)
        .await?;
        if let [(id,)] = rows.as_slice() {
            return Ok(Some(*id));
        }
        if !rows.is_empty() {
            return Ok(None);
        }
        // Tapedeck keeps no address of its own. An account named after one is
        // the only other place it could be.
        self.get_user_id_by_username(email).await
    }

    pub async fn list_identities(&self, user_id: i64) -> Result<Vec<IdentityRow>, sqlx::Error> {
        sqlx::query_as(&crate::sql!(
            "SELECT id, provider_type, provider_id, external_username, external_email,
                    created_at, last_login_at
               FROM user_identities WHERE user_id = ? ORDER BY id"
        ))
        .bind(user_id)
        .fetch_all(&self.pool)
        .await
    }

    pub async fn unlink_identity(&self, user_id: i64, id: i64) -> Result<bool, sqlx::Error> {
        let r =
            sqlx::query(&crate::sql!("DELETE FROM user_identities WHERE id = ? AND user_id = ?"))
                .bind(id)
                .bind(user_id)
                .execute(&self.pool)
                .await?;
        Ok(r.rows_affected() > 0)
    }

    pub async fn has_password(&self, user_id: i64) -> Result<bool, sqlx::Error> {
        let row: Option<(String,)> =
            sqlx::query_as(&crate::sql!("SELECT password_hash FROM users WHERE id = ?"))
                .bind(user_id)
                .fetch_optional(&self.pool)
                .await?;
        Ok(row.is_some_and(|(h,)| h != NO_PASSWORD))
    }

    /// The enabled account behind an id, as a session sees it.
    pub async fn active_user(&self, id: i64) -> Result<Option<AuthUser>, sqlx::Error> {
        let row: Option<(String, String)> = sqlx::query_as(&crate::sql!(
            "SELECT username, role FROM users WHERE id = ? AND disabled = 0"
        ))
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|(username, role)| AuthUser {
            user_id: id,
            username,
            is_admin: role == "admin",
        }))
    }

    /// Make an account for somebody a provider vouched for, named `wanted` or,
    /// when that is taken, `wanted-2`, `wanted-3` and so on.
    ///
    /// Names are compared without case: `/u/{name}` and the Plex mapping are.
    pub async fn create_external_user(
        &self,
        wanted: &str,
        display_name: Option<&str>,
        who: &ExternalId,
    ) -> Result<i64, sqlx::Error> {
        for n in 1..1000 {
            let name = if n == 1 { wanted.to_string() } else { format!("{wanted}-{n}") };
            if self.get_user_id_by_username(&name).await?.is_some() {
                continue;
            }
            let id = match self.create_user(&name, display_name, NO_PASSWORD, "user").await {
                Ok(id) => id,
                // Somebody took it in between.
                Err(e) if is_unique_violation(&e) => continue,
                Err(e) => return Err(e),
            };
            return match self.link_identity(id, who).await {
                Ok(Linked::Yes) => Ok(id),
                // The same person signed in twice at once, and the other
                // request made their account first.
                Ok(Linked::Taken) => {
                    self.delete_user(id).await?;
                    self.identity_owner(who).await?.ok_or(sqlx::Error::RowNotFound)
                }
                Err(e) => {
                    let _ = self.delete_user(id).await;
                    Err(e)
                }
            };
        }
        Err(sqlx::Error::Protocol("no free username".into()))
    }

    /// Set the role a provider's groups call for. Refuses to take the last
    /// enabled admin's away, in the same statement that would.
    pub async fn sync_role(&self, id: i64, admin: bool) -> Result<bool, sqlx::Error> {
        let stmt = if admin {
            crate::sql!("UPDATE users SET role = 'admin' WHERE id = ? AND role <> 'admin'")
        } else {
            crate::sql!(
                "UPDATE users SET role = 'user' WHERE id = ? AND role = 'admin'
                    AND EXISTS (SELECT 1 FROM users o WHERE o.id <> users.id
                                   AND o.role = 'admin' AND o.disabled = 0)"
            )
        };
        Ok(sqlx::query(&stmt).bind(id).execute(&self.pool).await?.rows_affected() > 0)
    }

    /// A new password for an account, which becomes an enabled admin and is
    /// signed out everywhere. All of it or none.
    pub async fn recover_admin(&self, id: i64) -> Result<String, String> {
        let password = {
            use rand::Rng;
            let raw: [u8; 12] = rand::rng().random();
            hex::encode(raw)
        };
        let hash = Self::hash_password(&password).await?;
        let work = async {
            let mut tx = begin_write(&self.pool).await?;
            sqlx::query(&crate::sql!(
                "UPDATE users SET password_hash = ?, role = 'admin', disabled = 0 WHERE id = ?"
            ))
            .bind(hash)
            .bind(id)
            .execute(&mut *tx)
            .await?;
            sqlx::query(&crate::sql!("DELETE FROM web_sessions WHERE user_id = ?"))
                .bind(id)
                .execute(&mut *tx)
                .await?;
            tx.commit().await
        };
        work.await.map_err(|e: sqlx::Error| e.to_string())?;
        Ok(password)
    }

    /// Remember a sign-in that is about to leave for the provider.
    pub async fn put_oidc_state(
        &self,
        state: &str,
        browser: &str,
        s: &OidcState,
    ) -> Result<(), sqlx::Error> {
        let now = Self::now_secs();
        sqlx::query(&crate::sql!("DELETE FROM oidc_states WHERE expires_at < ?"))
            .bind(now)
            .execute(&self.pool)
            .await?;
        let verifier = self
            .secrets
            .encrypt(&s.pkce_verifier)
            .map_err(|e| sqlx::Error::Protocol(e.to_string()))?;
        sqlx::query(&crate::sql!(
            "INSERT INTO oidc_states
                (state_hash, browser_hash, nonce, pkce_verifier, redirect_uri, redirect_to,
                 link_user_id, created_at, expires_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)"
        ))
        .bind(Self::hash_token(state))
        .bind(Self::hash_token(browser))
        .bind(&s.nonce)
        .bind(verifier)
        .bind(&s.redirect_uri)
        .bind(&s.redirect_to)
        .bind(s.link_user_id)
        .bind(now)
        .bind(now + STATE_TTL_SECS)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Take a sign-in back, once. Nothing for a state that is unknown, used,
    /// too old, or began in another browser; the last also uses it up.
    //
    // `fetch_all` for the reason given on `consume_oauth_code`.
    pub async fn take_oidc_state(
        &self,
        state: &str,
        browser: &str,
    ) -> Result<Option<OidcState>, sqlx::Error> {
        type Row = (String, String, String, String, String, Option<i64>, i64);
        let rows: Vec<Row> = sqlx::query_as(&crate::sql!(
            "DELETE FROM oidc_states WHERE state_hash = ?
             RETURNING browser_hash, nonce, pkce_verifier, redirect_uri, redirect_to,
                       link_user_id, expires_at"
        ))
        .bind(Self::hash_token(state))
        .fetch_all(&self.pool)
        .await?;
        let Some((browser_hash, nonce, verifier, redirect_uri, redirect_to, link, expires)) =
            rows.into_iter().next()
        else {
            return Ok(None);
        };
        if expires <= Self::now_secs() || browser_hash != Self::hash_token(browser) {
            return Ok(None);
        }
        let Ok(pkce_verifier) = self.secrets.decrypt(&verifier) else { return Ok(None) };
        Ok(Some(OidcState { nonce, pkce_verifier, redirect_uri, redirect_to, link_user_id: link }))
    }
}
