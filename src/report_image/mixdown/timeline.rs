//! The arithmetic of a mixdown: where a layer is at a given millisecond.
//!
//! **This file has a twin**, `web/src/lib/mixdown.ts`. The browser plays a mixdown
//! by evaluating the same tracks the encoder does, so the two must agree on
//! every rule here: what a track is before its first key and after its last,
//! the easing, the order the transform is composed in, how a count rounds.
//! Change one, change the other — `the_browser_twin_follows_the_same_rules`
//! pins the numbers the TypeScript is written against.

use serde::{Deserialize, Serialize};

/// How a track approaches a key from the one before it.
///
/// `out` is the only curve the first mixdowns used and stays the default, so
/// a key written without `e` moves exactly as it always did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(as = MixdownEase)]
pub enum Ease {
    /// Cubic ease-out: fast away from the start, settling into the end.
    #[default]
    Out,
    /// Constant speed. What a spinning reel or a scrolling trace wants.
    Linear,
    /// Cubic ease-in-out: slow at both ends. For a ground that grows from a
    /// point to fill the frame.
    InOut,
    /// Ease-out that overshoots by about 9% and settles back: a sticker
    /// slapped on, a pill landing on a pile.
    Back,
}

fn is_out(e: &Ease) -> bool {
    *e == Ease::Out
}

/// One point on a track: at `t` milliseconds into the scene the value is `v`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[schema(as = MixdownKey)]
pub struct Key {
    pub t: u32,
    pub v: f32,
    /// The curve from the previous key to this one. Absent means `out`.
    #[serde(default, skip_serializing_if = "is_out")]
    pub e: Ease,
}

/// A stretch of a track that plays over and over.
///
/// Before `from_ms` the track is evaluated as written, which is where an
/// entrance goes; from `from_ms` on, time wraps every `period_ms`, so the keys
/// between `from_ms` and `from_ms + period_ms` loop for the rest of the scene.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[schema(as = MixdownRepeat)]
pub struct Repeat {
    pub from_ms: u32,
    pub period_ms: u32,
}

/// The edge a wipe starts from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(as = MixdownEdge)]
pub enum Edge {
    Left,
    Right,
    Top,
    Bottom,
}

/// A box a layer is revealed through, in the layer's own coordinates.
///
/// Drawn as a `clipPath` rectangle on the layer's group, so it moves with the
/// layer's transform — a headline can rise and wipe at once.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[schema(as = MixdownClip)]
pub struct Clip {
    /// `[x, y, width, height]` in mixdown pixels.
    pub bounds: [f32; 4],
    pub from: Edge,
}

/// How one layer moves. Every track is optional; an empty one means the
/// property stays at rest (opacity 1, no offset, scale 1).
///
/// Before a track's first key the value is the first key's, after its last
/// the last key's, and between two keys it eases out (cubic) from one to the
/// other.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(default)]
#[schema(as = MixdownTracks)]
pub struct Tracks {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub opacity: Vec<Key>,
    /// Horizontal offset in mixdown pixels.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub dx: Vec<Key>,
    /// Vertical offset in mixdown pixels; positive is down.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub dy: Vec<Key>,
    /// Uniform scale about the layer's `origin`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub scale: Vec<Key>,
    /// Horizontal scale about the `origin`, multiplied with `scale`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub scale_x: Vec<Key>,
    /// Vertical scale about the `origin`, multiplied with `scale`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub scale_y: Vec<Key>,
    /// Rotation about the `origin` in degrees, clockwise.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub rotate: Vec<Key>,
    /// How much of the layer's `clip` box is shown, 0 to 1. Ignored on a
    /// layer without a `clip`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub reveal: Vec<Key>,
    /// How much of the layer's stroke is drawn, 0 to 1. Ignored on a layer
    /// without a `draw_len`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub draw: Vec<Key>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repeat: Option<Repeat>,
}

/// A number that counts up while its layer is on screen.
///
/// The layer's `svg` carries the literal token `{{n}}` exactly once, and it is
/// replaced by the value at that moment, written with thousands separators.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[schema(as = MixdownCount)]
pub struct Count {
    pub from: i64,
    pub to: i64,
    pub start_ms: u32,
    pub end_ms: u32,
}

/// Where a layer is at one instant.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct State {
    pub opacity: f32,
    pub dx: f32,
    pub dy: f32,
    pub sx: f32,
    pub sy: f32,
    /// Degrees, clockwise.
    pub rot: f32,
    /// Share of the clip box shown; 1 at rest.
    pub reveal: f32,
    /// Share of the stroke drawn; 1 at rest.
    pub draw: f32,
}

/// Ease-out cubic: fast away from the start, settling into the end.
pub fn ease(p: f32) -> f32 {
    let q = 1.0 - p.clamp(0.0, 1.0);
    1.0 - q * q * q
}

/// The share of the way from one key to the next at progress `p`.
pub fn ease_with(e: Ease, p: f32) -> f32 {
    let p = p.clamp(0.0, 1.0);
    match e {
        Ease::Out => ease(p),
        Ease::Linear => p,
        Ease::InOut => {
            if p < 0.5 {
                4.0 * p * p * p
            } else {
                let q = -2.0 * p + 2.0;
                1.0 - q * q * q / 2.0
            }
        }
        Ease::Back => {
            const C1: f32 = 1.701_58;
            const C3: f32 = C1 + 1.0;
            let q = p - 1.0;
            1.0 + C3 * q * q * q + C1 * q * q
        }
    }
}

fn at(keys: &[Key], t: u32, rest: f32) -> f32 {
    let (Some(first), Some(last)) = (keys.first(), keys.last()) else {
        return rest;
    };
    if t <= first.t {
        return first.v;
    }
    if t >= last.t {
        return last.v;
    }
    for pair in keys.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        if t >= a.t && t < b.t {
            let span = (b.t - a.t).max(1) as f32;
            return a.v + (b.v - a.v) * ease_with(b.e, (t - a.t) as f32 / span);
        }
    }
    last.v
}

impl Key {
    /// A key reached with the default ease-out.
    pub fn at(t: u32, v: f32) -> Key {
        Key { t, v, e: Ease::Out }
    }

    /// A key reached along curve `e`.
    pub fn eased(t: u32, v: f32, e: Ease) -> Key {
        Key { t, v, e }
    }
}

fn key(t: u32, v: f32) -> Key {
    Key { t, v, e: Ease::Out }
}

fn key_e(t: u32, v: f32, e: Ease) -> Key {
    Key { t, v, e }
}

impl Tracks {
    /// The scene time the keys are read at: `t` itself, or `t` wrapped into
    /// the repeating stretch once it has been reached.
    pub fn local(&self, t: u32) -> u32 {
        match self.repeat {
            Some(r) if r.period_ms > 0 && t >= r.from_ms => {
                r.from_ms + (t - r.from_ms) % r.period_ms
            }
            _ => t,
        }
    }

    pub fn at(&self, t: u32) -> State {
        let t = self.local(t);
        let s = at(&self.scale, t, 1.0);
        State {
            opacity: at(&self.opacity, t, 1.0).clamp(0.0, 1.0),
            dx: at(&self.dx, t, 0.0),
            dy: at(&self.dy, t, 0.0),
            sx: s * at(&self.scale_x, t, 1.0),
            sy: s * at(&self.scale_y, t, 1.0),
            rot: at(&self.rotate, t, 0.0),
            reveal: at(&self.reveal, t, 1.0).clamp(0.0, 1.0),
            draw: at(&self.draw, t, 1.0).clamp(0.0, 1.0),
        }
    }

    /// These tracks with every track `other` sets laid over them — an
    /// entrance and a spin, a rise and a wipe. A track both set is `other`'s.
    pub fn and(mut self, other: Tracks) -> Tracks {
        fn over(mine: &mut Vec<Key>, theirs: Vec<Key>) {
            if !theirs.is_empty() {
                *mine = theirs;
            }
        }
        over(&mut self.opacity, other.opacity);
        over(&mut self.dx, other.dx);
        over(&mut self.dy, other.dy);
        over(&mut self.scale, other.scale);
        over(&mut self.scale_x, other.scale_x);
        over(&mut self.scale_y, other.scale_y);
        over(&mut self.rotate, other.rotate);
        over(&mut self.reveal, other.reveal);
        over(&mut self.draw, other.draw);
        if other.repeat.is_some() {
            self.repeat = other.repeat;
        }
        self
    }

    /// Every key of every track, for the checks that a scene has settled.
    #[cfg(test)]
    pub fn keys(&self) -> impl Iterator<Item = &Key> {
        [
            &self.opacity,
            &self.dx,
            &self.dy,
            &self.scale,
            &self.scale_x,
            &self.scale_y,
            &self.rotate,
            &self.reveal,
            &self.draw,
        ]
        .into_iter()
        .flatten()
    }

    /// Turn about the origin forever, a full turn every `period_ms`, from
    /// `start` on. A reel, a record, a starburst.
    pub fn spin(start: u32, period_ms: u32) -> Tracks {
        Tracks {
            rotate: vec![key(start, 0.0), key_e(start + period_ms, 360.0, Ease::Linear)],
            repeat: Some(Repeat { from_ms: start, period_ms }),
            ..Default::default()
        }
    }

    /// Wipe into view across the layer's `clip` box.
    pub fn wipe(start: u32) -> Tracks {
        Tracks {
            reveal: vec![key(start, 0.0), key_e(start + 900, 1.0, Ease::InOut)],
            ..Default::default()
        }
    }

    /// Draw a stroke from its start to its end. Needs `draw_len` on the layer.
    pub fn draw(start: u32, ms: u32) -> Tracks {
        Tracks {
            draw: vec![key(start, 0.0), key_e(start + ms, 1.0, Ease::InOut)],
            ..Default::default()
        }
    }

    /// Grow from nothing about the origin to full size: the ground of a new
    /// scene spreading out from a point. (Not the `reveal` *track*, which is
    /// how much of a clip box a wipe shows.)
    pub fn spread(start: u32) -> Tracks {
        Tracks {
            scale: vec![key(start, 0.0), key_e(start + 1000, 1.0, Ease::InOut)],
            ..Default::default()
        }
    }

    /// Fall in from above with a turn, overshoot, and land: a pill on a pile.
    pub fn tumble(start: u32) -> Tracks {
        Tracks {
            opacity: vec![key(start, 0.0), key(start + 200, 1.0)],
            dy: vec![key(start, -1400.0), key_e(start + 1000, 0.0, Ease::Back)],
            rotate: vec![key(start, -70.0), key_e(start + 1000, 0.0, Ease::Back)],
            ..Default::default()
        }
    }

    /// Pop in with an overshoot: a sticker slapped on.
    pub fn slap(start: u32) -> Tracks {
        Tracks {
            opacity: vec![key(start, 0.0), key(start + 160, 1.0)],
            scale: vec![key(start, 0.2), key_e(start + 700, 1.0, Ease::Back)],
            ..Default::default()
        }
    }

    /// Fade in while rising into place: the entrance most text makes.
    pub fn rise(start: u32) -> Tracks {
        Tracks {
            opacity: vec![key(start, 0.0), key(start + 420, 1.0)],
            dy: vec![key(start, 44.0), key(start + 560, 0.0)],
            ..Default::default()
        }
    }

    /// Fade in while growing to full size about the origin.
    pub fn pop(start: u32) -> Tracks {
        Tracks {
            opacity: vec![key(start, 0.0), key(start + 320, 1.0)],
            scale: vec![key(start, 0.82), key(start + 520, 1.0)],
            ..Default::default()
        }
    }

    /// Grow upwards from the origin, the way a bar stands up from a baseline.
    pub fn stand(start: u32) -> Tracks {
        Tracks { scale_y: vec![key(start, 0.0), key(start + 640, 1.0)], ..Default::default() }
    }

    /// Draw out to the right from the origin, the way a rule is ruled.
    pub fn rule(start: u32) -> Tracks {
        Tracks { scale_x: vec![key(start, 0.0), key(start + 520, 1.0)], ..Default::default() }
    }

    /// Nothing more than a fade.
    pub fn fade(start: u32) -> Tracks {
        Tracks { opacity: vec![key(start, 0.0), key(start + 420, 1.0)], ..Default::default() }
    }
}

impl Count {
    pub fn at(&self, t: u32) -> i64 {
        if t <= self.start_ms {
            return self.from;
        }
        if t >= self.end_ms {
            return self.to;
        }
        let p = (t - self.start_ms) as f32 / (self.end_ms - self.start_ms).max(1) as f32;
        self.from + ((self.to - self.from) as f64 * ease(p) as f64).round() as i64
    }
}

/// The SVG `transform` for a state, or `None` when the layer is at rest.
///
/// Composed as: move the origin to zero, scale, rotate, move it back, then
/// offset. So a scale or a turn never drifts the layer and an offset is never
/// scaled or turned.
pub fn transform(s: &State, origin: [f32; 2]) -> Option<String> {
    let [ox, oy] = origin;
    let moved = s.dx.abs() > 0.005 || s.dy.abs() > 0.005;
    let scaled = (s.sx - 1.0).abs() > 0.0005 || (s.sy - 1.0).abs() > 0.0005;
    let turned = s.rot.abs() > 0.0005;
    if !scaled && !turned {
        return moved.then(|| format!("translate({:.2} {:.2})", s.dx, s.dy));
    }
    let mut out = format!("translate({:.2} {:.2})", s.dx + ox, s.dy + oy);
    if turned {
        out.push_str(&format!(" rotate({:.3})", s.rot));
    }
    if scaled {
        out.push_str(&format!(" scale({:.4} {:.4})", s.sx, s.sy));
    }
    out.push_str(&format!(" translate({:.2} {:.2})", -ox, -oy));
    Some(out)
}

/// The part of a clip box that is shown at `p`, as `[x, y, w, h]`.
pub fn clip_rect(c: &Clip, p: f32) -> [f32; 4] {
    let [x, y, w, h] = c.bounds;
    let p = p.clamp(0.0, 1.0);
    match c.from {
        Edge::Left => [x, y, w * p, h],
        Edge::Right => [x + w * (1.0 - p), y, w * p, h],
        Edge::Top => [x, y, w, h * p],
        Edge::Bottom => [x, y + h * (1.0 - p), w, h * p],
    }
}

/// The `stroke-dashoffset` that shows share `p` of a stroke `len` long whose
/// `stroke-dasharray` is `len len`. Written where the layer has `{{dash}}`.
pub fn dash_offset(len: f32, p: f32) -> String {
    format!("{:.2}", len * (1.0 - p.clamp(0.0, 1.0)))
}

/// How visible the whole scene is at `t`: full, except for the fade that
/// hands over to the next scene. The last scene has `fade_out_ms = 0` and is
/// simply held.
pub fn envelope(t: u32, duration_ms: u32, fade_out_ms: u32) -> f32 {
    if fade_out_ms == 0 || t + fade_out_ms <= duration_ms {
        return 1.0;
    }
    (duration_ms.saturating_sub(t) as f32 / fade_out_ms as f32).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A track holds its first value until it starts and its last once it has
    /// finished. This is what lets a layer sit invisible until its turn
    /// without a key at zero.
    #[test]
    fn a_track_holds_before_its_first_key_and_after_its_last() {
        let t = Tracks::rise(500);
        assert_eq!(t.at(0).opacity, 0.0);
        assert_eq!(t.at(0).dy, 44.0);
        assert_eq!(t.at(5000).opacity, 1.0);
        assert_eq!(t.at(5000).dy, 0.0);
        let rest = Tracks::default().at(123);
        assert_eq!(
            rest,
            State {
                opacity: 1.0,
                dx: 0.0,
                dy: 0.0,
                sx: 1.0,
                sy: 1.0,
                rot: 0.0,
                reveal: 1.0,
                draw: 1.0
            }
        );
    }

    /// The exact numbers `web/src/lib/mixdown.ts` is written against. If these
    /// change, the browser and the video stop showing the same thing.
    #[test]
    fn the_browser_twin_follows_the_same_rules() {
        assert_eq!(ease(0.5), 0.875);
        let t = Tracks { dx: vec![key(0, 0.0), key(1000, 100.0)], ..Default::default() };
        assert_eq!(t.at(500).dx, 87.5);
        let c = Count { from: 0, to: 21_390, start_ms: 200, end_ms: 1200 };
        assert_eq!(c.at(0), 0);
        assert_eq!(c.at(700), 18_716);
        assert_eq!(c.at(1200), 21_390);
        assert_eq!(c.at(9000), 21_390, "a count ends on the real figure, never near it");
        assert_eq!(envelope(0, 4000, 240), 1.0);
        assert_eq!(envelope(3880, 4000, 240), 0.5);
        assert_eq!(envelope(4000, 4000, 240), 0.0);
        assert_eq!(envelope(4000, 4000, 0), 1.0);
        // The curves added for the styled mixdowns.
        assert_eq!(ease_with(Ease::Linear, 0.25), 0.25);
        assert_eq!(ease_with(Ease::InOut, 0.25), 0.0625);
        assert!((ease_with(Ease::Back, 0.5) - 1.087_697_5).abs() < 1e-5);
        let spin = Tracks::spin(1000, 2000);
        assert_eq!(spin.at(500).rot, 0.0);
        assert_eq!(spin.at(1500).rot, 90.0);
        assert_eq!(spin.at(3500).rot, 90.0, "the second turn repeats the first");
        let c = Clip { bounds: [100.0, 200.0, 400.0, 50.0], from: Edge::Left };
        assert_eq!(clip_rect(&c, 0.5), [100.0, 200.0, 200.0, 50.0]);
        let c = Clip { from: Edge::Bottom, ..c };
        assert_eq!(clip_rect(&c, 0.25), [100.0, 237.5, 400.0, 12.5]);
        assert_eq!(dash_offset(1000.0, 0.25), "750.00");
    }

    #[test]
    fn a_turn_is_about_the_origin_and_before_the_scale() {
        let rest = Tracks::default().at(0);
        let turned = State { rot: 90.0, ..rest };
        assert_eq!(
            transform(&turned, [10.0, 20.0]).as_deref(),
            Some("translate(10.00 20.00) rotate(90.000) translate(-10.00 -20.00)")
        );
        let both = State { rot: -12.0, sx: 2.0, sy: 2.0, dy: 5.0, ..rest };
        assert_eq!(
            transform(&both, [0.0, 0.0]).as_deref(),
            Some(
                "translate(0.00 5.00) rotate(-12.000) scale(2.0000 2.0000) translate(-0.00 -0.00)"
            )
        );
    }

    /// A key written without a curve reads back as the old ease-out, so a
    /// mixdown saved before curves existed plays exactly as it did.
    #[test]
    fn a_key_without_a_curve_is_the_old_ease_out() {
        let k: Key = serde_json::from_str(r#"{"t":10,"v":2.5}"#).unwrap();
        assert_eq!(k.e, Ease::Out);
        assert_eq!(serde_json::to_string(&k).unwrap(), r#"{"t":10,"v":2.5}"#);
        let k = key_e(0, 1.0, Ease::Back);
        assert_eq!(serde_json::to_string(&k).unwrap(), r#"{"t":0,"v":1.0,"e":"back"}"#);
    }

    #[test]
    fn a_layer_at_rest_writes_no_transform() {
        let rest = Tracks::default().at(0);
        assert_eq!(transform(&rest, [10.0, 20.0]), None);
        let moved = State { dy: 12.0, ..rest };
        assert_eq!(transform(&moved, [10.0, 20.0]).as_deref(), Some("translate(0.00 12.00)"));
        let scaled = State { sy: 0.5, ..rest };
        assert_eq!(
            transform(&scaled, [10.0, 20.0]).as_deref(),
            Some("translate(10.00 20.00) scale(1.0000 0.5000) translate(-10.00 -20.00)")
        );
    }
}
