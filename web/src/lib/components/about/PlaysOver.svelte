<script lang="ts">
	/** Plays by week, month or year, for its latest year or all of it. A
	 *  period without plays stays: the wait is part of the story (#205). */
	import type { StatAbout } from '#lib/api.js';
	import ChartTip from '#lib/components/charts/ChartTip.svelte';
	import Seg from '#lib/components/insights/Seg.svelte';
	import { addDays, lasting, longDay, longMonth, parseKey, shortMonth } from '#lib/dates.js';

	interface Props {
		a: StatAbout;
		/** `all`, or its latest year. Shared with the repeat rate below. */
		span: string;
	}
	let { a, span = $bindable() }: Props = $props();

	let lastDay = $derived(addDays(a.start_day, a.daily.findLastIndex((n) => n > 0)));
	let year = $derived(lastDay.slice(0, 4));
	let grain = $state('month');
	const GRAINS = [{ k: 'week', label: 'Week' }, { k: 'month', label: 'Month' }, { k: 'year', label: 'Year' }];
	function pick(g: string) {
		// One bar says nothing: years are only worth it side by side.
		if (g === 'year') span = 'all';
	}
	function pickSpan(s: string) {
		if (s !== 'all' && grain === 'year') grain = 'month';
	}

	const weekOf = (day: string) => addDays(day, -((parseKey(day).getUTCDay() - a.week_start + 7) % 7));
	const keyOf = (day: string) => (grain === 'week' ? weekOf(day) : day.slice(0, grain === 'month' ? 7 : 4));
	let bars = $derived.by(() => {
		const by = new Map<string, number>();
		const from = span === 'all' ? a.start_day : `${span}-01-01`;
		const end = span === 'all' ? addDays(a.start_day, a.daily.length - 1) : `${span}-12-31`;
		// Every day in the window, so that empty periods are there too.
		for (let day = from, i = Math.round((parseKey(from).getTime() - parseKey(a.start_day).getTime()) / 86_400_000); day <= end; day = addDays(day, 1), i++) {
			const k = keyOf(day);
			by.set(k, (by.get(k) ?? 0) + (a.daily[i] ?? 0));
		}
		return [...by].map(([key, plays]) => ({ key, plays }));
	});
	let peak = $derived(bars.reduce((best, b, i) => (b.plays > bars[best].plays ? i : best), 0));
	let top = $derived(Math.max(1, bars[peak]?.plays ?? 0));
	const long = (key: string) => (grain === 'year' ? key : grain === 'month' ? longMonth(key) : `the week of ${longDay(key)}`);
	const cap = (s: string) => s[0].toUpperCase() + s.slice(1);
	const plays = (n: number) => `${n.toLocaleString()} ${n === 1 ? 'play' : 'plays'}`;
	/** Month names while they fit, else each year where it starts. */
	let ticks = $derived(bars.map((b, i) => {
		if (grain === 'year') return b.key;
		const m = b.key.slice(0, 7);
		if (i && bars[i - 1].key.slice(0, 7) === m) return '';
		if (span !== 'all' || bars.length <= 14) return grain === 'week' && i === 0 && b.key.slice(0, 4) !== span ? '' : shortMonth(m);
		return i === 0 || bars[i - 1].key.slice(0, 4) !== b.key.slice(0, 4) ? b.key.slice(0, 4) : '';
	}));
	/** The longest stretch between two plays, when it says something. */
	let wait = $derived.by(() => {
		let [days, until, last] = [0, 0, 0];
		a.daily.forEach((n, i) => {
			if (!n) return;
			if (i - last > days) [days, until] = [i - last, i];
			last = i;
		});
		return days >= 60 ? { days, until: addDays(a.start_day, until) } : null;
	});

	let width = $state(0);
	let at = $state(-1);
	function read(e: PointerEvent) {
		const box = (e.currentTarget as HTMLElement).getBoundingClientRect();
		at = Math.min(bars.length - 1, Math.max(0, Math.floor(((e.clientX - box.left) / box.width) * bars.length)));
	}
</script>

<section class="s-sec">
	<div class="s-head">
		<div>
			<h2>Plays over time</h2>
			<p class="s-mu">Busiest in {long(bars[peak].key)}, with {plays(bars[peak].plays)}.{wait ? ` Once it was ${lasting(wait.days)} between two plays, until ${longDay(wait.until)}.` : ''}</p>
		</div>
		<div class="pick">
			<Seg options={GRAINS} bind:value={grain} label="Group plays by" onchange={pick} />
			{#if a.start_day.slice(0, 4) !== year}<Seg options={[{ k: year, label: year }, { k: 'all', label: 'All time' }]} bind:value={span} label="Period" onchange={pickSpan} />{/if}
		</div>
	</div>
	<div class="wrap" bind:clientWidth={width}>
		<div class="plot" class:tight={bars.length > 14} class:dense={bars.length > 60} role="img" onpointermove={read} onpointerleave={() => (at = -1)}
			aria-label="Plays by {grain}{span === 'all' ? '' : ` in ${span}`}, most in {long(bars[peak].key)} with {plays(bars[peak].plays)}">
			{#each bars as b, i}
				<div class:on={at === i}><i class:peak={i === peak && b.plays > 0} class:some={b.plays > 0} style="height:{(b.plays / top) * 100}%"></i></div>
			{/each}
			{#if bars[peak].plays}
				<b class="s-num" style={peak / bars.length > 0.7 ? `right:${(1 - (peak + 1) / bars.length) * 100}%` : `left:${(peak / bars.length) * 100}%`}>{bars[peak].plays.toLocaleString()} peak</b>
			{/if}
		</div>
		<div class="axis s-mu" aria-hidden="true">
			{#each ticks as t, i}{#if t}<span class:fold={grain === 'month' && span !== 'all' && i % 2 === 1} style="left:{(i / bars.length) * 100}%">{t}</span>{/if}{/each}
		</div>
		<ChartTip show={at >= 0 && !!bars[at]} x={((at + 0.5) / bars.length) * width} y={26} {width}>
			{#if bars[at]}<strong>{cap(long(bars[at].key))}</strong><br />{plays(bars[at].plays)}{/if}
		</ChartTip>
	</div>
</section>

<style>
	.pick { display: flex; gap: 8px 10px; flex-wrap: wrap; }
	.wrap { position: relative; }
	.plot { position: relative; display: flex; height: 222px; padding-top: 24px; }
	.plot > div { flex: 1; min-width: 0; padding: 0 5px; display: flex; align-items: flex-end; }
	.plot.tight > div { padding: 0 1.5px; }
	.plot.dense > div { padding: 0 0.5px; }
	.plot > div.on { background: color-mix(in srgb, var(--td-text) 6%, transparent); }
	i { display: block; width: 100%; border-radius: 4px 4px 0 0; background: color-mix(in srgb, var(--td-accent) 74%, var(--td-bg)); }
	.tight i { border-radius: 2px 2px 0 0; }
	.some { min-height: 2px; }
	.peak { background: var(--td-link); }
	b { position: absolute; top: 0; font-size: 13px; font-weight: 600; white-space: nowrap; }
	.axis { position: relative; height: 20px; margin-top: 6px; font-size: 12px; }
	.axis span { position: absolute; white-space: nowrap; }
	@media (max-width: 800px) { .plot { height: 180px; } .plot > div { padding: 0 2px; } .fold { display: none; } }
</style>
