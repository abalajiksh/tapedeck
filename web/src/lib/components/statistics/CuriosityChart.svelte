<script lang="ts">
	/** Different artists per 100 listens, month by month: the darker foot of a
	 *  bar is the ones never heard before. A month with few plays would tower
	 *  over the rest (three plays of three artists is 100), so those are gaps. */
	import type { StatsDiscovery } from '#lib/api.js';
	import ChartTip from '#lib/components/charts/ChartTip.svelte';
	import { longMonth } from '#lib/dates.js';
	import { scope } from '#lib/statistics.svelte.js';

	let { months, least = 100 }: { months: StatsDiscovery['curiosity']; least?: number } = $props();

	let bars = $derived.by(() => {
		const from = months.findIndex((m) => m.plays >= least);
		return from < 0 ? [] : months.slice(from).map((m) => {
			const said = m.plays >= least;
			return { ...m, said, all: said ? (m.artists / m.plays) * 100 : 0, fresh: said ? (m.new / m.plays) * 100 : 0 };
		});
	});
	let peak = $derived(Math.max(1, ...bars.map((b) => b.all)));
	/** The mean of the months that count among the last six. */
	let line = $derived(bars.map((_, i) => {
		const six = bars.slice(Math.max(0, i - 5), i + 1).filter((b) => b.said);
		return six.length ? six.reduce((n, b) => n + b.all, 0) / six.length : null;
	}));
	let points = $derived(line.map((v, i) => (v === null ? null : `${i + 0.5},${100 - (v / peak) * 100}`)).filter(Boolean).join(' '));
	let years = $derived(bars.flatMap((b, i) => (i === 0 || b.month.endsWith('-01') ? [{ i, y: b.month.slice(0, 4) }] : [])));

	let width = $state(0);
	let at = $state(-1);
	const move = (e: PointerEvent) => {
		const box = (e.currentTarget as HTMLElement).getBoundingClientRect();
		at = Math.min(bars.length - 1, Math.max(0, Math.floor(((e.clientX - box.left) / box.width) * bars.length)));
	};
</script>

{#if bars.length}
	<div class="wrap" bind:clientWidth={width}>
		<div class="plot" role="group" aria-label="Different artists per 100 listens, by month" onpointermove={move} onpointerleave={() => (at = -1)}>
			{#each bars as b}
				<button tabindex="-1" onclick={() => scope.set({ range: b.month })}
					aria-label="{longMonth(b.month)}: {b.said ? `${Math.round(b.all)} artists per 100 listens, ${b.new} of ${b.artists} new` : 'too few listens'}">
					<i class="old" style="height:{((b.all - b.fresh) / peak) * 100}%"></i><i class="new" style="height:{(b.fresh / peak) * 100}%"></i>
				</button>
			{/each}
			<svg viewBox="0 0 {bars.length} 100" preserveAspectRatio="none" aria-hidden="true"><polyline {points} /></svg>
		</div>
		<div class="years s-sm s-mu" aria-hidden="true">
			{#each years as y}<span style="left:{(y.i / bars.length) * 100}%">{y.y}</span>{/each}
		</div>
		<ChartTip show={at >= 0} x={((at + 0.5) / bars.length) * width} y={8} {width}>
			{@const b = bars[at]}
			{#if b}
				<strong>{longMonth(b.month)}</strong><br />
				{#if b.said}{Math.round(b.all)} artists for every 100 listens<br /><span class="s-mu">{b.new.toLocaleString()} of its {b.artists.toLocaleString()} artists were new</span>
				{:else}<span class="s-mu">{b.plays.toLocaleString()} plays, too few to say</span>{/if}
			{/if}
		</ChartTip>
	</div>
{/if}

<style>
	.wrap { position: relative; }
	.plot { position: relative; display: flex; gap: 2px; height: 210px; }
	button { flex: 1; min-width: 0; display: flex; flex-direction: column; justify-content: flex-end; border: 0; background: none; padding: 0; cursor: pointer; }
	button:hover { background: color-mix(in srgb, var(--td-text) 5%, transparent); }
	i { display: block; }
	.old { background: var(--td-heat-1); border-radius: 4px 4px 0 0; }
	.new { background: var(--td-heat-3); }
	svg { position: absolute; inset: 0; width: 100%; height: 100%; pointer-events: none; overflow: visible; }
	polyline { fill: none; stroke: var(--td-text); stroke-width: 2; vector-effect: non-scaling-stroke; }
	.years { position: relative; height: 18px; margin-top: 6px; font-size: 12px; }
	.years span { position: absolute; }
	@media (max-width: 800px) { .plot { gap: 1px; height: 170px; } }
</style>
