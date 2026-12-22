//! Format presets (#155): the formats a person can say a listen was in when
//! its client said nothing. A format given this way is **declared**, never
//! measured, and is kept in `scrobbles.declared_format`, apart from the
//! reported columns every fidelity figure reads.

use crate::models::AudioQuality;

/// The usual bitrates (kbps) of each lossy codec.
const LOSSY: &[(&str, &str, &[i32])] = &[
    ("mp3", "MP3", &[96, 128, 160, 192, 256, 320]),
    ("aac", "AAC", &[96, 128, 160, 192, 256, 320]),
    ("opus", "Opus", &[64, 96, 128, 160, 192, 256]),
    ("vorbis", "Ogg Vorbis", &[96, 128, 160, 192, 256, 320]),
];

/// The usual depth and rate of each lossless one.
const LOSSLESS: &[(&str, &str, &[(i32, i32)])] = &[
    ("flac", "FLAC", &[(16, 44_100), (16, 48_000), (24, 44_100), (24, 48_000), (24, 96_000)]),
    ("alac", "ALAC", &[(16, 44_100), (24, 48_000), (24, 96_000), (24, 192_000)]),
    ("wav", "WAV", &[(16, 44_100), (24, 48_000), (24, 96_000)]),
    ("aiff", "AIFF", &[(16, 44_100), (24, 48_000), (24, 96_000)]),
];

/// A format to declare.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, utoipa::ToSchema)]
pub struct Format {
    /// Lowercase: `opus`, `flac`.
    pub codec: String,
    /// kbps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bitrate: Option<i32>,
    /// Hz.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_rate: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bit_depth: Option<i32>,
}

/// One preset.
#[derive(Debug, Clone, serde::Serialize, utoipa::ToSchema)]
pub struct FormatPreset {
    /// What a rule or a profile names it by: `opus-128`, `flac-24-96000`, or
    /// `own-7` for one of yours.
    pub id: String,
    pub name: String,
    /// One you made, rather than built in.
    pub own: bool,
    #[serde(flatten)]
    pub format: Format,
    /// Worked out from the codec.
    pub is_lossless: bool,
}

impl Format {
    pub fn is_lossless(&self) -> bool {
        let mut q = AudioQuality { codec: Some(self.codec.clone()), ..Default::default() };
        q.classify_codec();
        q.is_lossless.unwrap_or(false)
    }

    /// The format as people write it: "Opus 128 kbps", "FLAC 24-bit/96 kHz".
    pub fn label(&self) -> String {
        let known = LOSSY.iter().map(|(c, n, _)| (*c, *n));
        let name = known
            .chain(LOSSLESS.iter().map(|(c, n, _)| (*c, *n)))
            .find(|(c, _)| *c == self.codec)
            .map(|(_, n)| n.to_string())
            .unwrap_or_else(|| self.codec.to_uppercase());
        let khz = |hz: i32| {
            let k = format!("{:.1}", f64::from(hz) / 1000.0);
            format!("{} kHz", k.strip_suffix(".0").unwrap_or(&k))
        };
        let shape = match (self.bit_depth, self.sample_rate) {
            (Some(b), Some(r)) => Some(format!("{b}-bit/{}", khz(r))),
            (Some(b), None) => Some(format!("{b}-bit")),
            (None, Some(r)) => Some(khz(r)),
            (None, None) => None,
        };
        let rate = self.bitrate.map(|b| format!("{b} kbps"));
        [Some(name), shape, rate].into_iter().flatten().collect::<Vec<_>>().join(" ")
    }

    /// Trimmed, lowercased and in range, or why not.
    pub fn check(mut self) -> Result<Self, &'static str> {
        self.codec = self.codec.trim().to_lowercase();
        if self.codec.is_empty() || self.codec.chars().count() > 32 {
            return Err("codec must be 1 to 32 characters");
        }
        if self.bitrate.is_some_and(|b| !(8..=50_000).contains(&b)) {
            return Err("bitrate must be 8 to 50000 kbps");
        }
        if self.sample_rate.is_some_and(|r| !(8_000..=50_000_000).contains(&r)) {
            return Err("sample_rate must be 8000 to 50000000 Hz");
        }
        if self.bit_depth.is_some_and(|d| !(1..=64).contains(&d)) {
            return Err("bit_depth must be 1 to 64");
        }
        Ok(self)
    }
}

pub fn preset(id: String, name: String, own: bool, format: Format) -> FormatPreset {
    let is_lossless = format.is_lossless();
    FormatPreset { id, name, own, format, is_lossless }
}

/// The built-in presets, in the order they are offered.
pub fn builtin() -> Vec<FormatPreset> {
    let mut out = Vec::new();
    let mut add = |id: String, f: Format| out.push(preset(id, f.label(), false, f));
    for (codec, _, rates) in LOSSY {
        for b in *rates {
            add(
                format!("{codec}-{b}"),
                Format {
                    codec: codec.to_string(),
                    bitrate: Some(*b),
                    sample_rate: None,
                    bit_depth: None,
                },
            );
        }
    }
    for (codec, _, shapes) in LOSSLESS {
        for (depth, rate) in *shapes {
            add(
                format!("{codec}-{depth}-{rate}"),
                Format {
                    codec: codec.to_string(),
                    bitrate: None,
                    sample_rate: Some(*rate),
                    bit_depth: Some(*depth),
                },
            );
        }
    }
    out
}

/// A stored format (JSON text) as the object it holds, both ways.
pub mod as_json_text {
    use super::Format;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S: Serializer>(v: &Option<String>, s: S) -> Result<S::Ok, S::Error> {
        v.as_deref().and_then(|t| serde_json::from_str::<Format>(t).ok()).serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
        let f = Option::<Format>::deserialize(d)?;
        Ok(f.and_then(|f| serde_json::to_string(&f).ok()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_have_unique_ids_and_readable_names() {
        let all = builtin();
        let ids: std::collections::HashSet<_> = all.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids.len(), all.len());
        let by = |id: &str| all.iter().find(|p| p.id == id).unwrap();
        assert_eq!(by("opus-128").name, "Opus 128 kbps");
        assert_eq!(by("flac-16-44100").name, "FLAC 16-bit/44.1 kHz");
        assert_eq!(by("flac-24-96000").name, "FLAC 24-bit/96 kHz");
        for p in &all {
            assert_eq!(p.is_lossless, p.format.bitrate.is_none(), "{}", p.id);
        }
    }

    #[test]
    fn a_format_of_your_own_is_folded_and_ranged() {
        let f = |codec: &str, bitrate| Format {
            codec: codec.into(),
            bitrate,
            sample_rate: None,
            bit_depth: None,
        };
        assert_eq!(f(" OPUS ", Some(510)).check().unwrap().codec, "opus");
        assert!(f(" ", None).check().is_err());
        assert!(f("mp3", Some(0)).check().is_err());
    }
}
