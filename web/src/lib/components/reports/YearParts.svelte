<script lang="ts">
	/** What only a year has room for: every day of it, and the favourites that
	 *  came and went. */
	import { goto } from '$app/navigation';
	import type { ReportGraphs, ReportPeriod } from '#lib/api.js';
	import YearDays from '#lib/components/statistics/YearDays.svelte';
	import YearWaves from '#lib/components/statistics/YearWaves.svelte';
	import { addDays, busyDay, daysBetween, today } from '#lib/dates.js';

	let { g, p, part }: { g: ReportGraphs['graphs']; p: ReportPeriod; part: 'days' | 'waves' } = $props();
	let year = $derived(Number(p.key));
	const now = today();
	const playsOn = (day: string): number | null => {
		if (!g.start_day || day > now) return null;
		return g.daily[daysBetween(g.start_day, day)] ?? 0;
	};
	let top = $derived(busyDay(g.daily));
	let waves = $derived({
		year,
		artists: g.waves.map((w) => {
			const months = Array<number>(12).fill(0);
			if (g.start_day) w.daily.forEach((x, i) => { months[Number(addDays(g.start_day!, i).slice(5, 7)) - 1] += x; });
			return { name: w.name, plays: w.plays, hours: 0, months };
		})
	});
</script>

{#if part === 'days'}
	<div class="s-head"><div><h2>Every day of the year</h2>
		<p class="s-mu">{p.plays.toLocaleString()} plays over {g.volume.active_days.toLocaleString()} days. Pick a day to see what played.</p></div>
		<div class="s-key"><span>No plays</span>{#each [0, 1, 2, 3, 4] as l}<i style="background:var(--td-heat-{l})"></i>{/each}<span>{top.toLocaleString()} or more</span></div></div>
	<YearDays {year} plays={playsOn} {top} chosen="" onpick={(day) => goto(`/stats/calendar?range=${year}&day=${day}`)} />
{:else}
	<div class="s-head"><div><h2>Obsession waves</h2>
		<p class="s-mu">Plays a month for {waves.artists.length === 1 ? 'the artist' : `the ${waves.artists.length} artists`} you played most this year.</p></div></div>
	<YearWaves year={waves} />
{/if}
