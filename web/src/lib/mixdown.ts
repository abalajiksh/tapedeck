/**
 * Playing a report mixdown: where a layer is at a given millisecond.
 *
 * **This file has a twin**, `src/report_image/mixdown/timeline.rs`. The server
 * draws every layer and evaluates the same tracks for each frame of the
 * video; this is the same arithmetic for the browser, so the mixdown on screen
 * and the MP4 show the same thing. Change one, change the other — the Rust
 * test `the_browser_twin_follows_the_same_rules` holds the numbers both are
 * written against (ease(0.5) = 0.875, a 0→21,390 count at its midpoint =
 * 18,716).
 */
import type {
	MixdownClip,
	MixdownCount,
	MixdownEase,
	MixdownKey,
	MixdownLayer,
	MixdownScene,
	MixdownTracks
} from '#lib/api.js';

/** The token a counting layer carries where its number goes. */
export const COUNT_TOKEN = '{{n}}';
/** The token a drawing layer carries as its `stroke-dashoffset`. */
export const DRAW_TOKEN = '{{dash}}';

/** Ease-out cubic. */
export function ease(p: number): number {
	const q = 1 - Math.min(1, Math.max(0, p));
	return 1 - q * q * q;
}

/** The share of the way from one key to the next at progress `p`. */
export function easeWith(e: MixdownEase | undefined, p: number): number {
	p = Math.min(1, Math.max(0, p));
	switch (e ?? 'out') {
		case 'linear':
			return p;
		case 'in_out': {
			if (p < 0.5) return 4 * p * p * p;
			const q = -2 * p + 2;
			return 1 - (q * q * q) / 2;
		}
		case 'back': {
			const c1 = 1.70158;
			const c3 = c1 + 1;
			const q = p - 1;
			return 1 + c3 * q * q * q + c1 * q * q;
		}
		default:
			return ease(p);
	}
}

/** The scene time a layer's keys are read at, wrapped once a repeat is reached. */
export function local(tr: MixdownTracks, t: number): number {
	const r = tr.repeat;
	if (r && r.period_ms > 0 && t >= r.from_ms) return r.from_ms + ((t - r.from_ms) % r.period_ms);
	return t;
}

function at(keys: MixdownKey[] | undefined, t: number, rest: number): number {
	if (!keys || keys.length === 0) return rest;
	const first = keys[0];
	const last = keys[keys.length - 1];
	if (t <= first.t) return first.v;
	if (t >= last.t) return last.v;
	for (let i = 0; i + 1 < keys.length; i++) {
		const a = keys[i];
		const b = keys[i + 1];
		if (t >= a.t && t < b.t) {
			return a.v + (b.v - a.v) * easeWith(b.e, (t - a.t) / Math.max(1, b.t - a.t));
		}
	}
	return last.v;
}

export interface LayerState {
	opacity: number;
	/** The SVG `transform`, or an empty string when the layer is at rest. */
	transform: string;
	/** The shown part of the layer's clip box, or null when it has none. */
	clip: [number, number, number, number] | null;
	/** Share of the stroke drawn, 0–1. */
	draw: number;
}

/** The shown part of a clip box at `p`, as `[x, y, w, h]`. */
export function clipRect(c: MixdownClip, p: number): [number, number, number, number] {
	const [x, y, w, h] = c.bounds;
	p = Math.min(1, Math.max(0, p));
	switch (c.from) {
		case 'left':
			return [x, y, w * p, h];
		case 'right':
			return [x + w * (1 - p), y, w * p, h];
		case 'top':
			return [x, y, w, h * p];
		default:
			return [x, y + h * (1 - p), w, h * p];
	}
}

/** The `stroke-dashoffset` that shows share `p` of a stroke `len` long. */
export function dashOffset(len: number, p: number): string {
	return (len * (1 - Math.min(1, Math.max(0, p)))).toFixed(2);
}

/** A layer's opacity, transform, clip and stroke at `t` milliseconds into its scene. */
export function layerState(layer: MixdownLayer, t: number): LayerState {
	const tr = layer.tracks;
	t = local(tr, t);
	const s = at(tr.scale, t, 1);
	const sx = s * at(tr.scale_x, t, 1);
	const sy = s * at(tr.scale_y, t, 1);
	const dx = at(tr.dx, t, 0);
	const dy = at(tr.dy, t, 0);
	const rot = at(tr.rotate, t, 0);
	const [ox, oy] = layer.origin;
	const moved = Math.abs(dx) > 0.005 || Math.abs(dy) > 0.005;
	const scaled = Math.abs(sx - 1) > 0.0005 || Math.abs(sy - 1) > 0.0005;
	const turned = Math.abs(rot) > 0.0005;
	let transform = '';
	if (scaled || turned) {
		// Origin to zero, scale, turn, back, then offset — so a scale or a
		// turn never drifts the layer and an offset is never scaled.
		transform = `translate(${dx + ox} ${dy + oy})`;
		if (turned) transform += ` rotate(${rot})`;
		if (scaled) transform += ` scale(${sx} ${sy})`;
		transform += ` translate(${-ox} ${-oy})`;
	} else if (moved) {
		transform = `translate(${dx} ${dy})`;
	}
	const reveal = Math.min(1, Math.max(0, at(tr.reveal, t, 1)));
	return {
		opacity: Math.min(1, Math.max(0, at(tr.opacity, t, 1))),
		transform,
		clip: layer.clip ? clipRect(layer.clip, reveal) : null,
		draw: Math.min(1, Math.max(0, at(tr.draw, t, 1)))
	};
}

/** The value a counting layer shows at `t`. Ends on the real figure. */
export function countAt(c: MixdownCount, t: number): number {
	if (t <= c.start_ms) return c.from;
	if (t >= c.end_ms) return c.to;
	const p = (t - c.start_ms) / Math.max(1, c.end_ms - c.start_ms);
	return c.from + Math.round((c.to - c.from) * ease(p));
}

/**
 * Thousands separators the way the server writes them — commas, whatever the
 * browser's locale — so a figure in the mixdown reads the same as in the video
 * and on the card.
 */
export function thousands(n: number): string {
	// A loop rather than the usual `\B(?=(\d{3})+(?!\d))` lookahead, which
	// backtracks on a long run of digits. Same output for every number,
	// negatives and `NaN`/`Infinity` included.
	const s = String(Math.trunc(n));
	const digits = s.startsWith('-') ? s.slice(1) : s;
	if (!/^\d+$/.test(digits)) return s;
	let out = '';
	for (let i = 0; i < digits.length; i++) {
		if (i > 0 && (digits.length - i) % 3 === 0) out += ',';
		out += digits[i];
	}
	return (digits === s ? '' : '-') + out;
}

/** How visible the whole scene is at `t`: full, until it hands over. */
export function envelope(scene: MixdownScene, t: number): number {
	if (scene.fade_out_ms === 0 || t + scene.fade_out_ms <= scene.duration_ms) return 1;
	return Math.min(1, Math.max(0, (scene.duration_ms - t) / scene.fade_out_ms));
}

/**
 * The typefaces the styled mixdowns are set in, as the server embeds them
 * (`report_image::fonts::FILES`): family, file, and the weights it covers. A
 * variable file covers a range.
 */
export const MIXDOWN_FONTS: { family: string; file: string; weight: string }[] = [
	{ family: 'Bebas Neue', file: 'BebasNeue-Regular.ttf', weight: '400' },
	{ family: 'Space Mono', file: 'SpaceMono-Regular.ttf', weight: '400' },
	{ family: 'Space Mono', file: 'SpaceMono-Bold.ttf', weight: '700' },
	{ family: 'Space Grotesk', file: 'SpaceGrotesk-Variable.ttf', weight: '300 700' },
	{ family: 'JetBrains Mono', file: 'JetBrainsMono-Variable.ttf', weight: '100 800' },
	{ family: 'Inter Tight', file: 'InterTight-Variable.ttf', weight: '100 900' },
	{ family: 'Inter', file: 'Inter-Variable.ttf', weight: '100 900' },
	{ family: 'Archivo Black', file: 'ArchivoBlack-Regular.ttf', weight: '400' },
	{ family: 'Archivo', file: 'Archivo-Variable.ttf', weight: '100 900' }
];

/** The families each style draws in, to load before its first frame. */
export const STYLE_FAMILIES: Record<string, string[]> = {
	cassette: ['400 1em "Bebas Neue"', '400 1em "Space Mono"', '700 1em "Space Mono"'],
	signal: ['700 1em "Space Grotesk"', '400 1em "JetBrains Mono"', '700 1em "JetBrains Mono"'],
	swiss: ['900 1em "Inter Tight"', '800 1em "Inter Tight"', '400 1em "Inter"', '700 1em "Inter"'],
	pop: ['400 1em "Archivo Black"', '400 1em "Archivo"', '700 1em "Archivo"']
};
