//! Audio quality, medium first (#162).
//!
//! The old score was one number off the file's format, and the ten points
//! between a CD rip and a 24/192 file were a bias toward container specs that
//! say nothing about how a record was mastered. This is Ashwin's two-pillar
//! design from #162: **Delivery** (how faithfully the bits reached you, a
//! multiplier that stops at 1.00 once a stream is transparent) times
//! **Mastering** (0–100, measured by vafthrudnir), plus a small Hi-Res
//! tie-break. Mastering is never invented: until vafthrudnir measures it, it
//! is unknown, and the stored score is the delivery tier alone, as
//! `100 × delivery`.
//!
//! Before anything is scored, the listen's **medium** decides which rules
//! apply. A vinyl side has no codec to grade and a concert has no file at all,
//! so neither is "digital with fields missing":
//!
//! | medium | scored as |
//! |---|---|
//! | `digital`, `video` | the tier table, weakest link wins |
//! | `cd`, `sacd` | known: 16/44.1 PCM and DSD64, transparent |
//! | `vinyl`, `cassette` | not scored, unless the listener counts analog in |
//! | `live` | never scored: a concert is a medium, not a quality |
//!
//! `quality_score` is a cache of this function. Changing a rule bumps
//! [`SCORING_VERSION`], and every history is re-scored in the background
//! (`Database::adopt_scoring`), so listens either side of a change stay
//! comparable — the reason the old formula was frozen.

use crate::models::{codec_is_dsd, codec_is_lossless, AudioQuality};

/// Bump when a rule below changes. Each user's history is re-scored once,
/// in the background, when the server finds it scored by an older version.
//
// 1: v0.140.0, the medium-first model (#162).
pub const SCORING_VERSION: i64 = 1;

/// A listen whose `source_id` starts with this came off a video (#161): a
/// concert's chapter or a music video. It is how `save_scrobble` knows to file
/// it as `video` without every source's `Play` growing a field.
pub const VIDEO_SOURCE_PREFIX: &str = "plex-video-";
/// The same for the other two servers that play videos.
pub const JELLYFIN_VIDEO_PREFIX: &str = "jellyfin-video-";
pub const EMBY_VIDEO_PREFIX: &str = "emby-video-";

/// The Hi-Res and DSD tie-break, in points: smaller than one mastering step,
/// so it only ever separates two masters that measure the same. It is clamped
/// away at the ceiling while mastering is unmeasured (100 × 1.00 + 2 = 100),
/// which is the point: without a measurement, a 24/192 file and a CD rip are
/// equally transparent.
pub const HIRES_BONUS: f64 = 2.0;

/// What kind of listen this is, which decides how (and whether) it is scored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Medium {
    /// A file or a stream. Everything that is not one of the others.
    Digital,
    /// The audio of a music video or a concert film (#161).
    Video,
    /// A CD on the Shelf: 16-bit / 44.1 kHz PCM by definition.
    Cd,
    /// An SACD on the Shelf: DSD64.
    Sacd,
    Vinyl,
    Cassette,
    /// An attended concert (#178). Shown with the **Concert** badge.
    Live,
}

impl Medium {
    pub fn as_str(self) -> &'static str {
        match self {
            Medium::Digital => "digital",
            Medium::Video => "video",
            Medium::Cd => "cd",
            Medium::Sacd => "sacd",
            Medium::Vinyl => "vinyl",
            Medium::Cassette => "cassette",
            Medium::Live => "live",
        }
    }

    /// The stored value back. Anything unrecognised reads as digital, which
    /// is what every listen was before the column existed.
    pub fn parse(s: Option<&str>) -> Self {
        match s.map(str::trim) {
            Some("video") => Medium::Video,
            Some("cd") => Medium::Cd,
            Some("sacd") => Medium::Sacd,
            Some("vinyl") => Medium::Vinyl,
            Some("cassette") => Medium::Cassette,
            Some("live") => Medium::Live,
            _ => Medium::Digital,
        }
    }

    /// A Shelf listen's medium, from the label `play_side` files under
    /// `submission_client` ("Vinyl", "CD", "SACD", "Cassette").
    pub fn for_listen(source_name: &str, source_id: &str, submission_client: Option<&str>) -> Self {
        if [VIDEO_SOURCE_PREFIX, JELLYFIN_VIDEO_PREFIX, EMBY_VIDEO_PREFIX]
            .iter()
            .any(|p| source_id.starts_with(p))
        {
            return Medium::Video;
        }
        if source_name == crate::db::concerts::SOURCE {
            return Medium::Live;
        }
        if source_name != "physical" {
            return Medium::Digital;
        }
        match submission_client.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
            Some("vinyl") => Medium::Vinyl,
            Some("cd") => Medium::Cd,
            Some("sacd") => Medium::Sacd,
            Some("cassette") => Medium::Cassette,
            _ => Medium::Digital,
        }
    }

    pub fn is_analog(self) -> bool {
        matches!(self, Medium::Vinyl | Medium::Cassette)
    }
}

/// What a Shelf CD or SACD is by definition: Red Book 16-bit / 44.1 kHz
/// stereo PCM, and DSD64. Stored on the listen like any reported format, so
/// every fidelity readout counts it as known. Vinyl and cassette have none.
pub fn shelf_quality(kind: &str) -> Option<AudioQuality> {
    let mut q = match kind {
        "cd" => AudioQuality {
            format_type: Some("pcm".into()),
            is_lossless: Some(true),
            bit_depth: Some(16),
            sample_rate: Some(44_100),
            channels: Some(2),
            ..Default::default()
        },
        "sacd" => AudioQuality {
            format_type: Some("dsd".into()),
            is_lossless: Some(true),
            dsd_multiplier: Some(64),
            dsd_rate: Some(2_822_400),
            sample_rate: Some(2_822_400),
            ..Default::default()
        },
        _ => return None,
    };
    q.compute_score();
    Some(q)
}

/// The per-user weights (Settings → Statistics). Not KDL and not Lua: they are
/// a listener's preference, not an instance's configuration (§#142).
#[derive(Clone, Debug, PartialEq)]
pub struct Prefs {
    /// Count vinyl and cassette in the averages, at the multipliers below.
    /// Off by default: an analog listen has no digital delivery to grade, and
    /// is shown under its own **Analog** bucket instead.
    pub count_analog: bool,
    pub vinyl: f64,
    pub cassette: f64,
}

impl Default for Prefs {
    fn default() -> Self {
        Prefs { count_analog: false, vinyl: 0.90, cassette: 0.75 }
    }
}

/// The delivery tiers of #162's table, as multipliers.
pub const TRANSPARENT: f64 = 1.00;
pub const NEAR_TRANSPARENT: f64 = 0.90;
pub const HIGH_SURROUND: f64 = 0.85;
pub const STANDARD_LOSSY: f64 = 0.75;
pub const LOW_BITRATE: f64 = 0.50;

/// A codec at a bitrate, as a delivery multiplier. `None` when it can't be
/// told: a lossy codec with no bitrate is not guessed at.
///
/// Lossless and DSD are transparent whatever their resolution — the ceiling.
/// The lossy thresholds are #162's table; surround codecs (AC3, E-AC3, DTS)
/// are judged on their whole bitrate, which is spread over more channels.
pub fn codec_tier(codec: &str, kbps: Option<i32>) -> Option<f64> {
    let c = codec.trim().to_ascii_lowercase();
    if c.is_empty() {
        return None;
    }
    if codec_is_lossless(&c) || codec_is_dsd(&c) {
        return Some(TRANSPARENT);
    }
    let b = kbps.filter(|b| *b > 0)?;
    let tier = match c.as_str() {
        "opus" => match b {
            160.. => NEAR_TRANSPARENT,
            96.. => STANDARD_LOSSY,
            _ => LOW_BITRATE,
        },
        "aac" | "he-aac" | "heaac" | "aac_latm" | "mp4a" => match b {
            256.. => NEAR_TRANSPARENT,
            97.. => STANDARD_LOSSY,
            _ => LOW_BITRATE,
        },
        "vorbis" | "ogg" => match b {
            192.. => NEAR_TRANSPARENT,
            112.. => STANDARD_LOSSY,
            _ => LOW_BITRATE,
        },
        // E-AC3 at 640 kbps and up is the streaming services' Atmos and DD+
        // top tier (768 across 5.1 and objects ≈ 128 a channel).
        "eac3" | "e-ac3" | "ec-3" | "ec3" => match b {
            640.. => HIGH_SURROUND,
            256.. => STANDARD_LOSSY,
            _ => LOW_BITRATE,
        },
        "ac3" | "ac-3" => match b {
            193.. => STANDARD_LOSSY,
            _ => LOW_BITRATE,
        },
        // DTS core: 1509 kbps on a disc, 754 on the half-rate variant.
        "dts" | "dca" => match b {
            1400.. => HIGH_SURROUND,
            _ => STANDARD_LOSSY,
        },
        // MP3, and any lossy codec not named above, on the MP3 scale: 320 and
        // V0 (≈245 average) are near-transparent.
        _ => match b {
            245.. => NEAR_TRANSPARENT,
            129.. => STANDARD_LOSSY,
            _ => LOW_BITRATE,
        },
    };
    Some(tier)
}

/// A Bluetooth codec, as the second link of the chain. `None` when the name
/// isn't a Bluetooth codec, so the caller can read it as a transcode target.
fn bluetooth_tier(codec: &str) -> Option<f64> {
    Some(match codec {
        "ldac" | "lhdc" => NEAR_TRANSPARENT,
        "aptx_hd" | "aptx-hd" | "aptxhd" | "aptx_adaptive" | "aptx-adaptive" | "lc3plus" => {
            HIGH_SURROUND
        }
        "aptx" | "lc3" => STANDARD_LOSSY,
        "sbc" | "sbc_xq" => LOW_BITRATE,
        _ => return None,
    })
}

/// The source: what the file or stream itself is.
fn source_tier(q: &AudioQuality) -> Option<f64> {
    let codec = q.codec.as_deref().unwrap_or("").trim();
    if q.format_type.as_deref() == Some("dsd") || codec_is_dsd(codec) {
        return Some(TRANSPARENT);
    }
    match q.is_lossless {
        Some(true) => Some(TRANSPARENT),
        // What the client stated is not overruled by the codec's name: lossy
        // by its own report is graded as lossy, on the MP3 scale unless the
        // codec is a lossy one we know.
        Some(false) => {
            let lossy = !codec.is_empty() && !codec_is_lossless(codec);
            codec_tier(if lossy { codec } else { "mp3" }, q.bitrate)
        }
        None if !codec.is_empty() => codec_tier(codec, q.bitrate),
        None => None,
    }
}

/// The link after the source, when there is one: a transcode by the server
/// (Plex, Jellyfin, Emby) or a Bluetooth codec on the way to the ears. Both
/// land in `delivery_codec`. `None` means nothing came between.
fn link_tier(q: &AudioQuality) -> Option<f64> {
    let dc = q.delivery_codec.as_deref().map(|s| s.trim().to_ascii_lowercase());
    match dc.as_deref() {
        Some(c) if !c.is_empty() => {
            if let Some(t) = bluetooth_tier(c) {
                return Some(t);
            }
            // A transcode target with its bitrate is graded like any source;
            // without one, re-encoded to something unknown reads as the
            // standard lossy tier (Bluetooth AAC, too, lands here).
            Some(codec_tier(c, q.delivery_bitrate).unwrap_or(STANDARD_LOSSY))
        }
        // The server said it transcoded and not into what: no worse than we
        // know, no better than near-transparent.
        _ if q.is_transcoded == Some(true) => Some(NEAR_TRANSPARENT),
        _ => None,
    }
}

/// Lossless above 48 kHz, or DSD: the tie-break's population.
pub fn is_hires(q: &AudioQuality) -> bool {
    let dsd =
        q.format_type.as_deref() == Some("dsd") || q.codec.as_deref().is_some_and(codec_is_dsd);
    dsd || (q.is_lossless == Some(true) && q.sample_rate.unwrap_or(0) > 48_000)
}

/// The delivery multiplier: the **weakest link** of source and what came after
/// it (decided 2026-12-17). A FLAC over SBC delivered SBC.
pub fn delivery(q: &AudioQuality) -> Option<f64> {
    let source = source_tier(q)?;
    Some(link_tier(q).map_or(source, |l| source.min(l)))
}

/// The score, 0–100, or `None` where there is nothing honest to say.
///
/// Mastering is unmeasured everywhere today, so a digital listen scores
/// `100 × delivery` (+ the tie-break, clamped). Once vafthrudnir measures a
/// master, this becomes `mastering × delivery + tie-break` per #162.
pub fn score(q: &AudioQuality, medium: Medium, prefs: &Prefs) -> Option<f64> {
    let d = match medium {
        Medium::Live => return None,
        Medium::Vinyl => {
            return prefs.count_analog.then(|| (100.0 * prefs.vinyl).clamp(0.0, 100.0))
        }
        Medium::Cassette => {
            return prefs.count_analog.then(|| (100.0 * prefs.cassette).clamp(0.0, 100.0))
        }
        Medium::Cd | Medium::Sacd => TRANSPARENT,
        Medium::Digital | Medium::Video => delivery(q)?,
    };
    let bonus =
        if d >= TRANSPARENT && (medium == Medium::Sacd || is_hires(q)) { HIRES_BONUS } else { 0.0 };
    Some((100.0 * d + bonus).clamp(0.0, 100.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(codec: &str, kbps: Option<i32>) -> AudioQuality {
        let mut q = AudioQuality { codec: Some(codec.into()), bitrate: kbps, ..Default::default() };
        q.fill_classification();
        q
    }
    fn digital(q: &AudioQuality) -> Option<f64> {
        score(q, Medium::Digital, &Prefs::default())
    }

    /// The bias #162 is about: a CD rip and a 24/192 file are both
    /// transparent, so neither outscores the other without a measured master.
    #[test]
    fn hi_res_is_not_better_than_a_cd_rip() {
        let mut cd = q("flac", Some(900));
        cd.bit_depth = Some(16);
        cd.sample_rate = Some(44_100);
        let mut hr = q("flac", Some(4600));
        hr.bit_depth = Some(24);
        hr.sample_rate = Some(192_000);
        assert_eq!(digital(&cd), Some(100.0));
        assert_eq!(digital(&hr), Some(100.0));
        assert_eq!(digital(&q("dsd_lsbf_planar", None)), Some(100.0));
    }

    #[test]
    fn lossy_codecs_land_in_the_tiers_of_the_table() {
        let cases: &[(&str, i32, f64)] = &[
            ("mp3", 320, 90.0),
            ("mp3", 245, 90.0),
            ("mp3", 192, 75.0),
            ("mp3", 128, 50.0),
            ("aac", 256, 90.0),
            ("aac", 160, 75.0),
            ("aac", 96, 50.0),
            ("opus", 160, 90.0),
            ("opus", 128, 75.0),
            ("opus", 64, 50.0),
            ("vorbis", 192, 90.0),
            ("vorbis", 128, 75.0),
            ("eac3", 768, 85.0),
            ("eac3", 448, 75.0),
            ("ac3", 640, 75.0),
            ("ac3", 192, 50.0),
            ("dts", 1509, 85.0),
            ("dts", 754, 75.0),
        ];
        for (codec, kbps, want) in cases {
            assert_eq!(digital(&q(codec, Some(*kbps))), Some(*want), "{codec} at {kbps}");
        }
    }

    #[test]
    fn lossless_surround_is_transparent() {
        for c in ["truehd", "mlp", "flac", "pcm_s24le", "alac"] {
            assert_eq!(digital(&q(c, Some(3000))), Some(100.0), "{c}");
        }
    }

    /// A lossy codec with no bitrate is not guessed at, and nothing known is
    /// nothing scored.
    #[test]
    fn a_stated_lossy_is_not_overruled_by_the_codec_name() {
        let mut f = q("flac", Some(256));
        f.is_lossless = Some(false);
        assert_eq!(digital(&f), Some(90.0));
        f.bitrate = None;
        assert_eq!(digital(&f), None);
    }

    #[test]
    fn an_unknown_is_not_scored() {
        assert_eq!(digital(&q("mp3", None)), None);
        assert_eq!(digital(&AudioQuality::default()), None);
    }

    /// Weakest link, one case per Bluetooth codec: the second link caps what
    /// the source delivered.
    #[test]
    fn bluetooth_is_the_weakest_link() {
        let cases: &[(&str, f64)] = &[
            ("ldac", 90.0),
            ("lhdc", 90.0),
            ("aptx_hd", 85.0),
            ("aptx_adaptive", 85.0),
            ("aptx", 75.0),
            ("aac", 75.0),
            ("sbc", 50.0),
            ("mystery", 75.0),
        ];
        for (bt, want) in cases {
            let mut f = q("flac", Some(1000));
            f.delivery_codec = Some((*bt).into());
            assert_eq!(digital(&f), Some(*want), "FLAC over {bt}");
        }
        // A link better than the source changes nothing.
        let mut m = q("mp3", Some(128));
        m.delivery_codec = Some("ldac".into());
        assert_eq!(digital(&m), Some(50.0));
    }

    #[test]
    fn a_transcode_scores_as_what_was_delivered() {
        let mut f = q("flac", Some(1000));
        f.is_transcoded = Some(true);
        f.delivery_codec = Some("mp3".into());
        f.delivery_bitrate = Some(192);
        assert_eq!(digital(&f), Some(75.0));
        f.delivery_codec = Some("opus".into());
        f.delivery_bitrate = Some(256);
        assert_eq!(digital(&f), Some(90.0));
        // Transcoded into who knows what.
        f.delivery_codec = None;
        f.delivery_bitrate = None;
        assert_eq!(digital(&f), Some(90.0));
    }

    #[test]
    fn the_medium_decides_first() {
        let none = AudioQuality::default();
        let p = Prefs::default();
        assert_eq!(score(&none, Medium::Cd, &p), Some(100.0));
        assert_eq!(score(&none, Medium::Sacd, &p), Some(100.0));
        assert_eq!(score(&none, Medium::Vinyl, &p), None, "analog is out by default");
        assert_eq!(score(&none, Medium::Cassette, &p), None);
        assert_eq!(score(&none, Medium::Live, &p), None, "a concert is never scored");
        let counted = Prefs { count_analog: true, ..Prefs::default() };
        assert_eq!(score(&none, Medium::Vinyl, &counted), Some(90.0));
        assert_eq!(score(&none, Medium::Cassette, &counted), Some(75.0));
        assert_eq!(score(&none, Medium::Live, &counted), None);
        // A FLAC rip of a concert film is still a file.
        assert_eq!(score(&q("truehd", Some(4000)), Medium::Video, &p), Some(100.0));
    }

    #[test]
    fn mediums_round_trip_and_shelf_labels_map() {
        for m in [
            Medium::Digital,
            Medium::Video,
            Medium::Cd,
            Medium::Sacd,
            Medium::Vinyl,
            Medium::Cassette,
            Medium::Live,
        ] {
            assert_eq!(Medium::parse(Some(m.as_str())), m);
        }
        assert_eq!(Medium::parse(None), Medium::Digital);
        assert_eq!(Medium::for_listen("physical", "shelf-1", Some("Vinyl")), Medium::Vinyl);
        assert_eq!(Medium::for_listen("physical", "shelf-1", Some("SACD")), Medium::Sacd);
        assert_eq!(Medium::for_listen("plex", "plex-1-x", Some("Vinyl")), Medium::Digital);
        assert_eq!(Medium::for_listen("Plex", "plex-video-7:3-scrobble-1", None), Medium::Video);
        assert_eq!(Medium::for_listen("jellyfin", "jellyfin-video-7:3-tv", None), Medium::Video);
        assert_eq!(Medium::for_listen("emby", "emby-video-7-scrobble-1", None), Medium::Video);
    }
}
