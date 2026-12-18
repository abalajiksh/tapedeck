//! What a Mixdown template can bind to (#84): one report period's facts as a
//! flat list of named, typed values. Read-only; Tapedeck draws nothing from
//! it. Rendering a user's own template is Starling's job, and these names
//! are the contract between the two.
//!
//! The vocabulary (scene, beat, cue, layer, keyframe, easing, transition,
//! binding) is documented in td-docs, `reference/mixdown-vocabulary`. A
//! **binding** is a key a layer names to be filled in: `top_artist.name`,
//! `period.plays`. Every binding has a `kind` saying how to show it, and a
//! key once published keeps its meaning: a change is a new key, and
//! [`BINDINGS_VERSION`] moves when one is added.
//!
//! Absent facts are absent bindings, never zeros or empty strings, so a
//! template can say "if `crush.name` is bound" and mean it. Pure: the
//! handler loads the period and its pictures.

use serde::Serialize;
use serde_json::{json, Value};
use utoipa::ToSchema;

use super::Art;
use crate::report_image::{Card, Unit};

/// Moves when a binding is added. Never moves for a removal: there are none.
pub const BINDINGS_VERSION: u32 = 1;

/// How a binding's value is shown.
#[derive(Debug, Clone, Copy, Serialize, ToSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[schema(as = MixdownBindingKind)]
pub enum Kind {
    /// A string to set as text.
    Text,
    /// A whole number of something (plays, artists), thousands separated.
    Count,
    /// A number of hours, possibly fractional.
    Hours,
    /// Unix seconds.
    Time,
    /// `#rrggbb`.
    Colour,
    /// A picture's address: a web URL, or a path on this server to fetch
    /// with the same credentials. Draw a fallback under it.
    Image,
    /// Numbers in order, for a bar or line; `labels` names each.
    Series,
    /// A list of records, each an object whose fields are listed in `about`.
    List,
}

/// One value a template can use.
#[derive(Debug, Clone, Serialize, ToSchema, PartialEq)]
#[schema(as = MixdownBinding)]
pub struct Binding {
    #[schema(example = "top_artist.name")]
    pub key: String,
    pub kind: Kind,
    /// Text, a number, a time, a list or an object, as `kind` says.
    // Was declared `Object`, which refused every string (Schemathesis, v0.140.0).
    pub value: Value,
    /// For a `series`: what each number is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub labels: Option<Vec<String>>,
    /// True when the figure is a lower bound: hours while some listens had
    /// no known length. Say "at least".
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub floor: bool,
    /// What it is.
    pub about: String,
}

/// Every binding for one period, in a stable order.
pub fn bindings(card: &Card, unit: Unit, key: &str, art: &Art) -> Vec<Binding> {
    let mut out = Vec::new();
    let mut put = |k: &str, kind: Kind, value: Value, about: &str| {
        out.push(Binding {
            key: k.into(),
            kind,
            value,
            labels: None,
            floor: false,
            about: about.into(),
        });
    };
    put("period.unit", Kind::Text, json!(unit.as_str()), "week, month or year");
    put("period.key", Kind::Text, json!(key), "the period's key: 2026-W31, 2026-08, 2026");
    put("period.label", Kind::Text, json!(card.label), "the period as the report names it");
    if card.start > 0 {
        put("period.start", Kind::Time, json!(card.start), "the period's first listen");
        put("period.end", Kind::Time, json!(card.end), "the period's last listen");
    }
    if let Some(tz) = &card.timezone {
        put("period.timezone", Kind::Text, json!(tz), "the IANA zone dates are in");
    }
    put("period.plays", Kind::Count, json!(card.plays), "listens in the period, skips not counted");
    put("period.avg_daily", Kind::Count, json!(card.avg_daily), "listens a day, on average");
    put("period.artists", Kind::Count, json!(card.artists), "different artists played");
    put("period.albums", Kind::Count, json!(card.albums), "different records played");
    put("period.tracks", Kind::Count, json!(card.tracks), "different tracks played");
    if card.new_artists > 0 {
        put(
            "period.new_artists",
            Kind::Count,
            json!(card.new_artists),
            "artists heard for the first time",
        );
    }
    if card.sides > 0 {
        put("period.sides", Kind::Count, json!(card.sides), "sides played off the shelf");
    }
    if card.rank > 0 && card.rank_of > 0 {
        put(
            "period.rank",
            Kind::Count,
            json!(card.rank),
            "where it ranks by listens among its kind",
        );
        put(
            "period.rank_of",
            Kind::Count,
            json!(card.rank_of),
            "how many periods of its kind there are",
        );
    }
    let hex = |c: &&str| {
        c.len() == 7 && c.starts_with('#') && c[1..].chars().all(|x| x.is_ascii_hexdigit())
    };
    if let Some(c) = card.colour.as_deref().filter(hex) {
        put("period.colour", Kind::Colour, json!(c), "the period's blended colour from its genres");
    }

    if let Some(a) = &card.top_artist {
        put("top_artist.name", Kind::Text, json!(a.name), "the artist played most");
        put("top_artist.plays", Kind::Count, json!(a.plays), "their listens in the period");
        if card.top_artist_hours > 0.0 {
            put(
                "top_artist.hours",
                Kind::Hours,
                json!(card.top_artist_hours),
                "their hours in the period",
            );
        }
    }
    if let Some(u) = &art.artist {
        put("top_artist.image", Kind::Image, json!(u), "their portrait");
    }
    if let Some(a) = &card.top_album {
        put("top_album.title", Kind::Text, json!(a.title), "the record played most");
        put("top_album.artist", Kind::Text, json!(a.artist), "who it is filed under");
        put("top_album.plays", Kind::Count, json!(a.plays), "its listens in the period");
    }
    if let Some(u) = &art.album {
        put("top_album.image", Kind::Image, json!(u), "its cover");
    }
    if let Some(t) = &card.top_track {
        put("top_track.title", Kind::Text, json!(t.title), "the track played most");
        put("top_track.artist", Kind::Text, json!(t.artist), "who made it");
        put("top_track.plays", Kind::Count, json!(t.plays), "its listens in the period");
    }
    if let Some(u) = &art.track {
        put("top_track.image", Kind::Image, json!(u), "the cover of the album it is from");
    }
    if let Some(c) = &card.crush {
        put(
            "crush.name",
            Kind::Text,
            json!(c.name),
            "the artist who rose most against the periods before",
        );
        put("crush.plays", Kind::Count, json!(c.plays), "their listens in the period");
        if let Some(t) = card.crush_since {
            put("crush.since", Kind::Time, json!(t), "when they were first played");
        }
    }
    if let Some(c) = &card.top_chain {
        put("top_chain.name", Kind::Text, json!(c), "the signal chain with the most hours");
    }

    let list = |v: Vec<Value>| Value::Array(v);
    if !card.top_artists.is_empty() {
        put(
            "top_artists",
            Kind::List,
            list(
                card.top_artists
                    .iter()
                    .map(|a| json!({"name": a.name, "plays": a.plays}))
                    .collect(),
            ),
            "the five artists played most: name, plays",
        );
    }
    if !card.top_albums.is_empty() {
        put(
            "top_albums",
            Kind::List,
            list(
                card.top_albums
                    .iter()
                    .map(|a| json!({"title": a.title, "artist": a.artist, "plays": a.plays}))
                    .collect(),
            ),
            "the five records played most: title, artist, plays",
        );
    }
    if !card.top_tracks.is_empty() {
        put(
            "top_tracks",
            Kind::List,
            list(
                card.top_tracks
                    .iter()
                    .map(|a| json!({"title": a.title, "artist": a.artist, "plays": a.plays}))
                    .collect(),
            ),
            "the five tracks played most: title, artist, plays",
        );
    }
    if !card.on_repeat.is_empty() {
        put(
            "on_repeat",
            Kind::List,
            list(
                card.on_repeat
                    .iter()
                    .map(|a| json!({"title": a.title, "artist": a.artist, "plays": a.plays}))
                    .collect(),
            ),
            "tracks played again and again: title, artist, plays",
        );
    }
    if !card.genres.is_empty() {
        put(
            "genres",
            Kind::List,
            list(
                card.genres
                    .iter()
                    .map(|(n, s)| json!({"name": n, "share": *s as f64 / 100.0}))
                    .collect(),
            ),
            "the biggest genres, artist-level: name, share (0–1)",
        );
    }
    if !card.chains.is_empty() {
        put(
            "chains",
            Kind::List,
            list(
                card.chains
                    .iter()
                    .map(|c| json!({"name": c.name, "hours": c.hours, "plays": c.plays}))
                    .collect(),
            ),
            "signal chains by hours: name, hours, plays",
        );
    }
    if !card.milestones.is_empty() {
        put(
            "milestones",
            Kind::List,
            json!(card.milestones),
            "milestones passed in the period, as sentences",
        );
    }

    // Hours, and the series, carry their own extras.
    out.push(Binding {
        key: "period.hours".into(),
        kind: Kind::Hours,
        value: json!(card.hours),
        labels: None,
        floor: card.no_duration > 0,
        about: "hours of listening; a floor while some listens had no known length".into(),
    });
    if !card.sub.is_empty() {
        out.push(Binding {
            key: "period.sub".into(),
            kind: Kind::Series,
            value: json!(card.sub),
            labels: Some(card.sub_labels.clone()),
            floor: false,
            about: "listens per part: a week's days, a month's weeks, a year's months".into(),
        });
    }
    if card.clock.len() == 24 {
        out.push(Binding {
            key: "period.clock".into(),
            kind: Kind::Series,
            value: json!(card.clock),
            labels: Some((0..24).map(|h| format!("{h:02}")).collect()),
            floor: false,
            about: "listens per hour of the day, local time".into(),
        });
    }
    if let Some(p) = &card.prev {
        out.push(Binding {
            key: "prev.label".into(),
            kind: Kind::Text,
            value: json!(p.label),
            labels: None,
            floor: false,
            about: "the period before, as the report names it".into(),
        });
        out.push(Binding {
            key: "prev.plays".into(),
            kind: Kind::Count,
            value: json!(p.plays),
            labels: None,
            floor: false,
            about: "its listens".into(),
        });
        out.push(Binding {
            key: "prev.hours".into(),
            kind: Kind::Hours,
            value: json!(p.hours),
            labels: None,
            floor: false,
            about: "its hours".into(),
        });
    }
    // Both travel or neither does (see `Card::company`).
    if let Some((with, of)) = card.company {
        out.push(Binding {
            key: "company.listens".into(),
            kind: Kind::Count,
            value: json!(with),
            labels: None,
            floor: false,
            about: "listens marked as heard with somebody".into(),
        });
        out.push(Binding {
            key: "company.of".into(),
            kind: Kind::Count,
            value: json!(of),
            labels: None,
            floor: false,
            about: "the listens that share is out of: those anyone marked either way".into(),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::report_image::card::{Named, Titled};

    #[test]
    fn a_period_becomes_typed_bindings_and_absent_facts_stay_absent() {
        let card = Card {
            label: "August 2026".into(),
            plays: 1234,
            hours: 61.5,
            no_duration: 3,
            top_artist: Some(Named { name: "A.R. Rahman".into(), plays: 88 }),
            top_track: Some(Titled {
                title: "Kadhal Rojave".into(),
                artist: "A.R. Rahman".into(),
                plays: 9,
            }),
            sub: vec![10, 20, 30, 40],
            sub_labels: vec!["W1".into(), "W2".into(), "W3".into(), "W4".into()],
            ..Card::default()
        };
        let art = Art { artist: Some("/api/v1/artists/1/picture".into()), ..Art::default() };
        let b = bindings(&card, Unit::Month, "2026-08", &art);
        let get = |k: &str| b.iter().find(|x| x.key == k);
        assert_eq!(get("period.plays").unwrap().value, json!(1234));
        assert_eq!(get("top_artist.name").unwrap().kind, Kind::Text);
        assert_eq!(get("top_artist.image").unwrap().kind, Kind::Image);
        assert!(get("period.hours").unwrap().floor, "hours are a floor while lengths are missing");
        assert_eq!(get("period.sub").unwrap().labels.as_ref().unwrap().len(), 4);
        assert!(get("crush.name").is_none(), "no crush, no binding");
        assert!(get("top_album.title").is_none());
        assert!(get("company.listens").is_none() && get("company.of").is_none());
        // Keys are unique.
        let mut keys: Vec<&str> = b.iter().map(|x| x.key.as_str()).collect();
        keys.sort();
        let n = keys.len();
        keys.dedup();
        assert_eq!(keys.len(), n);
    }
}
