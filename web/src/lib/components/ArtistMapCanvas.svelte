<script lang="ts">
	// The Artist Map's drawing (#160): edges in SVG, artists as buttons over it,
	// so each node gets focus, Tab order and a label for free.
	//
	// Two layouts, as the design board draws them (INTEGRATION.md §3.3, §4):
	//
	// `genre`, the full map. Artists keep their Every Noise direction (left to
	// right dense to spiky, top to bottom organic to mechanical), but the raw
	// coordinates bunch whole scenes into one spot and leave most of the space
	// empty. So each axis is half its true position and half its rank among
	// what's shown, which spreads the panel evenly and keeps every neighbour on
	// the side it was on; then circles are pushed apart on screen, pulled back
	// towards where they belong. The map is dragged (or moved with the arrow
	// keys) to look around, and zooms (#184) with the buttons, a pinch, Ctrl or
	// ⌘ and the wheel, a double click, or + − 0. A plain wheel still scrolls the
	// page: the map fills most of it, and would otherwise be a trap.
	//
	// Circles are pushed apart once for each whole stage, and a zoom between
	// two stages sits between their layouts, so a pinch never works it out
	// again on every frame.
	//
	// `radial`, the artist page's embed: the centre in the middle, played
	// neighbours on an inner ring, "New to you" further out, two hops
	// outermost, on ellipses as wide as the panel. Each ring keeps its
	// artists in their Every Noise bearing order and is turned to agree with
	// those bearings, so the embed points the same way as the full map, but
	// is spaced evenly round the circle so a scene never piles up on one side.
	import { onDestroy, untrack } from 'svelte';
	import type { ArtistMapData, ArtistMapNode } from '#lib/api.js';
	import { copyText } from '#lib/copy.js';
	import { showArtwork } from '#lib/prefs.js';

	interface Props {
		data: ArtistMapData;
		layout?: 'genre' | 'radial';
		selected?: string | null;
		height?: number;
		/** Genre layout only: 0 frames everything shown; each stage is closer.
	 *  Bound: the map zooms itself too, and not only by whole stages. */
		zoom?: number;
		maxZoom?: number;
		onselect?: (detail: ArtistMapNode) => void;
	}

	let {
		data,
		layout = 'genre',
		selected = null,
		height = 600,
		zoom = $bindable(0),
		maxZoom = 4,
		onselect
	}: Props = $props();


	let width = $state(760);
	let toast = $state('');
	let toastTimer: ReturnType<typeof setTimeout> | null = null;
	onDestroy(() => toastTimer && clearTimeout(toastTimer));

	function say(msg: string) {
		toast = msg;
		if (toastTimer) clearTimeout(toastTimer);
		toastTimer = setTimeout(() => (toast = ''), 1800);
	}

	async function copy(n: ArtistMapNode) {
		say((await copyText(n.name)) ? `Copied “${n.name}” to the clipboard` : 'Couldn’t reach the clipboard');
	}

	// ── Dragging state (used by click, below) ──
	let dragging = $state(false);
	let moved = false;

	function click(e: MouseEvent, n: ArtistMapNode) {
		// The end of a drag that began on a node is not a click on it.
		if (moved) return;
		if (e.shiftKey) {
			e.preventDefault();
			void copy(n);
			return;
		}
		onselect?.(n);
	}

	function nodeKey(e: KeyboardEvent, n: ArtistMapNode) {
		if ((e.key === 'c' || e.key === 'C') && !e.metaKey && !e.ctrlKey && !e.altKey) {
			e.preventDefault();
			void copy(n);
		}
	}

	const PAD = 40;
	const exemplar = (id: string) => id.startsWith('x:');

	/** How much a circle grows with the zoom: enough for a face to be one. */
	const grow = (z: number) => 1 + z * 0.3;
	function size(n: ArtistMapNode, z = 0): number {
		if (layout === 'radial') {
			if (n.id === centre) return 64;
			if (n.hop === 2) return 16;
			if (!n.in_history) return 20;
			return Math.round(18 + 26 * Math.sqrt(n.plays / maxPlays));
		}
		return Math.round((n.in_history ? Math.min(48, 12 + 0.7 * Math.sqrt(n.plays)) : 16) * grow(z));
	}
	const labelW = (n: ArtistMapNode, big: boolean) => n.name.length * (big ? 8.2 : 6.6) + 16;
	const sub = (n: ArtistMapNode) =>
		n.hop === 2 ? '2 hops' : n.in_history ? `${n.plays.toLocaleString()} plays` : 'new to you';

	// ── Genre layout ──
	type Places2 = Map<string, { u: number; v: number }>;

	const scaleAt = (z: number) => Math.pow(1.7, z);

	// Laid out for one whole stage, as shares of the world: circles kept
	// apart, each pulled back towards its place. Kept until the data or the
	// panel changes.
	type Places = Map<string, { x: number; y: number }>;
	let stages = new Map<number, Places>();
	let laidOut: unknown[] = [];
	function stage(z: number, unit: Places2, worldW: number, worldH: number): Places {
		const known = stages.get(z);
		if (known) return known;
		const out: Places = new Map();
		const pts = data.nodes.map((n) => {
			const p = unit.get(n.id) ?? { u: 0.5, v: 0.5 };
			return { id: n.id, x: p.u * worldW, y: p.v * worldH, tx: p.u * worldW, ty: p.v * worldH, r: size(n, z) / 2 };
		});
		const gap = 6;
		for (let pass = 0; pass < 40; pass++) {
			let worst = 0;
			for (let i = 0; i < pts.length; i++) {
				const a = pts[i];
				for (let j = i + 1; j < pts.length; j++) {
					const b = pts[j];
					const min = a.r + b.r + gap;
					let dx = b.x - a.x, dy = b.y - a.y;
					if (Math.abs(dx) >= min || Math.abs(dy) >= min) continue;
					const d2 = dx * dx + dy * dy;
					if (d2 >= min * min) continue;
					let d = Math.sqrt(d2);
					if (d < 0.01) {
						dx = ((i * 7 + j) % 5) - 2 || 1;
						dy = ((i + j * 3) % 5) - 2 || 1;
						d = Math.hypot(dx, dy);
					}
					const push = (min - d) / 2;
					worst = Math.max(worst, push);
					a.x -= (dx / d) * push; a.y -= (dy / d) * push;
					b.x += (dx / d) * push; b.y += (dy / d) * push;
				}
			}
			for (const p of pts) {
				p.x += (p.tx - p.x) * 0.04; p.y += (p.ty - p.y) * 0.04;
				p.x = Math.min(Math.max(p.x, 0), worldW); p.y = Math.min(Math.max(p.y, 0), worldH);
			}
			if (worst < 0.5) break;
		}
		for (const p of pts) out.set(p.id, { x: p.x / worldW, y: p.y / worldH });
		stages.set(z, out);
		return out;
	}
	function between(unit: Places2, z: number, w: number, h: number): Places {
		const out: Places = new Map();
		if (layout !== 'genre') return out;
		if (laidOut[0] !== unit || laidOut[1] !== w || laidOut[2] !== h) {
			laidOut = [unit, w, h];
			stages = new Map();
		}
		const at = (s: number) =>
			stage(s, unit, Math.max(1, (w - PAD * 2) * scaleAt(s)), Math.max(1, (h - PAD * 2) * scaleAt(s)));
		const lo = Math.floor(z), f = z - lo;
		const a = at(lo), b = f ? at(lo + 1) : a;
		const ww = Math.max(1, (w - PAD * 2) * scaleAt(z)), wh = Math.max(1, (h - PAD * 2) * scaleAt(z));
		for (const [id, p] of a) {
			const q = b.get(id) ?? p;
			out.set(id, { x: (p.x + (q.x - p.x) * f) * ww, y: (p.y + (q.y - p.y) * f) * wh });
		}
		return out;
	}

	/** The point a gesture zooms about, for the one rescale it causes. */
	let about: { x: number; y: number } | null = null;
	let root = $state<HTMLElement>();
	function zoomTo(z: number, clientX: number, clientY: number) {
		const next = Math.min(maxZoom, Math.max(0, z));
		if (next === zoom) return;
		if (!root) return;
		const r = root.getBoundingClientRect();
		about = { x: clientX - r.left, y: clientY - r.top };
		zoom = next;
	}
	// Not `onwheel`: that listener would be passive, and this one stops the page
	// from zooming with the map.
	$effect(() => {
		const el = root;
		el?.addEventListener('wheel', wheel, { passive: false });
		return () => el?.removeEventListener('wheel', wheel);
	});
	function wheel(e: WheelEvent) {
		// A trackpad's pinch arrives as a wheel with Ctrl held.
		if (layout !== 'genre' || !(e.ctrlKey || e.metaKey)) return;
		e.preventDefault();
		const px = e.deltaY * (e.deltaMode === 1 ? 16 : 1);
		zoomTo(zoom - Math.max(-60, Math.min(60, px)) / 100, e.clientX, e.clientY);
	}
	function doubleClick(e: MouseEvent) {
		if (layout !== 'genre' || (e.target as HTMLElement).closest('.node')) return;
		zoomTo(Math.floor(zoom) + 1, e.clientX, e.clientY);
	}

	// The view: where the world's top-left corner sits on screen.
	let offX = $state(PAD), offY = $state(PAD);
	let lastScale = $state(1);
	let lastData = $state.raw<ArtistMapData | null>(null);
	function rescale(next: number) {
		// A pinch or the wheel zooms about where it is. The buttons keep the
		// selection in view if there is one, else the middle.
		const p = selected ? world.get(selected) : null;
		const k = next / lastScale;
		if (next === 1) { offX = PAD; offY = PAD; }
		else if (about) { offX = about.x - (about.x - offX) * k; offY = about.y - (about.y - offY) * k; }
		else if (p && k > 1) { offX = width / 2 - p.x; offY = height / 2 - p.y; }
		else { const cx = width / 2, cy = height / 2; offX = cx - (cx - offX) * k; offY = cy - (cy - offY) * k; }
		lastScale = next;
		about = null;
		clampView();
	}
	function clampView() {
		if (layout !== 'genre') return;
		const slack = 80;
		offX = Math.min(PAD + slack, Math.max(width - PAD - worldW - slack, offX));
		offY = Math.min(PAD + slack, Math.max(height - PAD - worldH - slack, offY));
		if (worldW <= width - PAD * 2) offX = PAD;
		if (worldH <= height - PAD * 2) offY = PAD;
	}

	// ── Dragging ──
	let startX = 0, startY = 0, baseX = 0, baseY = 0;
	// Fingers on the map, for the pinch.
	const fingers = new Map<number, { x: number; y: number }>();
	let pinch: { gap: number; zoom: number } | null = null;
	const spread = () => {
		const [a, b] = [...fingers.values()];
		return { gap: Math.max(1, Math.hypot(a.x - b.x, a.y - b.y)), x: (a.x + b.x) / 2, y: (a.y + b.y) / 2 };
	};
	function down(e: PointerEvent) {
		if (layout === 'genre' && e.pointerType === 'touch') {
			fingers.set(e.pointerId, { x: e.clientX, y: e.clientY });
			if (fingers.size === 2) {
				pinch = { gap: spread().gap, zoom };
				dragging = false;
				moved = true;
				return;
			}
		}
		if (!pannable || e.button !== 0 || pinch) return;
		dragging = true; moved = false;
		startX = e.clientX; startY = e.clientY; baseX = offX; baseY = offY;
	}
	function move(e: PointerEvent) {
		if (fingers.has(e.pointerId)) fingers.set(e.pointerId, { x: e.clientX, y: e.clientY });
		if (pinch && fingers.size === 2) {
			const s = spread();
			zoomTo(pinch.zoom + Math.log(s.gap / pinch.gap) / Math.log(1.7), s.x, s.y);
			return;
		}
		if (!dragging) return;
		const dx = e.clientX - startX, dy = e.clientY - startY;
		if (!moved && Math.hypot(dx, dy) < 4) return;
		if (!moved) (e.currentTarget as HTMLElement).setPointerCapture(e.pointerId);
		moved = true;
		offX = baseX + dx; offY = baseY + dy;
		clampView();
	}
	function up(e: PointerEvent) {
		fingers.delete(e.pointerId);
		if (fingers.size < 2) pinch = null;
		dragging = false;
		// Let the click that ends a drag see `moved`, then forget it.
		setTimeout(() => (moved = false), 0);
	}
	function panKey(e: KeyboardEvent) {
		if (layout !== 'genre' || e.metaKey || e.ctrlKey || e.altKey) return;
		// Zooming works from an artist too; moving is the map's own.
		const z = e.key === '+' || e.key === '=' ? Math.floor(zoom + 1) : e.key === '-' ? Math.ceil(zoom - 1) : e.key === '0' ? 0 : null;
		if (z !== null) {
			e.preventDefault();
			zoom = Math.min(maxZoom, Math.max(0, z));
			return;
		}
		if (!pannable || e.target !== e.currentTarget) return;
		const step = 80;
		const d = ({ ArrowLeft: [step, 0], ArrowRight: [-step, 0], ArrowUp: [0, step], ArrowDown: [0, -step] } as Record<string, number[]>)[e.key];
		if (!d) return;
		e.preventDefault();
		offX += d[0]; offY += d[1];
		clampView();
	}

	// ── Radial layout ──
	type Box = { x: number; y: number; w: number; h: number };
	function boxOf(n: ArtistMapNode, x: number, y: number): Box {
		const d = size(n), w = Math.max(d, labelW(n, false)) + 8;
		return { x: x - w / 2, y: y - d / 2, w, h: d + 38 };
	}
	const hits = (a: Box, b: Box) => a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h;

	function radial(ns: ArtistMapNode[], w: number, h: number, links: { from: string; to: string }[]) {
		const out = new Map<string, { px: number; py: number }>();
		const c = ns.find((n) => n.id === centre);
		if (!c) return out;
		const cx = w / 2, cy = h / 2 - 12;
		const rx = w / 2 - 70, ry = h / 2 - 56;
		out.set(c.id, { px: cx, py: cy });
		const placed: Box[] = [boxOf(c, cx, cy)];
		const rings: [ArtistMapNode[], number][] = [
			[ns.filter((n) => n.hop === 1 && n.in_history), 0.56],
			[ns.filter((n) => n.hop === 1 && !n.in_history), 0.84],
			[ns.filter((n) => n.hop === 2), 1]
		];
		for (const [ring, frac] of rings) {
			if (!ring.length) continue;
			// Every Noise bearing from the centre, the vertical stretch taken out.
			const items = ring
				.map((n) => ({ n, a: Math.atan2((n.y - c.y) / 15, n.x - c.x), f: frac }))
				.sort((p, q) => p.a - q.a);
			if (frac < 1) {
				// One scene's artists mostly share a bearing, which would put a
				// whole ring on one side. Keep their order round the circle, space
				// them evenly, and turn the ring so it agrees with the bearings as
				// a whole (their circular mean).
				const step = (2 * Math.PI) / items.length;
				let sx = 0, sy = 0;
				items.forEach((it, i) => { sx += Math.cos(it.a - i * step); sy += Math.sin(it.a - i * step); });
				const base = Math.atan2(sy, sx);
				items.forEach((it, i) => (it.a = base + i * step));
			} else {
				// Two hops out: straight out beyond the neighbour it's linked
				// through, siblings fanned a little either side.
				const seen = new Map<string, number>();
				for (const it of items) {
					const l = links.find((e) => e.from === it.n.id || e.to === it.n.id);
					const via = l && out.get(l.from === it.n.id ? l.to : l.from);
					if (!via) continue;
					const k = seen.get(l.from === it.n.id ? l.to : l.from) ?? 0;
					seen.set(l.from === it.n.id ? l.to : l.from, k + 1);
					it.a = Math.atan2((via.py - cy) / ry, (via.px - cx) / rx) + (k % 2 ? 1 : -1) * Math.ceil(k / 2) * 0.22;
				}
				items.sort((p, q) => p.a - q.a);
			}
			const at = (it: { a: number; f: number }) => ({
				x: cx + Math.cos(it.a) * rx * it.f,
				y: cy + Math.sin(it.a) * ry * it.f
			});
			// Turn neighbours apart along the ring until their names don't touch.
			for (let pass = 0; pass < 160; pass++) {
				let clash = false;
				for (let i = 0; i < items.length; i++) {
					const a = items[i], b = items[(i + 1) % items.length];
					if (a === b) break;
					const pa = at(a), pb = at(b);
					if (!hits(boxOf(a.n, pa.x, pa.y), boxOf(b.n, pb.x, pb.y))) continue;
					clash = true;
					a.a -= 0.02;
					b.a += 0.02;
				}
				if (!clash) break;
			}
			for (const it of items) {
				// Anything still on top of an inner ring steps outwards a little.
				let p = at(it);
				for (let k = 0; k < 6 && placed.some((b) => hits(boxOf(it.n, p.x, p.y), b)); k++) {
					it.f += 0.07;
					p = at(it);
				}
				const d = size(it.n), lw = labelW(it.n, false);
				const x = Math.min(Math.max(p.x, lw / 2 + 6), w - lw / 2 - 6);
				const y = Math.min(Math.max(p.y, d / 2 + 6), h - d / 2 - 40);
				out.set(it.n.id, { px: x, py: y });
				placed.push(boxOf(it.n, x, y));
			}
		}
		return out;
	}

	// ── Pictures (#184) ──
	// Only yours have one, and only on a circle big enough to tell a face:
	// below that a picture is a smudge, and the plain dot says more.
	let failed = $state(new Set<string>());
	const face = (n: ArtistMapNode, d: number, broken: Set<string>, show: boolean) =>
		show && d >= 24 && n.image_url && !broken.has(n.image_url) ? n.image_url : null;
	let centre = $derived(layout === 'radial' ? (data.center ?? data.nodes.find((n) => n.hop === 0)?.id ?? null) : null);
	// ── Sizes ──
	let maxPlays = $derived(Math.max(1, ...data.nodes.filter((n) => n.in_history && n.hop !== 0).map((n) => n.plays)));
	// Where each artist belongs, 0–1 on each axis: half true position, half rank.
	let unit = $derived.by(() => {
		const out = new Map<string, { u: number; v: number }>();
		const ns = data.nodes;
		if (!ns.length) return out;
		const axis = (get: (n: ArtistMapNode) => number) => {
			const vals = ns.map(get);
			const lo = Math.min(...vals), hi = Math.max(...vals);
			const order = ns.map((_, i) => i).sort((a, b) => vals[a] - vals[b]);
			const rank = new Array<number>(ns.length);
			order.forEach((idx, r) => (rank[idx] = ns.length > 1 ? r / (ns.length - 1) : 0.5));
			return vals.map((v, i) => 0.5 * (hi > lo ? (v - lo) / (hi - lo) : 0.5) + 0.5 * rank[i]);
		};
		const us = axis((n) => n.x), vs = axis((n) => n.y);
		ns.forEach((n, i) => out.set(n.id, { u: us[i], v: vs[i] }));
		return out;
	});
	let scale = $derived(scaleAt(zoom));
	let worldW = $derived(Math.max(1, (width - PAD * 2) * scale));
	let worldH = $derived(Math.max(1, (height - PAD * 2) * scale));
	let world = $derived(between(unit, zoom, width, height));
	$effect.pre(() => {
		if (data !== lastData) { lastData = data; offX = PAD; offY = PAD; lastScale = scale; }
	});
	$effect.pre(() => {
		if (layout === 'genre' && scale !== lastScale) untrack(() => rescale(scale));
	});
	let pannable = $derived(layout === 'genre' && zoom > 0);
	// The embed draws what the board draws: the centre's own links, and for
	// each artist two hops out, its strongest link back to the inner rings.
	let drawn = $derived.by(() => {
		if (layout !== 'radial') return data.edges;
		const hop = new Map(data.nodes.map((n) => [n.id, n.hop ?? 0]));
		const best = new Map<string, { from: string; to: string; score: number }>();
		const out: { from: string; to: string; score: number }[] = [];
		for (const e of data.edges) {
			if (e.from === centre || e.to === centre) { out.push(e); continue; }
			const [far, near] = hop.get(e.from) === 2 ? [e.from, e.to] : [e.to, e.from];
			if (hop.get(far) !== 2 || hop.get(near) !== 1) continue;
			const cur = best.get(far);
			if (!cur || e.score > cur.score) best.set(far, e);
		}
		return [...out, ...best.values()];
	});
	let positions = $derived.by(() => {
		if (layout === 'radial') return radial(data.nodes, width, height, drawn);
		const out = new Map<string, { px: number; py: number }>();
		for (const [id, p] of world) {
			const px = offX + p.x, py = offY + p.y;
			if (px < -60 || px > width + 60 || py < -60 || py > height + 60) continue;
			out.set(id, { px, py });
		}
		return out;
	});
	let neighbours = $derived.by(() => {
		const s = new Set<string>();
		if (!selected) return s;
		for (const e of data.edges) {
			if (e.from === selected) s.add(e.to);
			if (e.to === selected) s.add(e.from);
		}
		return s;
	});
	// Names written without hovering. In the embed, all of them. On the full
	// map: the selection and its neighbours, then the most played, each only
	// where it touches no name already written.
	let labelled = $derived.by(() => {
		const keep = new Set<string>();
		if (layout === 'radial') {
			for (const n of data.nodes) keep.add(n.id);
			return keep;
		}
		// A name may cross a small circle (it sits on its own pill), but not
		// another name or a big circle, which reads as a different artist.
		const boxes: Box[] = [];
		for (const n of data.nodes) {
			const p = positions.get(n.id);
			const d = size(n, zoom);
			if (p && d >= 30) boxes.push({ x: p.px - d / 2 + 4, y: p.py - d / 2 + 4, w: d - 8, h: d - 8 });
		}
		const order = [...data.nodes].sort((a, b) => {
			const pri = (n: ArtistMapNode) => (n.id === selected ? 3 : neighbours.has(n.id) ? 2 : n.in_history ? 1 : 0);
			return pri(b) - pri(a) || b.plays - a.plays;
		});
		for (const n of order) {
			const p = positions.get(n.id);
			if (!p || p.px < 0 || p.px > width || p.py < 0 || p.py > height) continue;
			const big = n.id === selected;
			const lw = labelW(n, big), top = p.py + size(n, zoom) / 2 + 3;
			const box = { x: p.px - lw / 2, y: top, w: lw, h: big ? 22 : 18 };
			const forced = n.id === selected || neighbours.has(n.id);
			if (!forced) {
				if (box.x < 0 || box.x + box.w > width || box.y + box.h > height) continue;
				if (boxes.some((b) => hits(box, b))) continue;
			}
			boxes.push(box);
			keep.add(n.id);
		}
		return keep;
	});
	/** How far a name moves along to stay inside the panel, at its edges. */
	const nudge = (x: number, w: number) => Math.round(Math.max(0, w / 2 + 4 - x) - Math.max(0, x + w / 2 + 4 - width));
</script>

<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
<div class="amap" class:pannable class:dragging style="height:{height}px;" bind:clientWidth={width} bind:this={root}
	ondblclick={doubleClick}
	onpointerdown={down} onpointermove={move} onpointerup={up} onpointercancel={up}
	tabindex={layout === 'genre' ? 0 : -1} role={layout === 'genre' ? 'application' : undefined}
	aria-label={layout === 'genre' ? 'Artist map. Plus and minus zoom; drag, or use the arrow keys, to move around.' : undefined}
	onkeydown={panKey}>
	<svg width={width} height={height} aria-hidden="true">
		{#each drawn as e (e.from + '|' + e.to)}
			{@const a = positions.get(e.from)}
			{@const b = positions.get(e.to)}
			{#if a && b}
				{@const far = layout === 'radial' && e.from !== centre && e.to !== centre}
				{@const on = !!selected && (e.from === selected || e.to === selected)}
				<line x1={a.px} y1={a.py} x2={b.px} y2={b.py}
					class="edge" class:new={exemplar(e.from) || exemplar(e.to)} class:far
					class:on={layout === 'genre' && on}
					class:dim={layout === 'genre' && !!selected && !on} />
			{/if}
		{/each}
	</svg>
	{#each data.nodes as n (n.id)}
		{@const p = positions.get(n.id)}
		{#if p}
			{@const d = size(n, zoom)}
			{@const pic = face(n, d, failed, $showArtwork)}
			{@const sel = layout === 'radial' ? n.id === centre : n.id === selected}
			<button class="node" class:new={!n.in_history} class:sel class:far={n.hop === 2}
				class:dim={layout === 'genre' && !!selected && n.id !== selected && !neighbours.has(n.id)}
				style="left:{p.px}px;top:{p.py}px;"
				title={`Shift-click to copy “${n.name}”`}
				aria-label={n.in_history ? `${n.name}, ${n.plays.toLocaleString()} plays` : `${n.name}, not in your history`}
				aria-pressed={sel}
				onclick={(e) => click(e, n)} onkeydown={(e) => nodeKey(e, n)}>
				<span class="dot" class:pic={!!pic} style="width:{d}px;height:{d}px;">
					{#if pic}
						<img src={pic} alt="" loading="lazy" draggable="false" referrerpolicy="no-referrer"
							onerror={() => (failed = new Set(failed).add(pic))}>
					{/if}
				</span>
				<span class="label" class:always={labelled.has(n.id)} class:radial={layout === 'radial'} style="margin-left:{nudge(p.px, labelW(n, sel))}px;">
					<span class="nm">{n.name}</span>
					{#if layout === 'radial' && !sel}<span class="sub">{sub(n)}</span>{/if}
				</span>
			</button>
		{/if}
	{/each}
	{#if toast}<div class="toast" role="status">{toast}</div>{/if}
</div>

<style>
	.amap {
		position: relative; width: 100%; overflow: hidden; outline: none; touch-action: pan-y; user-select: none;
		background:
			radial-gradient(circle at 25% 30%, color-mix(in srgb, var(--td-accent) 9%, transparent) 0, transparent 40%),
			radial-gradient(circle at 75% 75%, color-mix(in srgb, var(--td-accent-2) 11%, transparent) 0, transparent 42%);
	}
	.amap.pannable { cursor: grab; touch-action: none; }
	.amap.dragging { cursor: grabbing; }
	.amap:focus-visible { box-shadow: inset 0 0 0 2px var(--td-accent); }
	svg { position: absolute; inset: 0; pointer-events: none; }
	.edge { stroke: var(--td-accent); stroke-width: 2; opacity: 0.55; }
	.edge.new { stroke: var(--td-accent-2); stroke-dasharray: 6 5; }
	.edge.far { stroke: var(--td-muted-3); stroke-width: 1.5; stroke-dasharray: 3 5; opacity: 0.7; }
	.edge.on { stroke-width: 3; opacity: 0.85; }
	.edge.dim { opacity: 0.22; }
	.node {
		position: absolute; transform: translate(-50%, -50%);
		border: 0; padding: 0; background: none; cursor: pointer; color: var(--td-text);
		transition: opacity 0.15s;
	}
	.amap.dragging .node { cursor: grabbing; }
	.dot { display: block; box-sizing: border-box; border-radius: 50%; background: var(--td-accent); }
	.dot.pic { overflow: hidden; border: 2px solid var(--td-accent); }
	.dot img { display: block; width: 100%; height: 100%; object-fit: cover; }
	.node.new .dot {
		background: color-mix(in srgb, var(--td-accent-2) 14%, var(--td-surface));
		border: 2.5px solid var(--td-accent-2);
	}
	.node.far .dot { opacity: 0.75; }
	.node.far.new .dot { border-style: dashed; border-width: 2px; }
	.node.sel .dot {
		background: var(--td-panel); border: 0;
		box-shadow: 0 0 0 6px color-mix(in srgb, var(--td-accent) 38%, transparent);
	}
	.node.sel { z-index: 3; }
	.node.dim { opacity: 0.38; }
	.node:hover, .node:focus-visible { z-index: 4; }
	.node:focus-visible .dot { outline: 2px solid var(--td-text); outline-offset: 3px; }
	.label {
		position: absolute; left: 50%; top: calc(100% + 3px); transform: translateX(-50%);
		display: none; flex-direction: column; align-items: center; gap: 2px;
		pointer-events: none; white-space: nowrap;
	}
	.label.always, .node:hover .label, .node:focus-visible .label { display: flex; }
	.nm {
		font-size: 11.5px; font-weight: 700; color: var(--td-text);
		background: color-mix(in srgb, var(--td-surface) 88%, transparent);
		padding: 1px 7px; border-radius: 999px;
	}
	.label.radial .nm { font-size: 12.5px; }
	.sub { font-size: 11px; color: var(--td-muted); }
	.node.new .nm { font-style: italic; color: var(--td-muted); }
	.node.sel .nm { font-family: Caprasimo, serif; font-weight: 400; font-size: 15px; color: var(--td-text); font-style: normal; }
	.toast {
		position: absolute; left: 50%; bottom: 18px; transform: translateX(-50%);
		background: var(--td-panel); color: var(--td-on-accent); white-space: nowrap;
		padding: 9px 16px; border-radius: 999px; font-size: 13px; font-weight: 600; z-index: 5;
		box-shadow: 0 12px 32px color-mix(in srgb, var(--td-panel) 30%, transparent);
	}
	@media (prefers-reduced-motion: reduce) { .node { transition: none; } }
</style>
