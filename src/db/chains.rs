//! Preferences, signal chains, and output-device bindings.
//!
//! Chain and gear hours are **derived from the listens** (`CHAIN_COLUMNS`),
//! never accumulated — an accumulator cannot take hours back when a chain is
//! un-assigned, and only a derivation is retroactive.

use super::*;

impl Database {
    /// Returns the user's `settings` JSON object (defaults to `{}`).
    pub async fn get_preferences(&self, user_id: i64) -> Result<serde_json::Value, sqlx::Error> {
        let row: Option<(Option<String>,)> =
            sqlx::query_as(&crate::sql!("SELECT settings FROM users WHERE id = ?"))
                .bind(user_id)
                .fetch_optional(&self.pool)
                .await?;
        let json = row
            .and_then(|(s,)| s)
            .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
            .filter(|v| v.is_object())
            .unwrap_or_else(|| serde_json::json!({}));
        Ok(json)
    }
    /// Every user's scrobble threshold, in one query.
    ///
    /// One query for everybody rather than one per user: the engine refreshes
    /// this on a clock of its own and would otherwise be doing a lookup per user
    /// per tick to read two numbers that almost never change. Users who have
    /// never touched the setting are simply absent — the caller falls back to
    /// the default, so this returns nothing at all on a fresh instance.
    pub async fn scrobble_thresholds(
        &self,
    ) -> Result<HashMap<i64, crate::models::ScrobbleThreshold>, sqlx::Error> {
        let rows: Vec<(i64, Option<String>)> = sqlx::query_as(&crate::sql!(
            "SELECT id, settings FROM users WHERE settings IS NOT NULL"
        ))
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(|(id, settings)| {
                let json = serde_json::from_str::<serde_json::Value>(&settings?).ok()?;
                // Only users who actually set one, so the default stays the
                // single source of truth for everybody else. Asked through
                // `is_configured` rather than inline, because
                // `GET /api/v1/scrobble-settings` reports the same fact to a
                // client and a second copy of the test would be free to
                // disagree about whether a number was chosen.
                if !crate::models::ScrobbleThreshold::is_configured(&json) {
                    return None;
                }
                Some((id, crate::models::ScrobbleThreshold::from_prefs(&json)))
            })
            .collect())
    }
    /// Shallow-merge `patch` into the user's stored preferences and persist.
    /// Returns the merged object.
    pub async fn merge_preferences(
        &self,
        user_id: i64,
        patch: &serde_json::Value,
    ) -> Result<serde_json::Value, sqlx::Error> {
        let mut current = self.get_preferences(user_id).await?;
        if let (Some(obj), Some(p)) = (current.as_object_mut(), patch.as_object()) {
            for (k, v) in p {
                obj.insert(k.clone(), v.clone());
            }
        }
        sqlx::query(&crate::sql!("UPDATE users SET settings = ? WHERE id = ?"))
            .bind(current.to_string())
            .bind(user_id)
            .execute(&self.pool)
            .await?;
        Ok(current)
    }
    pub async fn create_chain(&self, chain: &SignalChain) -> Result<i64, sqlx::Error> {
        let components = self.normalise_slots(chain.user_id, &chain.components, &[]).await?;
        let components_json = serde_json::to_string(&components).unwrap_or_else(|_| "[]".into());
        let now = Self::now_secs();
        let result = sqlx::query_as::<_, (i64,)>(&crate::sql!("INSERT INTO signal_chains (uuid, user_id, name, description, components, listening_context, icon, is_active, created_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?) RETURNING id")).bind(new_uuid()).bind(chain.user_id).bind(&chain.name).bind(&chain.description)
        .bind(&components_json).bind(chain.listening_context.as_str()).bind(&chain.icon)
        .bind(chain.is_active).bind(now)
        .fetch_all(&self.pool).await?;
        result.first().map(|r| r.0).ok_or(sqlx::Error::RowNotFound)
    }
    pub async fn get_chains(&self, user_id: i64) -> Result<Vec<SignalChain>, sqlx::Error> {
        let rows: Vec<ChainRow> = sqlx::query_as(&crate::sql!(&format!(
            "SELECT {} FROM signal_chains s WHERE s.user_id = ? ORDER BY s.name ASC, s.id",
            Self::CHAIN_COLUMNS
        )))
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(|r| r.into()).collect())
    }
    /// When each of this user's chains last carried a listen, by chain id.
    /// Skips are not listening, so they do not count as use.
    pub async fn chain_last_used(
        &self,
        user_id: i64,
    ) -> Result<std::collections::BTreeMap<i64, i64>, sqlx::Error> {
        let rows: Vec<(i64, i64)> = sqlx::query_as(&crate::sql!(
            "SELECT chain_id, MAX(timestamp) FROM scrobbles
              WHERE user_id = ? AND chain_id IS NOT NULL AND skipped = FALSE
              GROUP BY chain_id"
        ))
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().collect())
    }
    pub async fn get_chain(
        &self,
        user_id: i64,
        chain_id: i64,
    ) -> Result<Option<SignalChain>, sqlx::Error> {
        let row: Option<ChainRow> = sqlx::query_as(&crate::sql!(&format!(
            "SELECT {} FROM signal_chains s WHERE s.id = ? AND s.user_id = ?",
            Self::CHAIN_COLUMNS
        )))
        .bind(chain_id)
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| r.into()))
    }
    /// Resolve a chain *name* (as sent by clients in `tapedeck_chain.chain_id`)
    /// to its id for this user. Case-insensitive.
    /// Every side played of one pressing, as `(side, played_at)`.
    ///
    /// The key a shelf import dedups on: re-importing the same archive must not
    /// double the wear recorded against a stylus.
    pub async fn plays_for_release(
        &self,
        user_id: i64,
        release_id: i64,
    ) -> Result<Vec<(String, i64)>, sqlx::Error> {
        sqlx::query_as(&crate::sql!(
            "SELECT side, played_at FROM physical_plays
              WHERE user_id = ? AND release_id = ?"
        ))
        .bind(user_id)
        .bind(release_id)
        .fetch_all(&self.pool)
        .await
    }
    pub async fn get_chain_by_name(
        &self,
        user_id: i64,
        name: &str,
    ) -> Result<Option<i64>, sqlx::Error> {
        let row: Option<(i64,)> = sqlx::query_as(&crate::sql!(
            "SELECT id FROM signal_chains WHERE user_id = ? AND LOWER(name) = LOWER(?)",
        ))
        .bind(user_id)
        .bind(name)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|(id,)| id))
    }
    /// A source device's configured default chain, if any (fallback for listens
    /// that don't carry an explicit chain or output binding).
    pub async fn get_device_default_chain(
        &self,
        user_id: i64,
        device_id: i64,
    ) -> Result<Option<i64>, sqlx::Error> {
        let row: Option<(Option<i64>,)> = sqlx::query_as(&crate::sql!(
            "SELECT default_chain_id FROM devices WHERE id = ? AND user_id = ?",
        ))
        .bind(device_id)
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.and_then(|(c,)| c))
    }
    /// The chain a device defaults to, looked up by the **key the source
    /// reports** rather than by our row id.
    ///
    /// Exists so a *now-playing* entry can carry the chain its eventual listen
    /// will be attributed to, which is what lets Patch apply the shared-chain
    /// rule to a live deck. The scrobble path resolves the same thing through
    /// `upsert_device`, and that is a **write** — fine once per banked listen,
    /// wrong every five seconds for something still playing. This one only
    /// reads: a device that has never been seen simply has no chain yet, which
    /// is the honest answer for a source we have not banked anything from.
    pub async fn device_chain_by_key(
        &self,
        user_id: i64,
        machine_id: &str,
    ) -> Result<Option<i64>, sqlx::Error> {
        let row: Option<(Option<i64>,)> = sqlx::query_as(&crate::sql!(
            "SELECT default_chain_id FROM devices WHERE user_id = ? AND machine_id = ?",
        ))
        .bind(user_id)
        .bind(machine_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.and_then(|(c,)| c))
    }
    /// Point a source device at a chain (or clear it with `None`).
    pub async fn set_device_default_chain(
        &self,
        user_id: i64,
        device_id: i64,
        chain_id: Option<i64>,
    ) -> Result<bool, sqlx::Error> {
        let result = sqlx::query(&crate::sql!(
            "UPDATE devices SET default_chain_id = ?
              WHERE id = ? AND user_id = ?
                AND (? = 0 OR EXISTS (SELECT 1 FROM signal_chains WHERE id = ? AND user_id = ?))",
        ))
        // The chain is checked in the write itself. The handler's own check can
        // be out of date by now, and the foreign key then answered 500.
        .bind(chain_id)
        .bind(device_id)
        .bind(user_id)
        .bind(chain_id.unwrap_or(0))
        .bind(chain_id.unwrap_or(0))
        .bind(user_id)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }
    /// The key a step is recognised by across an edit: the gear row it names,
    /// or its own name when it is free text.
    ///
    /// Positions cannot do this job — inserting a subwoofer between the DAC and
    /// the monitors moves the monitors down one, and a comparison by index
    /// would read that as two boxes changing rather than one arriving.
    fn step_key(c: &ChainComponent) -> String {
        match c.equipment_id {
            Some(id) => format!("eq:{id}"),
            None => format!("name:{}", c.name.trim().to_lowercase()),
        }
    }

    /// Stamp `since` on gear this chain did not name before.
    ///
    /// **Chain hours are derived from the listens**, which is right — assigning
    /// a chain to a listen recorded months ago really does mean the listen ran
    /// through that chain. What it cannot mean is that every *box* the chain
    /// names today was in the path back then. Without a date, adding a
    /// subwoofer to a two-year-old chain credits it with two years of use on
    /// the day it is unboxed.
    ///
    /// Three rules, and the first is what keeps every existing chain unchanged:
    ///
    /// * **A step already named keeps whatever it had**, including nothing. A
    ///   chain that predates this field goes on meaning "all of it", which is
    ///   what it always meant.
    /// * **A `since` the caller supplied is never overwritten**, so correcting
    ///   the date to the day the box actually arrived survives the next save —
    ///   and so does clearing it back to "it was always here".
    /// * **Only [`Self::update_chain`] stamps.** Creating a chain stamps
    ///   nothing: its components *are* the chain, so there is no earlier
    ///   arrangement for them to have joined.
    fn stamp_new_steps(
        components: &[ChainComponent],
        was: &[ChainComponent],
    ) -> Vec<ChainComponent> {
        let known: HashSet<String> = was.iter().map(Self::step_key).collect();
        let now = Self::now_secs() as i64;
        components
            .iter()
            .map(|c| {
                let mut c = c.clone();
                if c.since.is_none() && !known.contains(&Self::step_key(&c)) {
                    c.since = Some(now);
                }
                c
            })
            .collect()
    }

    pub async fn update_chain(
        &self,
        user_id: i64,
        chain_id: i64,
        name: &str,
        description: Option<&str>,
        components: &[ChainComponent],
        listening_context: &str,
        icon: Option<&str>,
    ) -> Result<bool, sqlx::Error> {
        // What the chain named a moment ago, so gear arriving now can be dated.
        // One indexed read on a path somebody triggers by pressing Save.
        let was: Vec<ChainComponent> = sqlx::query_scalar::<_, String>(&crate::sql!(
            "SELECT components FROM signal_chains WHERE id = ? AND user_id = ?"
        ))
        .bind(chain_id)
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await?
        .and_then(|j| serde_json::from_str(&j).ok())
        .unwrap_or_default();
        let components = &Self::stamp_new_steps(components, &was);
        let components = &self.normalise_slots(user_id, components, &was).await?;

        let components_json = serde_json::to_string(components).unwrap_or_else(|_| "[]".into());
        let res = sqlx::query(&crate::sql!(// `shared` is deliberately absent. This is a whole-record replace
            // of everything the editor owns, and sharing is not the editor's —
            // it is switched from the chain drawer or Patch → Decks. Adding it
            // here would un-publish a chain as a side effect of renaming it,
            // which is the shape that silently erased gear notes in v0.50.0.
            "UPDATE signal_chains SET name = ?, description = ?, components = ?, listening_context = ?, icon = ?
             WHERE id = ? AND user_id = ?")).bind(name).bind(description).bind(&components_json).bind(listening_context).bind(icon)
         .bind(chain_id).bind(user_id).execute(&self.pool).await?;
        Ok(res.rows_affected() > 0)
    }
    /// Delete a chain, first unlinking (not deleting) anything that references
    /// it — listens and sessions keep their data with `chain_id` cleared. Done
    /// in a transaction so we never leave dangling FKs (sqlx enables them).
    ///
    /// **Ten tables carry a chain reference and this used to clear four**, so
    /// deleting a chain that a token pointed at, or that a record on the shelf
    /// named, or that had a *variant*, failed outright with a foreign-key
    /// violation. The variant case is the one that bit: `chain_variants.chain_id`
    /// is `NOT NULL`, so the moment anyone set up the feature v0.54.0 shipped,
    /// the chain it belonged to became undeletable — and the error surfaces as a
    /// 500 with nothing saying which reference is in the way.
    ///
    /// Variants are **deleted** rather than unlinked, unlike everything else
    /// here: a variant is a set of overrides indexed into a chain's components,
    /// so without that chain it is not a degraded row, it is a meaningless one.
    /// The listens that pointed at those variants keep their own data and lose
    /// only the variant, which is what a null variant already means everywhere.
    pub async fn delete_chain(&self, user_id: i64, chain_id: i64) -> Result<bool, sqlx::Error> {
        // Ownership is settled **first**, so everything below can clear by chain
        // id alone. That matters for `pairing_requests`, whose `user_id` is
        // nullable — scoping its clear by user would skip exactly the rows that
        // then block the delete.
        let owned: Option<(i64,)> = sqlx::query_as(&crate::sql!(
            "SELECT id FROM signal_chains WHERE id = ? AND user_id = ?"
        ))
        .bind(chain_id)
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await?;
        if owned.is_none() {
            return Ok(false);
        }

        let mut tx = crate::db::begin_write(&self.pool).await?;

        // Anything pointing at a *variant* of this chain has to let go before
        // the variants themselves can be deleted.
        for table in [
            "scrobbles",
            "physical_plays",
            "physical_releases",
            "chain_bindings",
            "device_bindings",
        ] {
            sqlx::query(&crate::sql!(&format!(
                "UPDATE {table} SET chain_variant_id = NULL
                  WHERE chain_variant_id IN
                        (SELECT id FROM chain_variants WHERE chain_id = ?)"
            )))
            .bind(chain_id)
            .execute(&mut *tx)
            .await?;
        }
        // What was on when means nothing without the chain.
        sqlx::query(&crate::sql!("DELETE FROM chain_fittings WHERE chain_id = ?"))
            .bind(chain_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query(&crate::sql!("DELETE FROM chain_variants WHERE chain_id = ?"))
            .bind(chain_id)
            .execute(&mut *tx)
            .await?;

        // Everything that merely *names* the chain keeps its row and loses the
        // reference.
        for (table, column) in [
            ("scrobbles", "chain_id"),
            ("sessions", "chain_id"),
            ("devices", "default_chain_id"),
            ("chain_bindings", "chain_id"),
            ("device_bindings", "chain_id"),
            ("tokens", "default_chain_id"),
            ("physical_plays", "chain_id"),
            ("physical_releases", "chain_id"),
            ("physical_spins", "chain_id"),
            ("pairing_requests", "default_chain_id"),
        ] {
            sqlx::query(&crate::sql!(&format!(
                "UPDATE {table} SET {column} = NULL WHERE {column} = ?"
            )))
            .bind(chain_id)
            .execute(&mut *tx)
            .await?;
        }

        // Rooms hold the chain by a link row; the rooms themselves stay.
        sqlx::query(&crate::sql!("DELETE FROM chain_rooms WHERE chain_id = ? AND user_id = ?"))
            .bind(chain_id)
            .bind(user_id)
            .execute(&mut *tx)
            .await?;

        let res =
            sqlx::query(&crate::sql!("DELETE FROM signal_chains WHERE id = ? AND user_id = ?"))
                .bind(chain_id)
                .bind(user_id)
                .execute(&mut *tx)
                .await?;
        tx.commit().await?;
        Ok(res.rows_affected() > 0)
    }
    /// Record that we saw a listen come through this output device. Inserts a
    /// new unmapped row (chain_id NULL) the first time, else bumps hits/last_seen
    /// and refreshes the interface. Never overwrites an existing chain mapping.
    pub async fn record_output(
        &self,
        user_id: i64,
        identifier: &str,
        interface: Option<&str>,
    ) -> Result<(), sqlx::Error> {
        let now = Self::now_secs();
        sqlx::query(&crate::sql!(
            "INSERT INTO chain_bindings (user_id, identifier, interface, chain_id, last_seen, hits)
             VALUES (?, ?, ?, NULL, ?, 1)
             ON CONFLICT(user_id, identifier) DO UPDATE SET
                hits = chain_bindings.hits + 1, last_seen = excluded.last_seen,
                interface = COALESCE(excluded.interface, chain_bindings.interface)",
        ))
        .bind(user_id)
        .bind(identifier)
        .bind(interface)
        .bind(now)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
    /// Resolve an output-device identifier to its bound chain and the setup
    /// of it that output carries, if mapped.
    ///
    /// The variant is the one the person chose for this output, which is why
    /// it is the one rung of the ladder that may name a variant at ingest: a
    /// client cannot know which stylus is fitted, but the person who mapped
    /// the output told us what is usually on it — the rule a pressing's
    /// `chain_variant_id` already follows on the shelf.
    pub async fn resolve_binding(
        &self,
        user_id: i64,
        identifier: &str,
    ) -> Result<Option<(i64, Option<i64>)>, sqlx::Error> {
        let row: Option<(Option<i64>, Option<i64>)> = sqlx::query_as(&crate::sql!(
            "SELECT chain_id, chain_variant_id FROM chain_bindings
              WHERE user_id = ? AND identifier = ?",
        ))
        .bind(user_id)
        .bind(identifier)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.and_then(|(c, v)| c.map(|c| (c, v))))
    }
    pub async fn list_bindings(&self, user_id: i64) -> Result<Vec<BindingRow>, sqlx::Error> {
        sqlx::query_as(&crate::sql!("SELECT * FROM chain_bindings WHERE user_id = ? ORDER BY chain_id IS NOT NULL, last_seen DESC"))
            .bind(user_id).fetch_all(&self.pool).await
    }
    /// Assign (or clear, with None) the chain for an output identifier, and
    /// which setup of it. Creates the binding if the identifier hasn't been
    /// seen yet (manual add).
    ///
    /// **Both are always written together**, the rule a session follows: a
    /// variant left behind when the chain changes would pair listens with
    /// components that were never fitted together. The caller checks the
    /// variant belongs to the chain; clearing the chain clears the variant
    /// here regardless.
    pub async fn set_binding(
        &self,
        user_id: i64,
        identifier: &str,
        chain_id: Option<i64>,
        chain_variant_id: Option<i64>,
    ) -> Result<(), sqlx::Error> {
        let now = Self::now_secs();
        let chain_variant_id = chain_id.and(chain_variant_id);
        sqlx::query(&crate::sql!(
            "INSERT INTO chain_bindings (user_id, identifier, chain_id, chain_variant_id, last_seen, hits)
             VALUES (?, ?, ?, ?, ?, 0)
             ON CONFLICT(user_id, identifier) DO UPDATE SET
                chain_id = excluded.chain_id, chain_variant_id = excluded.chain_variant_id",
        ))
        .bind(user_id)
        .bind(identifier)
        .bind(chain_id)
        .bind(chain_variant_id)
        .bind(now)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
    pub async fn delete_binding(&self, user_id: i64, id: i64) -> Result<bool, sqlx::Error> {
        let res =
            sqlx::query(&crate::sql!("DELETE FROM chain_bindings WHERE id = ? AND user_id = ?"))
                .bind(id)
                .bind(user_id)
                .execute(&self.pool)
                .await?;
        Ok(res.rows_affected() > 0)
    }
}
