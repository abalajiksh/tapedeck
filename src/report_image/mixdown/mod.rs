//! A report period as a short animated mixdown.
//!
//! The same facts as the share card, told one at a time: a handful of scenes,
//! each a stack of layers that fade, rise and count into place. It is played
//! two ways from **one description**:
//!
//! * the browser inlines each layer's SVG and moves it by evaluating the
//!   tracks (`web/src/lib/mixdown.ts`);
//! * the server evaluates the same tracks at each frame's timestamp, writes
//!   the whole frame as one SVG and rasterises it for the video
//!   (`crate::report_video`).
//!
//! So there is still one thing that *draws* — every layer comes out of the
//! `svg::Doc` writer the cards use, with the embedded fonts and the measured
//! text — and two small evaluators that only move what was drawn.
//!
//! A frame is redrawn from SVG rather than composited from layers rasterised
//! once. That was measured on the Pi 4B (2026-11-10): the year card parses and
//! rasterises in 62 ms, while compositing eight pre-drawn tiles with
//! `tiny-skia` took 93 ms. Flat shapes and text are cheaper to draw again than
//! bitmaps are to move.

pub mod bindings;
mod scenes;
mod styles;
pub mod timeline;

use std::fmt::Write;

use serde::Serialize;

use super::card::Card;
use super::layout::Unit;
use super::theme::Theme;
pub use timeline::{Clip, Count, Ease, Edge, Key, Repeat, Tracks};

/// The mixdown shape. One size on purpose: a mixdown is a phone held upright.
pub const WIDTH: u32 = 1080;
pub const HEIGHT: u32 = 1920;
/// Frames per second of the video. The browser plays at the display's rate.
pub const FPS: u32 = 30;
/// The token a counting layer carries where its number goes.
pub const COUNT_TOKEN: &str = "{{n}}";
/// The token a drawing layer carries as its `stroke-dashoffset`.
pub const DRAW_TOKEN: &str = "{{dash}}";

/// The pictures a mixdown may show, as addresses a browser can load: an
/// `http(s)` URL, or a path under this server's own `/api/v1/`.
///
/// Every one is optional and every one has the lettered tile underneath it,
/// so a picture that is missing, refused or fails to load leaves the design
/// the cards already have rather than a hole.
#[derive(Clone, Debug, Default)]
pub struct Art {
    /// The top artist's portrait.
    pub artist: Option<String>,
    /// The cover of the record of the period.
    pub album: Option<String>,
    /// The cover of the album the track of the period is from.
    pub track: Option<String>,
}

/// How a mixdown looks. `Classic` is the card's own design and the only one
/// the `theme` applies to; the others carry their own palettes and faces.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    Classic,
    /// A tape being wound: reels, VU levels, a turntable and a J-card.
    Cassette,
    /// Phosphor traces on a scope: a 24-hour clock, a spectrum, a signal path.
    Signal,
    /// A strict grid, giant numerals, red and black.
    Swiss,
    /// Saturated blocks, stickers and tumbling pills.
    Pop,
}

impl Style {
    #[cfg(test)]
    pub const ALL: [Style; 5] =
        [Style::Classic, Style::Cassette, Style::Signal, Style::Swiss, Style::Pop];

    /// Anything unknown is `Classic`, the way an unknown theme is dark.
    pub fn parse(s: Option<&str>) -> Style {
        match s.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
            Some("cassette") => Style::Cassette,
            Some("signal") => Style::Signal,
            Some("swiss") => Style::Swiss,
            Some("pop") => Style::Pop,
            _ => Style::Classic,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Style::Classic => "classic",
            Style::Cassette => "cassette",
            Style::Signal => "signal",
            Style::Swiss => "swiss",
            Style::Pop => "pop",
        }
    }
}

/// Whether an address is one a mixdown will put in an `href`.
///
/// These come from the database — a cover URL a source reported, a portrait
/// somebody pasted — so the shapes are named rather than trusted: a web URL,
/// or one of this server's own API paths with nothing that climbs out of it.
pub fn href_ok(href: &str) -> bool {
    let plain = !href.is_empty()
        && href.len() <= 2048
        && !href.chars().any(|c| c.is_control() || c.is_whitespace());
    let web = href.starts_with("https://") || href.starts_with("http://");
    let own = href.starts_with("/api/v1/") && !href.contains("..") && !href.contains("//");
    plain && (web || own)
}

/// One thing on screen: a piece of SVG and how it moves.
#[derive(Clone, Debug, Serialize, utoipa::ToSchema)]
#[schema(as = MixdownLayer)]
pub struct Layer {
    /// SVG elements in mixdown coordinates (no `<svg>` root). Text is already
    /// fitted and escaped; draw it as it is.
    pub svg: String,
    /// The point scales are taken about, in mixdown pixels.
    pub origin: [f32; 2],
    pub tracks: Tracks,
    /// Present when `svg` carries the `{{n}}` token.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub count: Option<Count>,
    /// The box the layer is revealed through by its `reveal` track.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clip: Option<Clip>,
    /// The length of the stroke its `draw` track draws, in mixdown pixels.
    /// Present when `svg` carries the `{{dash}}` token, as the
    /// `stroke-dashoffset` of a stroke whose `stroke-dasharray` is this
    /// length twice.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub draw_len: Option<f32>,
}

/// A few seconds about one fact.
#[derive(Clone, Debug, Serialize, utoipa::ToSchema)]
#[schema(as = MixdownScene)]
pub struct Scene {
    /// What the scene is about: `intro`, `volume`, `shape`, `artist`,
    /// `record`, `discovery` or `outro`. A period with nothing to say about
    /// one of these has no such scene.
    pub id: String,
    pub duration_ms: u32,
    /// How long the scene takes to fade into the next one, at its end. Zero
    /// for the last scene, which is held.
    pub fade_out_ms: u32,
    /// Bottom first.
    pub layers: Vec<Layer>,
}

/// A whole mixdown: a ground that never moves and the scenes played over it.
#[derive(Clone, Debug, Serialize, utoipa::ToSchema)]
pub struct Mixdown {
    pub width: u32,
    pub height: u32,
    /// The video's frame rate. A player may draw more often than this.
    pub fps: u32,
    pub unit: String,
    /// The period's own name: "2026", "August 2026", "Week of 17 August".
    pub label: String,
    pub theme: String,
    /// `classic`, `cassette`, `signal`, `swiss` or `pop`.
    pub style: String,
    /// SVG drawn under every scene and never animated.
    pub background: String,
    pub scenes: Vec<Scene>,
    /// False when a string that is drawn contains a character the embedded
    /// fonts cannot draw. The video may then show boxes for it; a browser,
    /// which has its own fonts, usually will not.
    pub fully_covered: bool,
    /// Every picture a layer refers to, with the largest side it is drawn at
    /// in mixdown pixels. For the video renderer, which has to fetch and size
    /// them before the first frame; a browser just follows the `href`s.
    #[serde(skip)]
    pub art: Vec<(String, u32)>,
}

impl Mixdown {
    /// Build the mixdown of one period in the classic look.
    #[cfg(test)]
    pub fn build(c: &Card, unit: Unit, theme: Theme, art: &Art) -> Mixdown {
        scenes::build(c, unit, theme, art)
    }

    /// Build the mixdown of one period in a style. `theme` applies to
    /// `Classic` only.
    pub fn build_styled(c: &Card, unit: Unit, theme: Theme, art: &Art, style: Style) -> Mixdown {
        match style {
            Style::Classic => scenes::build(c, unit, theme, art),
            other => styles::build(c, unit, art, other),
        }
    }

    /// A season — Christmas, Halloween, Easter — told with the year's scenes
    /// and the season's name. `c.sub` is plays per month of the season, and
    /// `rank`, `avg_daily` and `new_artists` stay zero, so the lines about a
    /// period's place among others are left out rather than misworded.
    pub fn build_season(c: &Card, theme: Theme, art: &Art) -> Mixdown {
        scenes::build_named(c, Unit::Year, theme, art, Some("SEASON"))
    }

    pub fn duration_ms(&self) -> u32 {
        self.scenes.iter().map(|s| s.duration_ms).sum()
    }

    pub fn frames(&self) -> u32 {
        (self.duration_ms() as u64 * self.fps as u64).div_ceil(1000) as u32
    }

    /// Which scene a moment falls in, and how far into it. Past the end is
    /// the last scene's last moment, so a rounding frame never draws nothing.
    pub fn locate(&self, ms: u32) -> (usize, u32) {
        let mut left = ms;
        for (i, s) in self.scenes.iter().enumerate() {
            if left < s.duration_ms {
                return (i, left);
            }
            left -= s.duration_ms;
        }
        let last = self.scenes.len().saturating_sub(1);
        (last, self.scenes.get(last).map(|s| s.duration_ms).unwrap_or(0))
    }

    /// The complete SVG of one frame.
    ///
    /// Deterministic to the byte for a given `(scene, t)`, and identical for
    /// two moments in which nothing moved — which is how the encoder knows a
    /// frame is a repeat without rasterising it.
    pub fn frame_svg(&self, scene: usize, t: u32) -> String {
        let mut out = String::with_capacity(self.background.len() + 8 * 1024);
        let _ = write!(
            out,
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}">"#,
            w = self.width,
            h = self.height
        );
        out.push_str(&self.background);
        let Some(s) = self.scenes.get(scene) else {
            out.push_str("</svg>");
            return out;
        };

        let env = timeline::envelope(t, s.duration_ms, s.fade_out_ms);
        if env > 0.001 {
            if env < 0.999 {
                let _ = write!(out, r#"<g opacity="{env:.3}">"#);
            } else {
                out.push_str("<g>");
            }
            for (li, layer) in s.layers.iter().enumerate() {
                let st = layer.tracks.at(t);
                // An invisible layer is left out rather than drawn at zero:
                // usvg would still lay its text out.
                if st.opacity <= 0.001 {
                    continue;
                }
                // So is one whose wipe has not begun.
                let clip = layer.clip.as_ref().map(|c| timeline::clip_rect(c, st.reveal));
                if let Some([x, y, w, h]) = clip {
                    if w <= 0.01 || h <= 0.01 {
                        continue;
                    }
                    // Read in the user space of the group that refers to it,
                    // which is inside the layer's transform, so the box is in
                    // the layer's own coordinates and moves with it.
                    let _ = write!(
                        out,
                        r#"<clipPath id="mx-clip-{li}"><rect x="{x:.2}" y="{y:.2}" width="{w:.2}" height="{h:.2}"/></clipPath>"#
                    );
                }
                out.push_str("<g");
                if let Some(tf) = timeline::transform(&st, layer.origin) {
                    let _ = write!(out, r#" transform="{tf}""#);
                }
                if st.opacity < 0.999 {
                    let _ = write!(out, r#" opacity="{:.3}""#, st.opacity);
                }
                out.push('>');
                // On an inner group, so the outer one keeps exactly the
                // attributes it always had and a frame without clips is
                // byte-for-byte what it was.
                if clip.is_some() {
                    let _ = write!(out, r#"<g clip-path="url(#mx-clip-{li})">"#);
                }
                let mut body = std::borrow::Cow::Borrowed(layer.svg.as_str());
                if let Some(c) = &layer.count {
                    body = body.replace(COUNT_TOKEN, &super::layout::nf(c.at(t))).into();
                }
                if let Some(len) = layer.draw_len {
                    body = body.replace(DRAW_TOKEN, &timeline::dash_offset(len, st.draw)).into();
                }
                out.push_str(&body);
                if clip.is_some() {
                    out.push_str("</g>");
                }
                out.push_str("</g>");
            }
            out.push_str("</g>");
        }
        out.push_str("</svg>");
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options() -> usvg::Options<'static> {
        let mut opt = usvg::Options {
            fontdb: std::sync::Arc::new(super::super::fonts::db().clone()),
            ..Default::default()
        };
        opt.font_family = super::super::fonts::BODY.to_string();
        opt
    }

    /// Pictures of every kind a mixdown takes: a remote cover, one of this
    /// server's own paths, and an address with markup in it.
    fn sample_art() -> Art {
        Art {
            artist: Some("/api/v1/artists/12/pictures/portrait".into()),
            album: Some("https://coverartarchive.org/release/abc/123-500.jpg".into()),
            track: Some("https://example.org/a.jpg?x=1&y=\"2\"".into()),
        }
    }

    /// Every unit in every style.
    fn mixdowns() -> Vec<(Unit, Mixdown)> {
        let mut out = Vec::new();
        for u in [Unit::Week, Unit::Month, Unit::Year] {
            for style in Style::ALL {
                let c = Card::sample(u);
                out.push((u, Mixdown::build_styled(&c, u, Theme::Dark, &sample_art(), style)));
            }
        }
        out
    }

    /// Every frame of every mixdown is a document usvg accepts.
    ///
    /// A layer's fragment is concatenated into the frame, so one unescaped
    /// name or one unclosed group fails the *whole* frame — and in a video
    /// that is a job that dies halfway. Sampled across each scene, including
    /// its first and last millisecond and the middle of its fade.
    #[test]
    fn every_scene_parses_at_every_stage_of_its_life() {
        let opt = options();
        for (unit, mixdown) in mixdowns() {
            assert!(mixdown.scenes.len() >= 3, "{unit:?} tells almost nothing");
            for (i, s) in mixdown.scenes.iter().enumerate() {
                let fade = s.duration_ms.saturating_sub(s.fade_out_ms / 2);
                for t in [0, 1, 300, 900, 1500, 2500, s.duration_ms / 2, fade, s.duration_ms] {
                    let svg = mixdown.frame_svg(i, t);
                    usvg::Tree::from_str(&svg, &opt).unwrap_or_else(|e| {
                        panic!("{}/{unit:?}/{} at {t} ms: {e}", mixdown.style, s.id)
                    });
                }
            }
        }
    }

    /// A name with markup in it cannot break a frame.
    #[test]
    fn a_name_with_markup_in_it_cannot_break_a_frame() {
        use super::super::card::{Named, Titled};
        let mut c = Card::sample(Unit::Year);
        let odd = "Simon & <Garfunkel> \"x\"";
        c.label = "<2026> & \"co\"".into();
        c.top_artist = Some(Named { name: odd.into(), plays: 12 });
        c.top_chain = Some("\"Desk\" <2>".into());
        c.crush = Some(Named { name: odd.into(), plays: 40 });
        c.crush_album = Some(Named { name: odd.into(), plays: 20 });
        c.top_tracks = vec![Titled { title: odd.into(), artist: odd.into(), plays: 3 }];
        c.top_albums = c.top_tracks.clone();
        c.shelf_rows = vec![(odd.into(), odd.into(), "<B>".into(), 4)];
        c.chains[1].name = odd.into();
        let opt = options();
        for style in Style::ALL {
            let mixdown = Mixdown::build_styled(&c, Unit::Year, Theme::Light, &sample_art(), style);
            for (i, s) in mixdown.scenes.iter().enumerate() {
                for t in [s.duration_ms / 2, s.duration_ms] {
                    usvg::Tree::from_str(&mixdown.frame_svg(i, t), &opt)
                        .unwrap_or_else(|e| panic!("{}/{}: {e}", mixdown.style, s.id));
                }
            }
        }
    }

    /// A count ends on the figure the report gave, and the token never
    /// reaches a frame.
    #[test]
    fn a_count_lands_on_the_real_figure_and_the_token_is_never_drawn() {
        for (unit, mixdown) in mixdowns() {
            for (i, s) in mixdown.scenes.iter().enumerate() {
                for t in [0, s.duration_ms / 3, s.duration_ms] {
                    let frame = mixdown.frame_svg(i, t);
                    assert!(
                        !frame.contains(COUNT_TOKEN) && !frame.contains(DRAW_TOKEN),
                        "{}/{unit:?}/{} at {t} ms draws a raw token",
                        mixdown.style,
                        s.id
                    );
                }
                for l in &s.layers {
                    match l.draw_len {
                        Some(len) => {
                            assert!(len > 0.0, "{}", s.id);
                            assert_eq!(l.svg.matches(DRAW_TOKEN).count(), 1, "{}", s.id);
                        }
                        None => assert!(!l.svg.contains(DRAW_TOKEN), "{}", s.id),
                    }
                }
                for l in &s.layers {
                    match &l.count {
                        Some(c) => {
                            assert_eq!(l.svg.matches(COUNT_TOKEN).count(), 1, "{}", s.id);
                            assert!(
                                c.end_ms <= s.duration_ms,
                                "{} still counting at its end",
                                s.id
                            );
                        }
                        None => assert!(!l.svg.contains(COUNT_TOKEN), "{}", s.id),
                    }
                }
            }
        }
        let year =
            Mixdown::build(&Card::sample(Unit::Year), Unit::Year, Theme::Dark, &Art::default());
        let vol = year.scenes.iter().position(|s| s.id == "volume").expect("a volume scene");
        assert!(year.frame_svg(vol, year.scenes[vol].duration_ms - 400).contains("21,390"));
    }

    /// Every entrance has finished before the scene starts to leave, so the
    /// moment before the fade shows the whole scene at rest.
    #[test]
    fn every_layer_has_arrived_before_its_scene_fades() {
        for (unit, mixdown) in mixdowns() {
            for s in &mixdown.scenes {
                let settle = s.duration_ms - s.fade_out_ms;
                for (k, l) in s.layers.iter().enumerate() {
                    let tr = &l.tracks;
                    // A loop never settles by design; its entrance must.
                    let last = tr
                        .keys()
                        .map(|k| k.t)
                        .filter(|t| tr.repeat.is_none_or(|r| *t <= r.from_ms))
                        .max()
                        .unwrap_or(0);
                    assert!(
                        last + 600 <= settle,
                        "{unit:?}/{} layer {k} arrives at {last} ms of {settle}",
                        s.id
                    );
                    // A loop (a blinking cursor) is meant to keep moving.
                    if tr.repeat.is_none() {
                        assert_eq!(
                            tr.at(settle).opacity,
                            1.0,
                            "{}/{unit:?}/{} layer {k}",
                            mixdown.style,
                            s.id
                        );
                    }
                }
            }
        }
    }

    /// A layer whose entrance starts after the scene does is not on screen
    /// in the scene's first frame — the check that would have caught a
    /// blinking cursor whose blink track replaced its fade-in.
    #[test]
    fn nothing_that_enters_later_is_there_at_the_start() {
        for (unit, mixdown) in mixdowns() {
            for s in &mixdown.scenes {
                for (k, l) in s.layers.iter().enumerate() {
                    let first = l.tracks.opacity.first();
                    if let Some(key) = first.filter(|key| key.t > 0 && key.v <= 0.001) {
                        assert!(
                            l.tracks.at(0).opacity <= 0.001,
                            "{}/{unit:?}/{} layer {k} is visible before its entrance at {} ms",
                            mixdown.style,
                            s.id,
                            key.t
                        );
                    }
                    // A blink is always in a loop: its keys before the loop
                    // must start hidden unless it is meant to be there at once.
                    if let (Some(r), Some(first)) = (l.tracks.repeat, first) {
                        if r.from_ms > 0 && first.v > 0.001 && first.t > 0 {
                            panic!(
                                "{}/{unit:?}/{} layer {k} loops from {} ms but shows from 0",
                                mixdown.style, s.id, r.from_ms
                            );
                        }
                    }
                }
            }
        }
    }

    /// A held moment produces the same bytes twice — the encoder's cue to
    /// repeat a frame instead of drawing it — and a moving one does not.
    #[test]
    fn a_held_moment_is_the_same_frame_and_a_moving_one_is_not() {
        let mixdown =
            Mixdown::build(&Card::sample(Unit::Year), Unit::Year, Theme::Dark, &Art::default());
        let s = &mixdown.scenes[0];
        let rest = s.duration_ms - s.fade_out_ms - 100;
        assert_eq!(mixdown.frame_svg(0, rest), mixdown.frame_svg(0, rest + 33));
        assert_ne!(mixdown.frame_svg(0, 200), mixdown.frame_svg(0, 233));
    }

    /// A period with nothing in it but a count still tells a mixdown, and one
    /// with no top artist has no scene about one rather than an empty scene.
    #[test]
    fn a_thin_period_drops_scenes_rather_than_drawing_empty_ones() {
        let c = Card { label: "March 2019".into(), plays: 3, ..Default::default() };
        let mixdown = Mixdown::build(&c, Unit::Month, Theme::Dark, &Art::default());
        let ids: Vec<&str> = mixdown.scenes.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["intro", "volume", "outro"]);
        assert_eq!(mixdown.scenes.last().unwrap().fade_out_ms, 0, "the last scene is held");
        let (scene, t) = mixdown.locate(mixdown.duration_ms() + 5000);
        assert_eq!(scene, mixdown.scenes.len() - 1);
        assert_eq!(t, mixdown.scenes[scene].duration_ms);
    }

    /// A styled mixdown of a period with nothing but a count in it is short,
    /// not broken: an intro, the count, a close.
    #[test]
    fn a_thin_period_is_a_short_styled_mixdown() {
        let opt = options();
        let c = Card { label: "March 2019".into(), plays: 3, ..Default::default() };
        for style in Style::ALL {
            let m = Mixdown::build_styled(&c, Unit::Month, Theme::Dark, &Art::default(), style);
            assert!(m.scenes.len() >= 2, "{}", m.style);
            assert_eq!(m.style, style.as_str());
            for (i, s) in m.scenes.iter().enumerate() {
                usvg::Tree::from_str(&m.frame_svg(i, s.duration_ms), &opt)
                    .unwrap_or_else(|e| panic!("{}/{}: {e}", m.style, s.id));
            }
        }
    }

    /// An unknown style is the classic one, the way an unknown theme is dark.
    #[test]
    fn a_style_is_parsed_and_an_unknown_one_is_classic() {
        for style in Style::ALL {
            assert_eq!(Style::parse(Some(style.as_str())), style);
        }
        assert_eq!(Style::parse(Some(" Cassette ")), Style::Cassette);
        assert_eq!(Style::parse(Some("vaporwave")), Style::Classic);
        assert_eq!(Style::parse(None), Style::Classic);
    }

    /// A picture is named in the mixdown exactly when a layer draws it, and an
    /// address that is not a web URL or one of this server's own paths never
    /// reaches a frame.
    #[test]
    fn only_addresses_a_mixdown_may_load_are_drawn() {
        let year =
            Mixdown::build(&Card::sample(Unit::Year), Unit::Year, Theme::Dark, &sample_art());
        assert_eq!(year.art.len(), 3);
        let all: String = (0..year.scenes.len()).map(|i| year.frame_svg(i, 2500)).collect();
        for (href, px) in &year.art {
            assert!(*px >= 100, "{href} is drawn at {px}px");
            assert!(all.contains(&super::super::svg::esc(href)), "{href} is listed but not drawn");
        }

        for bad in [
            "file:///etc/passwd",
            "/etc/passwd",
            "javascript:alert(1)",
            "/api/v1/../x",
            "",
            "//evil.example/x.jpg",
            "https://a b",
        ] {
            assert!(!href_ok(bad), "{bad:?}");
            let art =
                Art { artist: Some(bad.into()), album: Some(bad.into()), track: Some(bad.into()) };
            let s = Mixdown::build(&Card::sample(Unit::Year), Unit::Year, Theme::Dark, &art);
            assert!(s.art.is_empty(), "{bad:?} was accepted");
            assert!(!(0..s.scenes.len()).any(|i| s.frame_svg(i, 2500).contains("<image")));
        }
        assert!(href_ok("/api/v1/art/5"));
        assert!(href_ok("https://coverartarchive.org/release/x/1-500.jpg"));
    }

    /// Writes one PNG per scene (at rest) to `TAPEDECK_CARD_DIR`, because
    /// nothing above can tell that a scene is ugly.
    /// `TAPEDECK_CARD_DIR=/tmp/mixdown cargo test -- --ignored render_the_mixdown`
    #[test]
    #[ignore]
    fn render_the_mixdown_to_look_at() {
        let dir = std::env::var("TAPEDECK_CARD_DIR").expect("set TAPEDECK_CARD_DIR");
        std::fs::create_dir_all(&dir).expect("mkdir");
        let opt = options();
        // `TAPEDECK_MIXDOWN_STYLE=cassette` draws one style only.
        let only = std::env::var("TAPEDECK_MIXDOWN_STYLE").ok();
        for unit in [Unit::Week, Unit::Month, Unit::Year] {
            for (style, theme) in Style::ALL
                .into_iter()
                .flat_map(|s| {
                    let themes: &[Theme] = if s == Style::Classic {
                        &[Theme::Dark, Theme::Light]
                    } else {
                        &[Theme::Dark]
                    };
                    themes.iter().map(move |t| (s, *t))
                })
                .filter(|(s, _)| only.as_deref().is_none_or(|o| o == s.as_str()))
            {
                let mixdown =
                    Mixdown::build_styled(&Card::sample(unit), unit, theme, &Art::default(), style);
                for (i, s) in mixdown.scenes.iter().enumerate() {
                    let svg = mixdown.frame_svg(i, s.duration_ms - s.fade_out_ms - 1);
                    let tree = usvg::Tree::from_str(&svg, &opt).expect("svg");
                    let mut px = tiny_skia::Pixmap::new(WIDTH, HEIGHT).expect("pixmap");
                    resvg::render(&tree, tiny_skia::Transform::identity(), &mut px.as_mut());
                    let path = format!(
                        "{dir}/mixdown-{}-{}-{}-{i}-{}.png",
                        style.as_str(),
                        unit.as_str(),
                        theme.as_str(),
                        s.id
                    );
                    px.save_png(&path).expect("write");
                    println!("{path}");
                }
            }
        }
    }
}
