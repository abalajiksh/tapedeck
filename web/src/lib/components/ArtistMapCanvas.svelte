<script lang="ts">
	// The Artist Map's drawing (#160): edges in SVG, artists as buttons over it,
	// so each node gets focus, Tab order and a label for free.
	//
	// Two layouts. `genre` places artists where their genres sit in Every
	// Noise space, framed to what is shown and compressed vertically like the
	// Genre Map (the space is fifteen times taller than wide). `radial` is the
	// artist page's embed: the centre in the middle, played neighbours on an
	// inner ring, "New to you" further out, two hops outermost — each at its
	// Every Noise bearing from the centre, so the embed agrees with the map.
	import { createEventDispatcher, onDestroy } from 'svelte';
	import type { ArtistMapData, ArtistMapNode } from '#lib/api.js';
	import { copyText } from '#lib/copy.js';

	export let data: ArtistMapData;
	export let layout: 'genre' | 'radial' = 'genre';
	export let selected: string | null = null;
	export let height = 600;
	/** Genre layout only: 0 frames everything shown, each stage closes in on
	 *  the selection. */
	export let zoom = 0;
	/** How many names are always written; the rest show on hover and focus. */
	export let labelCount = 28;

	const dispatch = createEventDispatcher<{ select: ArtistMapNode }>();

	let width = 760;
	let toast = '';
	let toastTimer: ReturnType<typeof setTimeout> | null = null;
	onDestroy(() => toastTimer && clearTimeout(toastTimer));

	function say(msg: string) {
		toast = msg;
		if (toastTimer) clearTimeout(toastTimer);
		toastTimer = setTimeout(() => (toast = ''), 1800);
	}

	async function copy(n: ArtistMapNode) {
		say((await copyText(n.name)) ? `Copied “${n.name}”` : 'Couldn’t reach the clipboard');
	}

	function click(e: MouseEvent, n: ArtistMapNode) {
		if (e.shiftKey) {
			e.preventDefault();
			void copy(n);
			return;
		}
		dispatch('select', n);
	}

	function key(e: KeyboardEvent, n: ArtistMapNode) {
		if ((e.key === 'c' || e.key === 'C') && !e.metaKey && !e.ctrlKey && !e.altKey) {
			e.preventDefault();
			void copy(n);
		}
	}

	const PAD = 34;
	const size = (n: ArtistMapNode) => (n.in_history ? Math.min(46, 12 + 0.7 * Math.sqrt(n.plays)) : 16);

	// ── Genre layout: a window onto true coordinates, one scale per axis ──
	$: box = (() => {
		const ns = data.nodes;
		if (!ns.length) return { x0: 0, y0: 0, x1: 1, y1: 1 };
		const xs = ns.map((n) => n.x), ys = ns.map((n) => n.y);
		let x0 = Math.min(...xs), x1 = Math.max(...xs), y0 = Math.min(...ys), y1 = Math.max(...ys);
		// A lone cluster still gets some room around it.
		if (x1 - x0 < 60) { x0 -= 30; x1 += 30; }
		if (y1 - y0 < 600) { y0 -= 300; y1 += 300; }
		return { x0, y0, x1, y1 };
	})();
	$: focusNode = data.nodes.find((n) => n.id === selected) ?? null;
	$: view = (() => {
		const f = Math.pow(1.9, zoom);
		const w = (box.x1 - box.x0) / f, h = (box.y1 - box.y0) / f;
		const cx = focusNode && zoom > 0 ? focusNode.x : (box.x0 + box.x1) / 2;
		const cy = focusNode && zoom > 0 ? focusNode.y : (box.y0 + box.y1) / 2;
		const x = Math.min(Math.max(cx - w / 2, box.x0), box.x1 - w);
		const y = Math.min(Math.max(cy - h / 2, box.y0), box.y1 - h);
		return { x, y, w, h };
	})();

	// ── Radial layout ──
	function radial(ns: ArtistMapNode[], centreId: string | null, w: number, h: number) {
		const out = new Map<string, { px: number; py: number }>();
		const c = ns.find((n) => n.id === centreId) ?? ns.find((n) => n.hop === 0);
		if (!c) return out;
		const cx = w / 2, cy = h / 2;
		const r = Math.min(w, h) / 2 - PAD;
		out.set(c.id, { px: cx, py: cy });
		const rings: [ArtistMapNode[], number][] = [
			[ns.filter((n) => n.hop === 1 && n.in_history), r * 0.5],
			[ns.filter((n) => n.hop === 1 && !n.in_history), r * 0.76],
			[ns.filter((n) => n.hop === 2), r * 0.98]
		];
		for (const [ring, radius] of rings) {
			if (!ring.length) continue;
			// Bearing in Every Noise space, with the vertical stretch taken out.
			const placed = ring
				.map((n) => ({ n, a: Math.atan2((n.y - c.y) / 15, n.x - c.x) }))
				.sort((p, q) => p.a - q.a);
			// Nudge apart anything closer than an even share would allow.
			const gap = Math.min((2 * Math.PI) / placed.length, 0.5) * 0.9;
			for (let i = 1; i < placed.length; i++) {
				if (placed[i].a - placed[i - 1].a < gap) placed[i].a = placed[i - 1].a + gap;
			}
			for (const { n, a } of placed) {
				out.set(n.id, { px: cx + Math.cos(a) * radius, py: cy + Math.sin(a) * radius });
			}
		}
		return out;
	}

	$: positions = (() => {
		if (layout === 'radial') return radial(data.nodes, data.center, width, height);
		const out = new Map<string, { px: number; py: number }>();
		const iw = width - PAD * 2, ih = height - PAD * 2;
		const pts: { id: string; px: number; py: number; r: number }[] = [];
		for (const n of data.nodes) {
			const px = PAD + ((n.x - view.x) / view.w) * iw;
			const py = PAD + ((n.y - view.y) / view.h) * ih;
			if (px < -20 || px > width + 20 || py < -20 || py > height + 20) continue;
			pts.push({ id: n.id, px, py, r: size(n) / 2 });
		}
		// Artists with the same genres share a centroid; push overlapping
		// circles apart a little, on screen only, so each can be clicked.
		for (let pass = 0; pass < 12; pass++) {
			let moved = false;
			for (let i = 0; i < pts.length; i++) {
				for (let j = i + 1; j < pts.length; j++) {
					const a = pts[i], b = pts[j];
					let dx = b.px - a.px, dy = b.py - a.py;
					const min = a.r + b.r + 10;
					const d2 = dx * dx + dy * dy;
					if (d2 >= min * min) continue;
					const d = Math.sqrt(d2) || 0.01;
					if (d2 === 0) { dx = 1; dy = 0.3; }
					const push = (min - d) / 2;
					a.px -= (dx / d) * push; a.py -= (dy / d) * push;
					b.px += (dx / d) * push; b.py += (dy / d) * push;
					moved = true;
				}
			}
			if (!moved) break;
		}
		for (const p of pts) out.set(p.id, { px: p.px, py: p.py });
		return out;
	})();

	$: neighbours = (() => {
		const s = new Set<string>();
		if (!selected) return s;
		for (const e of data.edges) {
			if (e.from === selected) s.add(e.to);
			if (e.to === selected) s.add(e.from);
		}
		return s;
	})();
	// Names written without hovering: the most played first, each only where
	// it doesn't run into one already written. The selection and its
	// neighbours always get theirs.
	$: labelled = (() => {
		const keep = new Set<string>();
		const boxes: [number, number, number, number][] = [];
		const order = [...data.nodes].sort((a, b) => {
			const pri = (n: ArtistMapNode) => (n.id === selected ? 2 : neighbours.has(n.id) ? 1 : 0);
			return pri(b) - pri(a) || b.plays - a.plays;
		});
		for (const n of order) {
			const p = positions.get(n.id);
			if (!p) continue;
			const forced = n.id === selected || neighbours.has(n.id);
			if (!forced && (keep.size >= labelCount || (!n.in_history && layout !== 'radial'))) continue;
			const w = n.name.length * 6.4 + 6, top = p.py + size(n) / 2 + 2;
			const box: [number, number, number, number] = [p.px - w / 2, top, p.px + w / 2, top + 15];
			const hit = boxes.some((b) => box[0] < b[2] && box[2] > b[0] && box[1] < b[3] && box[3] > b[1]);
			if (hit && n.id !== selected) continue;
			boxes.push(box);
			keep.add(n.id);
		}
		return keep;
	})();
	const exemplar = (id: string) => id.startsWith('x:');
</script>

<div class="amap" style="height:{height}px;" bind:clientWidth={width}>
	<svg width={width} height={height} aria-hidden="true">
		{#each data.edges as e (e.from + '|' + e.to)}
			{@const a = positions.get(e.from)}
			{@const b = positions.get(e.to)}
			{#if a && b}
				<line x1={a.px} y1={a.py} x2={b.px} y2={b.py}
					class="edge" class:new={exemplar(e.from) || exemplar(e.to)}
					class:dim={selected && e.from !== selected && e.to !== selected}
					stroke-width={1 + e.score * 1.6} />
			{/if}
		{/each}
	</svg>
	{#each data.nodes as n (n.id)}
		{@const p = positions.get(n.id)}
		{#if p}
			{@const d = size(n)}
			<button class="node" class:new={!n.in_history} class:sel={n.id === selected}
				class:dim={!!selected && n.id !== selected && !neighbours.has(n.id)} class:far={n.hop === 2}
				style="left:{p.px}px;top:{p.py}px;width:{d}px;height:{d}px;"
				aria-label={n.in_history
					? `${n.name}, ${n.plays.toLocaleString()} plays`
					: `${n.name}, new to you`}
				aria-pressed={n.id === selected}
				on:click={(e) => click(e, n)} on:keydown={(e) => key(e, n)}>
				<span class="label" class:always={labelled.has(n.id)}>{n.name}</span>
			</button>
		{/if}
	{/each}
	{#if toast}<div class="toast" role="status">{toast}</div>{/if}
</div>

<style>
	.amap { position: relative; width: 100%; overflow: hidden; }
	svg { position: absolute; inset: 0; }
	.edge { stroke: var(--td-accent); opacity: 0.55; }
	.edge.new { stroke: var(--td-accent-2); stroke-dasharray: 4 4; }
	.edge.dim { opacity: 0.22; }
	.node {
		position: absolute; transform: translate(-50%, -50%);
		border-radius: 50%; border: 0; padding: 0; cursor: pointer;
		background: var(--td-accent); box-shadow: 0 0 0 2px var(--td-surface);
		transition: opacity 0.15s;
	}
	.node.new { background: var(--td-surface); box-shadow: 0 0 0 2.5px var(--td-accent-2); }
	.node.far { opacity: 0.8; }
	.node.far.new { box-shadow: 0 0 0 2px var(--td-accent-2); border: 1px dashed var(--td-accent-2); }
	.node.sel { background: var(--td-panel); box-shadow: 0 0 0 6px color-mix(in srgb, var(--td-accent) 45%, transparent); z-index: 3; }
	.node.dim { opacity: 0.38; }
	.node:focus-visible { outline: 2px solid var(--td-text); outline-offset: 3px; z-index: 4; }
	.label {
		position: absolute; left: 50%; top: calc(100% + 3px); transform: translateX(-50%);
		white-space: nowrap; font-size: 11.5px; font-weight: 600; color: var(--td-text);
		pointer-events: none; display: none;
		text-shadow: 0 0 3px var(--td-surface), 0 0 3px var(--td-surface);
	}
	.label.always, .node:hover .label, .node:focus-visible .label { display: block; }
	.node.sel .label { font-family: Caprasimo, serif; font-weight: 400; font-size: 14px; }
	.node.new .label { color: var(--td-muted); font-style: italic; }
	.toast {
		position: absolute; left: 50%; bottom: 14px; transform: translateX(-50%);
		background: var(--td-panel); color: var(--td-on-accent);
		padding: 8px 14px; border-radius: 999px; font-size: 13px; z-index: 5;
	}
	@media (prefers-reduced-motion: reduce) { .node { transition: none; } }
</style>
