//! Rules for listens by where they came from (#155): "from this player, or
//! through this service, or both" → a chain, a format, or both. The chain is a
//! rung of the chain ladder, below the output bindings and above the token's
//! default chain. The format is **declared** (`crate::formats`) and only ever
//! given to a listen whose client sent none.
//!
//! A rule naming both beats a player's, which beats a service's. The chain and
//! the format are chosen separately, so a player's chain and a service's
//! format can meet on one listen. Values match case-insensitively; a service
//! matches the name the client sent or its domain.
//!
//! A listening profile is the same declaration made by hand: on until it is
//! switched off, and it beats a rule while it is on.

use super::Database;
use crate::formats::{builtin, preset, Format, FormatPreset};

/// A listen with no format of any kind reported, and not a side of vinyl or a
/// concert, whose missing format is not a gap.
const FORMATLESS: &str = "medium = 'digital' AND format_type IS NULL AND codec IS NULL
        AND bitrate IS NULL AND sample_rate IS NULL AND bit_depth IS NULL
        AND is_lossless IS NULL AND delivery_codec IS NULL";

/// One rule, as the settings list shows it.
#[derive(Debug, Clone, serde::Serialize, utoipa::ToSchema, sqlx::FromRow)]
pub struct ListenRule {
    pub id: i64,
    /// Empty when the rule is about any player.
    pub media_player: String,
    /// Empty when the rule is about any service.
    pub music_service: String,
    pub chain_id: Option<i64>,
    pub chain_name: Option<String>,
    /// A format preset's id.
    pub preset: Option<String>,
    pub created_at: i64,
}

/// What the rules say about one listen.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Ruled {
    pub chain: Option<i64>,
    /// The preset, and the rule that named it.
    pub preset: Option<(String, i64)>,
}

/// A listening profile.
#[derive(Debug, Clone, serde::Serialize, utoipa::ToSchema, sqlx::FromRow)]
pub struct ListeningProfile {
    pub id: i64,
    pub name: String,
    /// A format preset's id.
    pub preset: String,
    /// When it was switched on, epoch seconds; null when it is off.
    pub active_since: Option<i64>,
}

impl ListenRule {
    /// How closely this rule matches, or `None` when it doesn't.
    fn rank(&self, player: &str, services: [&str; 2]) -> Option<u8> {
        let same = |a: &str, b: &str| !b.is_empty() && a.to_lowercase() == b.to_lowercase();
        let (by_player, by_service) =
            (!self.media_player.is_empty(), !self.music_service.is_empty());
        let service = services.iter().position(|s| same(&self.music_service, s));
        if (by_player && !same(&self.media_player, player)) || (by_service && service.is_none()) {
            return None;
        }
        match (by_player, service) {
            (true, Some(_)) => Some(3),
            (true, None) => Some(2),
            // The name sent before the domain.
            (false, Some(at)) => Some(1 - at as u8),
            (false, None) => None,
        }
    }
}

impl Database {
    pub async fn listen_rules(&self, user_id: i64) -> Result<Vec<ListenRule>, sqlx::Error> {
        sqlx::query_as(&crate::sql!(
            "SELECT r.id, r.media_player, r.music_service, r.chain_id, c.name AS chain_name,
                    r.preset, r.created_at
               FROM listen_rules r LEFT JOIN signal_chains c ON c.id = r.chain_id
              WHERE r.user_id = ? AND (r.chain_id IS NOT NULL OR r.preset IS NOT NULL)
              ORDER BY LOWER(r.media_player), LOWER(r.music_service)"
        ))
        .bind(user_id)
        .fetch_all(&self.pool)
        .await
    }

    /// Add a rule, or replace what an existing one for the same player and
    /// service says. The caller has checked the chain and the preset.
    pub async fn put_listen_rule(
        &self,
        user_id: i64,
        media_player: &str,
        music_service: &str,
        chain_id: Option<i64>,
        preset: Option<&str>,
    ) -> Result<i64, sqlx::Error> {
        sqlx::query_scalar(&crate::sql!(
            "INSERT INTO listen_rules (user_id, media_player, music_service, chain_id, preset, created_at)
             VALUES (?, ?, ?, ?, ?, ?)
             ON CONFLICT (user_id, media_player, music_service)
             DO UPDATE SET chain_id = excluded.chain_id, preset = excluded.preset
             RETURNING id"
        ))
        .bind(user_id)
        .bind(media_player.trim())
        .bind(music_service.trim())
        .bind(chain_id)
        .bind(preset)
        .bind(Self::now_secs())
        .fetch_one(&self.pool)
        .await
    }

    pub async fn delete_listen_rule(&self, user_id: i64, id: i64) -> Result<bool, sqlx::Error> {
        Ok(sqlx::query(&crate::sql!("DELETE FROM listen_rules WHERE id = ? AND user_id = ?"))
            .bind(id)
            .bind(user_id)
            .execute(&self.pool)
            .await?
            .rows_affected()
            > 0)
    }

    /// The chain and the format the rules give a listen from this player and
    /// service, each from the closest rule that names one.
    // Matched here rather than in SQL: a person has a handful of rules, and
    // SQLite's LOWER folds ASCII only.
    pub async fn rules_for(
        &self,
        user_id: i64,
        media_player: Option<&str>,
        music_service_name: Option<&str>,
        music_service: Option<&str>,
    ) -> Result<Ruled, sqlx::Error> {
        let said = |v: Option<&str>| v.unwrap_or_default().trim().to_string();
        let (player, name, domain) =
            (said(media_player), said(music_service_name), said(music_service));
        if player.is_empty() && name.is_empty() && domain.is_empty() {
            return Ok(Ruled::default());
        }
        let mut hits: Vec<(u8, ListenRule)> = self
            .listen_rules(user_id)
            .await?
            .into_iter()
            .filter_map(|r| r.rank(&player, [&name, &domain]).map(|n| (n, r)))
            .collect();
        hits.sort_by_key(|(n, _)| std::cmp::Reverse(*n));
        Ok(Ruled {
            chain: hits.iter().find_map(|(_, r)| r.chain_id),
            preset: hits.iter().find_map(|(_, r)| r.preset.clone().map(|p| (p, r.id))),
        })
    }

    /// The rules of v0.139.0 named a player or a service and always a chain.
    /// Copied once; the old table is left as it was.
    pub(super) async fn carry_chain_rules_once(&self) -> Result<(), sqlx::Error> {
        const MARKER: &str = "chain_rules_carried";
        if self.get_app_setting(MARKER).await?.is_some() {
            return Ok(());
        }
        let n = sqlx::query(&crate::sql!(
            "INSERT INTO listen_rules (user_id, media_player, music_service, chain_id, created_at)
             SELECT user_id, CASE WHEN field = 'media_player' THEN value ELSE '' END,
                    CASE WHEN field = 'music_service' THEN value ELSE '' END, chain_id, created_at
               FROM chain_rules WHERE TRUE
             ON CONFLICT DO NOTHING"
        ))
        .execute(&self.pool)
        .await?
        .rows_affected();
        if n > 0 {
            tracing::info!("⚙️ Migrating: {n} chain rule(s) can name a player and a service now");
        }
        self.set_app_setting(MARKER, "1").await
    }

    // ── Presets ──

    /// The built-in presets, then this person's own.
    pub async fn format_presets(&self, user_id: i64) -> Result<Vec<FormatPreset>, sqlx::Error> {
        type Row = (i64, String, String, Option<i64>, Option<i64>, Option<i64>);
        let own: Vec<Row> = sqlx::query_as(&crate::sql!(
            "SELECT id, name, codec, bitrate, sample_rate, bit_depth FROM format_presets
              WHERE user_id = ? ORDER BY LOWER(name), id"
        ))
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;
        let int = |v: Option<i64>| v.and_then(|v| i32::try_from(v).ok());
        let mut out = builtin();
        out.extend(own.into_iter().map(|(id, name, codec, bitrate, rate, depth)| {
            let format = Format {
                codec,
                bitrate: int(bitrate),
                sample_rate: int(rate),
                bit_depth: int(depth),
            };
            preset(format!("own-{id}"), name, true, format)
        }));
        Ok(out)
    }

    pub async fn format_preset(
        &self,
        user_id: i64,
        id: &str,
    ) -> Result<Option<FormatPreset>, sqlx::Error> {
        Ok(self.format_presets(user_id).await?.into_iter().find(|p| p.id == id))
    }

    pub async fn add_format_preset(
        &self,
        user_id: i64,
        name: &str,
        f: &Format,
    ) -> Result<String, sqlx::Error> {
        let id: i64 = sqlx::query_scalar(&crate::sql!(
            "INSERT INTO format_presets (user_id, name, codec, bitrate, sample_rate, bit_depth, created_at)
             VALUES (?, ?, ?, ?, ?, ?, ?) RETURNING id"
        ))
        .bind(user_id)
        .bind(name)
        .bind(&f.codec)
        .bind(f.bitrate)
        .bind(f.sample_rate)
        .bind(f.bit_depth)
        .bind(Self::now_secs())
        .fetch_one(&self.pool)
        .await?;
        Ok(format!("own-{id}"))
    }

    /// Remove one of your presets. `None`: no such preset. `Some(n)` with
    /// `n > 0`: that many rules and profiles still use it, and it stays.
    pub async fn delete_format_preset(
        &self,
        user_id: i64,
        id: &str,
    ) -> Result<Option<i64>, sqlx::Error> {
        let Some(row) = id.strip_prefix("own-").and_then(|n| n.parse::<i64>().ok()) else {
            return Ok(None);
        };
        let used: i64 = sqlx::query_scalar(&crate::sql!(
            "SELECT (SELECT COUNT(*) FROM listen_rules WHERE user_id = ?1 AND preset = ?2)
                  + (SELECT COUNT(*) FROM listening_profiles WHERE user_id = ?1 AND preset = ?2)"
        ))
        .bind(user_id)
        .bind(id)
        .fetch_one(&self.pool)
        .await?;
        if used > 0 {
            return Ok(Some(used));
        }
        let gone =
            sqlx::query(&crate::sql!("DELETE FROM format_presets WHERE id = ? AND user_id = ?"))
                .bind(row)
                .bind(user_id)
                .execute(&self.pool)
                .await?
                .rows_affected();
        Ok((gone > 0).then_some(0))
    }

    // ── Profiles ──

    pub async fn listening_profiles(
        &self,
        user_id: i64,
    ) -> Result<Vec<ListeningProfile>, sqlx::Error> {
        sqlx::query_as(&crate::sql!(
            "SELECT p.id, p.name, p.preset,
                    (SELECT MAX(s.started_at) FROM listening_profile_spans s
                      WHERE s.profile_id = p.id AND s.ended_at IS NULL) AS active_since
               FROM listening_profiles p WHERE p.user_id = ? ORDER BY LOWER(p.name), p.id"
        ))
        .bind(user_id)
        .fetch_all(&self.pool)
        .await
    }

    pub async fn add_listening_profile(
        &self,
        user_id: i64,
        name: &str,
        preset: &str,
    ) -> Result<i64, sqlx::Error> {
        sqlx::query_scalar(&crate::sql!(
            "INSERT INTO listening_profiles (user_id, name, preset, created_at) VALUES (?, ?, ?, ?)
             RETURNING id"
        ))
        .bind(user_id)
        .bind(name)
        .bind(preset)
        .bind(Self::now_secs())
        .fetch_one(&self.pool)
        .await
    }

    /// Remove a profile. The formats it declared stay on their listens.
    pub async fn delete_listening_profile(
        &self,
        user_id: i64,
        id: i64,
    ) -> Result<bool, sqlx::Error> {
        let mut tx = super::begin_write(&self.pool).await?;
        sqlx::query(&crate::sql!(
            "DELETE FROM listening_profile_spans WHERE profile_id = ? AND user_id = ?"
        ))
        .bind(id)
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
        let gone = sqlx::query(&crate::sql!(
            "DELETE FROM listening_profiles WHERE id = ? AND user_id = ?"
        ))
        .bind(id)
        .bind(user_id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        Ok(gone > 0)
    }

    /// Switch to a profile, or to none. Returns whether it exists.
    ///
    /// The time it was on is kept rather than an on/off flag, so a listen sent
    /// late gets the profile of when it was played.
    pub async fn switch_listening_profile(
        &self,
        user_id: i64,
        profile: Option<i64>,
        now: i64,
    ) -> Result<bool, sqlx::Error> {
        let mut tx = super::begin_write(&self.pool).await?;
        if let Some(id) = profile {
            let there: i64 = sqlx::query_scalar(&crate::sql!(
                "SELECT COUNT(*) FROM listening_profiles WHERE id = ? AND user_id = ?"
            ))
            .bind(id)
            .bind(user_id)
            .fetch_one(&mut *tx)
            .await?;
            if there == 0 {
                return Ok(false);
            }
            let on: i64 = sqlx::query_scalar(&crate::sql!(
                "SELECT COUNT(*) FROM listening_profile_spans
                  WHERE user_id = ? AND profile_id = ? AND ended_at IS NULL"
            ))
            .bind(user_id)
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
            if on > 0 {
                return Ok(true);
            }
        }
        sqlx::query(&crate::sql!(
            "UPDATE listening_profile_spans SET ended_at = ? WHERE user_id = ? AND ended_at IS NULL"
        ))
        .bind(now)
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
        if let Some(id) = profile {
            sqlx::query(&crate::sql!(
                "INSERT INTO listening_profile_spans (user_id, profile_id, started_at) VALUES (?, ?, ?)"
            ))
            .bind(user_id)
            .bind(id)
            .bind(now)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(true)
    }

    /// The preset of the profile that was on at `at`, with the profile's id.
    async fn profile_at(
        &self,
        user_id: i64,
        at: i64,
    ) -> Result<Option<(String, i64)>, sqlx::Error> {
        sqlx::query_as(&crate::sql!(
            "SELECT p.preset, p.id FROM listening_profile_spans s
               JOIN listening_profiles p ON p.id = s.profile_id
              WHERE s.user_id = ? AND s.started_at <= ? AND (s.ended_at IS NULL OR s.ended_at > ?)
              ORDER BY s.started_at DESC LIMIT 1"
        ))
        .bind(user_id)
        .bind(at)
        .bind(at)
        .fetch_optional(&self.pool)
        .await
    }

    // ── Declaring ──

    /// The format to declare for a listen without one, and what says so: the
    /// profile that was on when it was played, else the rule's.
    pub async fn format_to_declare(
        &self,
        user_id: i64,
        played_at: i64,
        ruled: Option<&(String, i64)>,
    ) -> Result<Option<(Format, String)>, sqlx::Error> {
        let (id, by) = match self.profile_at(user_id, played_at).await? {
            Some((p, profile)) => (p, format!("profile:{profile}")),
            None => match ruled {
                Some((p, rule)) => (p.clone(), format!("rule:{rule}")),
                None => return Ok(None),
            },
        };
        Ok(self.format_preset(user_id, &id).await?.map(|p| (p.format, by)))
    }

    /// Store a declared format on a listen just saved, unless it has one.
    pub async fn declare_format(
        &self,
        user_id: i64,
        source_id: &str,
        source_name: &str,
        (format, by): &(Format, String),
    ) -> Result<bool, sqlx::Error> {
        let done = sqlx::query(&crate::sql!(&format!(
            "UPDATE scrobbles SET declared_format = ?, declared_by = ?
              WHERE user_id = ? AND source_id = ? AND source_name = ?
                AND declared_format IS NULL AND {FORMATLESS}"
        )))
        .bind(json_of(format))
        .bind(by)
        .bind(user_id)
        .bind(source_id)
        .bind(source_name)
        .execute(&self.pool)
        .await?;
        Ok(done.rows_affected() > 0)
    }

    /// Give a rule's format to the listens already here that it matches and
    /// that have none, reported or declared. `dry_run` only counts them.
    pub async fn apply_rule_format(
        &self,
        user_id: i64,
        rule: &ListenRule,
        format: &Format,
        dry_run: bool,
    ) -> Result<i64, sqlx::Error> {
        let matching = format!(
            "declared_format IS NULL AND {FORMATLESS}
                AND (? = '' OR LOWER(media_player) = LOWER(?))
                AND (? = '' OR LOWER(music_service_name) = LOWER(?) OR LOWER(music_service) = LOWER(?))"
        );
        if dry_run {
            return sqlx::query_scalar(&crate::sql!(&format!(
                "SELECT COUNT(*) FROM scrobbles WHERE user_id = ? AND skipped = FALSE AND {matching}"
            )))
            .bind(user_id)
            .bind(&rule.media_player)
            .bind(&rule.media_player)
            .bind(&rule.music_service)
            .bind(&rule.music_service)
            .bind(&rule.music_service)
            .fetch_one(&self.pool)
            .await;
        }
        Ok(sqlx::query(&crate::sql!(&format!(
            "UPDATE scrobbles SET declared_format = ?, declared_by = ?
              WHERE user_id = ? AND skipped = FALSE AND {matching}"
        )))
        .bind(json_of(format))
        .bind(format!("rule:{}", rule.id))
        .bind(user_id)
        .bind(&rule.media_player)
        .bind(&rule.media_player)
        .bind(&rule.music_service)
        .bind(&rule.music_service)
        .bind(&rule.music_service)
        .execute(&self.pool)
        .await?
        .rows_affected() as i64)
    }

    /// Take back every format this rule declared.
    pub async fn clear_rule_formats(&self, user_id: i64, rule: i64) -> Result<i64, sqlx::Error> {
        Ok(sqlx::query(&crate::sql!(
            "UPDATE scrobbles SET declared_format = NULL, declared_by = NULL
              WHERE user_id = ? AND declared_by = ?"
        ))
        .bind(user_id)
        .bind(format!("rule:{rule}"))
        .execute(&self.pool)
        .await?
        .rows_affected() as i64)
    }
}

fn json_of(f: &Format) -> String {
    serde_json::to_string(f).unwrap_or_default()
}
