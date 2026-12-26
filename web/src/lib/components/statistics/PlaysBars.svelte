<script lang="ts">
	/** Plays by day, month or year, each beside the stretch before. A month or
	 *  a year is a window of its own, so its bar selects it; a day opens on
	 *  the calendar. */
	import { goto } from '$app/navigation';
	import type { StatsOverview } from '#lib/api.js';
	import ChartTip from '#lib/components/charts/ChartTip.svelte';
	import { longDay, longMonth, parseKey, shortMonth, WEEKDAYS } from '#lib/dates.js';
	import { scope } from '#lib/statistics.svelte.js';

	interface Props {
		bars: StatsOverview['bars'];
		unit: StatsOverview['bar'];
		/** What the paler bars are: "2025". */
		before: string;
	}
	let { bars, unit, before }: Props = $props();

	let peak = $derived(Math.max(1, ...bars.map((b) => Math.max(b.plays, b.previous ?? 0))));
	let paired = $derived(bars.some((b) => b.previous !== null));
	const long = (key: string) => (unit === 'day' ? longDay(key) : unit === 'month' ? longMonth(key) : key);
	/** A week names its days; a month's 31 would run together, so every fifth. */
	const tick = (key: string, i: number) => {
		if (unit === 'year') return key;
		if (unit === 'month') return shortMonth(key);
		const d = parseKey(key);
		if (bars.length <= 7) return WEEKDAYS[(d.getUTCDay() + 6) % 7];
		return i % 5 ? '' : `${d.getUTCDate()} ${shortMonth(key)}`;
	};
	const pick = (key: string) =>
		unit === 'day' ? goto(`/stats/calendar${scope.query}${scope.query ? '&' : '?'}day=${key}`) : scope.set({ range: key });
	const said = (b: Props['bars'][number]) =>
		`${long(b.key)}: ${b.plays.toLocaleString()} plays${b.previous === null ? '' : `, ${b.previous.toLocaleString()} in ${unit === 'day' ? 'the stretch before' : before}`}`;

	let width = $state(0);
	let at = $state(-1);
</script>

<div class="wrap" bind:clientWidth={width} role="group" aria-label="Plays by {unit}" onpointerleave={() => (at = -1)}>
	<div class="plot" class:tight={bars.length > 14}>
		{#each bars as b, i}
			<button aria-label={said(b)} onclick={() => pick(b.key)} onpointerenter={() => (at = i)}
				onfocus={() => (at = i)} onblur={() => (at = -1)}>
				{#if paired}<i class="was" style="height:{((b.previous ?? 0) / peak) * 100}%"></i>{/if}
				<i class="now" class:some={b.plays > 0} style="height:{(b.plays / peak) * 100}%"></i>
			</button>
		{/each}
	</div>
	<div class="s-axis" class:tight={bars.length > 14} aria-hidden="true">
		{#each bars as b, i}<span class:fold={unit === 'month' && bars.length > 7 && i % 2 === 1}>{tick(b.key, i)}</span>{/each}
	</div>
	<ChartTip show={at >= 0 && !!bars[at]} x={((at + 0.5) / bars.length) * width} y={8} {width}>
		{#if bars[at]}
			<strong>{long(bars[at].key)}</strong><br />{bars[at].plays.toLocaleString()} plays
			{#if bars[at].previous !== null}<br /><span class="s-mu">{bars[at].previous?.toLocaleString()} in {unit === 'day' ? 'the stretch before' : before}</span>{/if}
		{/if}
	</ChartTip>
</div>

<style>
	.wrap { position: relative; }
	.plot { display: flex; gap: 10px; height: 190px; }
	.plot.tight, .s-axis.tight { gap: 3px; }
	.s-axis { gap: 10px; }
	.s-axis span { white-space: nowrap; }
	button {
		flex: 1; min-width: 0; height: 100%; display: flex; gap: 2px; align-items: flex-end;
		border: 0; background: none; padding: 0; cursor: pointer; border-radius: 4px;
	}
	button:hover { background: color-mix(in srgb, var(--td-text) 5%, transparent); }
	i { display: block; min-width: 0; border-radius: 4px 4px 0 0; }
	.was { flex: 1; background: var(--td-track); }
	.now { flex: 2; background: var(--td-accent); }
	.some { min-height: 2px; }
	@media (max-width: 800px) {
		.plot, .s-axis { gap: 5px; }
		.plot.tight, .s-axis.tight { gap: 1px; }
		.fold { visibility: hidden; }
	}
</style>
