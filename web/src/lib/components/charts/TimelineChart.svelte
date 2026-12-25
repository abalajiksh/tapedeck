<script lang="ts">
	/**
	 * One record's or artist's plays over time, by week, month or year (#205).
	 * The first play and the busiest period are marked; the pointer reads any
	 * period. Empty periods are drawn at zero: the wait is part of the story.
	 */
	import { LayerCake, Svg } from 'layercake';
	import type { CakeFrame } from './graphs.js';
	import { scaleLinear } from 'd3-scale';
	import ChartTip from './ChartTip.svelte';
	import { fmtDate, nf, parseDay, pointerX, share, valueTicks } from './graphs';
	import type { Timeline } from '#lib/api.js';

	interface Props {
		t: Timeline;
		height?: number;
	}

	let { t, height = 200 }: Props = $props();

	type Grain = 'week' | 'month' | 'year';
	const GRAINS: Grain[] = ['week', 'month', 'year'];
	const DAY = 86_400_000;
	const pad = { top: 20, right: 10, bottom: 24, left: 34 };

	let span = $derived(t.days.length ? (parseDay(t.days[t.days.length - 1].day).getTime() - parseDay(t.days[0].day).getTime()) / DAY : 0);
	let chosen = $state<Grain | null>(null);
	let grain = $derived(chosen ?? (span > 6 * 365 ? 'year' : span > 200 ? 'month' : 'week') as Grain);

	/** The first day of the period a date is in. `ws` is the first day of a week, 0 for Sunday. */
	function floor(d: Date, g: Grain, ws: number): Date {
		const [y, m] = [d.getUTCFullYear(), d.getUTCMonth()];
		if (g === 'year') return new Date(Date.UTC(y, 0, 1));
		if (g === 'month') return new Date(Date.UTC(y, m, 1));
		return new Date(d.getTime() - ((d.getUTCDay() + 7 - ws) % 7) * DAY);
	}
	function next(d: Date, g: Grain): Date {
		if (g === 'week') return new Date(d.getTime() + 7 * DAY);
		return new Date(Date.UTC(d.getUTCFullYear() + (g === 'year' ? 1 : 0), g === 'year' ? 0 : d.getUTCMonth() + 1, 1));
	}
	function bucket(days: Timeline['days'], g: Grain, ws: number): { at: Date; plays: number }[] {
		if (!days.length) return [];
		const by = new Map<number, number>();
		for (const d of days) {
			const k = floor(parseDay(d.day), g, ws).getTime();
			by.set(k, (by.get(k) ?? 0) + d.plays);
		}
		const out = [];
		const end = floor(parseDay(days[days.length - 1].day), g, ws);
		for (let p = floor(parseDay(days[0].day), g, ws); p <= end; p = next(p, g)) out.push({ at: p, plays: by.get(p.getTime()) ?? 0 });
		return out;
	}
	let points = $derived(bucket(t.days, grain, t.week_start));
	let n = $derived(points.length);
	let max = $derived(Math.max(1, ...points.map((p) => p.plays)));
	let peak = $derived(points.reduce((best, p, i) => (p.plays > (points[best]?.plays ?? -1) ? i : best), 0));
	/** Kept off the edges, and one point sits in the middle. */
	let domain = $derived(n > 1 ? [0, n - 1] : [-1, 1]);
	let step = $derived(Math.max(1, Math.ceil(n / 6)));

	function name(d: Date, g: Grain): string {
		if (g === 'year') return String(d.getUTCFullYear());
		if (g === 'month') return d.toLocaleDateString(undefined, { timeZone: 'UTC', month: 'long', year: 'numeric' });
		return `the week of ${fmtDate(d)}`;
	}
	const short = (d: Date, g: Grain) =>
		g === 'year' ? String(d.getUTCFullYear()) : d.toLocaleDateString(undefined, g === 'month'
			? { timeZone: 'UTC', month: 'short', year: '2-digit' } : { timeZone: 'UTC', day: 'numeric', month: 'short' });
	const path = (x: (i: number) => number, y: (v: number) => number, ps: typeof points) =>
		ps.map((p, i) => `${i ? 'L' : 'M'}${x(i).toFixed(1)},${y(p.plays).toFixed(1)}`).join('');
	const plays = (k: number) => `${nf(k)} play${k === 1 ? '' : 's'}`;
	const days = (k: number) => `${nf(k)} day${k === 1 ? '' : 's'}`;

	let hover = $state<number | null>(null);
	let tipX = $state(0);
	let wrapWidth = $state(0);
	function move(e: PointerEvent, invert: (px: number) => number) {
		const x = pointerX(e);
		hover = Math.min(n - 1, Math.max(0, Math.round(invert(x))));
		tipX = x + pad.left;
	}
</script>

{#if n}
	<div class="top">
		<p class="facts">
			{#if t.repeats}<span><strong>{share(t.repeats, t.plays)}</strong> of plays were of a track you had already played.</span>{/if}
			{#if t.quiet_days != null}<span>Last played <strong>{t.quiet_days === 0 ? 'today' : `${days(t.quiet_days)} ago`}</strong>.</span>{/if}
			{#if t.longest_gap && t.longest_gap.days > 1}
				<span>Longest wait: <strong>{days(t.longest_gap.days)}</strong>, until {fmtDate(parseDay(t.longest_gap.to))}.</span>
			{/if}
		</p>
		<div class="seg" role="group" aria-label="Group plays by">
			{#each GRAINS as g}
				<button class="seg-b" class:on={grain === g} aria-pressed={grain === g} onclick={() => { chosen = g; hover = null; }}>{g[0].toUpperCase() + g.slice(1)}</button>
			{/each}
		</div>
	</div>
	<div class="wrap" style="height:{height}px;" bind:clientWidth={wrapWidth}
		role="img" aria-label="Plays by {grain}: first in {name(points[0].at, grain)}, most in {name(points[peak].at, grain)} with {plays(points[peak].plays)}">
		<LayerCake padding={pad} x="i" y="v" xScale={scaleLinear()} yScale={scaleLinear()} xDomain={domain} yDomain={[0, max]} data={[]}>
			{#snippet children({ xScale, yScale, width, height: h }: CakeFrame)}
				<Svg>
					{#each valueTicks(max).filter(Number.isInteger) as v}
						<line x1="0" x2={width} y1={yScale(v)} y2={yScale(v)} class="grid" />
						<text x="-6" y={yScale(v)} dy="0.32em" text-anchor="end" class="tick">{nf(v)}</text>
					{/each}
					{#if n > 1}
						<path d="{path(xScale, yScale, points)}L{xScale(n - 1)},{h}L{xScale(0)},{h}Z" fill="var(--td-accent)" opacity="0.14" />
						<path d={path(xScale, yScale, points)} class="line" />
					{/if}
					{#each points as p, i}
						{#if i % step === 0}
							<text x={xScale(i)} y={h + 16} text-anchor={i === 0 && n > 1 ? 'start' : 'middle'} class="tick">{short(p.at, grain)}</text>
						{/if}
					{/each}
					<circle cx={xScale(peak)} cy={yScale(points[peak].plays)} r="4.5" class="mark" />
					<text x={xScale(peak)} y={yScale(points[peak].plays) - 9} class="note"
						text-anchor={xScale(peak) > width * 0.75 ? 'end' : xScale(peak) < width * 0.25 ? 'start' : 'middle'}>
						{peak === 0 ? 'first and most' : 'most'} · {nf(points[peak].plays)}
					</text>
					{#if peak !== 0}
						<circle cx={xScale(0)} cy={yScale(points[0].plays)} r="4" class="mark first" />
						<!-- Dropped when the peak's own label would sit on it. -->
						{#if xScale(peak) > 90}<text x={xScale(0)} y={yScale(points[0].plays) - 9} class="note">first</text>{/if}
					{/if}
					{#if hover !== null && points[hover]}
						<line x1={xScale(hover)} x2={xScale(hover)} y1="0" y2={h} class="cross" />
						<circle cx={xScale(hover)} cy={yScale(points[hover].plays)} r="3.5" fill="var(--td-text)" />
					{/if}
					<rect x="0" y="0" width={Math.max(width, 0)} height={h} fill="transparent" role="presentation"
						onpointermove={(e) => move(e, xScale.invert)} onpointerleave={() => (hover = null)} />
				</Svg>
			{/snippet}
				</LayerCake>
		<ChartTip x={tipX} y={8} width={wrapWidth} show={hover !== null}>
			{#if hover !== null && points[hover]}
				<strong>{name(points[hover].at, grain)}</strong><br />{plays(points[hover].plays)}
			{/if}
		</ChartTip>
	</div>
{/if}

<style>
	.top { display: flex; gap: 12px; align-items: flex-start; flex-wrap: wrap; margin-bottom: 10px; }
	.facts { flex: 1 1 260px; margin: 0; font-size: 13px; line-height: 1.5; color: var(--td-muted); }
	.facts strong { color: var(--td-text); }
	.seg { display: inline-flex; gap: 2px; border: 1px solid var(--td-border); border-radius: 999px; padding: 2px; }
	.seg-b { border: 0; background: none; color: var(--td-muted); font: inherit; font-size: 12.5px; padding: 3px 11px; border-radius: 999px; cursor: pointer; }
	.seg-b.on { background: var(--td-accent); color: var(--td-on-accent, #fff); }
	.wrap { position: relative; width: 100%; }
	.grid { stroke: var(--td-border); stroke-width: 1; }
	.line { fill: none; stroke: var(--td-accent); stroke-width: 2; stroke-linejoin: round; }
	.mark { fill: var(--td-accent-hi); }
	.first { fill: var(--td-accent); }
	.cross { stroke: var(--td-muted-2); stroke-width: 1; }
	.tick { font-size: 11px; fill: var(--td-muted-3); font-family: inherit; }
	.note { font-size: 11px; fill: var(--td-text); font-weight: 600; font-family: inherit; }
</style>
