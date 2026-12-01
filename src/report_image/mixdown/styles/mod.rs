//! The styled mixdowns: the same period told in another look.
//!
//! Four designs, each its own module, sharing this builder. They follow the
//! classic mixdown's rules (`super::scenes`): every figure is the report's own,
//! a scene with nothing to say is left out rather than drawn empty, hours and
//! minutes are a floor whenever a listen had no length, and nothing about a
//! person other than the user is drawn, because a mixdown is made to be
//! shared. What differs is the look: each style carries its own palette and
//! faces (so `theme` does not apply), and its scenes hand over with a wipe or a
//! spreading ground instead of a fade.
//!
//! The geometry is ported from the Claude Design bundle of 2026-12-01
//! (`generator/var_*.py`); every element there with an animation became one
//! layer here, with its origin where the design's `transform-origin` was.

mod cassette;
mod pop;
mod signal;
mod swiss;

use super::super::card::Card;
use super::super::fonts::{ellipsise, width, Face};
use super::super::layout::Unit;
use super::super::svg::{Anchor, Doc};
use super::{Art, Clip, Count, Edge, Layer, Mixdown, Scene, Style, Tracks, FPS, HEIGHT, WIDTH};

pub(super) const W: f32 = WIDTH as f32;
pub(super) const H: f32 = HEIGHT as f32;

/// How a scene's ground arrives over the one before it.
#[derive(Clone, Copy)]
pub(super) enum Ground {
    /// Already there.
    Cut,
    /// Wiped in across the frame from an edge.
    Wipe(Edge),
    /// A disc growing from a point until it covers the frame.
    Spread(f32, f32),
}

pub(super) struct S<'a> {
    pub c: &'a Card,
    pub unit: Unit,
    #[allow(dead_code)]
    pub art: &'a Art,
    covered: bool,
    used: Vec<(String, u32)>,
    /// The colour the frame was left at by the scene before, which the next
    /// scene's ground is drawn over so the hand-over has no seam.
    prev_ground: Option<String>,
}

/// How wide `s` is with `ls` units of tracking between its characters.
pub(super) fn tw(s: &str, face: Face, px: f32, ls: f32) -> f32 {
    let n = s.chars().count() as f32;
    width(s, face, px) + ls * (n - 1.0).max(0.0)
}

/// The largest size up to `max` at which `s` fits `room`, tracking scaled with
/// it, never below 40% of `max` (past that the caller's ellipsis takes over).
pub(super) fn fit(s: &str, face: Face, max: f32, room: f32, ls: f32) -> f32 {
    let w = tw(s, face, max, ls);
    if w <= room {
        max
    } else {
        (max * room / w * 0.985).max(max * 0.4)
    }
}

/// As [`fit`], but allowed to go as small as 15% of `max`: for a headline
/// that is a period's name, which reads better small than cut.
pub(super) fn fit_name(s: &str, face: Face, max: f32, room: f32, ls: f32) -> f32 {
    let w = tw(s, face, max, ls);
    if w <= room {
        max
    } else {
        (max * room / w * 0.985).max(max * 0.15)
    }
}

/// A period's name inside a sentence: "Week of 10 August" is a title, and
/// mid-sentence it is "the week of 10 August". Months and years are names
/// already.
pub(super) fn in_sentence(label: &str) -> String {
    match label.strip_prefix("Week of ") {
        Some(rest) => format!("the week of {rest}"),
        None => label.to_string(),
    }
}

/// `s` cut with an ellipsis to fit `room` at `px`, allowing for tracking.
pub(super) fn clip_text(s: &str, face: Face, px: f32, room: f32, ls: f32) -> String {
    let n = s.chars().count() as f32;
    ellipsise(s, face, px, room - ls * (n - 1.0).max(0.0))
}

/// The box a line of text set at baseline `y` occupies, for a wipe through
/// it. Generous above and below, so no ascender or descender is cut.
pub(super) fn text_box(x: f32, y: f32, w: f32, px: f32, anchor: Anchor) -> [f32; 4] {
    let left = match anchor {
        Anchor::Start => x,
        Anchor::Middle => x - w / 2.0,
        Anchor::End => x - w,
    };
    [left - px * 0.1, y - px * 1.0, w + px * 0.2, px * 1.35]
}

pub(super) fn scene(id: &str, duration_ms: u32, layers: Vec<Layer>) -> Scene {
    // No fade: each scene's ground wipes or spreads over the last one's, and a
    // fade to the background between them would flash it.
    Scene { id: id.to_string(), duration_ms, fade_out_ms: 0, layers }
}

/// `n` with the noun, singular for one.
pub(super) fn count_of(n: i64, one: &str, many: &str) -> String {
    format!("{} {}", super::super::layout::nf(n), if n == 1 { one } else { many })
}

impl<'a> S<'a> {
    fn new(c: &'a Card, unit: Unit, art: &'a Art) -> Self {
        S { c, unit, art, covered: true, used: Vec::new(), prev_ground: None }
    }

    /// One layer, drawn by `draw` into a fresh document.
    pub fn layer(
        &mut self,
        origin: [f32; 2],
        tracks: Tracks,
        draw: impl FnOnce(&mut Doc),
    ) -> Layer {
        let mut d = Doc::new(W, H);
        draw(&mut d);
        self.covered &= d.fully_covered();
        Layer { svg: d.into_fragment(), origin, tracks, count: None, clip: None, draw_len: None }
    }

    /// A layer wiped into view through `bounds` from the edge `from`,
    /// starting at `start`, with any other `tracks` laid over the wipe.
    pub fn wiped(
        &mut self,
        bounds: [f32; 4],
        from: Edge,
        start: u32,
        tracks: Tracks,
        draw: impl FnOnce(&mut Doc),
    ) -> Layer {
        let origin = [bounds[0] + bounds[2] / 2.0, bounds[1] + bounds[3] / 2.0];
        let mut l = self.layer(origin, Tracks::wipe(start).and(tracks), draw);
        l.clip = Some(Clip { bounds, from });
        l
    }

    /// A layer whose one stroke draws itself from `start` over `ms`. `draw`
    /// returns the stroke's length, which `Doc::drawn_line` reports.
    pub fn drawn(
        &mut self,
        origin: [f32; 2],
        start: u32,
        ms: u32,
        draw: impl FnOnce(&mut Doc) -> f32,
    ) -> Layer {
        let mut len = 0.0;
        // Hidden until it starts: a round cap on a stroke of no length is
        // still a dot.
        let tracks = Tracks {
            opacity: vec![super::Key::at(start, 0.0), super::Key::at(start + 60, 1.0)],
            ..Tracks::draw(start, ms)
        };
        let mut l = self.layer(origin, tracks, |d| len = draw(d));
        l.draw_len = Some(len);
        l
    }

    /// A layer carrying `{{dash}}` moved by its own `tracks` (a flow loop):
    /// `draw` returns the `draw_len`.
    pub fn dashed(
        &mut self,
        origin: [f32; 2],
        tracks: Tracks,
        draw: impl FnOnce(&mut Doc) -> f32,
    ) -> Layer {
        let mut len = 0.0;
        let mut l = self.layer(origin, tracks, |d| len = draw(d));
        l.draw_len = Some(len);
        l
    }

    /// A layer whose `{{n}}` counts from 0 to `to` between `start` and `end`.
    pub fn counted(
        &mut self,
        origin: [f32; 2],
        tracks: Tracks,
        to: i64,
        start: u32,
        end: u32,
        draw: impl FnOnce(&mut Doc),
    ) -> Layer {
        let mut l = self.layer(origin, tracks, draw);
        l.count = Some(Count { from: 0, to, start_ms: start, end_ms: end });
        l
    }

    /// A scene's ground: the colour the last scene left, and this one's
    /// arriving over it. The first scene's arrives over nothing.
    pub fn ground(&mut self, colour: &str, how: Ground) -> Vec<Layer> {
        let mut out = Vec::new();
        let prev = self.prev_ground.replace(colour.to_string());
        let arriving = !matches!(how, Ground::Cut) && prev.as_deref().is_some_and(|p| p != colour);
        if let (true, Some(p)) = (arriving, prev.as_deref()) {
            let p = p.to_string();
            out.push(self.layer([0.0, 0.0], Tracks::default(), |d| {
                d.rect(0.0, 0.0, W, H, &p);
            }));
        }
        let colour = colour.to_string();
        out.push(match how {
            _ if !arriving => self.layer([0.0, 0.0], Tracks::default(), |d| {
                d.rect(0.0, 0.0, W, H, &colour);
            }),
            Ground::Wipe(edge) => {
                let mut l = self.layer([W / 2.0, H / 2.0], Tracks::wipe(0), |d| {
                    d.rect(0.0, 0.0, W, H, &colour);
                });
                l.clip = Some(Clip { bounds: [0.0, 0.0, W, H], from: edge });
                l
            }
            Ground::Spread(cx, cy) => self.layer([cx, cy], Tracks::spread(0), |d| {
                d.circle(cx, cy, 2300.0, &colour);
            }),
            Ground::Cut => unreachable!("handled by the guard"),
        });
        out
    }

    /// The unit as a noun: "week", "month", "year".
    pub fn noun(&self) -> &'static str {
        self.unit.as_str()
    }

    /// Minutes of listening. A floor whenever a listen had no length.
    pub fn minutes(&self) -> i64 {
        (self.c.hours * 60.0).round() as i64
    }

    /// The bucket a sub-bar stands for, spelled out: "August", "Tuesday",
    /// "week 3". The report's own labels are abbreviations.
    pub fn bucket_name(&self, i: usize) -> String {
        const MONTHS: [&str; 12] = [
            "January",
            "February",
            "March",
            "April",
            "May",
            "June",
            "July",
            "August",
            "September",
            "October",
            "November",
            "December",
        ];
        const DAYS: [&str; 7] =
            ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"];
        match self.unit {
            Unit::Year => MONTHS.get(i).map(|s| s.to_string()),
            Unit::Week => DAYS.get(i).map(|s| s.to_string()),
            Unit::Month => Some(format!("week {}", i + 1)),
        }
        .unwrap_or_default()
    }

    /// The single-letter-ish label under a sub-bar.
    pub fn bucket_label(&self, i: usize) -> String {
        match self.unit {
            Unit::Year | Unit::Week => {
                self.bucket_name(i).chars().next().map(|c| c.to_string()).unwrap_or_default()
            }
            Unit::Month => format!("W{}", i + 1),
        }
    }

    fn finish(self, style: Style, background: String, scenes: Vec<Scene>) -> Mixdown {
        Mixdown {
            width: WIDTH,
            height: HEIGHT,
            fps: FPS,
            unit: self.unit.as_str().to_string(),
            label: self.c.label.clone(),
            // The styles carry their own palettes; the field says which the
            // classic look would have used, which is the default.
            theme: "dark".to_string(),
            style: style.as_str().to_string(),
            background,
            scenes,
            fully_covered: self.covered,
            art: self.used,
        }
    }
}

pub(super) fn build(c: &Card, unit: Unit, art: &Art, style: Style) -> Mixdown {
    let s = S::new(c, unit, art);
    match style {
        Style::Cassette => cassette::build(s),
        Style::Signal => signal::build(s),
        Style::Swiss => swiss::build(s),
        Style::Pop => pop::build(s),
        // `Mixdown::build_styled` sends the classic look to `scenes`.
        Style::Classic => super::scenes::build(c, unit, super::super::theme::Theme::Dark, art),
    }
}
