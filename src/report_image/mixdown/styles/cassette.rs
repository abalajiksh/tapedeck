//! Cassette: a period wound onto a tape.
//!
//! Spinning reels, a minute counter, VU levels, the shelf's turntable, the
//! crush on an index card, and a J-card to finish. Bebas Neue over Space Mono,
//! on warm brown, cream, teal and orange.
//!
//! Ported from `generator/var_b.py`. Two deliberate departures from it: the
//! intro's tape label is set in its own band above the reel window (the
//! design's title ran into the reels and its `C-90`), and every headline is
//! fitted to the frame (the design's ran off it whenever the fonts fell back).

use super::super::super::fonts::Face;
use super::super::super::layout::{nf, Unit};
use super::super::super::svg::{Anchor, Doc};
use super::super::{Ease, Edge, Key, Layer, Mixdown, Repeat, Scene, Style, Tracks, COUNT_TOKEN};
use super::{clip_text, count_of, fit, scene, text_box, tw, Ground, H, S, W};

const BG: &str = "#2b2019";
const LABEL: &str = "#f2e6cc";
const ORANGE: &str = "#ec7a2f";
const TEAL: &str = "#2f8f8a";
const MUST: &str = "#e7b53c";
const SHELL: &str = "#3d2f25";
/// The shell's raised foot, the design's `brightness(1.25)` worked out.
const SHELL_LIT: &str = "#4c3b2e";
const DEEP: &str = "#1d4a47";
const WINDOW: &str = "#1a1411";
const TAPE: &str = "#5b4434";
const REEL: &str = "#cbbd9f";
const COUNTER: &str = "#120d0a";
const REC: &str = "#ff3b2f";
const ARM: &str = "#c9c2b3";
const VINYL: &str = "#0f0f0f";
const GROOVE: &str = "#262626";
/// White at 12% over the vinyl: the light catching the grooves.
const GLARE: &str = "#2d2d2d";
const RULED: &str = "#d5c6a6";

/// The left margin almost everything hangs from, and the room right of it.
const X: f32 = 90.0;
const ROOM: f32 = 900.0;

// ── Motion, as the design's CSS classes ──

/// `rise`: up 70 px while fading in.
fn rise(d: u32) -> Tracks {
    Tracks {
        opacity: vec![Key::at(d, 0.0), Key::at(d + 500, 1.0)],
        dy: vec![Key::at(d, 70.0), Key::at(d + 800, 0.0)],
        ..Default::default()
    }
}

/// `drop`: falls in from above and overshoots.
fn drop(d: u32) -> Tracks {
    Tracks {
        opacity: vec![Key::at(d, 0.0), Key::at(d + 200, 1.0)],
        dy: vec![Key::at(d, -900.0), Key::eased(d + 900, 0.0, Ease::Back)],
        ..Default::default()
    }
}

/// `slidel` / `slider`: in from off the frame on one side.
fn slide(d: u32, from: f32) -> Tracks {
    Tracks { dx: vec![Key::at(d, from), Key::at(d + 900, 0.0)], ..Default::default() }
}

/// `blink`: on for half a second, off for half, forever.
fn blink() -> Tracks {
    Tracks {
        opacity: vec![
            Key::at(0, 1.0),
            Key::eased(500, 1.0, Ease::Linear),
            Key::eased(501, 0.0, Ease::Linear),
            Key::eased(1000, 0.0, Ease::Linear),
        ],
        repeat: Some(Repeat { from_ms: 0, period_ms: 1000 }),
        ..Default::default()
    }
}

// ── Drawing ──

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

/// A reel: hub, six spokes, the wound tape.
fn reel(d: &mut Doc, cx: f32, cy: f32, r: f32) {
    d.circle(cx, cy, r, LABEL).circle(cx, cy, r * 0.78, REEL);
    for k in 0..6 {
        let a = std::f32::consts::PI * k as f32 / 3.0;
        let (c, s) = (a.cos(), a.sin());
        d.line(
            cx + r * 0.28 * c,
            cy + r * 0.28 * s,
            cx + r * 0.62 * c,
            cy + r * 0.62 * s,
            BG,
            r * 0.14,
        );
    }
    d.circle(cx, cy, r * 0.22, BG);
}

/// Greedy word wrap into at most `lines` lines of `room`; the last line takes
/// the rest and is cut with an ellipsis.
fn wrap(s: &str, face: Face, px: f32, room: f32, lines: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    let words: Vec<&str> = s.split_whitespace().collect();
    for (i, w) in words.iter().enumerate() {
        let next = if cur.is_empty() { w.to_string() } else { format!("{cur} {w}") };
        if tw(&next, face, px, 0.0) <= room || cur.is_empty() {
            cur = next;
        } else {
            out.push(std::mem::take(&mut cur));
            if out.len() == lines - 1 {
                cur = words[i..].join(" ");
                break;
            }
            cur = w.to_string();
        }
    }
    if !cur.is_empty() {
        out.push(clip_text(&cur, face, px, room, 0.0));
    }
    out
}

struct Cassette<'a> {
    s: S<'a>,
}

impl Cassette<'_> {
    /// A small tracked heading in Space Mono, faded in.
    fn eyebrow(&mut self, s: &str, fill: &'static str, start: u32) -> Layer {
        let px = 36.0;
        let s = clip_text(s, Face::MonoBold, px, ROOM, 3.0);
        self.s.layer([X, 300.0], Tracks::fade(start), |d| {
            text(d, X, 300.0, &s, Face::MonoBold, px, fill, Anchor::Start, 3.0, 1.0);
        })
    }

    /// One line of Space Mono, risen into place.
    #[allow(clippy::too_many_arguments)]
    fn mono(
        &mut self,
        y: f32,
        s: &str,
        px: f32,
        bold: bool,
        fill: &'static str,
        op: f32,
        start: u32,
    ) -> Layer {
        let face = if bold { Face::MonoBold } else { Face::Mono };
        let s = clip_text(s, face, px, ROOM, 0.0);
        self.s.layer([X, y], rise(start), |d| {
            text(d, X, y, &s, face, px, fill, Anchor::Start, 0.0, op);
        })
    }

    /// A Bebas headline wiped in from the left, fitted to the frame.
    fn headline(
        &mut self,
        y: f32,
        s: &str,
        max: f32,
        fill: &'static str,
        ls: f32,
        start: u32,
    ) -> Layer {
        let px = fit(s, Face::Bebas, max, ROOM, ls);
        let ls = ls * px / max;
        let s = clip_text(s, Face::Bebas, px, ROOM, ls);
        let w = tw(&s, Face::Bebas, px, ls);
        let bounds = text_box(X, y, w, px, Anchor::Start);
        self.s.wiped(bounds, Edge::Left, start, Tracks::default(), |d| {
            text(d, X, y, &s, Face::Bebas, px, fill, Anchor::Start, ls, 1.0);
        })
    }

    fn intro(&mut self) -> Scene {
        let c = self.s.c;
        let mut layers = self.s.ground(BG, Ground::Cut);
        layers.push(self.eyebrow("TAPEDECK · SIDE A", LABEL, 100));
        layers.push(self.s.layer([955.0, 302.0], Tracks::default(), |d| {
            text(d, 955.0, 302.0, "REC", Face::MonoBold, 34.0, REC, Anchor::End, 0.0, 1.0);
        }));
        layers.push(self.s.layer([980.0, 290.0], blink(), |d| {
            d.circle(980.0, 290.0, 14.0, REC);
        }));

        // The cassette. The label's title has a band of its own above the reel
        // window, and is fitted beside the `C-90` rather than run into it.
        let (x, y, w, h) = (90.0_f32, 520.0_f32, 900.0_f32, 570.0_f32);
        let side = "C-90";
        let side_px = 34.0;
        let side_w = tw(side, Face::MonoBold, side_px, 0.0);
        let title = format!("MIXDOWN {}", c.label.to_uppercase());
        let title_room = (w - 152.0) - side_w - 28.0;
        let title_px = fit(&title, Face::Bebas, 76.0, title_room, 2.0);
        let title = clip_text(&title, Face::Bebas, title_px, title_room, 2.0);
        let win_y = y + 140.0;
        let (rl, rr, ry) = (x + w * 0.33, x + w * 0.67, win_y + 52.0);
        layers.push(self.s.layer([x + w / 2.0, y + h / 2.0], drop(250), |d| {
            d.rounded(x, y, w, h, 34.0, SHELL);
            d.rounded(x + 40.0, y + 36.0, w - 80.0, h * 0.62, 18.0, LABEL);
            for (k, col) in [ORANGE, MUST, TEAL].iter().enumerate() {
                d.rect(x + 40.0, y + 264.0 + 24.0 * k as f32, w - 80.0, 24.0, col);
            }
            text(
                d,
                x + 76.0,
                y + 118.0,
                &title,
                Face::Bebas,
                title_px,
                BG,
                Anchor::Start,
                2.0,
                1.0,
            );
            text(
                d,
                x + w - 76.0,
                y + 112.0,
                side,
                Face::MonoBold,
                side_px,
                BG,
                Anchor::End,
                0.0,
                1.0,
            );
            d.rounded(x + w * 0.27, win_y, w * 0.46, 104.0, 52.0, WINDOW);
            d.line(rl, ry, rr, ry, TAPE, 40.0);
            d.poly(
                &[
                    (x + w * 0.2, y + h),
                    (x + w * 0.26, y + h - 90.0),
                    (x + w * 0.74, y + h - 90.0),
                    (x + w * 0.8, y + h),
                ],
                true,
                Some((SHELL_LIT, 1.0)),
                None,
            );
            for hx in [0.30, 0.44, 0.56, 0.70] {
                d.circle(x + w * hx, y + h - 42.0, 13.0, WINDOW);
            }
        }));
        // The reels fall with the shell, then turn once it has landed: a loop
        // wraps every track of its layer, so the fall has to be over first.
        for cx in [rl, rr] {
            layers.push(self.s.layer([cx, ry], drop(250).and(Tracks::spin(1150, 2400)), |d| {
                reel(d, cx, ry, 46.0);
            }));
        }

        layers.push(self.headline(1380.0, "PRESS PLAY", 180.0, LABEL, 4.0, 1000));
        let sub = format!("{}, wound onto one tape.", count_of(c.plays, "scrobble", "scrobbles"));
        layers.push(self.mono(1470.0, &sub, 34.0, false, LABEL, 1.0, 1400));
        for (k, col) in [ORANGE, MUST, TEAL].iter().enumerate() {
            let yy = 1700.0 + 46.0 * k as f32;
            layers.push(self.s.layer([0.0, yy], Tracks::rule(1300 + 120 * k as u32), |d| {
                d.rect(0.0, yy, W, 46.0, col);
            }));
        }
        scene("intro", 4400, layers)
    }

    fn minutes(&mut self) -> Option<Scene> {
        let c = self.s.c;
        let minutes = self.s.minutes();
        if minutes <= 0 {
            return None;
        }
        let floor = c.hours_are_a_floor();
        let mut layers = self.s.ground(LABEL, Ground::Wipe(Edge::Bottom));
        let head = if floor { "AT LEAST THIS MANY MINUTES" } else { "MINUTES ON THE COUNTER" };
        layers.push(self.eyebrow(head, BG, 200));

        layers.push(self.s.layer([540.0, 520.0], Tracks::slap(250), |d| {
            d.rounded(90.0, 360.0, 900.0, 320.0, 28.0, BG);
            d.rounded(120.0, 390.0, 840.0, 260.0, 16.0, COUNTER);
        }));
        let px = fit(&nf(minutes), Face::Bebas, 250.0, 800.0, 8.0);
        let ls = 8.0 * px / 250.0;
        layers.push(self.s.counted([540.0, 610.0], Tracks::fade(400), minutes, 400, 1800, |d| {
            text(d, 540.0, 610.0, COUNT_TOKEN, Face::Bebas, px, MUST, Anchor::Middle, ls, 1.0);
        }));
        // The counter's wheels, over the digits.
        layers.push(self.s.layer([540.0, 520.0], Tracks::slap(250), |d| {
            for k in 1..7 {
                let lx = 120.0 + 120.0 * k as f32;
                d.rect(lx - 1.5, 390.0, 3.0, 260.0, BG);
            }
        }));

        let tapes = (minutes + 89) / 90;
        let lead = if floor { "At least enough" } else { "Enough" };
        if tapes == 1 {
            layers.push(self.mono(
                790.0,
                &format!("{lead} to fill a C90."),
                40.0,
                true,
                BG,
                1.0,
                1800,
            ));
        } else {
            let s = format!("{lead} to fill {} C90s,", nf(tapes));
            layers.push(self.mono(790.0, &s, 40.0, true, BG, 1.0, 1800));
            layers.push(self.mono(845.0, "back to back.", 40.0, true, BG, 1.0, 1950));
        }

        // Against the period before, when there was one with hours in it.
        if let Some(prev) = c.prev.as_ref().filter(|p| p.hours > 0.0 && !p.label.is_empty()) {
            let r = c.hours / prev.hours;
            let name = prev.label.to_uppercase();
            let s = if r >= 1.05 {
                format!("{:.1}× THE {name} TAPE", r)
            } else {
                format!("{}% OF THE {name} TAPE", (r * 100.0).round() as i64)
            };
            layers.push(self.headline(990.0, &s, 92.0, ORANGE, 2.0, 2300));
        }

        // Tapes piling up.
        let cols = [ORANGE, TEAL, MUST, SHELL, ORANGE, TEAL, MUST, SHELL];
        let tilt = [-3.0, 4.0, -2.0, 5.0, -4.0, 2.0, -5.0, 3.0];
        for k in 0..8 {
            let cx = 540.0 + ((k % 3) as f32 - 1.0) * 30.0;
            let cy = 1720.0 - 92.0 * k as f32;
            let (col, deg) = (cols[k], tilt[k]);
            layers.push(self.s.layer([cx, cy], drop(900 + 160 * k as u32), |d| {
                d.group(cx, cy, deg, 0.0, 0.0);
                d.rounded(-280.0, -42.0, 560.0, 84.0, 14.0, col);
                d.rounded(-230.0, -28.0, 460.0, 34.0, 6.0, LABEL);
                d.circle(-80.0, 20.0, 12.0, BG).circle(80.0, 20.0, 12.0, BG);
                d.end_group();
            }));
        }
        Some(scene("volume", 4800, layers))
    }

    fn levels(&mut self) -> Option<Scene> {
        let c = self.s.c;
        let peak = c.sub.iter().copied().max().unwrap_or(0);
        if c.sub.len() < 2 || peak <= 0 {
            return None;
        }
        let peak_at = c.sub.iter().position(|v| *v == peak).unwrap_or(0);
        let mut layers = self.s.ground(BG, Ground::Cut);
        let head = match self.s.unit {
            Unit::Year => "LEVELS, MONTH BY MONTH",
            Unit::Month => "LEVELS, WEEK BY WEEK",
            Unit::Week => "LEVELS, DAY BY DAY",
        };
        layers.push(self.eyebrow(head, LABEL, 100));

        const ROWS: usize = 18;
        let n = c.sub.len();
        let gap = 15.0;
        let cw = (ROOM - gap * (n as f32 - 1.0)) / n as f32;
        let col_x = |i: usize| X + (cw + gap) * i as f32;
        let led_y = |k: usize| 1450.0 - 52.0 * k as f32;
        layers.push(self.s.layer([X, 1450.0], Tracks::fade(100), |d| {
            for i in 0..n {
                for k in 0..ROWS {
                    d.rounded_opacity(col_x(i), led_y(k), cw, 42.0, 6.0, LABEL, 0.07);
                }
            }
        }));
        for (i, v) in c.sub.iter().enumerate() {
            let lit = ((ROWS as f32) * *v as f32 / peak as f32).round() as usize;
            if lit == 0 {
                continue;
            }
            let x = col_x(i);
            let start = 300 + 60 * i as u32;
            let mut l = self.s.layer([x, 1492.0], Tracks::default(), |d| {
                for k in 0..lit {
                    let col = if k < 11 {
                        TEAL
                    } else if k < 15 {
                        MUST
                    } else {
                        ORANGE
                    };
                    d.rounded(x, led_y(k), cw, 42.0, 6.0, col);
                }
            });
            // Lit from the bottom, one LED at a time.
            let top = led_y(lit - 1);
            l.clip =
                Some(super::super::Clip { bounds: [x, top, cw, 1492.0 - top], from: Edge::Bottom });
            l.tracks.reveal =
                vec![Key::at(start, 0.0), Key::eased(start + 45 * lit as u32, 1.0, Ease::Linear)];
            layers.push(l);
        }
        let labels: Vec<String> = (0..n).map(|i| self.s.bucket_label(i)).collect();
        layers.push(self.s.layer([X, 1550.0], Tracks::fade(300), |d| {
            for (i, lab) in labels.iter().enumerate() {
                let fill = if i == peak_at { ORANGE } else { LABEL };
                let px = fit(lab, Face::MonoBold, 34.0, cw, 0.0);
                text(
                    d,
                    col_x(i) + cw / 2.0,
                    1550.0,
                    lab,
                    Face::MonoBold,
                    px,
                    fill,
                    Anchor::Middle,
                    0.0,
                    1.0,
                );
            }
        }));

        let name = self.s.bucket_name(peak_at);
        layers.push(self.headline(
            1700.0,
            &format!("{} HIT THE RED", name.to_uppercase()),
            112.0,
            ORANGE,
            2.0,
            1900,
        ));
        let word = if peak == 1 { "scrobble" } else { "scrobbles" };
        // At most "1,234,567 scrobbles in September." — well inside the frame.
        let line = format!("{COUNT_TOKEN} {word} in {name}.");
        layers.push(self.s.counted([X, 1770.0], rise(2100), peak, 1900, 2800, |d| {
            text(d, X, 1770.0, &line, Face::Mono, 34.0, LABEL, Anchor::Start, 0.0, 1.0);
        }));
        // The quietest bucket that was not silent, when there is one besides
        // the peak.
        let quiet = c
            .sub
            .iter()
            .enumerate()
            .filter(|(i, v)| **v > 0 && *i != peak_at)
            .min_by_key(|(i, v)| (**v, *i));
        if let Some((qi, qv)) = quiet {
            let s = format!("Quietest: {}, {}.", self.s.bucket_name(qi), nf(*qv));
            layers.push(self.mono(1820.0, &s, 34.0, false, LABEL, 0.7, 2300));
        }
        Some(scene("shape", 5200, layers))
    }

    fn shelf(&mut self) -> Option<Scene> {
        let c = self.s.c;
        let first = c.shelf_rows.first()?.clone();
        if c.sides <= 0 {
            return None;
        }
        let mut layers = self.s.ground(DEEP, Ground::Spread(540.0, 900.0));
        layers.push(self.headline(360.0, "OFF THE SHELF", 150.0, LABEL, 3.0, 200));
        let word = if c.sides == 1 { "side" } else { "sides" };
        let line = format!("{COUNT_TOKEN} {word} played on the turntable");
        layers.push(self.s.counted([92.0, 440.0], rise(500), c.sides, 500, 1500, |d| {
            text(d, 92.0, 440.0, &line, Face::MonoBold, 34.0, LABEL, Anchor::Start, 0.0, 1.0);
        }));

        // The sleeve of the most-spun side, pulled out to the left.
        let (title, artist, side, spins) = first;
        let lines = wrap(&title.to_uppercase(), Face::Bebas, 90.0, 580.0, 2);
        // Short of where the record covers the sleeve's foot.
        let artist = clip_text(&artist.to_uppercase(), Face::MonoBold, 34.0, 280.0, 0.0);
        layers.push(self.s.layer([440.0, 880.0], slide(300, -1300.0), |d| {
            d.rounded(120.0, 560.0, 640.0, 640.0, 10.0, LABEL);
            for (k, l) in lines.iter().enumerate() {
                let px = fit(l, Face::Bebas, 90.0, 580.0, 0.0);
                text(
                    d,
                    150.0,
                    640.0 + 80.0 * k as f32,
                    l,
                    Face::Bebas,
                    px,
                    BG,
                    Anchor::Start,
                    0.0,
                    1.0,
                );
            }
            text(d, 150.0, 1160.0, &artist, Face::MonoBold, 34.0, BG, Anchor::Start, 0.0, 1.0);
        }));
        // The record slides out of it, then plays at 33⅓.
        let (rx, ry) = (620.0, 880.0);
        let side_label =
            clip_text(&format!("SIDE {}", side.to_uppercase()), Face::Bebas, 46.0, 200.0, 0.0);
        let spun = count_of(spins, "SPIN", "SPINS");
        layers.push(self.s.layer(
            [rx, ry],
            slide(600, 1300.0).and(Tracks::spin(1500, 1800)),
            |d| {
                d.circle(rx, ry, 330.0, VINYL);
                let mut r = 150.0;
                while r < 330.0 {
                    d.ring(rx, ry, r, GROOVE, 3.0, 1.0);
                    r += 18.0;
                }
                // The light on the grooves: an arc a little inside the edge.
                let arc: Vec<(f32, f32)> = (0..=12)
                    .map(|i| {
                        let a = (191.0 + 68.0 * i as f32 / 12.0).to_radians();
                        (rx + 306.0 * a.cos(), ry + 306.0 * a.sin())
                    })
                    .collect();
                d.poly(&arc, false, None, Some((GLARE, 10.0)));
                d.circle(rx, ry, 120.0, ORANGE);
                text(
                    d,
                    rx,
                    ry - 10.0,
                    &side_label,
                    Face::Bebas,
                    46.0,
                    BG,
                    Anchor::Middle,
                    0.0,
                    1.0,
                );
                text(d, rx, ry + 40.0, &spun, Face::MonoBold, 26.0, BG, Anchor::Middle, 0.0, 1.0);
                d.circle(rx, ry, 10.0, BG);
            },
        ));
        let swing =
            Tracks { rotate: vec![Key::at(1200, -38.0), Key::at(2400, 0.0)], ..Default::default() };
        layers.push(self.s.layer([980.0, 560.0], swing, |d| {
            d.line(980.0, 560.0, 900.0, 980.0, ARM, 16.0);
            d.circle(980.0, 560.0, 34.0, ARM);
            d.rounded(870.0, 960.0, 60.0, 40.0, 6.0, ARM);
        }));

        let most = c.shelf_rows.iter().map(|r| r.3).max().unwrap_or(1).max(1);
        for (i, (t, a, sd, n)) in c.shelf_rows.iter().take(5).enumerate() {
            let y = 1340.0 + 78.0 * i as f32;
            let name = clip_text(&format!("{t} · side {sd}"), Face::MonoBold, 36.0, 530.0, 0.0);
            let by = clip_text(a, Face::Mono, 26.0, 530.0, 0.0);
            let bar = 270.0 * *n as f32 / most as f32;
            let fill = if i == 0 { MUST } else { TEAL };
            let n = nf(*n);
            layers.push(self.s.layer([X, y], rise(1500 + 120 * i as u32), |d| {
                text(d, X, y, &name, Face::MonoBold, 36.0, LABEL, Anchor::Start, 0.0, 1.0);
                text(d, X, y + 34.0, &by, Face::Mono, 26.0, LABEL, Anchor::Start, 0.0, 0.6);
                d.rounded(640.0, y - 26.0, bar.max(6.0), 30.0, 6.0, fill);
                text(d, 990.0, y, &n, Face::MonoBold, 36.0, LABEL, Anchor::End, 0.0, 1.0);
            }));
        }
        // The turntable chain's hours, if one is marked as a turntable.
        let vinyl = c
            .chains
            .iter()
            .filter(|ch| ch.icon == "turntable" && ch.hours > 0.0)
            .max_by(|a, b| a.hours.total_cmp(&b.hours));
        if let Some(ch) = vinyl {
            let lead = if c.hours_are_a_floor() { "At least " } else { "" };
            let s = format!("{lead}{:.1} hours through the {} chain.", ch.hours, ch.name);
            let px = fit(&s, Face::Mono, 30.0, ROOM, 0.0);
            let s = clip_text(&s, Face::Mono, px, ROOM, 0.0);
            layers.push(self.s.layer([X, 1800.0], Tracks::fade(2400), |d| {
                text(d, X, 1800.0, &s, Face::Mono, px, LABEL, Anchor::Start, 0.0, 0.8);
            }));
        }
        Some(scene("shelf", 5400, layers))
    }

    fn discovery(&mut self) -> Option<Scene> {
        let c = self.s.c;
        let found = if self.s.unit == Unit::Year { c.new_artists } else { 0 };
        let crush = c.crush.clone();
        if found <= 0 && crush.is_none() {
            return None;
        }
        let mut layers = self.s.ground(ORANGE, Ground::Wipe(Edge::Top));
        layers.push(self.eyebrow("NEW ON THE TAPE", BG, 200));

        let card_y = if found > 0 {
            let px = fit(&nf(found), Face::Bebas, 420.0, 920.0, 0.0);
            layers.push(self.s.counted([80.0, 700.0], rise(300), found, 300, 1400, |d| {
                text(d, 80.0, 700.0, COUNT_TOKEN, Face::Bebas, px, BG, Anchor::Start, 0.0, 1.0);
            }));
            let s = if found == 1 {
                "artist you'd never played before."
            } else {
                "artists you'd never played before."
            };
            layers.push(self.mono(790.0, s, 38.0, true, BG, 1.0, 700));
            980.0
        } else {
            440.0
        };

        if let Some(cr) = crush {
            let name = cr.name.to_uppercase();
            let name_px = fit(&name, Face::Bebas, 170.0, 760.0, 2.0);
            let name = clip_text(&name, Face::Bebas, name_px, 760.0, 2.0);
            let mut lines: Vec<(String, bool, &'static str)> = Vec::new();
            let plays = count_of(cr.plays, "play", "plays");
            lines.push((
                match c.crush_since.and_then(|t| c.day_month(t)) {
                    Some(day) => format!("{plays} — all since {day}."),
                    None => format!("{plays}, all of them new to you."),
                },
                true,
                BG,
            ));
            if let Some(al) = &c.crush_album {
                lines.push((
                    format!("{}: {}.", al.name, count_of(al.plays, "play", "plays")),
                    false,
                    BG,
                ));
            }
            if let Some(tr) = c
                .crush_track
                .as_ref()
                .filter(|t| c.crush_album.as_ref().is_none_or(|a| a.name != t.name))
            {
                lines.push((
                    format!("{}, {}.", tr.name, count_of(tr.plays, "time", "times")),
                    false,
                    BG,
                ));
            }
            // How fast it happened, when it was fast: the first listen was in
            // the last three weeks of the period.
            if let Some(since) = c.crush_since.filter(|_| c.end > 0) {
                let days = ((c.end - since).max(0) + 86_399) / 86_400;
                let span = match days {
                    7 => Some("One week".to_string()),
                    14 => Some("Two weeks".to_string()),
                    21 => Some("Three weeks".to_string()),
                    1 => Some("One day".to_string()),
                    2..=20 => Some(format!("{days} days")),
                    _ => None,
                };
                if let Some(span) = span {
                    lines.push((format!("{span}. That was enough."), true, ORANGE));
                }
            }
            let lines: Vec<(String, bool, &'static str)> = lines
                .into_iter()
                .take(4)
                .map(|(s, b, f)| {
                    let face = if b { Face::MonoBold } else { Face::Mono };
                    (clip_text(&s, face, 32.0, 730.0, 0.0), b, f)
                })
                .collect();
            let (ox, oy) = (90.0, card_y);
            layers.push(self.s.layer([ox + 450.0, oy + 360.0], Tracks::tumble(1300), |d| {
                d.group(ox, oy, -2.0, 0.0, 0.0);
                d.rounded(0.0, 0.0, 900.0, 720.0, 8.0, LABEL);
                d.rect(0.0, 0.0, 60.0, 720.0, TEAL);
                d.rect(60.0, 0.0, 840.0, 14.0, MUST);
                text(
                    d,
                    110.0,
                    110.0,
                    "YOUR CRUSH",
                    Face::MonoBold,
                    34.0,
                    ORANGE,
                    Anchor::Start,
                    3.0,
                    1.0,
                );
                text(
                    d,
                    104.0,
                    290.0,
                    &name,
                    Face::Bebas,
                    name_px,
                    BG,
                    Anchor::Start,
                    2.0 * name_px / 170.0,
                    1.0,
                );
                for k in 0..5 {
                    d.rect(110.0, 379.0 + 70.0 * k as f32, 730.0, 2.0, RULED);
                }
                for (k, (s, b, f)) in lines.iter().enumerate() {
                    let face = if *b { Face::MonoBold } else { Face::Mono };
                    text(
                        d,
                        110.0,
                        366.0 + 70.0 * k as f32,
                        s,
                        face,
                        32.0,
                        f,
                        Anchor::Start,
                        0.0,
                        1.0,
                    );
                }
                d.end_group();
            }));
        }
        Some(scene("discovery", 5200, layers))
    }

    fn jcard(&mut self) -> Scene {
        let c = self.s.c;
        let mut layers = self.s.ground(BG, Ground::Wipe(Edge::Left));
        let title = format!("MIXDOWN {}", c.label.to_uppercase());
        let tpx = fit(&title, Face::Bebas, 150.0, 820.0, 4.0);
        let tls = 4.0 * tpx / 150.0;
        let title = clip_text(&title, Face::Bebas, tpx, 820.0, tls);
        layers.push(self.s.layer([540.0, 950.0], drop(200), |d| {
            d.group(80.0, 170.0, 0.0, 0.0, 0.0);
            d.rounded(0.0, 0.0, 920.0, 1560.0, 10.0, LABEL);
            d.rect(0.0, 0.0, 920.0, 220.0, BG);
            for (k, col) in [ORANGE, MUST, TEAL].iter().enumerate() {
                d.rect(0.0, 220.0 + 22.0 * k as f32, 920.0, 22.0, col);
            }
            text(d, 50.0, 160.0, &title, Face::Bebas, tpx, LABEL, Anchor::Start, tls, 1.0);
            d.end_group();
        }));

        // Side A the songs, side B the records. A list the report does not
        // carry falls back to the one superlative it does, and a side with
        // nothing on it is left off the card.
        let songs: Vec<(String, i64)> = if c.top_tracks.is_empty() {
            c.top_track.iter().map(|t| (t.title.clone(), t.plays)).collect()
        } else {
            c.top_tracks.iter().map(|t| (t.title.clone(), t.plays)).collect()
        };
        let records: Vec<(String, i64)> = if c.top_albums.is_empty() {
            c.top_album.iter().map(|t| (t.title.clone(), t.plays)).collect()
        } else {
            c.top_albums.iter().map(|t| (t.title.clone(), t.plays)).collect()
        };
        let mut y = 560.0;
        let mut k = 0u32;
        for (head, rows) in [("SIDE A · TOP SONGS", songs), ("SIDE B · TOP RECORDS", records)] {
            if rows.is_empty() {
                continue;
            }
            y += 30.0;
            let w = tw(head, Face::MonoBold, 32.0, 3.0);
            let yy = y;
            layers.push(self.s.wiped(
                text_box(130.0, yy, w, 32.0, Anchor::Start),
                Edge::Left,
                700 + 140 * k,
                Tracks::default(),
                |d| {
                    text(d, 130.0, yy, head, Face::MonoBold, 32.0, ORANGE, Anchor::Start, 3.0, 1.0);
                },
            ));
            y += 70.0;
            k += 1;
            for (i, (t, n)) in rows.iter().take(5).enumerate() {
                let n = nf(*n);
                let room = 950.0 - 130.0 - tw(&n, Face::Mono, 36.0, 0.0) - 30.0;
                let s = clip_text(&format!("{:02}  {t}", i + 1), Face::MonoBold, 36.0, room, 0.0);
                let w = tw(&s, Face::MonoBold, 36.0, 0.0);
                let yy = y;
                layers.push(self.s.wiped(
                    text_box(130.0, yy, w, 36.0, Anchor::Start),
                    Edge::Left,
                    700 + 140 * k,
                    Tracks::default(),
                    |d| {
                        text(d, 130.0, yy, &s, Face::MonoBold, 36.0, BG, Anchor::Start, 0.0, 1.0);
                    },
                ));
                layers.push(self.s.layer([950.0, yy], Tracks::fade(900 + 140 * k), |d| {
                    text(d, 950.0, yy, &n, Face::Mono, 36.0, BG, Anchor::End, 0.0, 1.0);
                }));
                y += 70.0;
                k += 1;
            }
        }

        layers.push(self.s.drawn([130.0, 1520.0], 2400, 1400, |d| {
            d.drawn_line(130.0, 1520.0, 950.0, 1520.0, BG, 3.0)
        }));
        let plus = if c.hours_are_a_floor() { "+" } else { "" };
        let mut first = vec![format!("{} SCROBBLES", nf(c.plays))];
        if self.s.minutes() > 0 {
            first.push(format!("{}{plus} MIN", nf(self.s.minutes())));
        }
        let mut second = Vec::new();
        if c.artists > 0 {
            second.push(format!("{} ARTISTS", nf(c.artists)));
        }
        if c.sides > 0 {
            second.push(format!("{} SIDES", nf(c.sides)));
        }
        for (i, (yy, parts)) in [(1590.0, first), (1645.0, second)].into_iter().enumerate() {
            if parts.is_empty() {
                continue;
            }
            let s = clip_text(&parts.join(" · "), Face::MonoBold, 34.0, 820.0, 0.0);
            layers.push(self.s.layer([130.0, yy], Tracks::fade(2600 + 150 * i as u32), |d| {
                text(d, 130.0, yy, &s, Face::MonoBold, 34.0, BG, Anchor::Start, 0.0, 1.0);
            }));
        }
        layers.push(self.s.layer([540.0, 1830.0], Tracks::fade(3000), |d| {
            text(
                d,
                540.0,
                1830.0,
                "made with tapedeck",
                Face::Mono,
                30.0,
                LABEL,
                Anchor::Middle,
                0.0,
                0.7,
            );
        }));
        scene("outro", 7200, layers)
    }
}

pub(super) fn build(s: S<'_>) -> Mixdown {
    let mut b = Cassette { s };
    let mut scenes = vec![b.intro()];
    scenes.extend(b.minutes());
    scenes.extend(b.levels());
    scenes.extend(b.shelf());
    scenes.extend(b.discovery());
    scenes.push(b.jcard());

    let mut d = Doc::new(W, H);
    d.rect(0.0, 0.0, W, H, BG);
    let background = d.into_fragment();
    b.s.finish(Style::Cassette, background, scenes)
}
