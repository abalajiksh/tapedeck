//! Same tracks, two chains (#166): the listens of the tracks played through
//! both sides of an A/B, laid out side by side.
//!
//! A side is a chain, or a piece of gear. Gear is read per listen with the
//! same rules `equipment_seconds` uses for hours: the chain's steps, replaced
//! at a position by the listen's own variant (a slot swap, a cartridge
//! change), and a step dated `since` only from that date. So two headphones
//! swapped at one step of one chain compare as two sides, which is the A/B a
//! reviewer runs most.
//!
//! Sittings play no part: the comparison is over listens in a span, so a test
//! that hops between sources (and is cut into many sittings by the device
//! change) reads the same as one that does not. Nothing here judges which
//! side is better.

use super::*;
use std::collections::{BTreeMap, HashSet};

/// The most tracks one comparison lists. A long history on two chains can
/// share thousands; the view is for a test, and the newest come first.
pub const AB_TRACK_CAP: usize = 500;

/// One side of the comparison, as asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AbSide {
    Chain(i64),
    Gear(i64),
}

/// One listen of a compared track.
#[derive(Debug, Clone, serde::Serialize, utoipa::ToSchema, sqlx::FromRow)]
pub struct AbListen {
    pub id: i64,
    pub timestamp: i64,
    /// The track's length, seconds.
    pub duration: Option<i64>,
    /// How far it got, milliseconds, when the source said.
    pub listened_ms: Option<i64>,
    /// Shown, never counted: a skip is a fact about the listen, not a play.
    pub skipped: bool,
    pub format_type: Option<String>,
    pub codec: Option<String>,
    pub sample_rate: Option<i64>,
    pub bit_depth: Option<i64>,
    pub dsd_rate: Option<i64>,
    pub is_lossless: Option<bool>,
    /// The liner note on this listen, rendered, when there is one. Filled by
    /// the handler.
    #[sqlx(skip)]
    pub note_html: Option<String>,
    #[sqlx(skip)]
    #[serde(skip)]
    #[schema(ignore)]
    pub note_md: Option<String>,
    #[serde(skip)]
    #[schema(ignore)]
    pub title: String,
    #[serde(skip)]
    #[schema(ignore)]
    pub artist: String,
    #[serde(skip)]
    #[schema(ignore)]
    pub artist_credit: Option<String>,
    #[serde(skip)]
    #[schema(ignore)]
    pub album: Option<String>,
    #[serde(skip)]
    #[schema(ignore)]
    pub album_artist: String,
    #[serde(skip)]
    #[schema(ignore)]
    pub chain_id: i64,
    #[serde(skip)]
    #[schema(ignore)]
    pub chain_variant_id: Option<i64>,
}

/// A track played (not only skipped) through both sides.
#[derive(Debug, Clone, serde::Serialize, utoipa::ToSchema)]
pub struct AbTrack {
    pub title: String,
    pub artist: String,
    pub artist_credit: Option<String>,
    pub album: Option<String>,
    pub album_artist: String,
    /// Oldest first, skips included and marked.
    pub a: Vec<AbListen>,
    pub b: Vec<AbListen>,
}

/// What one side received, over every listen of it in the span.
#[derive(Debug, Clone, Default, serde::Serialize, utoipa::ToSchema)]
pub struct AbSummary {
    /// Played listens (skips are not among them).
    pub listens: i64,
    /// Played listens of the tracks in common.
    pub listens_in_common: i64,
    pub skips: i64,
    /// Listens whose format is known, the population of `lossless`.
    pub known: i64,
    /// Lossless or DSD, of `known`.
    pub lossless: i64,
    /// What arrived, most listens first: "FLAC 24/96", "DSD128", "AAC".
    pub formats: Vec<AbFormat>,
}

#[derive(Debug, Clone, serde::Serialize, utoipa::ToSchema)]
pub struct AbFormat {
    pub label: String,
    pub listens: i64,
}

/// A liner note written on one side's listen.
#[derive(Debug, Clone, serde::Serialize, utoipa::ToSchema)]
pub struct AbNote {
    pub scrobble_id: i64,
    pub title: String,
    pub artist: String,
    pub timestamp: i64,
    pub body_html: String,
    #[serde(skip)]
    #[schema(ignore)]
    pub body_md: String,
}

/// The comparison, before notes are rendered.
#[derive(Debug, Clone, Default)]
pub struct AbResult {
    pub tracks: Vec<AbTrack>,
    /// More tracks were in common than `AB_TRACK_CAP`.
    pub truncated: bool,
    pub a: AbSummary,
    pub b: AbSummary,
    pub a_notes: Vec<AbNote>,
    pub b_notes: Vec<AbNote>,
}

/// The gear a listen went through: the chain's steps with the listen's
/// variant applied, each step only from its `since`. The rules of
/// `equipment_seconds`, for one listen.
pub fn gear_of_listen(
    components: &[ChainComponent],
    applied: &[VariantOverride],
    timestamp: i64,
) -> HashSet<i64> {
    let mut out = HashSet::new();
    for (i, c) in components.iter().enumerate() {
        match applied.iter().find(|o| o.position == i as i64) {
            // Replaced (or removed) for this variant: the box that was there
            // was not in the path.
            Some(o) => out.extend(o.equipment_id),
            None => {
                if let Some(id) = c.equipment_id {
                    if c.since.is_none_or(|s| timestamp >= s) {
                        out.insert(id);
                    }
                }
            }
        }
    }
    // An override past the end adds a step the chain does not have.
    for o in applied.iter().filter(|o| o.position as usize >= components.len()) {
        out.extend(o.equipment_id);
    }
    out
}

/// "FLAC 24/96", "DSD128", "MP3", or None when nothing was said.
pub fn format_label(l: &AbListen) -> Option<String> {
    if l.format_type.as_deref() == Some("dsd") || l.dsd_rate.is_some() {
        return Some(match l.dsd_rate {
            Some(r) if r > 0 => format!("DSD{}", r / 44_100),
            _ => "DSD".into(),
        });
    }
    let codec = l.codec.as_deref().map(str::trim).filter(|c| !c.is_empty())?.to_uppercase();
    Some(match (l.bit_depth, l.sample_rate) {
        (Some(b), Some(r)) if b > 0 && r > 0 => {
            let khz = r as f64 / 1000.0;
            let khz = if khz.fract() == 0.0 { format!("{khz:.0}") } else { format!("{khz:.1}") };
            format!("{codec} {b}/{khz}")
        }
        (_, Some(r)) if r > 0 => format!("{codec} {:.1} kHz", r as f64 / 1000.0),
        _ => codec,
    })
}

fn fold(s: &str) -> String {
    s.trim().to_lowercase()
}

/// Known and lossless, by the rule `FIDELITY_KNOWN` writes in SQL: DSD, a
/// stated lossless flag, or a codec.
fn fidelity(l: &AbListen) -> (bool, bool) {
    let dsd = l.format_type.as_deref() == Some("dsd");
    let known = dsd || l.is_lossless.is_some() || l.codec.as_deref().is_some_and(|c| !c.is_empty());
    (known, known && (dsd || l.is_lossless == Some(true)))
}

impl Database {
    /// The chains a side's listens can be on, and for gear, the test a
    /// listen on one of them must pass.
    async fn ab_scope(&self, user_id: i64, side: AbSide) -> Result<Option<AbScope>, sqlx::Error> {
        let chains: Vec<(i64, String)> = sqlx::query_as(&crate::sql!(
            "SELECT id, components FROM signal_chains WHERE user_id = ?"
        ))
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;
        match side {
            AbSide::Chain(id) => {
                Ok(chains.iter().any(|(c, _)| *c == id).then(|| AbScope::chain(id)))
            }
            AbSide::Gear(gear) => {
                if !self.owns_equipment(user_id, gear).await? {
                    return Ok(None);
                }
                let variants: Vec<(i64, i64, String)> = sqlx::query_as(&crate::sql!(
                    "SELECT id, chain_id, overrides FROM chain_variants WHERE user_id = ?"
                ))
                .bind(user_id)
                .fetch_all(&self.pool)
                .await?;
                let base: HashMap<i64, Vec<ChainComponent>> = chains
                    .into_iter()
                    .map(|(id, json)| (id, serde_json::from_str(&json).unwrap_or_default()))
                    .collect();
                let overrides: HashMap<i64, (i64, Vec<VariantOverride>)> = variants
                    .into_iter()
                    .map(|(id, chain, json)| {
                        (id, (chain, serde_json::from_str(&json).unwrap_or_default()))
                    })
                    .collect();
                // A chain is a candidate when the gear is a step of it or of
                // any of its variants; each listen is then tested on its own.
                let candidates: Vec<i64> = base
                    .iter()
                    .filter(|(id, comps)| {
                        comps.iter().any(|c| c.equipment_id == Some(gear))
                            || overrides.values().any(|(owner, o)| {
                                owner == *id && o.iter().any(|x| x.equipment_id == Some(gear))
                            })
                    })
                    .map(|(id, _)| *id)
                    .collect();
                Ok(Some(AbScope { chains: candidates, gear: Some((gear, base, overrides)) }))
            }
        }
    }

    /// Every listen of one side in the span, played and skipped.
    async fn ab_listens(
        &self,
        user_id: i64,
        scope: &AbScope,
        since: Option<i64>,
        until: Option<i64>,
    ) -> Result<Vec<AbListen>, sqlx::Error> {
        if scope.chains.is_empty() {
            return Ok(Vec::new());
        }
        let ph = vec!["?"; scope.chains.len()].join(", ");
        // Two reads rather than one, so each says which population it is:
        // the plays, and the skips the view shows beside them.
        let played = format!(
            "SELECT id, timestamp, duration, listened_ms, skipped, format_type, codec,
                    sample_rate, bit_depth, dsd_rate, is_lossless, title, artist,
                    artist_credit, album, COALESCE(album_filed_under, artist) AS album_artist,
                    chain_id, chain_variant_id
               FROM scrobbles
              WHERE user_id = ? AND skipped = FALSE AND chain_id IN ({ph})
                AND (? IS NULL OR timestamp >= ?) AND (? IS NULL OR timestamp < ?)"
        );
        let skips = format!(
            "SELECT id, timestamp, duration, listened_ms, skipped, format_type, codec,
                    sample_rate, bit_depth, dsd_rate, is_lossless, title, artist,
                    artist_credit, album, COALESCE(album_filed_under, artist) AS album_artist,
                    chain_id, chain_variant_id
               FROM scrobbles
              WHERE user_id = ? AND skipped = TRUE AND chain_id IN ({ph})
                AND (? IS NULL OR timestamp >= ?) AND (? IS NULL OR timestamp < ?)"
        );
        let mut out = Vec::new();
        for raw in [played, skips] {
            let stmt = crate::sql!(&raw);
            let mut q = sqlx::query_as::<_, AbListen>(&stmt).bind(user_id);
            for c in &scope.chains {
                q = q.bind(c);
            }
            out.extend(
                q.bind(since).bind(since).bind(until).bind(until).fetch_all(&self.pool).await?,
            );
        }
        if let Some((gear, base, overrides)) = &scope.gear {
            out.retain(|l| {
                let Some(components) = base.get(&l.chain_id) else { return false };
                let applied = l
                    .chain_variant_id
                    .and_then(|v| overrides.get(&v))
                    .filter(|(owner, _)| *owner == l.chain_id)
                    .map(|(_, o)| o.as_slice())
                    .unwrap_or(&[]);
                gear_of_listen(components, applied, l.timestamp).contains(gear)
            });
        }
        Ok(out)
    }

    /// Same tracks, two sides. `None` when either side is not the caller's.
    /// `playlist`, when given, keeps only that playlist's tracks.
    pub async fn ab_compare(
        &self,
        user_id: i64,
        a: AbSide,
        b: AbSide,
        since: Option<i64>,
        until: Option<i64>,
        playlist: Option<i64>,
    ) -> Result<Option<AbResult>, sqlx::Error> {
        let (Some(sa), Some(sb)) =
            (self.ab_scope(user_id, a).await?, self.ab_scope(user_id, b).await?)
        else {
            return Ok(None);
        };
        let mut la = self.ab_listens(user_id, &sa, since, until).await?;
        let mut lb = self.ab_listens(user_id, &sb, since, until).await?;
        if let Some(pid) = playlist {
            let keep: HashSet<(String, String)> = self
                .playlist_tracks(user_id, pid)
                .await?
                .into_iter()
                .map(|t| (fold(&t.title), fold(&t.artist)))
                .collect();
            la.retain(|l| keep.contains(&(fold(&l.title), fold(&l.artist))));
            lb.retain(|l| keep.contains(&(fold(&l.title), fold(&l.artist))));
        }
        // A listen both sides claim (a gear side inside a chain side) would
        // compare a play with itself: it stays on neither.
        let ids_a: HashSet<i64> = la.iter().map(|l| l.id).collect();
        let both: HashSet<i64> = lb.iter().map(|l| l.id).filter(|id| ids_a.contains(id)).collect();
        la.retain(|l| !both.contains(&l.id));
        lb.retain(|l| !both.contains(&l.id));

        let key = |l: &AbListen| (fold(&l.title), fold(&l.artist));
        let played = |ls: &[AbListen]| -> HashSet<(String, String)> {
            ls.iter().filter(|l| !l.skipped).map(key).collect()
        };
        let common: HashSet<(String, String)> =
            played(&la).intersection(&played(&lb)).cloned().collect();

        let summary = |ls: &[AbListen]| {
            let mut s = AbSummary::default();
            let mut formats: BTreeMap<String, i64> = BTreeMap::new();
            for l in ls {
                if l.skipped {
                    s.skips += 1;
                    continue;
                }
                s.listens += 1;
                if common.contains(&key(l)) {
                    s.listens_in_common += 1;
                }
                let (known, lossless) = fidelity(l);
                s.known += known as i64;
                s.lossless += lossless as i64;
                if let Some(f) = format_label(l) {
                    *formats.entry(f).or_insert(0) += 1;
                }
            }
            let mut f: Vec<AbFormat> =
                formats.into_iter().map(|(label, listens)| AbFormat { label, listens }).collect();
            f.sort_by(|x, y| y.listens.cmp(&x.listens).then_with(|| x.label.cmp(&y.label)));
            s.formats = f;
            s
        };
        let mut result = AbResult { a: summary(&la), b: summary(&lb), ..Default::default() };

        // Notes on any listen of a side, not only the common tracks: a note
        // on B's take of a track A never played is still about B.
        let ids: Vec<i64> = la.iter().chain(lb.iter()).map(|l| l.id).collect();
        let notes = self.notes_on_listens(user_id, &ids).await?;
        for l in la.iter_mut().chain(lb.iter_mut()) {
            l.note_md = notes.get(&l.id).cloned();
        }
        let gather = |ls: &[AbListen]| -> Vec<AbNote> {
            let mut n: Vec<AbNote> = ls
                .iter()
                .filter_map(|l| {
                    Some(AbNote {
                        scrobble_id: l.id,
                        title: l.title.clone(),
                        artist: l.artist.clone(),
                        timestamp: l.timestamp,
                        body_html: String::new(),
                        body_md: l.note_md.clone()?,
                    })
                })
                .collect();
            n.sort_by_key(|x| x.timestamp);
            n
        };
        result.a_notes = gather(&la);
        result.b_notes = gather(&lb);

        let mut by_track: HashMap<(String, String), AbTrack> = HashMap::new();
        for (side_b, ls) in [(false, la), (true, lb)] {
            for l in ls {
                let k = key(&l);
                if !common.contains(&k) {
                    continue;
                }
                let t = by_track.entry(k).or_insert_with(|| AbTrack {
                    title: l.title.clone(),
                    artist: l.artist.clone(),
                    artist_credit: l.artist_credit.clone(),
                    album: l.album.clone(),
                    album_artist: l.album_artist.clone(),
                    a: Vec::new(),
                    b: Vec::new(),
                });
                if side_b {
                    t.b.push(l)
                } else {
                    t.a.push(l)
                }
            }
        }
        let mut tracks: Vec<AbTrack> = by_track.into_values().collect();
        for t in &mut tracks {
            t.a.sort_by_key(|l| l.timestamp);
            t.b.sort_by_key(|l| l.timestamp);
        }
        // Most recently compared first, then by title for a stable order.
        let last =
            |t: &AbTrack| t.a.iter().chain(t.b.iter()).map(|l| l.timestamp).max().unwrap_or(0);
        tracks.sort_by(|x, y| last(y).cmp(&last(x)).then_with(|| x.title.cmp(&y.title)));
        result.truncated = tracks.len() > AB_TRACK_CAP;
        tracks.truncate(AB_TRACK_CAP);
        result.tracks = tracks;
        Ok(Some(result))
    }

    /// The note body on each of these listens, by listen id.
    async fn notes_on_listens(
        &self,
        user_id: i64,
        ids: &[i64],
    ) -> Result<HashMap<i64, String>, sqlx::Error> {
        let mut out = HashMap::new();
        // Chunked: a long comparison holds thousands of listens and SQLite
        // caps the number of placeholders.
        for chunk in ids.chunks(500) {
            let raw = format!(
                "SELECT scrobble_id, body_md FROM notes
                  WHERE user_id = ? AND scrobble_id IN ({})",
                vec!["?"; chunk.len()].join(", ")
            );
            let stmt = crate::sql!(&raw);
            let mut q = sqlx::query_as::<_, (i64, String)>(&stmt).bind(user_id);
            for id in chunk {
                q = q.bind(id);
            }
            out.extend(q.fetch_all(&self.pool).await?);
        }
        Ok(out)
    }
}

/// Which chains a side can be on, and for gear, what each listen is tested
/// against.
type GearTest = (i64, HashMap<i64, Vec<ChainComponent>>, HashMap<i64, (i64, Vec<VariantOverride>)>);

struct AbScope {
    chains: Vec<i64>,
    gear: Option<GearTest>,
}

impl AbScope {
    fn chain(id: i64) -> Self {
        AbScope { chains: vec![id], gear: None }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(id: Option<i64>, since: Option<i64>) -> ChainComponent {
        ChainComponent {
            component_type: crate::models::ComponentType::Transducer,
            name: "x".into(),
            detail: None,
            since,
            equipment_id: id,
            options: None,
            slot_name: None,
        }
    }
    fn swap(position: i64, id: Option<i64>) -> VariantOverride {
        serde_json::from_value(
            serde_json::json!({"position": position, "equipment_id": id, "name": "y"}),
        )
        .unwrap()
    }

    #[test]
    fn a_listens_gear_follows_its_variant_and_the_steps_dates() {
        let comps = [step(Some(1), None), step(Some(2), Some(100))];
        assert_eq!(gear_of_listen(&comps, &[], 50), HashSet::from([1]));
        assert_eq!(gear_of_listen(&comps, &[], 100), HashSet::from([1, 2]));
        // The swap at step 1 puts 3 in the path and takes 2 out.
        assert_eq!(gear_of_listen(&comps, &[swap(1, Some(3))], 200), HashSet::from([1, 3]));
        // Removed for this variant, and a step added past the end.
        assert_eq!(
            gear_of_listen(&comps, &[swap(0, None), swap(5, Some(9))], 200),
            HashSet::from([2, 9])
        );
    }

    #[test]
    fn formats_read_as_a_person_says_them() {
        let mut l = blank();
        assert_eq!(format_label(&l), None);
        l.codec = Some("flac".into());
        l.bit_depth = Some(24);
        l.sample_rate = Some(96_000);
        assert_eq!(format_label(&l).as_deref(), Some("FLAC 24/96"));
        l.sample_rate = Some(44_100);
        l.bit_depth = Some(16);
        assert_eq!(format_label(&l).as_deref(), Some("FLAC 16/44.1"));
        l.format_type = Some("dsd".into());
        l.dsd_rate = Some(5_644_800);
        assert_eq!(format_label(&l).as_deref(), Some("DSD128"));
    }

    fn blank() -> AbListen {
        AbListen {
            id: 0,
            timestamp: 0,
            duration: None,
            listened_ms: None,
            skipped: false,
            format_type: None,
            codec: None,
            sample_rate: None,
            bit_depth: None,
            dsd_rate: None,
            is_lossless: None,
            note_html: None,
            note_md: None,
            title: String::new(),
            artist: String::new(),
            artist_credit: None,
            album: None,
            album_artist: String::new(),
            chain_id: 0,
            chain_variant_id: None,
        }
    }
}
