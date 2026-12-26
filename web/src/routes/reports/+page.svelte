<script lang="ts">
	/** Reports: every month and week as a tape on a shelf. A tape opens its
	 *  chapter, `/reports/2026-08`; a year opens from the name on its shelf. */
	import { onMount } from 'svelte';
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import { api, type ReportTape } from '#lib/api.js';
	import Covers from '#lib/components/reports/Covers.svelte';
	import Deck from '#lib/components/reports/Deck.svelte';
	import JCard from '#lib/components/reports/JCard.svelte';
	import MixdownPlayer from '#lib/components/reports/MixdownPlayer.svelte';
	import Shelf from '#lib/components/reports/Shelf.svelte';
	import Loads from '#lib/components/statistics/Loads.svelte';
	import ToTop from '#lib/components/ToTop.svelte';
	import { reportTitle } from '#lib/dates.js';
	import { load } from '#lib/statistics.svelte.js';
	import { syncUrl } from '#lib/url.js';

	let q = $derived(page.url.searchParams);
	let unit = $derived<'month' | 'week'>(q.get('tapes') === 'weeks' || q.get('unit') === 'week' ? 'week' : 'month');
	let covers = $derived(q.get('show') === 'covers');
	const answer = load(() => unit, () => api.getReportTapes(unit));

	let picked = $state('');
	let family = $state<ReportTape['family'] | ''>('');
	let playing = $state(false);

	function set(change: Record<string, string>) {
		const next = new URLSearchParams(q.toString());
		next.delete('unit');
		for (const [k, v] of Object.entries(change)) v ? next.set(k, v) : next.delete(k);
		syncUrl(next.size ? `/reports?${next}` : '/reports');
	}

	// A chapter used to be `?unit=month&at=3`, counted back from the newest.
	onMount(async () => {
		const [old, at] = [q.get('unit'), Number(q.get('at') ?? 0)];
		if ((old !== 'year' && !(old && at > 0)) || !['week', 'month', 'year'].includes(old ?? '')) return;
		const [p] = (await api.getReports(old as 'week' | 'month' | 'year', 1, at)).periods;
		if (p) await goto(`/reports/${p.key}`, { replaceState: true });
	});
</script>

<svelte:head><title>Reports · Tapedeck</title></svelte:head>

<h1 class="h-display">Reports</h1>
<p class="s-mu lead">
	{#if covers}The artist you played most, {unit === 'month' ? 'month by month' : 'week by week'}. The picture opens the {unit} and the name opens the artist.
	{:else}A chapter for every {unit}. Pull out a tape to see what was on it.{/if}
</p>

<Loads of={answer} what="your reports">
	{#snippet children(d)}
		{#if !d.tapes.length}
			<div class="s-card"><h2 class="s-h3">Nothing on the shelf yet</h2>
				<p class="s-mu none">A month gets its tape with its first play. <a class="s-link" href="/import">Import a history</a> or <a class="s-link" href="/settings">connect a player</a>.</p></div>
		{:else}
			{@const at = Math.max(0, d.tapes.findIndex((t) => t.key === picked) + 1) || d.tapes.length}
			{@const out = d.tapes[at - 1]}
			<Deck {unit} {covers} {at} of={d.tapes.length} {family} have={new Set(d.tapes.map((t) => t.family))}
				onunit={(u) => { picked = ''; set({ tapes: u === 'week' ? 'weeks' : '' }); }}
				oncovers={(c) => set({ show: c ? 'covers' : '' })} onfamily={(f) => (family = f)} />
			{#if d.capped}<p class="s-note capped">Your history is longer than this server reads at once, so the oldest tapes are missing or short.</p>{/if}
			{#if covers}
				<Covers tapes={d.tapes} years={d.years} unit={d.unit} />
			{:else}
				<div class="rack">
					<div class="left"><Shelf tapes={d.tapes} years={d.years} unit={d.unit} chosen={out.key} {family} onpick={(k) => (picked = k)} /></div>
					<div class="right"><JCard tape={out} unit={d.unit} no={at} of={d.tapes.length} onmixdown={() => (playing = true)} /></div>
				</div>
				{#key out.key}
					<MixdownPlayer unit={d.unit} offset={d.tapes.length - at} label={reportTitle(out.key, out.start)} bind:open={playing} />
				{/key}
			{/if}
		{/if}
	{/snippet}
</Loads>
<ToTop />

<style>
	h1 { font-size: 38px; margin: 0; }
	.lead { margin: 6px 0 20px; }
	.none { margin: 0; }
	.capped { margin: 0 0 14px; }
	.rack { display: flex; gap: 18px; align-items: flex-start; }
	.left { flex: 1 1 0; min-width: 0; }
	.right { flex: 0 0 320px; }
	@media (max-width: 1000px) {
		.rack { flex-direction: column-reverse; }
		.left, .right { flex: none; width: 100%; }
		.right { position: sticky; top: 8px; z-index: 3; }
	}
</style>
