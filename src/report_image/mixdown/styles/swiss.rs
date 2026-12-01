//! Swiss: the period set on a strict grid.
//!
//! Giant numerals, hairline rules that draw themselves, red and black on
//! paper. Inter Tight over Inter.
//!
//! Ported from `generator/var_d.py`, with one change of substance: the
//! design's "heard together" scene listed the people the listens were tagged
//! with, by name and by count. A mixdown is made to be shared, and they never
//! agreed to be in it, so the scene lists what was played with company
//! (`company.artists`, the user's own listening) and says how many people,
//! never who.

use super::super::super::fonts::Face;
use super::super::super::layout::{nf, Unit};
use super::super::super::svg::{Anchor, Doc};
use super::super::{Edge, Key, Layer, Mixdown, Scene, Style, Tracks, COUNT_TOKEN};
use super::{clip_text, count_of, fit, fit_name, in_sentence, scene, text_box, tw, H, S, W};

const PAPER: &str = "#efede6";
const BLK: &str = "#111111";
const RED: &str = "#e3001b";
const GRY: &str = "#6f6c66";

const X: f32 = 80.0;
const RIGHT: f32 = 1000.0;
const ROOM: f32 = 920.0;

fn rise(d: u32) -> Tracks {
    Tracks {
        opacity: vec![Key::at(d, 0.0), Key::at(d + 500, 1.0)],
        dy: vec![Key::at(d, 70.0), Key::at(d + 800, 0.0)],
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

/// Greedy word wrap into at most `lines` lines of `room`, the last one cut.
fn wrap(s: &str, face: Face, px: f32, room: f32, lines: usize) -> Vec<String> {
    let words: Vec<&str> = s.split_whitespace().collect();
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    for (i, w) in words.iter().enumerate() {
        let next = if cur.is_empty() { w.to_string() } else { format!("{cur} {w}") };
        if cur.is_empty() || tw(&next, face, px, 0.0) <= room {
            cur = next;
            continue;
        }
        out.push(std::mem::take(&mut cur));
        if out.len() + 1 == lines {
            cur = words[i..].join(" ");
            break;
        }
        cur = w.to_string();
    }
    if !cur.is_empty() {
        out.push(clip_text(&cur, face, px, room, 0.0));
    }
    out
}

/// `a / b`, rounded up. (`i64::div_ceil` is not stable.)
fn ceil_div(a: i64, b: i64) -> i64 {
    (a + b - 1) / b.max(1)
}

/// A round number of scrobbles per dot, so `of` comes to at most `max` dots.
fn per_dot(of: i64, max: i64) -> i64 {
    // 1, 2, 5, 10, 20, 50, …
    let mut step = 1;
    while ceil_div(of, step) > max {
        step = match step {
            s if s.to_string().starts_with('1') => s * 2,
            s if s.to_string().starts_with('2') => s / 2 * 5,
            s => s * 2,
        };
    }
    step
}

struct Swiss<'a> {
    s: S<'a>,
}

impl Swiss<'_> {
    /// The running head every scene opens with: a title, maybe a note on the
    /// right, and a rule under them that draws itself.
    fn head(&mut self, title: &str, right: Option<&str>, layers: &mut Vec<Layer>) {
        layers.push(self.s.drawn([X, 170.0], 0, 900, |d| {
            d.drawn_poly(&[(X, 170.0), (RIGHT, 170.0)], BLK, 4.0, 1.0)
        }));
        let tw_ = right.map(|r| tw(r, Face::Inter, 38.0, 0.0) + 40.0).unwrap_or(0.0);
        let title = clip_text(title, Face::InterBold, 38.0, ROOM - tw_, 0.0);
        let right = right.map(str::to_string);
        layers.push(self.s.layer([X, 140.0], Tracks::fade(100), |d| {
            text(d, X, 140.0, &title, Face::InterBold, 38.0, BLK, Anchor::Start, 0.0);
            if let Some(r) = &right {
                text(d, RIGHT, 140.0, r, Face::Inter, 38.0, GRY, Anchor::End, 0.0);
            }
        }));
    }

    /// A rule that draws itself.
    fn rule(&mut self, y: f32, x1: f32, x2: f32, sw: f32, start: u32) -> Layer {
        self.s.drawn([x1, y], start, 900, |d| d.drawn_poly(&[(x1, y), (x2, y)], BLK, sw, 1.0))
    }

    /// One line of Inter, risen into place, fitted then cut to `room`.
    #[allow(clippy::too_many_arguments)]
    fn line(
        &mut self,
        x: f32,
        y: f32,
        s: &str,
        face: Face,
        px: f32,
        fill: &'static str,
        room: f32,
        start: u32,
    ) -> Layer {
        let px = fit(s, face, px, room, 0.0);
        let s = clip_text(s, face, px, room, 0.0);
        self.s.layer([x, y], rise(start), |d| text(d, x, y, &s, face, px, fill, Anchor::Start, 0.0))
    }

    /// Giant Inter Tight, wiped in from `from`.
    #[allow(clippy::too_many_arguments)]
    fn giant(
        &mut self,
        x: f32,
        y: f32,
        s: &str,
        max: f32,
        room: f32,
        fill: &'static str,
        ls: f32,
        from: Edge,
        start: u32,
    ) -> Layer {
        let px = fit_name(s, Face::TightBlack, max, room, ls * max / 100.0);
        let ls = ls * px / 100.0;
        let s = clip_text(s, Face::TightBlack, px, room, ls);
        let w = tw(&s, Face::TightBlack, px, ls);
        self.s.wiped(text_box(x, y, w, px, Anchor::Start), from, start, Tracks::default(), |d| {
            text(d, x, y, &s, Face::TightBlack, px, fill, Anchor::Start, ls);
        })
    }

    fn intro(&mut self) -> Scene {
        let c = self.s.c.clone();
        let mut layers = Vec::new();
        let unit = match self.s.unit {
            Unit::Week => "Week",
            Unit::Month => "Month",
            Unit::Year => "Year",
        };
        self.head("Tapedeck", Some(&format!("{unit} in listening")), &mut layers);

        // A year is split as the design split it: "20" over a red "26". Any
        // other period sets its name, with its month or week number in red.
        let year = c.label.len() == 4 && c.label.chars().all(|ch| ch.is_ascii_digit());
        let (top, red) = if year {
            (c.label[..2].to_string(), Some(c.label[2..].to_string()))
        } else {
            let fmt = if self.s.unit == Unit::Week { "%V" } else { "%m" };
            (c.label.clone(), c.local(c.start, fmt).filter(|_| c.start > 0))
        };
        let tpx = if year { 280.0 } else { fit(&top, Face::TightBlack, 150.0, ROOM, -6.0) };
        let top = clip_text(&top, Face::TightBlack, tpx, ROOM, -6.0 * tpx / 150.0);
        layers.push(self.s.layer([76.0, 440.0], rise(200), |d| {
            text(
                d,
                76.0,
                440.0,
                &top,
                Face::TightBlack,
                tpx,
                BLK,
                Anchor::Start,
                -12.0 * tpx / 280.0,
            );
        }));
        if let Some(red) = red {
            layers.push(self.giant(
                20.0,
                1160.0,
                &red,
                900.0,
                1040.0,
                RED,
                -5.5,
                Edge::Bottom,
                400,
            ));
        }
        layers.push(self.giant(76.0, 1400.0, "Mixdown", 190.0, ROOM, BLK, -4.0, Edge::Left, 900));
        layers.push(self.s.layer([120.0, 1600.0], Tracks::slap(1300), |d| {
            d.rect(X, 1560.0, 80.0, 80.0, RED);
        }));
        layers.push(self.line(
            200.0,
            1595.0,
            &count_of(c.plays, "scrobble", "scrobbles"),
            Face::InterBold,
            42.0,
            BLK,
            800.0,
            1400,
        ));
        if c.start > 0 && c.end > 0 {
            if let (Some(a), Some(b)) = (c.local(c.start, "%d.%m"), c.local(c.end, "%d.%m.%Y")) {
                layers.push(self.line(
                    200.0,
                    1645.0,
                    &format!("{a} — {b}"),
                    Face::Inter,
                    42.0,
                    GRY,
                    800.0,
                    1500,
                ));
            }
        }
        for k in 0..6 {
            let x = X + 184.0 * k as f32;
            layers.push(self.s.drawn([x, 1760.0], 1600 + 60 * k, 500, |d| {
                d.drawn_poly(&[(x, 1760.0), (x, 1840.0)], BLK, 2.0, 1.0)
            }));
        }
        layers.push(self.rule(1840.0, X, RIGHT, 4.0, 1600));
        scene("intro", 4200, layers)
    }

    fn minutes(&mut self) -> Option<Scene> {
        let c = self.s.c.clone();
        let min = self.s.minutes();
        if min <= 0 {
            return None;
        }
        let floor = c.hours_are_a_floor();
        let mut layers = Vec::new();
        self.head("01 — Minutes", None, &mut layers);
        let px = fit(&nf(min), Face::TightBlack, 240.0, ROOM, -10.0);
        let ls = -10.0 * px / 240.0;
        layers.push(self.s.counted([X, 500.0], Tracks::fade(200), min, 200, 1600, |d| {
            text(d, 72.0, 500.0, COUNT_TOKEN, Face::TightBlack, px, BLK, Anchor::Start, ls);
        }));
        let what = if floor { "minutes of music, at least" } else { "minutes of music" };
        layers.push(self.line(X, 580.0, what, Face::Inter, 44.0, GRY, ROOM, 500));

        let Some(p) = c.prev.clone().filter(|p| p.hours > 0.0) else {
            return Some(scene("volume", 4200, layers));
        };
        let prev_min = (p.hours * 60.0).round() as i64;
        let most = min.max(prev_min) as f32;
        let bars = [(p.label.clone(), prev_min, BLK, 700u32), (c.label.clone(), min, RED, 1000u32)];
        for (k, (label, v, col, d)) in bars.into_iter().enumerate() {
            let y = 770.0 + 250.0 * k as f32;
            let w = (920.0 * v as f32 / most).max(6.0);
            let label = clip_text(&label, Face::InterBold, 40.0, ROOM, 0.0);
            layers.push(self.s.layer([X, y], Tracks::fade(d), |dd| {
                text(dd, X, y, &label, Face::InterBold, 40.0, col, Anchor::Start, 0.0)
            }));
            layers.push(self.s.layer([X, y + 95.0], Tracks::rule(d + 100), |dd| {
                dd.rect(X, y + 30.0, w, 130.0, col);
            }));
            // The figure inside its bar when it fits there, else after it.
            let fig = nf(v);
            let fw = tw(&fig, Face::TightBold, 48.0, 0.0);
            let (fx, anchor, fill) = if fw + 48.0 < w {
                (X + w - 20.0, Anchor::End, PAPER)
            } else {
                (X + w + 24.0, Anchor::Start, BLK)
            };
            layers.push(self.s.layer([fx, y + 115.0], Tracks::fade(d + 600), |dd| {
                text(dd, fx, y + 115.0, &fig, Face::TightBold, 48.0, fill, anchor, 0.0);
            }));
        }
        let r = c.hours / p.hours;
        let pct = ((r - 1.0) * 100.0).round() as i64;
        let big = if pct >= 0 { format!("+{pct}%") } else { format!("{pct}%") };
        layers.push(self.giant(72.0, 1530.0, &big, 250.0, ROOM, RED, -5.6, Edge::Left, 2000));
        let say = if r >= 1.05 {
            format!("{:.1} times the minutes of {}.", r, in_sentence(&p.label))
        } else if r > 0.95 {
            format!("About the same as {}.", in_sentence(&p.label))
        } else {
            format!("{}% fewer minutes than {}.", -pct, in_sentence(&p.label))
        };
        for (k, l) in wrap(&say, Face::Inter, 46.0, ROOM, 2).iter().enumerate() {
            layers.push(self.line(
                X,
                1640.0 + 60.0 * k as f32,
                l,
                Face::Inter,
                46.0,
                BLK,
                ROOM,
                2400 + 100 * k as u32,
            ));
        }
        Some(scene("volume", 5200, layers))
    }

    fn records(&mut self) -> Option<Scene> {
        let c = self.s.c.clone();
        let recs: Vec<_> = if c.top_albums.is_empty() {
            c.top_album.iter().cloned().collect()
        } else {
            c.top_albums.clone()
        };
        if recs.is_empty() {
            return None;
        }
        let mut layers = Vec::new();
        self.head("02 — Records", Some("plays"), &mut layers);
        let most = recs.iter().map(|r| r.plays).max().unwrap_or(1).max(1) as f32;
        let mut y = 300.0;
        for (i, r) in recs.iter().take(5).enumerate() {
            let d = 300 + 220 * i as u32;
            let n = nf(r.plays);
            let room = RIGHT - 270.0 - tw(&n, Face::TightBlack, 60.0, 0.0) - 30.0;
            let lines = wrap(&r.title, Face::TightBold, 52.0, room, 2);
            let by = clip_text(&r.artist, Face::Inter, 36.0, room, 0.0);
            let hh = if lines.len() > 1 { 290.0 } else { 230.0 };
            let rank = format!("{:02}", i + 1);
            let yy = y;
            layers.push(self.s.layer([X, yy + 110.0], rise(d), |dd| {
                text(dd, X, yy + 110.0, &rank, Face::TightBlack, 120.0, RED, Anchor::Start, -6.0);
                for (j, t) in lines.iter().enumerate() {
                    text(
                        dd,
                        270.0,
                        yy + 60.0 + 58.0 * j as f32,
                        t,
                        Face::TightBold,
                        52.0,
                        BLK,
                        Anchor::Start,
                        -1.0,
                    );
                }
                text(
                    dd,
                    270.0,
                    yy + 60.0 + 58.0 * lines.len() as f32,
                    &by,
                    Face::Inter,
                    36.0,
                    GRY,
                    Anchor::Start,
                    0.0,
                );
                text(dd, RIGHT, yy + 110.0, &n, Face::TightBlack, 60.0, BLK, Anchor::End, 0.0);
            }));
            let w = (730.0 * r.plays as f32 / most).max(6.0);
            layers.push(self.s.layer([270.0, yy + hh - 30.0], Tracks::rule(d + 300), |dd| {
                dd.rect(270.0, yy + hh - 34.0, w, 8.0, RED);
            }));
            layers.push(self.rule(yy + hh, X, RIGHT, 2.0, d));
            y += hh;
        }
        Some(scene("record", 5600, layers))
    }

    /// Listens marked as heard with somebody, as a count of a count — and the
    /// music, not the people.
    fn together(&mut self) -> Option<Scene> {
        let c = self.s.c.clone();
        let (marked, of) = c.company.filter(|(m, o)| *m > 0 && *o > 0)?;
        let step = per_dot(of, 330);
        let dots = ceil_div(of, step);
        let red = ((marked as f64 / step as f64).round() as i64).clamp(1, dots);
        let mut layers = Vec::new();
        let note = format!("1 dot = {}", count_of(step, "scrobble", "scrobbles"));
        self.head("03 — Heard together", Some(&note), &mut layers);
        let cols = 22;
        let rows = ceil_div(dots, cols);
        for r in 0..rows {
            let row_y = 260.0 + 41.0 * r as f32;
            let row: Vec<(f32, bool)> = (0..cols)
                .map(|k| r * cols + k)
                .filter(|k| *k < dots)
                .map(|k| (110.0 + 41.0 * (k % cols) as f32, k < red))
                .collect();
            layers.push(self.s.layer([540.0, row_y], Tracks::slap(150 + 45 * r as u32), |d| {
                for (x, on) in &row {
                    if *on {
                        d.circle(*x, row_y, 14.0, RED);
                    } else {
                        d.circle(*x, row_y, 14.0, BLK);
                    }
                }
            }));
        }
        let px = fit(&nf(marked), Face::TightBlack, 240.0, ROOM, -10.0);
        let ls = -10.0 * px / 240.0;
        layers.push(self.s.counted([X, 1080.0], Tracks::fade(900), marked, 900, 2000, |d| {
            text(d, 72.0, 1080.0, COUNT_TOKEN, Face::TightBlack, px, RED, Anchor::Start, ls);
        }));
        layers.push(self.line(
            X,
            1160.0,
            &format!("of {} were marked", count_of(of, "scrobble", "scrobbles")),
            Face::Inter,
            44.0,
            BLK,
            ROOM,
            1200,
        ));
        layers.push(self.line(
            X,
            1220.0,
            "as heard with somebody.",
            Face::Inter,
            44.0,
            BLK,
            ROOM,
            1300,
        ));

        // What was on, not who was there.
        let artists: Vec<_> = c.company_artists.iter().take(4).cloned().collect();
        if let Some(most) = artists.first().map(|a| a.plays.max(1)) {
            layers.push(self.line(
                X,
                1320.0,
                "What was playing",
                Face::InterBold,
                34.0,
                GRY,
                ROOM,
                1450,
            ));
            for (i, a) in artists.iter().enumerate() {
                let y = 1410.0 + 90.0 * i as f32;
                let d = 1500 + 120 * i as u32;
                layers.push(self.rule(y - 55.0, X, RIGHT, 2.0, d));
                let name = clip_text(&a.name, Face::TightBold, 46.0, 450.0, 0.0);
                let n = nf(a.plays);
                layers.push(self.s.layer([X, y], Tracks::fade(d + 50), |dd| {
                    text(dd, X, y, &name, Face::TightBold, 46.0, BLK, Anchor::Start, 0.0);
                    text(dd, RIGHT, y, &n, Face::TightBold, 44.0, BLK, Anchor::End, 0.0);
                }));
                let w = (320.0 * a.plays as f32 / most as f32).max(6.0);
                let col = if i == 0 { RED } else { BLK };
                layers.push(self.s.layer([560.0, y], Tracks::rule(d + 150), |dd| {
                    dd.rect(560.0, y - 34.0, w, 36.0, col);
                }));
            }
        }
        let people = match c.company_people {
            0 => String::new(),
            1 => " with one person".to_string(),
            n => format!(" with {n} people"),
        };
        let s =
            format!("{:.1} hours together{people}, counted from what you tagged.", c.company_hours);
        layers.push(self.s.layer([X, 1820.0], Tracks::fade(2400), |d| {
            let px = fit(&s, Face::Inter, 34.0, ROOM, 0.0);
            text(d, X, 1820.0, &s, Face::Inter, px, GRY, Anchor::Start, 0.0);
        }));
        Some(scene("together", 5800, layers))
    }

    fn discovery(&mut self) -> Option<Scene> {
        let c = self.s.c.clone();
        let found = if self.s.unit == Unit::Year { c.new_artists } else { 0 };
        if found <= 0 && c.crush.is_none() {
            return None;
        }
        let mut layers = Vec::new();
        self.head("04 — New to you", None, &mut layers);
        let block_y = if found > 0 {
            let px = fit(&nf(found), Face::TightBlack, 380.0, ROOM, -18.0);
            let ls = -18.0 * px / 380.0;
            layers.push(self.s.counted([X, 620.0], Tracks::fade(200), found, 200, 1300, |d| {
                text(d, 64.0, 620.0, COUNT_TOKEN, Face::TightBlack, px, BLK, Anchor::Start, ls);
            }));
            let s = if found == 1 {
                "artist played for the first time."
            } else {
                "artists played for the first time."
            };
            layers.push(self.line(X, 760.0, s, Face::Inter, 44.0, BLK, ROOM, 500));
            860.0
        } else {
            300.0
        };
        if let Some(cr) = c.crush.clone() {
            let b = block_y;
            let mut l = self.s.layer([W / 2.0, b + 410.0], Tracks::wipe(1100), |d| {
                d.rect(0.0, b, W, 820.0, RED);
            });
            l.clip = Some(super::super::Clip { bounds: [0.0, b, W, 820.0], from: Edge::Left });
            layers.push(l);
            layers.push(self.s.layer([X, b + 110.0], Tracks::fade(1600), |d| {
                text(
                    d,
                    X,
                    b + 110.0,
                    "The crush",
                    Face::InterBold,
                    40.0,
                    PAPER,
                    Anchor::Start,
                    0.0,
                );
            }));
            let px = fit(&cr.name, Face::TightBlack, 210.0, ROOM, -10.0);
            let name = clip_text(&cr.name, Face::TightBlack, px, ROOM, -10.0 * px / 210.0);
            layers.push(self.s.layer([X, b + 320.0], rise(1700), |d| {
                text(
                    d,
                    70.0,
                    b + 320.0,
                    &name,
                    Face::TightBlack,
                    px,
                    PAPER,
                    Anchor::Start,
                    -10.0 * px / 210.0,
                );
            }));
            let plays = count_of(cr.plays, "play", "plays");
            let since = match c.crush_since.and_then(|t| c.day_month(t)) {
                Some(day) => format!("{plays} — all since {day}."),
                None => format!("{plays}, every one of them new."),
            };
            layers.push(self.line(X, b + 430.0, &since, Face::Inter, 46.0, PAPER, ROOM, 2000));
            let mut picks: Vec<(String, i64)> = Vec::new();
            if let Some(a) = &c.crush_album {
                picks.push((a.name.clone(), a.plays));
            }
            if let Some(t) =
                c.crush_track.as_ref().filter(|t| picks.first().is_none_or(|p| p.0 != t.name))
            {
                picks.push((t.name.clone(), t.plays));
            }
            if !picks.is_empty() {
                layers.push(self.s.drawn([X, b + 490.0], 2100, 900, |d| {
                    d.drawn_poly(&[(X, b + 490.0), (RIGHT, b + 490.0)], PAPER, 2.0, 1.0)
                }));
            }
            for (k, (t, n)) in picks.iter().enumerate() {
                let y = b + 570.0 + 80.0 * k as f32;
                let n = nf(*n);
                let t = clip_text(t, Face::TightBold, 44.0, ROOM - 160.0, 0.0);
                layers.push(self.s.layer([X, y], Tracks::fade(2200 + 100 * k as u32), |d| {
                    text(d, X, y, &t, Face::TightBold, 44.0, PAPER, Anchor::Start, 0.0);
                    text(d, RIGHT, y, &n, Face::TightBold, 44.0, PAPER, Anchor::End, 0.0);
                }));
            }
        }
        if found > 0 && c.artists > 0 {
            let share = found as f64 / c.artists as f64;
            let s = if (0.42..0.5).contains(&share) {
                "Almost half the artists you played were new.".to_string()
            } else if share >= 0.5 {
                "More than half the artists you played were new.".to_string()
            } else {
                format!("{} of the {} artists you played were new.", nf(found), nf(c.artists))
            };
            layers.push(self.line(X, 1800.0, &s, Face::Inter, 40.0, BLK, ROOM, 2600));
        }
        Some(scene("discovery", 5600, layers))
    }

    fn poster(&mut self) -> Scene {
        let c = self.s.c.clone();
        let mut layers = Vec::new();
        self.head("Tapedeck Mixdown", Some(&c.label), &mut layers);
        layers.push(self.giant(64.0, 470.0, &c.label, 330.0, ROOM, RED, -5.5, Edge::Bottom, 200));

        let plus = if c.hours_are_a_floor() { "+" } else { "" };
        let min = self.s.minutes();
        let stats: Vec<(&str, String)> = [
            ("Scrobbles", c.plays, ""),
            ("Minutes", min, plus),
            ("Artists", c.artists, ""),
            ("Albums", c.albums, ""),
            ("Tracks", c.tracks, ""),
            ("Sides", c.sides, ""),
        ]
        .into_iter()
        .filter(|(_, v, _)| *v > 0)
        .map(|(k, v, p)| (k, format!("{}{p}", nf(v))))
        .collect();
        for (k, (lab, val)) in stats.iter().enumerate() {
            let x = X + 470.0 * (k % 2) as f32;
            let y = 560.0 + 230.0 * (k / 2) as f32;
            let d = 500 + 120 * k as u32;
            layers.push(self.rule(y, x, x + 450.0, 3.0, d));
            let lab = lab.to_string();
            layers.push(self.s.layer([x, y + 50.0], Tracks::fade(d + 100), |dd| {
                text(dd, x, y + 50.0, &lab, Face::Inter, 34.0, GRY, Anchor::Start, 0.0)
            }));
            let px = fit(val, Face::TightBlack, 120.0, 450.0, -5.0);
            let val = val.clone();
            layers.push(self.s.layer([x, y + 170.0], rise(d + 150), |dd| {
                text(
                    dd,
                    x - 4.0,
                    y + 170.0,
                    &val,
                    Face::TightBlack,
                    px,
                    BLK,
                    Anchor::Start,
                    -5.0 * px / 120.0,
                );
            }));
        }
        layers.push(self.rule(1290.0, X, RIGHT, 3.0, 1300));
        let n = c.sub.len();
        let peak = c.sub.iter().copied().max().unwrap_or(0);
        if n >= 2 && peak > 0 {
            let head = match self.s.unit {
                Unit::Year => "Month by month",
                Unit::Month => "Week by week",
                Unit::Week => "Day by day",
            };
            layers.push(self.s.layer([X, 1340.0], Tracks::fade(1350), |d| {
                text(d, X, 1340.0, head, Face::Inter, 34.0, GRY, Anchor::Start, 0.0)
            }));
            let gap = 17.0;
            let bw = (ROOM - gap * (n as f32 - 1.0)) / n as f32;
            let at = c.sub.iter().position(|v| *v == peak).unwrap_or(0);
            for (i, v) in c.sub.iter().enumerate() {
                let x = X + (bw + gap) * i as f32;
                let h = 260.0 * *v as f32 / peak as f32;
                if *v > 0 {
                    let col = if i == at { RED } else { BLK };
                    layers.push(self.s.layer(
                        [x, 1640.0],
                        Tracks::stand(1400 + 50 * i as u32),
                        |d| {
                            d.rect(x, 1640.0 - h, bw, h, col);
                        },
                    ));
                }
            }
            let labels: Vec<String> = (0..n).map(|i| self.s.bucket_label(i)).collect();
            layers.push(self.s.layer([X, 1690.0], Tracks::fade(1400), |d| {
                for (i, l) in labels.iter().enumerate() {
                    let px = fit(l, Face::InterBold, 30.0, bw + gap, 0.0);
                    text(
                        d,
                        X + (bw + gap) * i as f32 + bw / 2.0,
                        1690.0,
                        l,
                        Face::InterBold,
                        px,
                        GRY,
                        Anchor::Middle,
                        0.0,
                    );
                }
            }));
        }
        let mut tops = Vec::new();
        if let Some(a) = &c.top_artist {
            tops.push(format!("Top artist  {}", a.name));
        }
        if let Some(t) = &c.top_track {
            tops.push(format!("Top track  {}", t.title));
        }
        for (k, t) in tops.iter().enumerate() {
            let y = 1800.0 + 50.0 * k as f32;
            let t = clip_text(t, Face::InterBold, 36.0, 820.0, 0.0);
            layers.push(self.s.layer([X, y], Tracks::fade(2100 + 100 * k as u32), |d| {
                text(d, X, y, &t, Face::InterBold, 36.0, BLK, Anchor::Start, 0.0)
            }));
        }
        layers.push(self.s.layer([970.0, 1830.0], Tracks::slap(2400), |d| {
            d.rect(940.0, 1800.0, 60.0, 60.0, RED);
        }));
        scene("outro", 7000, layers)
    }
}

pub(super) fn build(s: S<'_>) -> Mixdown {
    let mut b = Swiss { s };
    let mut scenes = vec![b.intro()];
    scenes.extend(b.minutes());
    scenes.extend(b.records());
    scenes.extend(b.together());
    scenes.extend(b.discovery());
    scenes.push(b.poster());
    let mut d = Doc::new(W, H);
    d.rect(0.0, 0.0, W, H, PAPER);
    let background = d.into_fragment();
    b.s.finish(Style::Swiss, background, scenes)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A dot stands for a round number of scrobbles, and there are never more
    /// dots than the grid holds.
    #[test]
    fn a_dot_is_a_round_number_and_the_grid_never_overflows() {
        assert_eq!(per_dot(300, 330), 1);
        assert_eq!(per_dot(33_005, 330), 200);
        assert_eq!(per_dot(21_390, 330), 100);
        for of in [1, 329, 331, 999, 5_000, 123_456] {
            let s = per_dot(of, 330);
            assert!(ceil_div(of, s) <= 330, "{of} at {s}");
            let lead = s.to_string().chars().next().unwrap();
            assert!(['1', '2', '5'].contains(&lead), "{s}");
        }
    }
}
