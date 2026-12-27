<script lang="ts">
	/**
	 * A year's three biggest genres, month by month, stacked. The names are
	 * fixed for the whole year (the server picks them), or the bands would
	 * change what they are half way along. Shares are of tag mentions, and what
	 * the three leave over is said, not drawn.
	 */
	import { area, curveLinear } from 'd3-shape';
	import { SERIES, valueTicks } from '#lib/components/charts/graphs.js';
	import { MONTHS } from '#lib/dates.js';

	let { names, shares }: { names: string[]; shares: number[][] } = $props();

	const H = 270;
	const PAD = { l: 44, r: 8, t: 8, b: 26 };
	let width = $state(0);
	/** Months with any tags; a month without is a gap, not a zero. */
	let on = $derived(shares.map((s) => s.reduce((a, b) => a + b, 0) > 0));
	let stacks = $derived(names.map((_, k) => shares.map((s) => {
		const from = s.slice(0, k).reduce((a, b) => a + b, 0);
		return [from, from + (s[k] ?? 0)] as [number, number];
	})));
	let peak = $derived(Math.max(0.01, ...(stacks.at(-1) ?? []).map((s) => s[1])) * 100);
	let ticks = $derived(valueTicks(peak, 2));
	let top = $derived(Math.max(peak, ticks[ticks.length - 1] ?? 0));
	const x = (i: number) => PAD.l + ((i + 0.5) / 12) * Math.max(0, width - PAD.l - PAD.r);
	const y = (share: number) => H - PAD.b - ((share * 100) / top) * (H - PAD.b - PAD.t);
	let shape = $derived(area<[number, number]>().defined((_, i) => on[i]).x((_, i) => x(i)).y0((d) => y(d[0])).y1((d) => y(d[1])).curve(curveLinear));
	let rest = $derived.by(() => {
		const heard = shares.filter((_, i) => on[i]);
		return heard.length ? Math.round((heard.reduce((n, s) => n + (s[names.length] ?? 0), 0) / heard.length) * 100) : 0;
	});
</script>

<div class="s-head">
	<div><h2>What you listened to, month by month</h2>
		<p class="s-mu">The year’s {names.length === 1 ? 'biggest genre' : `${['', '', 'two', 'three'][names.length]} biggest genres`}, as a share of genre tags. The rest, about {rest}%, is spread over smaller ones.</p></div>
	<div class="s-key">{#each names as n, i}<span><i style="background:{SERIES[i]}"></i>{n}</span>{/each}</div>
</div>
<div bind:clientWidth={width}>
	{#if width}
		<svg {width} height={H} role="img" aria-label="Share of genre tags each month for {names.join(', ')}">
			{#each ticks as t}<line x1={PAD.l} x2={width - PAD.r} y1={y(t / 100)} y2={y(t / 100)} /><text x="0" y={y(t / 100) + 4}>{t}%</text>{/each}
			{#each stacks as s, i}<path d={shape(s)} style="fill:{SERIES[i]}"><title>{names[i]}</title></path>{/each}
			{#each MONTHS as m, i}{#if width > 560 || i % 2 === 0}<text x={x(i)} y={H - 6} text-anchor="middle">{m}</text>{/if}{/each}
		</svg>
	{/if}
</div>

<style>
	svg { display: block; }
	line { stroke: var(--td-border); }
	path { stroke: var(--td-bg); stroke-width: 1.5; }
	text { font-size: 12px; fill: var(--td-muted); }
</style>
