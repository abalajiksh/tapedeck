//! One artist, several names (Tapedeck #154): 이문세 and "Lee Moon Sae",
//! 王羽佳 and "Yuja Wang" were two artists on every chart, because credits
//! are keyed by name.
//!
//! **An alias row re-keys credits.** `scrobble_artists` is where artists are
//! counted, so folding one name onto another means moving that person's
//! credits from the alias key to the canonical key (and showing the canonical
//! name on them). `scrobbles` is never touched: what the source sent stays in
//! `artist`, `artist_credit` and `artist_display`, which is also how an alias
//! is undone.
//!
//! Two ways in:
//! - **By MusicBrainz ID, automatically**: spellings that share an artist MBID
//!   fold together, but only spellings MusicBrainz lists as one of that
//!   artist's names (`artist_names`). A credit's MBID alone is not proof —
//!   older rows were zipped by position and a ListenBrainz mapping can name
//!   the wrong artist (`unify_artist_spellings` has the history).
//! - **By hand**: a spelling with no MBID is only ever folded once its owner
//!   says so. The Sanitiser suggests the ones whose name MusicBrainz lists for
//!   an artist they have.
//!
//! Which name is shown is the `artist_names` preference: `english` (the
//! default — MusicBrainz's primary `en` alias, else the spelling played most)
//! or `original` (MusicBrainz's own name for the artist).
//!
//! Aliases are per person; so is the name shown. Undoing an alias records the
//! pair as "not the same", so the automatic pass never folds it again.

use super::*;
use crate::musicbrainz::ArtistNames;
use std::collections::{HashMap, HashSet};

/// The preference key, and its values.
pub const ARTIST_NAMES_PREF: &str = "artist_names";

/// One alias, as the Sanitiser lists it.
#[derive(Debug, Clone, serde::Serialize, utoipa::ToSchema, sqlx::FromRow)]
#[schema(as = ArtistAlias)]
pub struct ArtistAliasRow {
    /// The spelling folded away.
    pub alias: String,
    /// The name its listens are counted under.
    pub canonical: String,
    /// `musicbrainz` (folded by artist MBID) or `user` (confirmed by hand).
    pub source: String,
    pub mbid: Option<String>,
    pub created_at: i64,
}

/// A spelling with no MusicBrainz ID that MusicBrainz lists as a name of an
/// artist you have.
#[derive(Debug, Clone, serde::Serialize, utoipa::ToSchema)]
pub struct AliasSuggestion {
    pub alias: String,
    pub alias_listens: i64,
    pub canonical: String,
    pub canonical_listens: i64,
    pub mbid: String,
    /// Why, in a sentence.
    pub because: String,
}

/// What confirming an alias can refuse.
#[derive(Debug, PartialEq)]
pub enum AliasRefusal {
    Same,
    NoListens(&'static str),
}

/// Is any letter outside the Latin script? Those are the names MusicBrainz's
/// aliases are fetched for — an English name to show, and a romanised
/// spelling to recognise.
pub fn non_latin(name: &str) -> bool {
    name.chars().any(|c| {
        c.is_alphabetic()
            && !(c.is_ascii()
                || ('\u{00C0}'..='\u{024F}').contains(&c)
                || ('\u{1E00}'..='\u{1EFF}').contains(&c))
    })
}

/// The stored form of `ArtistNames`, enough to recognise and pick a name.
struct Known {
    name: String,
    english: Option<String>,
    spellings: Vec<String>,
}

impl Known {
    /// Every name MusicBrainz gives the artist, its own first.
    fn all_names(&self) -> impl Iterator<Item = &String> {
        std::iter::once(&self.name).chain(&self.english).chain(&self.spellings)
    }
}

impl Known {
    fn knows(&self, spelling: &str) -> bool {
        self.spellings.iter().any(|n| artist_matches(n, spelling))
    }
}

type SpellingRow = (i64, String, String, String, i64);

impl Database {
    /// `english` (the default) or `original`.
    pub async fn artist_name_pref(&self, user_id: i64) -> String {
        let prefs = self.get_preferences(user_id).await.unwrap_or_default();
        match prefs.get(ARTIST_NAMES_PREF).and_then(|v| v.as_str()) {
            Some("original") => "original".into(),
            _ => "english".into(),
        }
    }

    /// Artist MBIDs whose names are worth a lookup: credited under more than
    /// one spelling, or named outside the Latin script. Most credited first.
    /// The rest get a placeholder row (`asked = 0`), so the next pass skips
    /// them until a second spelling turns up.
    pub async fn artists_needing_names(&self, limit: usize) -> Result<Vec<String>, sqlx::Error> {
        let rows: Vec<(String, String, i64, i64)> = sqlx::query_as(&crate::sql!(
            "SELECT sa.mbid, MAX(sa.name), COUNT(DISTINCT sa.artist_key), COUNT(*)
               FROM scrobble_artists sa LEFT JOIN artist_names n ON n.mbid = sa.mbid
              WHERE sa.mbid IS NOT NULL AND sa.mbid != '' AND (n.mbid IS NULL OR n.asked = 0)
              GROUP BY sa.mbid
             HAVING MAX(n.mbid) IS NULL OR COUNT(DISTINCT sa.artist_key) > 1"
        ))
        .fetch_all(&self.pool)
        .await?;
        let (mut wanted, rest): (Vec<_>, Vec<_>) =
            rows.into_iter().partition(|(_, name, keys, _)| *keys > 1 || non_latin(name));
        if !rest.is_empty() {
            let mut tx = super::begin_write(&self.pool).await?;
            for (mbid, name, _, _) in &rest {
                sqlx::query(&crate::sql!(
                    "INSERT INTO artist_names (mbid, name, sort_name, english, spellings, asked, updated_at)
                     VALUES (?, ?, '', NULL, '[]', 0, ?) ON CONFLICT (mbid) DO NOTHING"
                ))
                .bind(mbid)
                .bind(name)
                .bind(Self::now_secs())
                .execute(&mut *tx)
                .await?;
            }
            tx.commit().await?;
        }
        wanted.sort_by(|a, b| b.3.cmp(&a.3).then(a.0.cmp(&b.0)));
        Ok(wanted.into_iter().take(limit).map(|(m, ..)| m).collect())
    }

    pub async fn store_artist_names(&self, mbid: &str, n: &ArtistNames) -> Result<(), sqlx::Error> {
        sqlx::query(&crate::sql!(
            "INSERT INTO artist_names (mbid, name, sort_name, english, spellings, asked, updated_at)
             VALUES (?, ?, ?, ?, ?, 1, ?)
             ON CONFLICT (mbid) DO UPDATE SET
                name = excluded.name, sort_name = excluded.sort_name, english = excluded.english,
                spellings = excluded.spellings, asked = 1, updated_at = excluded.updated_at"
        ))
        .bind(mbid)
        .bind(&n.name)
        .bind(&n.sort_name)
        .bind(n.english())
        .bind(serde_json::to_string(&n.spellings()).unwrap_or_else(|_| "[]".into()))
        .bind(Self::now_secs())
        .execute(&self.pool)
        .await
        .map(|_| ())
    }

    async fn known_names(&self) -> Result<HashMap<String, Known>, sqlx::Error> {
        let rows: Vec<(String, String, Option<String>, String)> = sqlx::query_as(&crate::sql!(
            "SELECT mbid, name, english, spellings FROM artist_names WHERE asked = 1"
        ))
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(mbid, name, english, sp)| {
                let spellings = serde_json::from_str(&sp).unwrap_or_default();
                (mbid, Known { name, english, spellings })
            })
            .collect())
    }

    /// The automatic pass: fold the spellings MusicBrainz says are one artist,
    /// under the name each person's preference picks. Writes alias rows only;
    /// [`Self::apply_artist_aliases`] moves the credits. `None` = everyone.
    pub async fn group_artist_names(&self, user: Option<i64>) -> Result<u64, sqlx::Error> {
        let names = self.known_names().await?;
        if names.is_empty() {
            return Ok(0);
        }
        let uid = user.unwrap_or(0);
        let spellings: Vec<SpellingRow> = sqlx::query_as(&crate::sql!(
            "SELECT s.user_id, sa.mbid, sa.artist_key, MAX(sa.name), COUNT(*)
               FROM scrobble_artists sa JOIN scrobbles s ON s.id = sa.scrobble_id
              WHERE s.skipped = FALSE AND sa.mbid IS NOT NULL AND sa.mbid != ''
                AND (? = 0 OR s.user_id = ?)
              GROUP BY s.user_id, sa.mbid, sa.artist_key"
        ))
        .bind(uid)
        .bind(uid)
        .fetch_all(&self.pool)
        .await?;
        // (user, alias_key, alias_name, canonical_key, canonical_name, source, status, mbid)
        type AliasRow = (i64, String, String, String, String, String, String, Option<String>);
        let existing: Vec<AliasRow> = sqlx::query_as(&crate::sql!(
            "SELECT user_id, alias_key, alias_name, canonical_key, canonical_name, source, status, mbid
               FROM artist_aliases WHERE (? = 0 OR user_id = ?)"
        ))
        .bind(uid)
        .bind(uid)
        .fetch_all(&self.pool)
        .await?;

        let pair = |a: &str, b: &str| {
            if a < b {
                (a.to_string(), b.to_string())
            } else {
                (b.to_string(), a.to_string())
            }
        };
        let mut rejected: HashSet<(i64, (String, String))> = HashSet::new();
        // (user, alias_key) → where the person said it belongs.
        let mut by_hand: HashMap<(i64, String), (String, String)> = HashMap::new();
        let mut targets: HashSet<(i64, String)> = HashSet::new();
        // (user, mbid) → spellings: key → (name, listens)
        let mut groups: HashMap<(i64, String), HashMap<String, (String, i64)>> = HashMap::new();
        let mut mb_rows: HashMap<(i64, String), Vec<(String, String)>> = HashMap::new();
        for (u, alias_key, alias_name, canonical, canonical_name, source, status, mbid) in &existing
        {
            if status == "rejected" {
                rejected.insert((*u, pair(alias_key, canonical)));
                continue;
            }
            targets.insert((*u, canonical.clone()));
            if source == "user" {
                by_hand
                    .insert((*u, alias_key.clone()), (canonical.clone(), canonical_name.clone()));
            } else if let Some(m) = mbid {
                // A spelling already folded away has no credits of its own
                // left; it stays in its group so it stays folded.
                groups
                    .entry((*u, m.clone()))
                    .or_default()
                    .entry(alias_key.clone())
                    .or_insert((alias_name.clone(), 0));
                mb_rows
                    .entry((*u, m.clone()))
                    .or_default()
                    .push((alias_key.clone(), canonical.clone()));
            }
        }
        for (u, mbid, key, name, n) in spellings {
            let e = groups.entry((u, mbid)).or_default().entry(key).or_insert((name.clone(), 0));
            e.0 = name;
            e.1 += n;
        }

        let mut prefs: HashMap<i64, String> = HashMap::new();
        let mut changed = 0u64;
        for ((u, mbid), spellings) in groups {
            let Some(known) = names.get(&mbid) else { continue };
            let valid: Vec<(&String, &(String, i64))> =
                spellings.iter().filter(|(_, (name, _))| known.knows(name)).collect();
            if valid.is_empty() {
                continue;
            }
            let pref = match prefs.get(&u) {
                Some(p) => p.clone(),
                None => {
                    let p = self.artist_name_pref(u).await;
                    prefs.insert(u, p.clone());
                    p
                }
            };
            let most_played = valid
                .iter()
                .max_by(|a, b| a.1 .1.cmp(&b.1 .1).then(b.0.cmp(a.0)))
                .map(|(_, (name, _))| name.clone())
                .unwrap_or_default();
            let preferred = match pref.as_str() {
                "original" => Some(known.name.clone()).filter(|n| !n.trim().is_empty()),
                _ => known.english.clone(),
            };
            let mut display = preferred.unwrap_or_else(|| most_played.clone());
            let mut canonical = Database::artist_key(&display);
            // A name none of these listens uses must not land on somebody
            // else's credits: a first rename onto a key other people's
            // listens already use falls back to the spelling played most.
            let fresh = !valid.iter().any(|(k, _)| **k == canonical)
                && !targets.contains(&(u, canonical.clone()));
            if fresh && self.key_has_other_artist(u, &canonical, &mbid).await? {
                display = most_played;
                canonical = Database::artist_key(&display);
            }
            // The person's word wins: a name they folded onto another is
            // never made the canonical one again by this pass.
            if let Some((k, n)) = by_hand.get(&(u, canonical.clone())) {
                canonical = k.clone();
                display = n.clone();
            }

            let mut want: Vec<(String, String)> = Vec::new();
            for (key, (name, _)) in &valid {
                if **key == canonical
                    || by_hand.contains_key(&(u, (*key).clone()))
                    || rejected.contains(&(u, pair(key, &canonical)))
                {
                    continue;
                }
                want.push(((*key).clone(), name.clone()));
            }
            let had = mb_rows.remove(&(u, mbid.clone())).unwrap_or_default();
            let mut tx = super::begin_write(&self.pool).await?;
            // A spelling that is now the canonical one stops being an alias.
            for (key, _) in had.iter().filter(|(k, _)| !want.iter().any(|(w, _)| w == k)) {
                changed += sqlx::query(&crate::sql!(
                    "DELETE FROM artist_aliases
                      WHERE user_id = ? AND alias_key = ? AND source = 'musicbrainz' AND status = 'active'"
                ))
                .bind(u)
                .bind(key)
                .execute(&mut *tx)
                .await?
                .rows_affected();
            }
            for (key, name) in &want {
                let same = had.iter().any(|(k, c)| k == key && *c == canonical);
                if same {
                    continue;
                }
                changed += sqlx::query(&crate::sql!(
                    "INSERT INTO artist_aliases
                        (user_id, alias_key, alias_name, canonical_key, canonical_name, source, mbid, status, created_at)
                     VALUES (?, ?, ?, ?, ?, 'musicbrainz', ?, 'active', ?)
                     ON CONFLICT (user_id, alias_key) DO UPDATE SET
                        canonical_key = excluded.canonical_key, canonical_name = excluded.canonical_name,
                        mbid = excluded.mbid
                      WHERE artist_aliases.source = 'musicbrainz' AND artist_aliases.status = 'active'"
                ))
                .bind(u)
                .bind(key)
                .bind(name)
                .bind(&canonical)
                .bind(&display)
                .bind(&mbid)
                .bind(Self::now_secs())
                .execute(&mut *tx)
                .await?
                .rows_affected();
            }
            // The name shown follows the preference even where nothing new
            // folds: the canonical name on every alias into this key.
            sqlx::query(&crate::sql!(
                "UPDATE artist_aliases SET canonical_name = ?
                  WHERE user_id = ? AND canonical_key = ? AND status = 'active' AND canonical_name != ?"
            ))
            .bind(&display)
            .bind(u)
            .bind(&canonical)
            .bind(&display)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
        }
        self.flatten_artist_aliases(user).await?;
        Ok(changed)
    }

    /// Does `key` carry this person's credits of some other artist — an
    /// MBID other than `mbid`? Credits with no MBID don't count: the key is
    /// the English name MusicBrainz gives this artist, so a listen sent under
    /// it with no ID is that name, and already grouped with it by name.
    async fn key_has_other_artist(
        &self,
        user_id: i64,
        key: &str,
        mbid: &str,
    ) -> Result<bool, sqlx::Error> {
        let hit: Option<(i32,)> = sqlx::query_as(&crate::sql!(
            "SELECT 1 FROM scrobble_artists sa JOIN scrobbles s ON s.id = sa.scrobble_id
              WHERE s.user_id = ? AND s.skipped = FALSE AND sa.artist_key = ?
                AND sa.mbid IS NOT NULL AND sa.mbid != '' AND sa.mbid != ? LIMIT 1"
        ))
        .bind(user_id)
        .bind(key)
        .bind(mbid)
        .fetch_optional(&self.pool)
        .await?;
        Ok(hit.is_some())
    }

    /// An alias pointing at a key that is itself an alias points past it.
    async fn flatten_artist_aliases(&self, user: Option<i64>) -> Result<(), sqlx::Error> {
        let uid = user.unwrap_or(0);
        let rows: Vec<(i64, String, String, String)> = sqlx::query_as(&crate::sql!(
            "SELECT user_id, alias_key, canonical_key, canonical_name FROM artist_aliases
              WHERE status = 'active' AND (? = 0 OR user_id = ?)"
        ))
        .bind(uid)
        .bind(uid)
        .fetch_all(&self.pool)
        .await?;
        let map: HashMap<(i64, String), (String, String)> =
            rows.iter().map(|(u, a, c, n)| ((*u, a.clone()), (c.clone(), n.clone()))).collect();
        for (u, alias, canonical, _) in &rows {
            let mut end = (canonical.clone(), String::new());
            let mut hops = 0;
            while let Some(next) = map.get(&(*u, end.0.clone())) {
                hops += 1;
                if hops > 8 || next.0 == *alias {
                    break;
                }
                end = next.clone();
            }
            if hops == 0 || end.0 == *alias {
                continue;
            }
            sqlx::query(&crate::sql!(
                "UPDATE artist_aliases SET canonical_key = ?, canonical_name = ? WHERE user_id = ? AND alias_key = ?"
            ))
            .bind(&end.0)
            .bind(&end.1)
            .bind(u)
            .bind(alias)
            .execute(&self.pool)
            .await?;
        }
        Ok(())
    }

    /// Move credits onto their canonical key and name. Cheap when there is
    /// nothing to move: each statement is a point lookup on `artist_key`.
    /// Catches up whatever wrote a credit under an alias since — a re-credit,
    /// an import, the sanitiser; live listens land on the canonical key.
    pub async fn apply_artist_aliases(&self, user: Option<i64>) -> Result<u64, sqlx::Error> {
        let uid = user.unwrap_or(0);
        let rows: Vec<(i64, String, String, String)> = sqlx::query_as(&crate::sql!(
            "SELECT user_id, alias_key, canonical_key, canonical_name FROM artist_aliases
              WHERE status = 'active' AND (? = 0 OR user_id = ?)"
        ))
        .bind(uid)
        .bind(uid)
        .fetch_all(&self.pool)
        .await?;
        let mut moved = 0u64;
        let mut named: HashSet<(i64, String)> = HashSet::new();
        for (u, alias, canonical, name) in rows {
            let mut tx = super::begin_write(&self.pool).await?;
            // A listen crediting both spellings keeps one row, not two.
            sqlx::query(&crate::sql!(
                "DELETE FROM scrobble_artists
                  WHERE artist_key = ?
                    AND EXISTS (SELECT 1 FROM scrobbles s WHERE s.id = scrobble_artists.scrobble_id AND s.user_id = ?)
                    AND EXISTS (SELECT 1 FROM scrobble_artists o
                                 WHERE o.scrobble_id = scrobble_artists.scrobble_id AND o.artist_key = ?)"
            ))
            .bind(&alias)
            .bind(u)
            .bind(&canonical)
            .execute(&mut *tx)
            .await?;
            moved += sqlx::query(&crate::sql!(
                "UPDATE scrobble_artists SET artist_key = ?, name = ?
                  WHERE artist_key = ?
                    AND EXISTS (SELECT 1 FROM scrobbles s WHERE s.id = scrobble_artists.scrobble_id AND s.user_id = ?)"
            ))
            .bind(&canonical)
            .bind(&name)
            .bind(&alias)
            .bind(u)
            .execute(&mut *tx)
            .await?
            .rows_affected();
            if named.insert((u, canonical.clone())) {
                sqlx::query(&crate::sql!(
                    "UPDATE scrobble_artists SET name = ?
                      WHERE artist_key = ? AND name != ?
                        AND EXISTS (SELECT 1 FROM scrobbles s WHERE s.id = scrobble_artists.scrobble_id AND s.user_id = ?)"
                ))
                .bind(&name)
                .bind(&canonical)
                .bind(&name)
                .bind(u)
                .execute(&mut *tx)
                .await?;
            }
            tx.commit().await?;
        }
        Ok(moved)
    }

    /// The key and name a credit of `key` lands under for this person.
    pub(crate) async fn canonical_artist(
        &self,
        user_id: i64,
        key: &str,
    ) -> Result<Option<(String, String)>, sqlx::Error> {
        sqlx::query_as(&crate::sql!(
            "SELECT canonical_key, canonical_name FROM artist_aliases
              WHERE user_id = ? AND alias_key = ? AND status = 'active'"
        ))
        .bind(user_id)
        .bind(key)
        .fetch_optional(&self.pool)
        .await
    }

    /// The key an artist's listens are counted under: its own, or the
    /// artist it is an alias of.
    pub async fn counted_artist_key(
        &self,
        user_id: i64,
        name: &str,
    ) -> Result<String, sqlx::Error> {
        let key = Database::artist_key(name);
        Ok(self.canonical_artist(user_id, &key).await?.map(|(k, _)| k).unwrap_or(key))
    }

    /// The names counted under one artist (#172, the artist page), whichever
    /// of its names the page was opened by.
    pub async fn aliases_of(
        &self,
        user_id: i64,
        artist: &str,
    ) -> Result<Vec<ArtistAliasRow>, sqlx::Error> {
        let key = self.counted_artist_key(user_id, artist).await?;
        sqlx::query_as(&crate::sql!(
            "SELECT alias_name AS alias, canonical_name AS canonical, source, mbid, created_at
               FROM artist_aliases
              WHERE user_id = ? AND canonical_key = ? AND status = 'active'
              ORDER BY LOWER(alias_name)"
        ))
        .bind(user_id)
        .bind(&key)
        .fetch_all(&self.pool)
        .await
    }

    pub async fn artist_aliases(&self, user_id: i64) -> Result<Vec<ArtistAliasRow>, sqlx::Error> {
        sqlx::query_as(&crate::sql!(
            "SELECT alias_name AS alias, canonical_name AS canonical, source, mbid, created_at
               FROM artist_aliases WHERE user_id = ? AND status = 'active'
              ORDER BY LOWER(canonical_name), LOWER(alias_name)"
        ))
        .bind(user_id)
        .fetch_all(&self.pool)
        .await
    }

    /// Spellings with no MBID that MusicBrainz lists as a name of an artist
    /// this person has under another spelling. Never ones already folded or
    /// already answered "not the same".
    pub async fn artist_alias_suggestions(
        &self,
        user_id: i64,
    ) -> Result<Vec<AliasSuggestion>, sqlx::Error> {
        let names = self.known_names().await?;
        if names.is_empty() {
            return Ok(Vec::new());
        }
        let keys: Vec<(String, String, i64, Option<String>)> = sqlx::query_as(&crate::sql!(
            "SELECT sa.artist_key, MAX(sa.name), COUNT(*),
                    MAX(CASE WHEN sa.mbid IS NOT NULL AND sa.mbid != '' THEN sa.mbid END)
               FROM scrobble_artists sa JOIN scrobbles s ON s.id = sa.scrobble_id
              WHERE s.user_id = ? AND s.skipped = FALSE
              GROUP BY sa.artist_key"
        ))
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;
        let answered: Vec<(String, String, String)> = sqlx::query_as(&crate::sql!(
            "SELECT alias_key, canonical_key, status FROM artist_aliases WHERE user_id = ?"
        ))
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;
        let folded: HashSet<&str> =
            answered.iter().filter(|(_, _, s)| s == "active").map(|(a, _, _)| a.as_str()).collect();
        let no: HashSet<(&str, &str)> = answered
            .iter()
            .filter(|(_, _, s)| s == "rejected")
            .flat_map(|(a, c, _)| [(a.as_str(), c.as_str()), (c.as_str(), a.as_str())])
            .collect();

        // Each MBID's busiest key is where its listens are counted.
        let mut home: HashMap<&str, (&str, &str, i64)> = HashMap::new();
        // Only under a name MusicBrainz lists for it: a listen tagged with the
        // wrong artist's MBID must not make "Sam C.S." the home of Ilaiyaraaja
        // (#198).
        for (key, name, n, mbid) in &keys {
            if let Some(m) = mbid {
                let spelled = normalise_artist(name);
                let its_own = names
                    .get(m.as_str())
                    .is_some_and(|k| k.all_names().any(|s| normalise_artist(s) == spelled));
                if !its_own {
                    continue;
                }
                let e = home.entry(m.as_str()).or_insert((key, name, *n));
                if *n > e.2 {
                    *e = (key, name, *n);
                }
            }
        }
        // Normalised spelling → the MBIDs it names, over the artists here.
        let mut by_spelling: HashMap<String, Vec<&str>> = HashMap::new();
        for m in home.keys() {
            if let Some(k) = names.get(*m) {
                for s in &k.spellings {
                    let n = normalise_artist(s);
                    if !n.is_empty() {
                        by_spelling.entry(n).or_default().push(m);
                    }
                }
            }
        }
        let mut out = Vec::new();
        for (key, name, n, mbid) in &keys {
            if mbid.is_some() || folded.contains(key.as_str()) {
                continue;
            }
            let Some(ms) = by_spelling.get(&normalise_artist(name)) else { continue };
            // Two artists who share the spelling: not a suggestion anyone can
            // answer from here.
            if ms.len() != 1 {
                continue;
            }
            let m = ms[0];
            let (home_key, home_name, home_n) = home[m];
            if home_key == key || no.contains(&(key.as_str(), home_key)) {
                continue;
            }
            out.push(AliasSuggestion {
                alias: name.clone(),
                alias_listens: *n,
                canonical: home_name.to_string(),
                canonical_listens: home_n,
                mbid: m.to_string(),
                because: format!("MusicBrainz lists “{name}” as a name of {}", names[m].name),
            });
        }
        out.sort_by(|a, b| b.alias_listens.cmp(&a.alias_listens).then(a.alias.cmp(&b.alias)));
        Ok(out)
    }

    /// The listens and current name under `key`, for this person.
    async fn key_listens(
        &self,
        user_id: i64,
        key: &str,
    ) -> Result<(i64, Option<String>), sqlx::Error> {
        sqlx::query_as(&crate::sql!(
            "SELECT COUNT(*), MAX(sa.name) FROM scrobble_artists sa JOIN scrobbles s ON s.id = sa.scrobble_id
              WHERE s.user_id = ? AND s.skipped = FALSE AND sa.artist_key = ?"
        ))
        .bind(user_id)
        .bind(key)
        .fetch_one(&self.pool)
        .await
    }

    /// "These are one artist": count `alias`'s listens under `canonical`.
    /// Both must be artists this person has. Returns the credits moved.
    pub async fn confirm_artist_alias(
        &self,
        user_id: i64,
        alias: &str,
        canonical: &str,
    ) -> Result<Result<u64, AliasRefusal>, sqlx::Error> {
        let alias_key = Database::artist_key(alias);
        let mut canonical_key = Database::artist_key(canonical);
        if let Some((k, _)) = self.canonical_artist(user_id, &canonical_key).await? {
            canonical_key = k;
        }
        if alias_key.is_empty() || alias_key == canonical_key {
            return Ok(Err(AliasRefusal::Same));
        }
        let (alias_n, alias_name) = self.key_listens(user_id, &alias_key).await?;
        if alias_n == 0 {
            return Ok(Err(AliasRefusal::NoListens("alias")));
        }
        let (canon_n, canon_name) = self.key_listens(user_id, &canonical_key).await?;
        let Some(canon_name) = canon_name.filter(|_| canon_n > 0) else {
            return Ok(Err(AliasRefusal::NoListens("canonical")));
        };
        let mut tx = super::begin_write(&self.pool).await?;
        sqlx::query(&crate::sql!(
            "INSERT INTO artist_aliases
                (user_id, alias_key, alias_name, canonical_key, canonical_name, source, mbid, status, created_at)
             VALUES (?, ?, ?, ?, ?, 'user', NULL, 'active', ?)
             ON CONFLICT (user_id, alias_key) DO UPDATE SET
                alias_name = excluded.alias_name, canonical_key = excluded.canonical_key,
                canonical_name = excluded.canonical_name, source = 'user', mbid = NULL,
                status = 'active', created_at = excluded.created_at"
        ))
        .bind(user_id)
        .bind(&alias_key)
        .bind(alias_name.as_deref().unwrap_or(alias.trim()))
        .bind(&canonical_key)
        .bind(&canon_name)
        .bind(Self::now_secs())
        .execute(&mut *tx)
        .await?;
        // Whatever was folded onto the alias follows it.
        sqlx::query(&crate::sql!(
            "UPDATE artist_aliases SET canonical_key = ?, canonical_name = ?
              WHERE user_id = ? AND canonical_key = ? AND status = 'active'"
        ))
        .bind(&canonical_key)
        .bind(&canon_name)
        .bind(user_id)
        .bind(&alias_key)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(Ok(self.apply_artist_aliases(Some(user_id)).await?))
    }

    /// "Not the same artist": the suggestion goes, and neither the
    /// Sanitiser nor the automatic pass offers the pair again.
    pub async fn reject_artist_alias(
        &self,
        user_id: i64,
        alias: &str,
        canonical: &str,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(&crate::sql!(
            "INSERT INTO artist_aliases
                (user_id, alias_key, alias_name, canonical_key, canonical_name, source, mbid, status, created_at)
             VALUES (?, ?, ?, ?, ?, 'user', NULL, 'rejected', ?)
             ON CONFLICT (user_id, alias_key) DO UPDATE SET
                canonical_key = excluded.canonical_key, canonical_name = excluded.canonical_name,
                created_at = excluded.created_at
              WHERE artist_aliases.status = 'rejected'"
        ))
        .bind(user_id)
        .bind(Database::artist_key(alias))
        .bind(alias.trim())
        .bind(Database::artist_key(canonical))
        .bind(canonical.trim())
        .bind(Self::now_secs())
        .execute(&self.pool)
        .await
        .map(|_| ())
    }

    /// Undo an alias: the pair is recorded as "not the same", and every
    /// listen whose source sent the alias's spelling is credited under it
    /// again. Read from what the source sent (`artist`, `artist_credit`,
    /// `artist_display`), which the fold never touched. None if there was no
    /// such alias.
    pub async fn remove_artist_alias(
        &self,
        user_id: i64,
        alias: &str,
    ) -> Result<Option<u64>, sqlx::Error> {
        let alias_key = Database::artist_key(alias);
        let row: Option<(String, String)> = sqlx::query_as(&crate::sql!(
            "SELECT alias_name, canonical_key FROM artist_aliases
              WHERE user_id = ? AND alias_key = ? AND status = 'active'"
        ))
        .bind(user_id)
        .bind(&alias_key)
        .fetch_optional(&self.pool)
        .await?;
        let Some((alias_name, canonical_key)) = row else { return Ok(None) };
        let listens: Vec<(i64, String, Option<String>, Option<String>)> =
            sqlx::query_as(&crate::sql!(
                "SELECT sa.scrobble_id, s.artist, s.artist_credit, s.artist_display
               FROM scrobble_artists sa JOIN scrobbles s ON s.id = sa.scrobble_id
              WHERE s.user_id = ? AND sa.artist_key = ?"
            ))
            .bind(user_id)
            .bind(&canonical_key)
            .fetch_all(&self.pool)
            .await?;
        let sent =
            |artist: &str, credit: &Option<String>, display: &Option<String>| -> Vec<String> {
                let mut names = vec![artist.to_string()];
                for s in [credit, display].into_iter().flatten() {
                    names.push(s.clone());
                    names.extend(s.split("; ").map(str::to_string));
                }
                names
            };
        let mut tx = super::begin_write(&self.pool).await?;
        sqlx::query(&crate::sql!(
            "UPDATE artist_aliases SET status = 'rejected' WHERE user_id = ? AND alias_key = ?"
        ))
        .bind(user_id)
        .bind(&alias_key)
        .execute(&mut *tx)
        .await?;
        let mut restored = 0u64;
        for (id, artist, credit, display) in listens {
            let names = sent(&artist, &credit, &display);
            let keys: HashSet<String> = names.iter().map(|n| Database::artist_key(n)).collect();
            // Sent the alias and not the canonical name: the alias's listen.
            if keys.contains(&alias_key) && !keys.contains(&canonical_key) {
                restored += sqlx::query(&crate::sql!(
                    "UPDATE scrobble_artists SET artist_key = ?, name = ? WHERE scrobble_id = ? AND artist_key = ?"
                ))
                .bind(&alias_key)
                .bind(&alias_name)
                .bind(id)
                .bind(&canonical_key)
                .execute(&mut *tx)
                .await?
                .rows_affected();
            }
        }
        tx.commit().await?;
        Ok(Some(restored))
    }
}
