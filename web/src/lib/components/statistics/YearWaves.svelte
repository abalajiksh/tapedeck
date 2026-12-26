<script lang="ts">
	/** A year's favourites, plays a month, one line each. */
	import { curveMonotoneX, line } from 'd3-shape';
	import type { StatsReturning } from '#lib/api.js';
	import ChartTip from '#lib/components/charts/ChartTip.svelte';
	import { SERIES, valueTicks } from '#lib/components/charts/graphs.js';
	import { MONTHS } from '#lib/dates.js';
	import Name from './Name.svelte';

	let { year }: { year: StatsReturning['waves'][number] } = $props();

	const H = 250;
	const PAD = { l: 44, r: 8, t: 8, b: 26 };
	let width = $state(0);
	/** A year still running stops at this month. */
	let upTo = $derived(year.year === new Date().getFullYear() ? new Date().getMonth() + 1 : 12);
	let peak = $derived(Math.max(1, ...year.artists.flatMap((a) => a.months)));
	let ticks = $derived(valueTicks(peak, 2));
	let top = $derived(Math.max(peak, ticks[ticks.length - 1] ?? 0));
	const x = (i: number) => PAD.l + ((i + 0.5) / 12) * Math.max(0, width - PAD.l - PAD.r);
	const y = (v: number) => H - PAD.b - (v / top) * (H - PAD.b - PAD.t);
	let path = $derived(line<number>().x((_, i) => x(i)).y((v) => y(v)).curve(curveMonotoneX));
	let at = $state(-1);
	function move(e: PointerEvent) {
		const box = (e.currentTarget as Element).getBoundingClientRect();
		const i = Math.floor(((e.clientX - box.left - PAD.l) / (box.width - PAD.l - PAD.r)) * 12);
		at = i >= 0 && i < upTo ? i : -1;
	}
</script>

<ul class="s-list names">
	{#each year.artists as a, i}<li><i style="background:{SERIES[i]}"></i><Name item={a} kind="artist" /><span class="s-mu s-num">{a.plays.toLocaleString()}</span></li>{/each}
</ul>
<div class="wrap" bind:clientWidth={width}>
	{#if width}
		<svg {width} height={H} role="img" aria-label="Plays a month in {year.year} for {year.artists.map((a) => a.name).join(', ')}"
			onpointermove={move} onpointerleave={() => (at = -1)}>
			{#each ticks as t}<line x1={PAD.l} x2={width - PAD.r} y1={y(t)} y2={y(t)} class="grid" /><text x="0" y={y(t) + 4}>{t.toLocaleString()}</text>{/each}
			{#each MONTHS as m, i}{#if width > 560 || i % 2 === 0}<text x={x(i)} y={H - 6} text-anchor="middle">{m}</text>{/if}{/each}
			{#if at >= 0}<line x1={x(at)} x2={x(at)} y1={PAD.t} y2={H - PAD.b} class="cross" />{/if}
			{#each year.artists as a, i}
				<path d={path(a.months.slice(0, upTo))} fill="none" stroke={SERIES[i]} stroke-width="2.25" stroke-linecap="round" />
				{#if at >= 0}<circle cx={x(at)} cy={y(a.months[at])} r="4" fill={SERIES[i]} stroke="var(--td-bg)" stroke-width="2" />{/if}
			{/each}
		</svg>
	{/if}
	<ChartTip show={at >= 0} x={x(Math.max(0, at))} y={8} {width}>
		{#if at >= 0}
			<strong>{MONTHS[at]} {year.year}</strong>
			{#each year.artists.map((a, i) => ({ a, i })).sort((p, q) => q.a.months[at] - p.a.months[at]) as s}
				<div class="tip"><i style="background:{SERIES[s.i]}"></i>{s.a.name}<b class="s-num">{s.a.months[at].toLocaleString()}</b></div>
			{/each}
		{/if}
	</ChartTip>
</div>

<style>
	.names { display: flex; flex-wrap: wrap; gap: 6px 20px; font-size: 14px; margin-bottom: 14px; }
	.names li { display: inline-flex; align-items: center; gap: 6px; min-width: 0; }
	i { flex: none; width: 11px; height: 11px; border-radius: 3px; }
	.wrap { position: relative; }
	svg { display: block; }
	text { font-size: 12px; fill: var(--td-muted); }
	.grid { stroke: var(--td-border); }
	.cross { stroke: var(--td-muted); stroke-dasharray: 3 3; }
	.tip { display: flex; align-items: center; gap: 6px; }
	.tip b { margin-left: auto; padding-left: 12px; }
</style>
