//! Bold pop: the period in saturated blocks.
//!
//! Grounds that spread from a point, a spinning starburst, a sticker slapped
//! on, pills tumbling onto a pile, a sun over a 24-hour skyline. Archivo
//! Black over Archivo, in ink, lime, blue, coral, pink and cream.
//!
//! Ported from `generator/var_a.py`. The ring of text round the top artist's
//! initial is set one glyph at a time, each turned to its place on the
//! circle, rather than with `textPath`; the design's `✦` separator is a `·`,
//! which the embedded faces carry.

use std::f32::consts::{PI, TAU};

use super::super::super::fonts::{width, Face};
use super::super::super::layout::{nf, Unit};
use super::super::super::svg::{Anchor, Doc};
use super::super::{Ease, Edge, Key, Layer, Mixdown, Repeat, Scene, Style, Tracks, COUNT_TOKEN};
use super::{
    clip_text, count_of, fit, fit_name, in_sentence, scene, text_box, tw, Ground, H, S, W,
};

const INK: &str = "#141118";
const LIME: &str = "#d6ff3d";
const BLUE: &str = "#3b3bf5";
const CORAL: &str = "#ff5b3a";
const PINK: &str = "#ff9ad5";
const CREAM: &str = "#f7f0e1";
const MAGENTA: &str = "#d0569b";
const GREEN: &str = "#2a8a4a";
const MUTED: &str = "#55505c";

const X: f32 = 80.0;
const ROOM: f32 = 920.0;

fn rise(d: u32) -> Tracks {
    Tracks {
        opacity: vec![Key::at(d, 0.0), Key::at(d + 500, 1.0)],
        dy: vec![Key::at(d, 70.0), Key::at(d + 800, 0.0)],
        ..Default::default()
    }
}

fn slide(d: u32, from: f32) -> Tracks {
    Tracks { dx: vec![Key::at(d, from), Key::at(d + 900, 0.0)], ..Default::default() }
}

/// `pop`: in from a fifth of its size with an overshoot.
fn pop(d: u32) -> Tracks {
    Tracks::slap(d)
}

/// A bar bouncing for ever, half a second each way, out of phase by `phase`.
fn bounce(phase: u32) -> Tracks {
    Tracks {
        scale_y: vec![
            Key::at(phase, 1.0),
            Key::eased(phase + 500, 0.25, Ease::InOut),
            Key::eased(phase + 1000, 1.0, Ease::InOut),
        ],
        repeat: Some(Repeat { from_ms: phase, period_ms: 1000 }),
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
) {
    d.text_tracked(x, y, s, face, px, fill, anchor, ls, 1.0);
}

/// A star's outline: `n` points, `ro` out and `ri` in.
fn star(cx: f32, cy: f32, ro: f32, ri: f32, n: usize) -> Vec<(f32, f32)> {
    (0..2 * n)
        .map(|k| {
            let r = if k % 2 == 0 { ro } else { ri };
            let a = PI * k as f32 / n as f32 - PI / 2.0;
            (cx + r * a.cos(), cy + r * a.sin())
        })
        .collect()
}

/// An hour as a person says it: "5 PM", "midnight", "noon".
fn hour(h: usize) -> String {
    match h {
        0 => "midnight".into(),
        12 => "noon".into(),
        h if h < 12 => format!("{h} AM"),
        h => format!("{} PM", h - 12),
    }
}

/// The persona the busiest hour earns, in two lines, and whether it is a
/// night one (drawn with a moon rather than a sun).
fn persona(peak: usize) -> (&'static str, &'static str, bool) {
    match peak {
        16..=19 => ("THE GOLDEN", "HOUR REGULAR", false),
        22 | 23 | 0..=3 => ("THE NIGHT", "OWL", true),
        5..=9 => ("THE EARLY", "RISER", false),
        20 | 21 => ("THE EVENING", "REGULAR", true),
        4 => ("THE SMALL-", "HOURS LISTENER", true),
        _ => ("THE DAYTIME", "DRIFTER", false),
    }
}

/// "dance-pop" → "Dance-pop".
fn capitalised(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

struct Pop<'a> {
    s: S<'a>,
}

impl Pop<'_> {
    /// A line of Archivo, risen into place, fitted to `room`.
    #[allow(clippy::too_many_arguments)]
    fn line(
        &mut self,
        x: f32,
        y: f32,
        s: &str,
        face: Face,
        px: f32,
        fill: &'static str,
        anchor: Anchor,
        start: u32,
    ) -> Layer {
        let px = fit(s, face, px, ROOM, 0.0);
        let s = clip_text(s, face, px, ROOM, 0.0);
        self.s.layer([x, y], rise(start), |d| text(d, x, y, &s, face, px, fill, anchor, 0.0))
    }

    /// Archivo Black, fitted, moving in with `tracks`.
    fn big(&mut self, y: f32, s: &str, max: f32, fill: &'static str, tracks: Tracks) -> Layer {
        let px = fit(s, Face::Black, max, ROOM, 0.0);
        let s = clip_text(s, Face::Black, px, ROOM, 0.0);
        self.s.layer([X, y], tracks, |d| {
            text(d, 84.0, y, &s, Face::Black, px, fill, Anchor::Start, 0.0)
        })
    }

    fn intro(&mut self) -> Scene {
        let c = self.s.c.clone();
        let mut layers = self.s.ground(INK, Ground::Cut);
        // A starburst turning once every fourteen seconds, once it has landed.
        let burst = star(820.0, 520.0, 300.0, 215.0, 14);
        layers.push(self.s.layer([820.0, 520.0], pop(150).and(Tracks::spin(850, 14_000)), |d| {
            d.poly(&burst, true, Some((LIME, 1.0)), None);
        }));
        layers.push(self.s.layer([880.0, 1700.0], pop(500), |d| {
            d.circle(880.0, 1700.0, 300.0, BLUE);
        }));
        layers.push(self.s.layer([150.0, 300.0], pop(350), |d| {
            d.circle(150.0, 300.0, 110.0, CORAL);
        }));
        layers.push(self.s.layer([90.0, 190.0], Tracks::fade(100), |d| {
            text(d, 90.0, 190.0, "tapedeck", Face::ArchivoBold, 46.0, LIME, Anchor::Start, 2.0);
        }));
        layers.push(self.big(900.0, "YOUR", 230.0, CREAM, slide(250, -1300.0)));
        let label = c.label.to_uppercase();
        let lpx = fit_name(&label, Face::Black, 300.0, ROOM, 0.0);
        layers.push(self.s.layer([X, 1130.0], slide(420, 1300.0), |d| {
            text(d, 84.0, 1130.0, &label, Face::Black, lpx, LIME, Anchor::Start, 0.0);
        }));
        let px = fit("MIXDOWN", Face::Black, 150.0, ROOM, 0.0);
        let w = tw("MIXDOWN", Face::Black, px, 0.0);
        layers.push(self.s.wiped(
            text_box(90.0, 1310.0, w, px, Anchor::Start),
            Edge::Left,
            750,
            Tracks::default(),
            |d| {
                text(d, 90.0, 1310.0, "MIXDOWN", Face::Black, px, CREAM, Anchor::Start, 0.0);
            },
        ));
        let later = format!("{} later.", count_of(c.plays, "scrobble", "scrobbles"));
        layers.push(self.line(
            92.0,
            1440.0,
            &later,
            Face::ArchivoBold,
            52.0,
            CREAM,
            Anchor::Start,
            1150,
        ));
        layers.push(self.line(
            92.0,
            1510.0,
            "Let's rewind.",
            Face::ArchivoBold,
            52.0,
            LIME,
            Anchor::Start,
            1350,
        ));
        scene("intro", 4200, layers)
    }

    fn minutes(&mut self) -> Option<Scene> {
        let c = self.s.c.clone();
        let min = self.s.minutes();
        if min <= 0 {
            return None;
        }
        let mut layers = self.s.ground(BLUE, Ground::Spread(540.0, 1920.0));
        let floor = if c.hours_are_a_floor() { " at least" } else { "" };
        let lead = format!("In {} you listened for{floor}", in_sentence(&c.label));
        layers.push(self.line(X, 520.0, &lead, Face::ArchivoBold, 62.0, CREAM, Anchor::Start, 300));
        let px = fit(&nf(min), Face::Black, 190.0, ROOM, 0.0);
        layers.push(self.s.counted([X, 720.0], pop(450), min, 500, 1900, |d| {
            text(d, 76.0, 790.0, COUNT_TOKEN, Face::Black, px, LIME, Anchor::Start, 0.0);
        }));
        layers.push(self.line(X, 940.0, "minutes.", Face::Black, 120.0, CREAM, Anchor::Start, 700));
        let (days, hours) = (min / 1440, (min % 1440) / 60);
        let span = match (days, hours) {
            (0, h) => format!("That's {}", count_of(h.max(1), "hour", "hours")),
            (d, 0) => format!("That's {}", count_of(d, "day", "days")),
            (d, h) => format!(
                "That's {} and {}",
                count_of(d, "day", "days"),
                count_of(h, "hour", "hours")
            ),
        };
        layers.push(self.line(
            X,
            1120.0,
            &span,
            Face::ArchivoBold,
            54.0,
            CREAM,
            Anchor::Start,
            1900,
        ));
        layers.push(self.line(
            X,
            1185.0,
            "of sound, back to back.",
            Face::ArchivoBold,
            54.0,
            CREAM,
            Anchor::Start,
            2050,
        ));

        // The sticker: against the period before, when there was one.
        if let Some(p) = c.prev.clone().filter(|p| p.hours > 0.0) {
            let r = c.hours / p.hours;
            let big = if r >= 1.05 {
                format!("{r:.1}×")
            } else {
                format!("{}%", (r * 100.0).round() as i64)
            };
            let small = format!("vs {}", in_sentence(&p.label));
            let bpx = fit(&big, Face::Black, 120.0, 330.0, 0.0);
            let spx = fit(&small, Face::ArchivoBold, 38.0, 300.0, 0.0);
            let small = clip_text(&small, Face::ArchivoBold, spx, 300.0, 0.0);
            layers.push(self.s.layer([800.0, 1470.0], pop(2400), |d| {
                d.group(800.0, 1470.0, -12.0, 0.0, 0.0);
                d.circle(0.0, 0.0, 200.0, PINK);
                text(d, 0.0, 25.0, &big, Face::Black, bpx, INK, Anchor::Middle, 0.0);
                text(d, 0.0, 95.0, &small, Face::ArchivoBold, spx, INK, Anchor::Middle, 0.0);
                d.end_group();
            }));
        }
        // An equaliser bouncing along the bottom.
        for (i, h) in [220.0, 340.0, 160.0, 420.0, 260.0, 380.0, 200.0].iter().enumerate() {
            let x = 80.0 + 62.0 * i as f32;
            let h = *h;
            layers.push(self.s.layer([x + 22.0, 1840.0], bounce(130 * i as u32), |d| {
                d.rounded(x, 1840.0 - h, 44.0, h, 8.0, LIME);
            }));
        }
        Some(scene("volume", 4800, layers))
    }

    fn artist(&mut self) -> Option<Scene> {
        let c = self.s.c.clone();
        let a = c.top_artist.clone()?;
        let mut layers = self.s.ground(CORAL, Ground::Spread(540.0, 860.0));
        let unit = self.s.noun();
        layers.push(self.line(
            540.0,
            300.0,
            "Your #1 artist",
            Face::ArchivoBold,
            62.0,
            INK,
            Anchor::Middle,
            250,
        ));
        layers.push(self.s.layer([540.0, 860.0], pop(300), |d| {
            d.circle(540.0, 860.0, 330.0, INK);
        }));
        let initial = super::super::super::card::Card::initial(&a.name);
        layers.push(self.s.layer([540.0, 860.0], pop(550), |d| {
            text(d, 540.0, 990.0, &initial, Face::Black, 380.0, CORAL, Anchor::Middle, 0.0);
        }));
        // The ring, glyph by glyph, turning once every 22 seconds.
        let ring = format!("ARTIST OF THE {} · ", unit.to_uppercase()).repeat(3);
        let (px, r) = (46.0, 405.0);
        let mut total = 0.0;
        let glyphs: Vec<(String, f32)> = ring
            .chars()
            .map(|ch| {
                let s = ch.to_string();
                let w = width(&s, Face::Black, px) + 6.0;
                let mid = total + w / 2.0;
                total += w;
                (s, mid)
            })
            .collect();
        let total: f32 = total.max(1.0);
        // Spread over the whole circle, whatever the unit's word.
        let scale = TAU * r / total;
        layers.push(self.s.layer(
            [540.0, 860.0],
            Tracks::fade(700).and(Tracks::spin(1200, 22_000)),
            |d| {
                for (g, mid) in &glyphs {
                    if g == " " {
                        continue;
                    }
                    let deg = (mid * scale / r).to_degrees();
                    d.group(0.0, 0.0, deg, 540.0, 860.0);
                    text(
                        d,
                        540.0,
                        860.0 - r + px * 0.35,
                        g,
                        Face::Black,
                        px,
                        INK,
                        Anchor::Middle,
                        0.0,
                    );
                    d.end_group();
                }
            },
        ));
        let npx = fit(&a.name, Face::Black, 104.0, ROOM, 0.0);
        let name = clip_text(&a.name, Face::Black, npx, ROOM, 0.0);
        layers.push(self.s.layer([540.0, 1420.0], rise(900), |d| {
            text(d, 540.0, 1420.0, &name, Face::Black, npx, INK, Anchor::Middle, 0.0);
        }));
        let mins = (c.top_artist_hours * 60.0).round() as i64;
        let word = if a.plays == 1 { "play" } else { "plays" };
        let line = if mins > 0 {
            format!("{COUNT_TOKEN} {word} · {} minutes", nf(mins))
        } else {
            format!("{COUNT_TOKEN} {word}")
        };
        layers.push(self.s.counted([540.0, 1530.0], rise(1100), a.plays, 1100, 2300, |d| {
            text(d, 540.0, 1530.0, &line, Face::ArchivoBold, 54.0, INK, Anchor::Middle, 0.0);
        }));
        // "About 8 of every 100 minutes" — said only when it is three or more.
        if c.hours > 0.0 {
            let share = (100.0 * c.top_artist_hours / c.hours).round() as i64;
            if (3..=100).contains(&share) {
                layers.push(self.line(
                    540.0,
                    1680.0,
                    &format!("About {share} of every 100 minutes"),
                    Face::ArchivoBold,
                    46.0,
                    CREAM,
                    Anchor::Middle,
                    1900,
                ));
                layers.push(self.line(
                    540.0,
                    1740.0,
                    &format!("you listened, all {unit}."),
                    Face::ArchivoBold,
                    46.0,
                    CREAM,
                    Anchor::Middle,
                    2050,
                ));
            }
        }
        Some(scene("artist", 4800, layers))
    }

    fn songs(&mut self) -> Option<Scene> {
        let c = self.s.c.clone();
        let songs: Vec<_> = if c.top_tracks.is_empty() {
            c.top_track.iter().cloned().collect()
        } else {
            c.top_tracks.clone()
        };
        if songs.is_empty() {
            return None;
        }
        let mut layers = self.s.ground(CREAM, Ground::Spread(0.0, 0.0));
        let title = if songs.len() == 1 { "Your top song" } else { "Your top songs" };
        let px = fit(title, Face::Black, 104.0, ROOM, 0.0);
        let w = tw(title, Face::Black, px, 0.0);
        layers.push(self.s.wiped(
            text_box(X, 340.0, w, px, Anchor::Start),
            Edge::Left,
            250,
            Tracks::default(),
            |d| {
                text(d, X, 340.0, title, Face::Black, px, INK, Anchor::Start, 0.0);
            },
        ));
        let cols = [CORAL, BLUE, MAGENTA, INK, GREEN];
        let most = songs.iter().map(|t| t.plays).max().unwrap_or(1).max(1) as f32;
        for (i, t) in songs.iter().take(5).enumerate() {
            let y = 540.0 + 250.0 * i as f32;
            let d = 500 + 180 * i as u32;
            let col = cols[i];
            let title = clip_text(&t.title, Face::Black, 60.0, 750.0, 0.0);
            let by = clip_text(&t.artist, Face::ArchivoBold, 40.0, 750.0, 0.0);
            let rank = (i + 1).to_string();
            layers.push(self.s.layer([X, y], slide(d, 1300.0), |dd| {
                text(dd, X, y + 70.0, &rank, Face::Black, 170.0, col, Anchor::Start, 0.0);
                text(dd, 250.0, y, &title, Face::Black, 60.0, INK, Anchor::Start, 0.0);
                text(dd, 250.0, y + 52.0, &by, Face::ArchivoBold, 40.0, MUTED, Anchor::Start, 0.0);
            }));
            let w = (600.0 * t.plays as f32 / most).max(24.0);
            layers.push(self.s.layer([250.0, y + 92.0], Tracks::rule(d + 300), |dd| {
                dd.rounded(250.0, y + 80.0, w, 24.0, 12.0, col);
            }));
            let n = nf(t.plays);
            layers.push(self.s.layer([250.0 + w + 18.0, y + 102.0], Tracks::fade(d + 700), |dd| {
                text(
                    dd,
                    250.0 + w + 18.0,
                    y + 102.0,
                    &n,
                    Face::ArchivoBold,
                    34.0,
                    INK,
                    Anchor::Start,
                    0.0,
                );
            }));
        }
        Some(scene("songs", 5200, layers))
    }

    fn genres(&mut self) -> Option<Scene> {
        let c = self.s.c.clone();
        let first = c.genres.first()?.0.clone();
        let mut layers = self.s.ground(PINK, Ground::Spread(W, 0.0));
        layers.push(self.line(
            X,
            300.0,
            "Your sound",
            Face::ArchivoBold,
            62.0,
            INK,
            Anchor::Start,
            200,
        ));
        layers.push(self.big(
            470.0,
            &format!("{} led.", capitalised(&first)),
            150.0,
            INK,
            rise(350),
        ));
        if let Some((second, _)) = c.genres.get(1) {
            layers.push(self.big(
                590.0,
                &format!("{} followed.", capitalised(second)),
                100.0,
                INK,
                rise(550),
            ));
        }
        // The pile: the biggest at the bottom, each smaller one landing on it.
        // (x, y, tilt, height, font size, fill, text)
        let slots: [(f32, f32, f32, f32, f32, &str, &str); 6] = [
            (480.0, 1690.0, -4.0, 180.0, 100.0, INK, LIME),
            (650.0, 1520.0, 6.0, 150.0, 86.0, BLUE, CREAM),
            (420.0, 1375.0, -8.0, 130.0, 72.0, LIME, INK),
            (600.0, 1235.0, 3.0, 120.0, 60.0, CREAM, INK),
            (400.0, 1105.0, -5.0, 110.0, 58.0, CORAL, INK),
            (690.0, 990.0, 9.0, 110.0, 58.0, INK, PINK),
        ];
        for (k, ((name, _), (cx, cy, rot, h, fs, fill, tc))) in
            c.genres.iter().zip(slots).enumerate()
        {
            let fs = fit(name, Face::Black, fs, 820.0, 0.0);
            let name = clip_text(name, Face::Black, fs, 820.0, 0.0);
            let w = (tw(&name, Face::Black, fs, 0.0) + h * 0.9).max(h * 1.8);
            // Kept inside the frame, tilted or not.
            let cx = cx.clamp(w / 2.0 + 40.0, W - w / 2.0 - 40.0);
            layers.push(self.s.layer([cx, cy], Tracks::tumble(800 + 230 * k as u32), |d| {
                d.group(cx, cy, rot, 0.0, 0.0);
                d.rounded(-w / 2.0, -h / 2.0, w, h, h / 2.0, fill);
                text(d, 0.0, fs * 0.35, &name, Face::Black, fs, tc, Anchor::Middle, 0.0);
                d.end_group();
            }));
        }
        Some(scene("genres", 4800, layers))
    }

    fn persona(&mut self) -> Option<Scene> {
        let c = self.s.c.clone();
        if c.clock.len() != 24 {
            return None;
        }
        let peak = c.clock.iter().copied().max().unwrap_or(0);
        if peak <= 0 {
            return None;
        }
        let ph = c.clock.iter().position(|v| *v == peak).unwrap_or(0);
        let (l1, l2, night) = persona(ph);
        let mut layers = self.s.ground(LIME, Ground::Spread(540.0, 1000.0));
        layers.push(self.line(
            X,
            300.0,
            "Your listening persona",
            Face::ArchivoBold,
            58.0,
            INK,
            Anchor::Start,
            200,
        ));
        if night {
            // A moon: a cream disc with the sky taken out of it.
            layers.push(self.s.wiped(
                [240.0, 700.0, 600.0, 300.0],
                Edge::Bottom,
                300,
                Tracks::default(),
                |d| {
                    d.circle(540.0, 1000.0, 300.0, CREAM);
                    d.circle(640.0, 920.0, 250.0, LIME);
                },
            ));
        } else {
            let rays: Vec<((f32, f32), (f32, f32))> = (0..16)
                .map(|k| {
                    let a = TAU * k as f32 / 16.0;
                    (
                        (540.0 + 360.0 * a.cos(), 1000.0 + 360.0 * a.sin()),
                        (540.0 + 470.0 * a.cos(), 1000.0 + 470.0 * a.sin()),
                    )
                })
                .collect();
            layers.push(self.s.layer(
                [540.0, 1000.0],
                Tracks::fade(900).and(Tracks::spin(1400, 30_000)),
                |d| {
                    for (a, b) in &rays {
                        d.line(a.0, a.1, b.0, b.1, CORAL, 18.0);
                    }
                },
            ));
            layers.push(self.s.wiped(
                [240.0, 700.0, 600.0, 300.0],
                Edge::Bottom,
                300,
                Tracks::default(),
                |d| {
                    d.circle(540.0, 1000.0, 300.0, CORAL);
                },
            ));
        }
        // The horizon, and the day's hours hanging under it.
        layers.push(self.s.layer([0.0, 1000.0], Tracks::default(), |d| {
            d.rect(0.0, 1000.0, W, 920.0, LIME);
        }));
        layers.push(self.s.drawn([0.0, 1000.0], 200, 900, |d| {
            d.drawn_poly(&[(0.0, 1000.0), (W, 1000.0)], INK, 6.0, 1.0)
        }));
        for (h, v) in c.clock.iter().enumerate() {
            if *v <= 0 {
                continue;
            }
            let x = 40.0 + 42.0 * h as f32;
            let bh = 260.0 * *v as f32 / peak as f32;
            let op = if h == ph { 1.0 } else { 0.3 };
            // Hangs down from the horizon: scaled from its top edge.
            layers.push(self.s.layer([x, 1012.0], Tracks::stand(700 + 40 * h as u32), |d| {
                d.rounded_opacity(x, 1012.0, 32.0, bh, 6.0, INK, op);
            }));
        }
        let when = hour(ph);
        let label = when.to_uppercase();
        let lx = (40.0 + 42.0 * ph as f32 + 16.0).clamp(80.0, 1000.0);
        layers.push(self.s.layer([lx, 1322.0], Tracks::fade(1900), |d| {
            text(d, lx, 1322.0, &label, Face::ArchivoBold, 34.0, INK, Anchor::Middle, 0.0);
        }));
        layers.push(self.big(1500.0, l1, 130.0, INK, slide(1500, -1300.0)));
        layers.push(self.big(1620.0, l2, 100.0, INK, slide(1700, 1300.0)));
        let s =
            format!("Your busiest hour was {when}: {}.", count_of(peak, "scrobble", "scrobbles"));
        layers.push(self.line(X, 1730.0, &s, Face::ArchivoBold, 40.0, INK, Anchor::Start, 2300));
        let (qh, _) = c.clock.iter().enumerate().min_by_key(|(h, v)| (**v, *h)).unwrap_or((0, &0));
        if qh != ph {
            layers.push(self.line(
                X,
                1790.0,
                &format!("And the quietest, {}.", hour(qh)),
                Face::Archivo,
                36.0,
                INK,
                Anchor::Start,
                2450,
            ));
        }
        Some(scene("persona", 5200, layers))
    }

    fn summary(&mut self) -> Scene {
        let c = self.s.c.clone();
        let mut layers = self.s.ground(INK, Ground::Spread(540.0, 960.0));
        let head = format!("tapedeck · {} mixdown", c.label.to_lowercase());
        layers.push(self.s.layer([X, 180.0], Tracks::fade(200), |d| {
            let px = fit(&head, Face::ArchivoBold, 42.0, ROOM, 1.0);
            text(d, X, 180.0, &head, Face::ArchivoBold, px, LIME, Anchor::Start, 1.0);
        }));
        let min = self.s.minutes();
        let plus = if c.hours_are_a_floor() { "+" } else { "" };
        let mpx = fit(&format!("{}{plus}", nf(min)), Face::Black, 170.0, 840.0, 0.0);
        let l = self.s.counted([540.0, 420.0], pop(300), min, 400, 1600, |d| {
            d.rounded(X, 240.0, 920.0, 360.0, 36.0, CORAL);
            text(
                d,
                130.0,
                330.0,
                "Minutes listened",
                Face::ArchivoBold,
                44.0,
                INK,
                Anchor::Start,
                0.0,
            );
            text(
                d,
                124.0,
                530.0,
                &format!("{COUNT_TOKEN}{plus}"),
                Face::Black,
                mpx,
                INK,
                Anchor::Start,
                0.0,
            );
        });
        layers.push(l);

        let artists: Vec<String> = c.top_artists.iter().take(5).map(|a| a.name.clone()).collect();
        let songs: Vec<String> = c.top_tracks.iter().take(5).map(|t| t.title.clone()).collect();
        for (x, head, list) in [(X, "Top artists", artists), (560.0, "Top songs", songs)] {
            if list.is_empty() {
                continue;
            }
            layers.push(self.s.layer([x, 720.0], Tracks::fade(700), |d| {
                text(d, x, 720.0, head, Face::ArchivoBold, 40.0, LIME, Anchor::Start, 0.0)
            }));
            for (i, name) in list.iter().enumerate() {
                let y = 800.0 + 72.0 * i as f32;
                let s =
                    clip_text(&format!("{}  {name}", i + 1), Face::ArchivoBold, 44.0, 440.0, 0.0);
                layers.push(self.s.layer([x, y], rise(800 + 90 * i as u32), |d| {
                    text(d, x, y, &s, Face::ArchivoBold, 44.0, CREAM, Anchor::Start, 0.0)
                }));
            }
        }
        // Two tiles: the top genre, and what the period found or counted.
        let mut tiles: Vec<(&str, String, &str, &str)> = Vec::new();
        if let Some((g, _)) = c.genres.first() {
            tiles.push(("Top genre", capitalised(g), BLUE, CREAM));
        }
        if self.s.unit == Unit::Year && c.new_artists > 0 {
            tiles.push(("New artists", nf(c.new_artists), PINK, INK));
        } else {
            tiles.push(("Scrobbles", nf(c.plays), PINK, INK));
        }
        for (k, (lab, val, fill, ink)) in tiles.into_iter().enumerate() {
            let x = X + 480.0 * k as f32;
            let px = fit(&val, Face::Black, 120.0, 360.0, 0.0);
            let val = clip_text(&val, Face::Black, px, 360.0, 0.0);
            layers.push(self.s.layer([x + 220.0, 1360.0], pop(1400 + 150 * k as u32), |d| {
                d.rounded(x, 1230.0, 440.0, 260.0, 32.0, fill);
                text(d, x + 40.0, 1305.0, lab, Face::ArchivoBold, 40.0, ink, Anchor::Start, 0.0);
                text(d, x + 36.0, 1440.0, &val, Face::Black, px, ink, Anchor::Start, 0.0);
            }));
        }
        if let Some(ch) = c.chains.first() {
            let lead = if c.hours_are_a_floor() { "at least " } else { "" };
            let s = format!("{} · {lead}{:.0} h", ch.name, ch.hours);
            let px = fit(&s, Face::Black, 60.0, 840.0, 0.0);
            let s = clip_text(&s, Face::Black, px, 840.0, 0.0);
            layers.push(self.s.layer([540.0, 1640.0], pop(1700), |d| {
                d.rounded(X, 1530.0, 920.0, 220.0, 32.0, LIME);
                text(
                    d,
                    120.0,
                    1605.0,
                    "Most-used signal chain",
                    Face::ArchivoBold,
                    40.0,
                    INK,
                    Anchor::Start,
                    0.0,
                );
                text(d, 116.0, 1700.0, &s, Face::Black, px, INK, Anchor::Start, 0.0);
            }));
        }
        layers.push(self.s.layer([540.0, 1840.0], Tracks::fade(2200), |d| {
            d.text_tracked(
                540.0,
                1840.0,
                "Made with Tapedeck",
                Face::ArchivoBold,
                34.0,
                CREAM,
                Anchor::Middle,
                0.0,
                0.7,
            );
        }));
        scene("outro", 7000, layers)
    }
}

pub(super) fn build(s: S<'_>) -> Mixdown {
    let mut b = Pop { s };
    let mut scenes = vec![b.intro()];
    scenes.extend(b.minutes());
    scenes.extend(b.artist());
    scenes.extend(b.songs());
    scenes.extend(b.genres());
    scenes.extend(b.persona());
    scenes.push(b.summary());
    let mut d = Doc::new(W, H);
    d.rect(0.0, 0.0, W, H, INK);
    let background = d.into_fragment();
    b.s.finish(Style::Pop, background, scenes)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The persona is read off the busiest hour, in the user's own zone.
    #[test]
    fn the_persona_follows_the_busiest_hour() {
        assert_eq!(persona(17).1, "HOUR REGULAR");
        assert_eq!(persona(23).1, "OWL");
        assert_eq!(persona(2).1, "OWL");
        assert_eq!(persona(7).1, "RISER");
        assert_eq!(hour(0), "midnight");
        assert_eq!(hour(17), "5 PM");
        assert_eq!(hour(9), "9 AM");
    }
}
