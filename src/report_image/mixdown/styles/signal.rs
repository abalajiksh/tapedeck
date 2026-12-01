//! Signal: the period on an oscilloscope.
//!
//! Phosphor traces that draw themselves, a 24-hour polar clock, a spectrum
//! against the period before, the most-used signal path with signal flowing
//! through it, the fingerprint as a radar, and a terminal readout. Space
//! Grotesk over JetBrains Mono, green and amber on near-black.
//!
//! Ported from `generator/var_c.py`. The design's glow is a Gaussian blur,
//! the most expensive thing a Pi can be asked to rasterise thirty times a
//! second; here a glowing stroke is the stroke over a wider copy of itself at
//! a fifth of its opacity, and glowing text is just bright. The scan line the
//! design drifted over every scene at 4% opacity is left out: it made every
//! frame of the video unique for a change nobody can see.

use std::f32::consts::{FRAC_PI_2, PI, TAU};

use super::super::super::card::Card;
use super::super::super::fonts::Face;
use super::super::super::layout::{nf, Unit};
use super::super::super::svg::{Anchor, Doc};
use super::super::{Ease, Edge, Key, Layer, Mixdown, Repeat, Scene, Style, Tracks, COUNT_TOKEN};
use super::{clip_text, count_of, fit, scene, text_box, tw, H, S, W};

const BG: &str = "#06090a";
const GRID: &str = "#10261f";
const PH: &str = "#6dff8a";
const AMB: &str = "#ffb000";
const CYAN: &str = "#5fd4ff";
const DIM: &str = "#7fa395";
const WH: &str = "#e6fff0";

const X: f32 = 80.0;
const ROOM: f32 = 920.0;

fn rise(d: u32) -> Tracks {
    Tracks {
        opacity: vec![Key::at(d, 0.0), Key::at(d + 500, 1.0)],
        dy: vec![Key::at(d, 70.0), Key::at(d + 800, 0.0)],
        ..Default::default()
    }
}

/// `cap`: a peak-hold cap falling onto its bar.
fn cap(d: u32) -> Tracks {
    Tracks {
        opacity: vec![Key::at(d, 0.0), Key::at(d + 150, 1.0)],
        dy: vec![Key::at(d, -700.0), Key::eased(d + 1300, 0.0, Ease::Back)],
        ..Default::default()
    }
}

fn slide(d: u32, from: f32) -> Tracks {
    Tracks { dx: vec![Key::at(d, from), Key::at(d + 900, 0.0)], ..Default::default() }
}

/// A cursor that fades in until `from` and blinks from then on.
///
/// The entrance is part of the same opacity track: laid over a separate
/// fade with `Tracks::and`, the blink's track would replace it, and a track
/// sits at its first key's value before that key, so the cursor would be on
/// screen from the scene's first frame.
fn blink(from: u32) -> Tracks {
    Tracks {
        opacity: vec![
            Key::at(from.saturating_sub(300), 0.0),
            Key::at(from, 1.0),
            Key::eased(from + 500, 1.0, Ease::Linear),
            Key::eased(from + 501, 0.0, Ease::Linear),
            Key::eased(from + 1000, 0.0, Ease::Linear),
        ],
        repeat: Some(Repeat { from_ms: from, period_ms: 1000 }),
        ..Default::default()
    }
}

/// Dashes moving along a path for ever, appearing at `from`.
fn flow(from: u32, period: u32) -> Tracks {
    Tracks {
        opacity: vec![Key::at(from, 0.0), Key::at(from + 1, 1.0)],
        draw: vec![Key::at(from + 1, 0.0), Key::eased(from + 1 + period, 1.0, Ease::Linear)],
        repeat: Some(Repeat { from_ms: from + 1, period_ms: period }),
        ..Default::default()
    }
}

#[allow(clippy::too_many_arguments)]
fn text(
    d: &mut Doc,
    x: f32,
    y: f32,
    s: &str,
    face: Face,
    px: f32,
    fill: &str,
    anchor: Anchor,
    ls: f32,
    op: f32,
) {
    d.text_tracked(x, y, s, face, px, fill, anchor, ls, op);
}

/// The direction of the `i`-th of `n` spokes, from twelve o'clock.
fn spoke(i: usize, n: usize) -> f32 {
    TAU * i as f32 / n as f32 - FRAC_PI_2
}

/// "runs" → "Runs".
fn capitalised(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

/// The persona a fingerprint earns: named for the axis furthest above its
/// usual. Two lines, for the headline.
fn persona(axis: &str) -> (&'static str, &'static str) {
    match axis.to_ascii_lowercase().as_str() {
        "variety" => ("THE CRATE", "DIGGER"),
        "repeat" => ("ON HEAVY", "ROTATION"),
        "discovery" => ("THE", "EXPLORER"),
        "spread" => ("THE ALL-", "ROUNDER"),
        "runs" => ("THE LONG-RUN", "LISTENER"),
        _ => ("OFF THE", "USUAL"),
    }
}

struct Signal<'a> {
    s: S<'a>,
}

impl Signal<'_> {
    fn c(&self) -> Card {
        self.s.c.clone()
    }

    /// A mono label, faded in.
    #[allow(clippy::too_many_arguments)]
    fn label(
        &mut self,
        x: f32,
        y: f32,
        s: &str,
        px: f32,
        fill: &'static str,
        bold: bool,
        anchor: Anchor,
        ls: f32,
        start: u32,
    ) -> Layer {
        let face = if bold { Face::CodeBold } else { Face::Code };
        let s = clip_text(s, face, px, ROOM, ls);
        self.s.layer([x, y], Tracks::fade(start), |d| {
            text(d, x, y, &s, face, px, fill, anchor, ls, 1.0);
        })
    }

    /// A mono line risen into place.
    fn line(
        &mut self,
        y: f32,
        s: &str,
        px: f32,
        fill: &'static str,
        bold: bool,
        start: u32,
    ) -> Layer {
        let face = if bold { Face::CodeBold } else { Face::Code };
        let px = fit(s, face, px, ROOM, 0.0);
        let s = clip_text(s, face, px, ROOM, 0.0);
        self.s.layer([X, y], rise(start), |d| {
            text(d, X, y, &s, face, px, fill, Anchor::Start, 0.0, 1.0);
        })
    }

    /// A Grotesk headline wiped in from the left.
    fn headline(
        &mut self,
        y: f32,
        s: &str,
        max: f32,
        fill: &'static str,
        ls: f32,
        start: u32,
    ) -> Layer {
        let px = fit(s, Face::Grotesk, max, ROOM, ls);
        let ls = ls * px / max;
        let s = clip_text(s, Face::Grotesk, px, ROOM, ls);
        let w = tw(&s, Face::Grotesk, px, ls);
        self.s.wiped(
            text_box(X, y, w, px, Anchor::Start),
            Edge::Left,
            start,
            Tracks::default(),
            |d| {
                text(d, X, y, &s, Face::Grotesk, px, fill, Anchor::Start, ls, 1.0);
            },
        )
    }

    /// A trace that draws itself; a glowing one over a wide faint copy.
    #[allow(clippy::too_many_arguments)]
    fn trace(
        &mut self,
        pts: &[(f32, f32)],
        col: &'static str,
        sw: f32,
        op: f32,
        glow: bool,
        start: u32,
        ms: u32,
    ) -> Vec<Layer> {
        let o = pts.first().map(|p| [p.0, p.1]).unwrap_or([0.0, 0.0]);
        let mut out = Vec::new();
        if glow {
            out.push(self.s.drawn(o, start, ms, |d| d.drawn_poly(pts, col, sw * 3.0, 0.2 * op)));
        }
        out.push(self.s.drawn(o, start, ms, |d| d.drawn_poly(pts, col, sw, op)));
        out
    }

    fn intro(&mut self) -> Scene {
        let c = self.c();
        // The graticule in the background is the ground.
        let mut layers = Vec::new();
        // The signal and an echo of it, across the middle of the screen.
        let a: Vec<(f32, f32)> = (0..=180)
            .map(|i| {
                let x = i as f32 * 6.0;
                let env = (PI * x / W).sin();
                (x, 820.0 + 260.0 * env * (x / 34.0).sin() * (0.6 + 0.4 * (x / 190.0).sin()))
            })
            .collect();
        let b: Vec<(f32, f32)> = (0..=216)
            .map(|i| {
                let x = i as f32 * 5.0;
                (x, 820.0 + 120.0 * (PI * x / W).sin() * (x / 15.0).sin())
            })
            .collect();
        layers.extend(self.trace(&a, PH, 6.0, 1.0, true, 200, 1400));
        layers.extend(self.trace(&b, AMB, 3.0, 0.7, false, 600, 1400));

        layers.push(self.label(
            X,
            240.0,
            "CH1 · TAPEDECK",
            32.0,
            PH,
            true,
            Anchor::Start,
            3.0,
            100,
        ));
        if c.start > 0 && c.end > 0 {
            if let (Some(a), Some(b)) = (c.local(c.start, "%d.%m"), c.local(c.end, "%d.%m")) {
                let span = format!("SPAN {a}—{b}");
                layers.push(self.label(
                    1000.0,
                    240.0,
                    &span,
                    32.0,
                    DIM,
                    true,
                    Anchor::End,
                    0.0,
                    200,
                ));
            }
        }
        layers.push(self.headline(1300.0, "MIXDOWN", 190.0, WH, -4.0, 1300));
        let label = c.label.to_uppercase();
        let px = fit(&label, Face::CodeBold, 140.0, ROOM, 0.0);
        let label = clip_text(&label, Face::CodeBold, px, ROOM, 0.0);
        let w = tw(&label, Face::CodeBold, px, 0.0);
        layers.push(self.s.wiped(
            text_box(X, 1440.0, w, px, Anchor::Start),
            Edge::Left,
            1600,
            Tracks::default(),
            |d| {
                text(d, X, 1440.0, &label, Face::CodeBold, px, PH, Anchor::Start, 0.0, 1.0);
            },
        ));
        let n = format!("{} captured.", count_of(c.plays, "event", "events"));
        layers.push(self.line(1560.0, &n, 36.0, DIM, false, 2000));
        layers.push(self.s.layer([X, 1600.0], blink(2700), |d| {
            d.rect(X, 1600.0, 22.0, 40.0, PH);
        }));
        scene("intro", 4400, layers)
    }

    fn clock(&mut self) -> Option<Scene> {
        let c = self.c();
        if c.clock.len() != 24 {
            return None;
        }
        let peak = c.clock.iter().copied().max().unwrap_or(0);
        if peak <= 0 {
            return None;
        }
        let peak_h = c.clock.iter().position(|v| *v == peak).unwrap_or(0);
        // The graticule in the background is the ground.
        let mut layers = Vec::new();
        layers.push(self.headline(260.0, "YOUR 24-HOUR SIGNAL", 64.0, WH, 0.0, 100));
        let zone = c.timezone.clone().unwrap_or_else(|| "your time".into());
        let sub = format!("scrobbles by hour of day · {zone}");
        layers.push(self.label(X, 320.0, &sub, 30.0, DIM, false, Anchor::Start, 0.0, 300));

        let (cx, cy, r0, reach) = (540.0, 900.0, 150.0, 330.0);
        layers.push(self.s.layer([cx, cy], Tracks::fade(0), |d| {
            for r in [150.0, 270.0, 390.0, 510.0] {
                d.ring(cx, cy, r, GRID, 2.0, 1.0);
            }
        }));
        for (h, v) in c.clock.iter().enumerate() {
            if *v <= 0 {
                continue;
            }
            let a = spoke(h, 24);
            let len = reach * *v as f32 / peak as f32;
            let pts = [
                (cx + r0 * a.cos(), cy + r0 * a.sin()),
                (cx + (r0 + len) * a.cos(), cy + (r0 + len) * a.sin()),
            ];
            let col = if h == peak_h { AMB } else { PH };
            layers.extend(self.trace(&pts, col, 28.0, 1.0, h == peak_h, 300 + 55 * h as u32, 700));
        }
        layers.push(self.s.layer([cx, cy], Tracks::fade(300), |d| {
            for (h, lab) in [(0, "00"), (6, "06"), (12, "12"), (18, "18")] {
                let a = spoke(h, 24);
                let (x, y) = (cx + 500.0 * a.cos(), cy + 500.0 * a.sin() + 12.0);
                text(d, x, y, lab, Face::CodeBold, 32.0, DIM, Anchor::Middle, 0.0, 1.0);
            }
        }));
        let hh = format!("{peak_h:02}:00");
        layers.push(self.s.layer([cx, cy - 16.0], Tracks::slap(1700), |d| {
            text(d, cx, cy + 6.0, &hh, Face::CodeBold, 64.0, AMB, Anchor::Middle, 0.0, 1.0);
        }));
        layers.push(self.label(cx, cy + 50.0, "PEAK", 26.0, DIM, true, Anchor::Middle, 4.0, 1800));

        let word = if peak == 1 { "scrobble" } else { "scrobbles" };
        let line = format!("Peak at {hh} · {COUNT_TOKEN} {word}");
        layers.push(self.s.counted([X, 1530.0], rise(1900), peak, 1900, 2700, |d| {
            text(d, X, 1530.0, &line, Face::CodeBold, 40.0, WH, Anchor::Start, 0.0, 1.0);
        }));
        let (qh, qv) = c
            .clock
            .iter()
            .enumerate()
            .min_by_key(|(h, v)| (**v, *h))
            .map(|(h, v)| (h, *v))
            .unwrap_or((0, 0));
        if qh != peak_h {
            let s = format!("Quietest at {qh:02}:00 · {}", nf(qv));
            layers.push(self.line(1600.0, &s, 40.0, DIM, false, 2100));
        }
        // Midnight is said only when it was busy: half the peak or more.
        if peak_h != 0 && c.clock[0] * 2 >= peak {
            let s = format!("Still {} at midnight.", count_of(c.clock[0], "play", "plays"));
            layers.push(self.line(1670.0, &s, 40.0, DIM, false, 2300));
        }
        Some(scene("clock", 5200, layers))
    }

    fn spectrum(&mut self) -> Option<Scene> {
        let c = self.c();
        let n = c.sub.len();
        let peak = c.sub.iter().copied().max().unwrap_or(0);
        if n < 2 || peak <= 0 {
            return None;
        }
        let prev = c.prev.clone().filter(|p| p.plays > 0);
        // The graticule in the background is the ground.
        let mut layers = Vec::new();
        let head = match &prev {
            Some(p) => {
                format!("SPECTRUM · {} vs {}", c.label.to_uppercase(), p.label.to_uppercase())
            }
            None => format!("SPECTRUM · {}", c.label.to_uppercase()),
        };
        let hpx = fit(&head, Face::CodeBold, 44.0, ROOM, 2.0);
        layers.push(self.label(X, 260.0, &head, hpx, DIM, true, Anchor::Start, 2.0, 100));

        if let Some(p) = &prev {
            let r = c.plays as f64 / p.plays as f64;
            let big = if r >= 1.05 {
                format!("{r:.1}×")
            } else {
                format!("{}%", (r * 100.0).round() as i64)
            };
            let px = fit(&big, Face::Grotesk, 240.0, ROOM, 0.0);
            layers.push(self.s.layer([X, 420.0], Tracks::slap(200), |d| {
                text(d, 70.0, 500.0, &big, Face::Grotesk, px, AMB, Anchor::Start, 0.0, 1.0);
            }));
            let name = super::in_sentence(&p.label);
            layers.push(self.line(
                580.0,
                &format!("the scrobbles of {name}:"),
                36.0,
                WH,
                false,
                500,
            ));
            let line = format!("{} → {COUNT_TOKEN}", nf(p.plays));
            layers.push(self.s.counted([X, 630.0], rise(650), c.plays, 650, 1800, |d| {
                text(d, X, 630.0, &line, Face::CodeBold, 36.0, PH, Anchor::Start, 0.0, 1.0);
            }));
        } else {
            let px = fit(&nf(c.plays), Face::Grotesk, 200.0, ROOM, 0.0);
            layers.push(self.s.counted([X, 440.0], Tracks::slap(200), c.plays, 200, 1400, |d| {
                text(d, 70.0, 500.0, COUNT_TOKEN, Face::Grotesk, px, AMB, Anchor::Start, 0.0, 1.0);
            }));
            layers.push(self.line(
                580.0,
                &format!("scrobbles in {}.", c.label),
                36.0,
                WH,
                false,
                500,
            ));
        }

        let (base, top) = (1480.0, 760.0);
        let ghost: Option<Vec<i64>> =
            prev.as_ref().filter(|p| p.sub.len() == n).map(|p| p.sub.clone());
        let scale = ghost
            .iter()
            .flatten()
            .copied()
            .chain(c.sub.iter().copied())
            .max()
            .unwrap_or(peak)
            .max(1) as f32;
        let span = ROOM - 80.0;
        let gap = span / n as f32 * 0.23;
        let bw = (span - gap * (n as f32 - 1.0)) / n as f32;
        let bx = |i: usize| 90.0 + (bw + gap) * i as f32;
        for (i, v) in c.sub.iter().enumerate() {
            let x = bx(i);
            let h = (base - top) * *v as f32 / scale;
            if *v > 0 {
                layers.push(self.s.layer([x, base], Tracks::stand(700 + 60 * i as u32), |d| {
                    d.rounded_opacity(x, base - h, bw, h, 4.0, PH, 0.85);
                }));
            }
            layers.push(self.s.layer([x, base - h], cap(900 + 60 * i as u32), |d| {
                d.rounded(x - 2.0, base - h - 22.0, bw + 4.0, 10.0, 2.0, AMB);
            }));
        }
        let labels: Vec<String> = (0..n).map(|i| self.s.bucket_label(i)).collect();
        layers.push(self.s.layer([X, base], Tracks::fade(300), |d| {
            for (i, l) in labels.iter().enumerate() {
                let px = fit(l, Face::CodeBold, 30.0, bw + gap, 0.0);
                text(
                    d,
                    bx(i) + bw / 2.0,
                    base + 50.0,
                    l,
                    Face::CodeBold,
                    px,
                    DIM,
                    Anchor::Middle,
                    0.0,
                    1.0,
                );
            }
        }));
        if let (Some(g), Some(p)) = (&ghost, &prev) {
            let pts: Vec<(f32, f32)> = g
                .iter()
                .enumerate()
                .map(|(i, v)| (bx(i) + bw / 2.0, base - (base - top) * *v as f32 / scale))
                .collect();
            layers.extend(self.trace(&pts, CYAN, 5.0, 1.0, false, 1800, 1400));
            let this = format!("■ {}", c.label);
            let that = format!("— {}", p.label);
            let tx = X + tw(&this, Face::CodeBold, 32.0, 0.0) + 60.0;
            layers.push(self.label(X, 1640.0, &this, 32.0, PH, true, Anchor::Start, 0.0, 1800));
            layers.push(self.label(tx, 1640.0, &that, 32.0, CYAN, true, Anchor::Start, 0.0, 1900));
        }
        let at = c.sub.iter().position(|v| *v == peak).unwrap_or(0);
        let name = capitalised(&self.s.bucket_name(at));
        let s = format!("{name} was the loudest band: {}.", nf(peak));
        layers.push(self.line(1720.0, &s, 34.0, WH, false, 2300));
        Some(scene("shape", 5200, layers))
    }

    fn path(&mut self) -> Option<Scene> {
        let c = self.c();
        let top = c.chains.first()?.clone();
        // The graticule in the background is the ground.
        let mut layers = Vec::new();
        let head = format!("SIGNAL PATH · {}", top.name.to_uppercase());
        let hpx = fit(&head, Face::CodeBold, 40.0, ROOM, 2.0);
        layers.push(self.label(X, 250.0, &head, hpx, DIM, true, Anchor::Start, 2.0, 100));
        let minutes = (top.hours * 60.0).round() as i64;
        let px = fit(&format!("{} min", nf(minutes)), Face::Grotesk, 100.0, ROOM, 0.0);
        let line = format!("{COUNT_TOKEN} min");
        layers.push(self.s.counted([X, 360.0], rise(200), minutes, 200, 1500, |d| {
            text(d, X, 360.0, &line, Face::Grotesk, px, WH, Anchor::Start, 0.0, 1.0);
        }));
        let lead = if c.hours_are_a_floor() { "At least " } else { "" };
        let which = if c.chains.len() == 1 { "your only one" } else { "your most-used" };
        let s = format!("{lead}{:.1} hours through one chain — {which}.", top.hours);
        layers.push(self.line(420.0, &s, 30.0, DIM, false, 400));

        // The chain, source first. Past five steps it keeps the first four
        // and the last, which is what the sound came out of.
        let mut steps = top.components.clone();
        if steps.len() > 5 {
            let last = steps.pop();
            steps.truncate(4);
            steps.extend(last);
        }
        let hardest = c.gear.first().cloned();
        let m = steps.len();
        let (bw, bh) = (440.0, 110.0);
        let step_y = if m > 1 { ((1240.0 - 560.0) / (m as f32 - 1.0)).min(200.0) } else { 0.0 };
        let node_y = |k: usize| 560.0 + step_y * k as f32;
        for k in 0..m.saturating_sub(1) {
            let (y1, y2) = (node_y(k) + bh / 2.0, node_y(k + 1) - bh / 2.0);
            let pts = [(540.0, y1), (540.0, y2)];
            layers.push(self.s.drawn([540.0, y1], 500 + 250 * k as u32, 600, |d| {
                d.drawn_poly(&pts, GRID, 8.0, 1.0)
            }));
            let from = 1400 + 150 * k as u32;
            layers.push(self.s.dashed([540.0, y1], flow(from, 900), |d| {
                d.flow_poly(&pts, PH, 8.0, 1.0, 10.0, 30.0)
            }));
        }
        for (k, (name, kind)) in steps.iter().enumerate() {
            let y = node_y(k);
            let hot = hardest.as_ref().is_some_and(|g| g.0 == *name);
            let stroke = if hot { AMB } else { PH };
            let npx = fit(name, Face::Grotesk, 46.0, bw - 40.0, 0.0);
            let name = clip_text(name, Face::Grotesk, npx, bw - 40.0, 0.0);
            let kind = kind.to_uppercase();
            let (l, r, t, b) = (540.0 - bw / 2.0, 540.0 + bw / 2.0, y - bh / 2.0, y + bh / 2.0);
            layers.push(self.s.layer([540.0, y], Tracks::slap(400 + 230 * k as u32), |d| {
                d.rounded(l, t, bw, bh, 16.0, BG);
                d.poly(&[(l, t), (r, t), (r, b), (l, b)], true, None, Some((stroke, 3.0)));
                text(d, 540.0, y + 8.0, &name, Face::Grotesk, npx, WH, Anchor::Middle, 0.0, 1.0);
                text(
                    d,
                    540.0,
                    y + 40.0,
                    &kind,
                    Face::CodeBold,
                    22.0,
                    DIM,
                    Anchor::Middle,
                    4.0,
                    1.0,
                );
            }));
            // The hardest-working piece is named under the last box only:
            // anywhere else the line would sit on the next edge.
            if hot && k + 1 == m {
                let h = hardest.as_ref().map(|g| g.2).unwrap_or(0.0);
                let s = format!("{h:.1} h — your hardest-working piece");
                layers.push(self.label(
                    540.0,
                    b + 40.0,
                    &s,
                    26.0,
                    AMB,
                    true,
                    Anchor::Middle,
                    0.0,
                    1900,
                ));
            }
        }

        let others: Vec<_> = c.chains.iter().skip(1).take(4).cloned().collect();
        if let Some(most) = others.first().map(|o| o.hours).filter(|h| *h > 0.0) {
            layers.push(self.label(
                X,
                1420.0,
                "THE OTHER PATHS",
                32.0,
                DIM,
                true,
                Anchor::Start,
                3.0,
                1900,
            ));
            for (i, o) in others.iter().enumerate() {
                let y = 1490.0 + 80.0 * i as f32;
                let name = clip_text(&o.name, Face::Code, 34.0, 340.0, 0.0);
                let hrs = format!("{:.1} h", o.hours);
                let w = (380.0 * (o.hours / most) as f32).max(4.0);
                layers.push(self.s.layer([X, y], Tracks::fade(2000 + 100 * i as u32), |d| {
                    text(d, X, y + 12.0, &name, Face::Code, 34.0, WH, Anchor::Start, 0.0, 1.0);
                }));
                layers.push(self.s.layer([440.0, y], Tracks::rule(2050 + 100 * i as u32), |d| {
                    d.rounded(440.0, y - 16.0, w, 30.0, 4.0, CYAN);
                }));
                layers.push(self.label(
                    1000.0,
                    y + 12.0,
                    &hrs,
                    34.0,
                    CYAN,
                    true,
                    Anchor::End,
                    0.0,
                    2200 + 100 * i as u32,
                ));
            }
        }
        Some(scene("path", 5600, layers))
    }

    fn fingerprint(&mut self) -> Option<Scene> {
        let c = self.c();
        // One period is not a habit: with no baseline there is nothing to
        // compare against, so no scene.
        let f = c.fingerprint.clone().filter(|f| f.usual_periods >= 2 && f.axes.len() >= 3)?;
        let k = f.axes.len();
        let unit = self.s.noun();
        // The graticule in the background is the ground.
        let mut layers = Vec::new();
        layers.push(self.headline(260.0, "FINGERPRINT", 80.0, WH, 0.0, 100));
        let sub = format!("this {unit} vs your usual {unit}");
        layers.push(self.label(X, 320.0, &sub, 32.0, DIM, false, Anchor::Start, 0.0, 300));

        let ratio = |i: usize| if f.usual[i] > 0.0 { f.you[i] / f.usual[i] } else { 1.0 };
        let best = (0..k).max_by(|a, b| ratio(*a).total_cmp(&ratio(*b))).unwrap_or(0);
        let lifted = ratio(best) >= 1.3;
        let (cx, cy, rr) = (540.0, 860.0, 360.0);
        let at = |i: usize, v: f64| {
            let a = spoke(i, k);
            let r = rr * (v as f32).clamp(0.04, 1.0);
            (cx + r * a.cos(), cy + r * a.sin())
        };
        layers.push(self.s.layer([cx, cy], Tracks::fade(0), |d| {
            for frac in [0.25, 0.5, 0.75, 1.0] {
                let ring: Vec<(f32, f32)> = (0..k).map(|i| at(i, frac)).collect();
                d.poly(&ring, true, None, Some((GRID, 2.0)));
            }
            for i in 0..k {
                let (x, y) = at(i, 1.0);
                d.line(cx, cy, x, y, GRID, 2.0);
            }
        }));
        let axes = f.axes.clone();
        layers.push(self.s.layer([cx, cy], Tracks::fade(300), |d| {
            for (i, ax) in axes.iter().enumerate() {
                let a = spoke(i, k);
                let (lx, ly) = (cx + (rr + 70.0) * a.cos(), cy + (rr + 70.0) * a.sin() + 12.0);
                let fill = if lifted && i == best { AMB } else { DIM };
                text(
                    d,
                    lx,
                    ly,
                    &ax.to_uppercase(),
                    Face::CodeBold,
                    28.0,
                    fill,
                    Anchor::Middle,
                    2.0,
                    1.0,
                );
            }
        }));
        let mut usual: Vec<(f32, f32)> = (0..k).map(|i| at(i, f.usual[i])).collect();
        let mut you: Vec<(f32, f32)> = (0..k).map(|i| at(i, f.you[i])).collect();
        usual.push(usual[0]);
        you.push(you[0]);
        layers.extend(self.trace(&usual, CYAN, 4.0, 1.0, false, 500, 1400));
        let area = you.clone();
        layers.push(self.s.layer([cx, cy], Tracks::fade(1700), |d| {
            d.poly(&area, true, Some((AMB, 0.18)), None);
        }));
        layers.extend(self.trace(&you, AMB, 6.0, 1.0, true, 1100, 1400));
        layers.push(self.label(X, 1380.0, "— usual", 30.0, CYAN, true, Anchor::Start, 0.0, 700));
        let this = format!("— {}", c.label);
        layers.push(self.label(300.0, 1380.0, &this, 30.0, AMB, true, Anchor::Start, 0.0, 1200));

        let (l1, l2) = if lifted { persona(&f.axes[best]) } else { ("MUCH AS", "USUAL") };
        let px =
            fit(l1, Face::Grotesk, 120.0, ROOM, 0.0).min(fit(l2, Face::Grotesk, 120.0, ROOM, 0.0));
        layers.push(self.s.layer([X, 1530.0], slide(2000, -1300.0), |d| {
            text(d, 76.0, 1530.0, l1, Face::Grotesk, px, AMB, Anchor::Start, 0.0, 1.0);
        }));
        layers.push(self.s.layer([X, 1650.0], slide(2150, 1300.0), |d| {
            text(d, 76.0, 1650.0, l2, Face::Grotesk, px, AMB, Anchor::Start, 0.0, 1.0);
        }));
        let first = if lifted {
            format!(
                "{} +{:.0}% over your usual {unit}.",
                capitalised(&f.axes[best]),
                (ratio(best) - 1.0) * 100.0
            )
        } else {
            format!("Every axis within 30% of your usual {unit}.")
        };
        layers.push(self.line(1740.0, &first, 32.0, WH, true, 2600));
        let low = (0..k).filter(|i| *i != best).min_by(|a, b| ratio(*a).total_cmp(&ratio(*b)));
        if let Some(i) = low.filter(|i| ratio(*i) <= 0.9) {
            let s =
                format!("{} {:.0}% under it.", capitalised(&f.axes[i]), (1.0 - ratio(i)) * 100.0);
            layers.push(self.line(1790.0, &s, 32.0, DIM, false, 2750));
        }
        Some(scene("fingerprint", 5800, layers))
    }

    fn readout(&mut self) -> Scene {
        let c = self.c();
        // The graticule in the background is the ground.
        let mut layers = Vec::new();
        let slug: String = c.label.to_lowercase().split_whitespace().collect::<Vec<_>>().join("-");
        let prompt = format!("> tapedeck mixdown --{} {slug}", self.s.noun());
        let plus = if c.hours_are_a_floor() { "+" } else { "" };
        let mut rows: Vec<(&str, String)> = vec![("scrobbles", nf(c.plays))];
        let min = self.s.minutes();
        if min > 0 {
            rows.push(("minutes", format!("{}{plus}", nf(min))));
        }
        for (k, v) in [("artists", c.artists), ("albums", c.albums), ("tracks", c.tracks)] {
            if v > 0 {
                rows.push((k, nf(v)));
            }
        }
        if self.s.unit == Unit::Year && c.new_artists > 0 {
            rows.push(("new artists", nf(c.new_artists)));
        }
        if let Some(a) = &c.top_artist {
            rows.push(("top artist", a.name.clone()));
        }
        if let Some(t) = &c.top_track {
            rows.push(("top track", t.title.clone()));
        }
        if let Some(ch) = &c.top_chain {
            rows.push(("top chain", ch.clone()));
        }
        if c.sides > 0 {
            rows.push(("sides", nf(c.sides)));
        }
        if let Some(m) = c.milestones.first() {
            rows.push(("milestone", m.clone()));
        }
        rows.truncate(11);

        let y0 = 380.0;
        let prompt = clip_text(&prompt, Face::CodeBold, 38.0, ROOM, 0.0);
        let pw = tw(&prompt, Face::CodeBold, 38.0, 0.0);
        layers.push(self.s.wiped(
            text_box(X, y0, pw, 38.0, Anchor::Start),
            Edge::Left,
            200,
            Tracks::default(),
            |d| {
                text(d, X, y0, &prompt, Face::CodeBold, 38.0, PH, Anchor::Start, 0.0, 1.0);
            },
        ));
        let mut y = y0 + 132.0;
        for (i, (key, val)) in rows.iter().enumerate() {
            let k = i as u32 + 1;
            let kw = tw(key, Face::Code, 38.0, 0.0);
            let val = clip_text(val, Face::CodeBold, 38.0, ROOM - kw - 80.0, 0.0);
            let vw = tw(&val, Face::CodeBold, 38.0, 0.0);
            let yy = y;
            layers.push(self.s.wiped(
                text_box(X, yy, kw, 38.0, Anchor::Start),
                Edge::Left,
                500 + 170 * k,
                Tracks::default(),
                |d| {
                    text(d, X, yy, key, Face::Code, 38.0, DIM, Anchor::Start, 0.0, 1.0);
                },
            ));
            let (x1, x2) = (X + kw + 14.0, 1000.0 - vw - 14.0);
            if x2 > x1 + 10.0 {
                let pts = [(x1, yy - 10.0), (x2, yy - 10.0)];
                layers.push(
                    self.s.drawn([x1, yy], 600 + 170 * k, 700, |d| {
                        d.drawn_poly(&pts, GRID, 4.0, 1.0)
                    }),
                );
            }
            layers.push(self.s.layer([1000.0, yy], Tracks::fade(700 + 170 * k), |d| {
                text(d, 1000.0, yy, &val, Face::CodeBold, 38.0, WH, Anchor::End, 0.0, 1.0);
            }));
            y += 92.0;
        }
        let end = 700 + 170 * (rows.len() as u32 + 1);
        layers.push(self.label(X, y + 10.0, "> EOF", 38.0, PH, true, Anchor::Start, 0.0, end));
        let cy = y;
        layers.push(self.s.layer([220.0, cy], blink(end + 300), |d| {
            d.rect(220.0, cy - 22.0, 22.0, 40.0, PH);
        }));
        // A trace running along the bottom for as long as the end is held.
        let wave: Vec<(f32, f32)> = (0..=250)
            .map(|i| {
                let x = -200.0 + 6.0 * i as f32;
                (x, 1760.0 + 60.0 * (x / 24.0).sin() * (x / 300.0).sin())
            })
            .collect();
        layers.push(self.s.dashed([540.0, 1760.0], flow(300, 600), |d| {
            d.flow_poly(&wave, PH, 4.0, 0.6, 14.0, 6.0)
        }));
        scene("outro", end.max(4000) + 3200, layers)
    }
}

pub(super) fn build(s: S<'_>) -> Mixdown {
    let mut b = Signal { s };
    let mut scenes = vec![b.intro()];
    scenes.extend(b.clock());
    scenes.extend(b.spectrum());
    scenes.extend(b.path());
    scenes.extend(b.fingerprint());
    scenes.push(b.readout());

    // The scope's graticule, under every scene.
    let mut d = Doc::new(W, H);
    d.rect(0.0, 0.0, W, H, BG);
    let mut x = 0.0;
    while x <= W {
        d.rect(x - 1.0, 0.0, 2.0, H, GRID);
        x += 120.0;
    }
    let mut y = 0.0;
    while y <= H {
        d.rect(0.0, y - 1.0, W, 2.0, GRID);
        y += 120.0;
    }
    let background = d.into_fragment();
    b.s.finish(Style::Signal, background, scenes)
}
