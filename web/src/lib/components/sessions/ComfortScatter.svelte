<script lang="ts">
	/** Module E: familiarity (right: tracks you've played often) against
	 *  breadth (up: many artists), split at your own medians. */
	import { goto } from '$app/navigation';
	import type { SessionsOverview } from '#lib/api.js';
	import { dur, modeFill, MODES } from './fmt.js';

	interface Props {
		scatter: NonNullable<SessionsOverview['scatter']>;
	}

	let { scatter }: Props = $props();
	const W = 600, H = 300, P = 28;
	let xs = $derived(scatter.points.map((p) => p.x));
	let ys = $derived(scatter.points.map((p) => Math.log(Math.max(1, p.y))));
	let x0 = $derived(Math.min(...xs));
	let x1 = $derived(Math.max(...xs, x0 + 0.1));
	let y0 = $derived(Math.min(...ys));
	let y1 = $derived(Math.max(...ys, y0 + 0.1));
	let maxWall = $derived(Math.max(1, ...scatter.points.map((p) => p.wall_s)));
	const X = (v: number) => P + ((v - x0) / (x1 - x0)) * (W - 2 * P);
	const Y = (v: number) => H - P - ((Math.log(Math.max(1, v)) - y0) / (y1 - y0)) * (H - 2 * P);
	let mx = $derived(X(scatter.x_mid));
	let my = $derived(Y(scatter.y_mid));
	// Latest last, so it draws on top.
	let ordered = $derived([...scatter.points].sort((a, b) => Number(a.latest) - Number(b.latest)));
</script>

<svg viewBox="0 0 {W} {H}" role="img" aria-label="Sittings by familiarity and breadth">
	<line x1={mx} x2={mx} y1={P / 2} y2={H - P} class="split" />
	<line x1={P} x2={W - P / 2} y1={my} y2={my} class="split" />
	<text x={P + 4} y={P - 6} class="q">Exploring</text>
	<text x={W - P} y={P - 6} class="q" text-anchor="end">Greatest hits</text>
	<text x={P + 4} y={H - P - 6} class="q">Deep dive</text>
	<text x={W - P} y={H - P - 6} class="q" text-anchor="end">Comfort loop</text>
	{#each ordered as p (p.session_id)}
		<circle cx={X(p.x)} cy={Y(p.y)} r={3 + 7 * Math.sqrt(p.wall_s / maxWall)}
			fill={modeFill(p.mode)} class:latest={p.latest} role="link" tabindex="0"
			onclick={() => goto(`/session/${p.session_id}`)}
			onkeydown={(e) => e.key === 'Enter' && goto(`/session/${p.session_id}`)}>
			<title>{p.latest ? 'Latest · ' : ''}{p.quadrant} · {dur(p.wall_s)} · {p.y.toFixed(1)} artists · median {Math.round(10 ** p.x - 1)} earlier plays</title>
		</circle>
	{/each}
	<text x={W / 2} y={H - 6} class="ax" text-anchor="middle">more familiar tracks →</text>
	<text x="10" y={H / 2} class="ax" transform="rotate(-90 10 {H / 2})" text-anchor="middle">more artists →</text>
</svg>
<div class="legend">{#each MODES as m}<span><i style="background:{m.fill}"></i>{m.label}</span>{/each}<span><i class="ring"></i>latest</span> · size: length</div>

<style>
	svg { width: 100%; height: auto; display: block; }
	circle { opacity: 0.8; stroke: var(--td-surface); stroke-width: 1; cursor: pointer; }
	circle:hover, circle:focus { opacity: 1; stroke: var(--td-text); outline: none; }
	circle.latest { opacity: 1; stroke: var(--td-text); stroke-width: 3; }
	.split { stroke: var(--td-border); stroke-dasharray: 4 4; }
	.q { font-size: 12px; fill: var(--td-muted); font-style: italic; }
	.ax { font-size: 11px; fill: var(--td-muted-2); }
	.legend { display: flex; flex-wrap: wrap; gap: 12px; font-size: 12px; color: var(--td-muted); margin-top: 6px; }
	.legend i { display: inline-block; width: 10px; height: 10px; border-radius: 50%; margin-right: 5px; vertical-align: -1px; }
	.legend .ring { border: 2px solid var(--td-text); }
</style>
