//! What a station said, and the rules one station is held to.

use regex::Regex;
use serde::{Deserialize, Serialize};

use super::icy::{classify, Line};
use super::packs::{rule, swap};

pub const MAX_RULES: usize = 40;
const MAX_RULE: usize = 200;
pub const MAX_DWELL: u8 = 60;

/// Something a station said, from whichever source heard it.
#[derive(Debug, Clone, PartialEq)]
pub struct Said {
    /// Verbatim, for the air log. Empty when a track list names nothing.
    pub raw: String,
    /// The artist and title when they came apart from each other; free text
    /// otherwise, which [`classify`] judges.
    pub names: Option<(String, String)>,
    pub album: Option<String>,
    /// Unix seconds, when the station says when the song began.
    pub start: Option<i64>,
    /// `ICY`, `HLS`, `API`, `RT`, `RT+`, `DL` or `DL+`.
    pub source: &'static str,
}

impl Said {
    pub fn text(raw: impl Into<String>, source: &'static str) -> Self {
        Said { raw: raw.into(), names: None, album: None, start: None, source }
    }

    pub fn named(artist: String, title: String, source: &'static str) -> Self {
        Said {
            raw: format!("{artist} - {title}"),
            names: Some((artist, title)),
            album: None,
            start: None,
            source,
        }
    }

    /// A line somebody put the names in one by one is as good as it gets;
    /// free text off the air may still be scrolling in.
    fn is_loose(&self) -> bool {
        self.names.is_none() && matches!(self.source, "RT" | "DL")
    }
}

/// One of a listener's regular expressions, as the spec publishes it.
pub struct LineRule;

impl utoipa::PartialSchema for LineRule {
    fn schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
        utoipa::openapi::ObjectBuilder::new()
            .schema_type(utoipa::openapi::schema::Type::String)
            .max_length(Some(MAX_RULE))
            .examples(["^Now on air"])
            .into()
    }
}

impl utoipa::ToSchema for LineRule {}

/// One station's own rules, on its preset.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(default)]
pub struct StationRules {
    /// Lines that are never music on this station: regular expressions, in any
    /// case. At most 40, of at most 200 characters.
    #[schema(value_type = Vec<LineRule>, max_items = 40)]
    pub ignore: Vec<String>,
    /// How long a line of free text has to stand before it is believed, in
    /// seconds. Unset, text off the air waits 8 seconds and a stream's titles
    /// none.
    #[schema(minimum = 0, maximum = 60)]
    pub dwell_secs: Option<u8>,
    /// Whether a track MusicBrainz does not know waits for a yes. Unset, the
    /// Forward tagged tracks only rule decides.
    pub tagged_only: Option<bool>,
    /// Keep this station's listens here: never sent to Last.fm, ListenBrainz or
    /// Libre.fm.
    pub local_only: bool,
}

impl From<Option<String>> for StationRules {
    fn from(s: Option<String>) -> Self {
        s.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    }
}

/// Patterns as sent: trimmed, bounded and compiled once, so that a bad one is
/// refused when it is saved rather than ignored when it matters.
pub fn clean_rules(list: &[String]) -> Result<Vec<String>, String> {
    if list.len() > MAX_RULES {
        return Err(format!("At most {MAX_RULES} patterns"));
    }
    let list: Vec<String> =
        list.iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
    for r in &list {
        if r.chars().count() > MAX_RULE {
            return Err(format!("A pattern is at most {MAX_RULE} characters"));
        }
        rule(r)?;
    }
    Ok(list)
}

/// How a broadcast reached the listener, as far as the receiver says.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(default)]
pub struct Broadcast {
    /// `internet_radio`, `fm_rds`, `dab`, `dab_plus` or `hd_radio`.
    #[schema(pattern = "^(internet_radio|fm_rds|dab|dab_plus|hd_radio)$")]
    pub delivery: Option<String>,
    /// FM: MHz.
    pub frequency_mhz: Option<f64>,
    /// DAB: the block, e.g. `11B`.
    pub channel: Option<String>,
    /// DAB: the ensemble's name.
    pub ensemble: Option<String>,
    /// The station's PI code or service id, in hex.
    pub service_id: Option<String>,
    /// e.g. `HE-AAC`, `MP2`, `MP3`.
    pub codec: Option<String>,
    /// kbit/s.
    pub bitrate: Option<i32>,
    /// Hz.
    pub sample_rate: Option<i32>,
    /// dB.
    pub snr: Option<f64>,
    /// The hardware, e.g. `RTL-SDR Blog V4`.
    pub receiver: Option<String>,
}

pub const DELIVERIES: &[&str] = &["internet_radio", "fm_rds", "dab", "dab_plus", "hd_radio"];

impl Broadcast {
    pub fn is_empty(&self) -> bool {
        *self == Broadcast::default()
    }

    /// Fill in what `newer` knows; keep what it does not say.
    pub fn update(&mut self, newer: Broadcast) {
        macro_rules! take {
            ($($f:ident),*) => { $( if newer.$f.is_some() { self.$f = newer.$f; } )* };
        }
        take!(
            delivery,
            frequency_mhz,
            channel,
            ensemble,
            service_id,
            codec,
            bitrate,
            sample_rate,
            snr,
            receiver
        );
    }
}

/// `Option<Broadcast>` as a text column.
#[derive(Debug, Clone, Default, PartialEq, Serialize, utoipa::ToSchema)]
#[serde(transparent)]
pub struct BroadcastColumn(pub Option<Broadcast>);

impl From<Option<String>> for BroadcastColumn {
    fn from(s: Option<String>) -> Self {
        BroadcastColumn(s.and_then(|s| serde_json::from_str(&s).ok()))
    }
}

/// Everything that decides what a line is, compiled for one tuning.
#[derive(Debug, Clone, Default)]
pub struct Judge {
    pub ignore: Vec<Regex>,
    /// The stream writes `Title - Artist`.
    pub title_first: bool,
    /// The station's names, which are not an artist or a title.
    pub names: Vec<String>,
}

impl Judge {
    pub fn judge(&self, said: &Said) -> Line {
        if self.ignore.iter().any(|r| r.is_match(&said.raw)) {
            return Line::Other;
        }
        if let Some((artist, title)) = &said.names {
            return Line::Track { artist: artist.clone(), title: title.clone() };
        }
        let names: Vec<&str> = self.names.iter().map(String::as_str).collect();
        if self.title_first {
            classify(&swap(&said.raw), &names)
        } else {
            classify(&said.raw, &names)
        }
    }
}

/// Holds back text that is still arriving. RDS sends radiotext four characters
/// at a time and weak reception corrupts them, so a line is only believed once
/// it has stood unchanged; it then counts from when it first appeared.
#[derive(Debug, Clone, Default)]
pub struct Steady {
    waiting: Option<(Said, i64)>,
    /// Nothing has been believed since the connection opened, so whatever is
    /// next was on already.
    first: bool,
}

/// A line that has stood long enough.
#[derive(Debug, Clone, PartialEq)]
pub struct Believed {
    pub said: Said,
    /// When it first appeared.
    pub since: i64,
    /// It is the first of its connection.
    pub first: bool,
}

const LOOSE_DWELL: i64 = 8;

impl Steady {
    /// A line came in. What, if anything, is to be believed now, and since when.
    pub fn offer(
        &mut self,
        said: Said,
        now: i64,
        dwell: Option<u8>,
        first: bool,
    ) -> Option<Believed> {
        self.first |= first;
        let need = match dwell {
            Some(d) => i64::from(d),
            None if said.is_loose() => LOOSE_DWELL,
            None => 0,
        };
        if need == 0 || said.start.is_some() {
            self.waiting = None;
            return Some(self.believe(said, now));
        }
        match &self.waiting {
            Some((w, since)) if w.raw == said.raw => {
                if now - since < need {
                    return None;
                }
                // Kept, so that hearing it again is the same line again.
                let since = *since;
                Some(self.believe(said, since))
            }
            _ => {
                self.waiting = Some((said, now));
                None
            }
        }
    }

    fn believe(&mut self, said: Said, since: i64) -> Believed {
        Believed { said, since, first: std::mem::take(&mut self.first) }
    }

    /// Nothing new has come in: the waiting line may have stood long enough.
    pub fn due(&mut self, now: i64, dwell: Option<u8>) -> Option<Believed> {
        let (said, _) = self.waiting.clone()?;
        self.offer(said, now, dwell, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn radiotext_is_believed_once_it_stands_still() {
        let mut s = Steady::default();
        let rt = |t: &str| Said::text(t, "RT");
        assert_eq!(s.offer(rt("Silberm"), 0, None, true), None);
        assert_eq!(s.offer(rt("Silbermond - Sympho"), 2, None, false), None);
        assert_eq!(s.offer(rt("Silbermond - Symphonie"), 4, None, false), None);
        assert_eq!(s.due(9, None), None);
        let b = s.due(12, None).unwrap();
        // It was on at tune-in, however long its text took to settle.
        assert_eq!((b.said.raw.as_str(), b.since, b.first), ("Silbermond - Symphonie", 4, true));
        // Tagged names and a stream's titles come whole.
        assert!(
            !s.offer(Said::named("A".into(), "T".into(), "RT+"), 13, None, false).unwrap().first
        );
        assert!(s.offer(Said::text("A - T", "ICY"), 14, None, false).is_some());
        assert!(s.offer(Said::text("A - T", "ICY"), 15, Some(20), false).is_none());
    }

    #[test]
    fn a_rule_wins_over_the_shape_of_a_line() {
        let j = Judge {
            ignore: vec![rule("^jetzt im").unwrap()],
            title_first: true,
            names: vec!["Radio X".into()],
        };
        assert_eq!(j.judge(&Said::text("Jetzt im Studio - Anna", "ICY")), Line::Other);
        let track = Line::Track { artist: "Björk".into(), title: "Hyperballad".into() };
        assert_eq!(j.judge(&Said::text("Hyperballad - Björk", "ICY")), track);
        assert_eq!(j.judge(&Said::named("Björk".into(), "Hyperballad".into(), "API")), track);
        assert!(clean_rules(&["(".into()]).is_err());
        assert_eq!(clean_rules(&[" a ".into(), "".into()]).unwrap(), ["a"]);
    }

    #[test]
    fn a_receivers_later_word_only_adds() {
        let mut b = Broadcast { codec: Some("MP2".into()), snr: Some(9.0), ..Default::default() };
        b.update(Broadcast { snr: Some(12.5), ..Default::default() });
        assert_eq!((b.codec.as_deref(), b.snr), (Some("MP2"), Some(12.5)));
        let c = BroadcastColumn::from(Some(serde_json::to_string(&b).unwrap()));
        assert_eq!(c.0, Some(b));
        assert_eq!(StationRules::from(Some("{nope".into())), StationRules::default());
    }
}
