//! Chain rules (#155): "listens from this player, or through this service,
//! were played through that chain". A rung of the chain ladder, below the
//! output bindings and above the token's default chain. A player rule beats
//! a service rule, being nearer the hardware. Values match
//! case-insensitively; a service rule matches the name the client sent or
//! its domain.

use super::Database;

/// One rule, as the settings list shows it.
#[derive(Debug, Clone, serde::Serialize, utoipa::ToSchema, sqlx::FromRow)]
pub struct ChainRule {
    pub id: i64,
    /// `music_service` or `media_player`.
    pub field: String,
    pub value: String,
    pub chain_id: i64,
    pub chain_name: String,
    pub created_at: i64,
}

impl Database {
    pub async fn chain_rules(&self, user_id: i64) -> Result<Vec<ChainRule>, sqlx::Error> {
        sqlx::query_as(&crate::sql!(
            "SELECT r.id, r.field, r.value, r.chain_id, c.name AS chain_name, r.created_at
               FROM chain_rules r JOIN signal_chains c ON c.id = r.chain_id
              WHERE r.user_id = ? ORDER BY r.field, LOWER(r.value)"
        ))
        .bind(user_id)
        .fetch_all(&self.pool)
        .await
    }

    /// Add a rule, or point an existing one for the same value at another
    /// chain. The caller has checked the chain is this person's.
    pub async fn put_chain_rule(
        &self,
        user_id: i64,
        field: &str,
        value: &str,
        chain_id: i64,
    ) -> Result<i64, sqlx::Error> {
        sqlx::query_scalar(&crate::sql!(
            "INSERT INTO chain_rules (user_id, field, value, chain_id, created_at) VALUES (?, ?, ?, ?, ?)
             ON CONFLICT (user_id, field, value) DO UPDATE SET chain_id = excluded.chain_id
             RETURNING id"
        ))
        .bind(user_id)
        .bind(field)
        .bind(value.trim())
        .bind(chain_id)
        .bind(Self::now_secs())
        .fetch_one(&self.pool)
        .await
    }

    pub async fn delete_chain_rule(&self, user_id: i64, id: i64) -> Result<bool, sqlx::Error> {
        Ok(sqlx::query(&crate::sql!("DELETE FROM chain_rules WHERE id = ? AND user_id = ?"))
            .bind(id)
            .bind(user_id)
            .execute(&self.pool)
            .await?
            .rows_affected()
            > 0)
    }

    /// The chain a listen from this player or service is filed under, if a
    /// rule says so: the player's rule first, then the service's (by the name
    /// sent, then the domain). Returns the rule's field with the chain.
    pub async fn chain_by_rule(
        &self,
        user_id: i64,
        media_player: Option<&str>,
        music_service_name: Option<&str>,
        music_service: Option<&str>,
    ) -> Result<Option<(i64, &'static str)>, sqlx::Error> {
        let tries: [(&'static str, Option<&str>); 3] = [
            ("media_player", media_player),
            ("music_service", music_service_name),
            ("music_service", music_service),
        ];
        for (field, value) in tries {
            let Some(v) = value.map(str::trim).filter(|v| !v.is_empty()) else { continue };
            let hit: Option<i64> = sqlx::query_scalar(&crate::sql!(
                "SELECT chain_id FROM chain_rules
                  WHERE user_id = ? AND field = ? AND LOWER(value) = LOWER(?)"
            ))
            .bind(user_id)
            .bind(field)
            .bind(v)
            .fetch_optional(&self.pool)
            .await?;
            if let Some(c) = hit {
                return Ok(Some((c, field)));
            }
        }
        Ok(None)
    }
}
