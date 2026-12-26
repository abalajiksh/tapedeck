<script lang="ts">
	import { untrack } from 'svelte';
	/**
	 * The Sessions card on Insights and in reports (item 22): the typical
	 * session and where the hours go, with the way to the full overview.
	 * Replaces the listens histogram and the Devoted / Mixed / Scattered bar.
	 */
	import { api, type SessionsOverview } from '#lib/api.js';
	import Columns from '#lib/components/statistics/Columns.svelte';

	interface Props {
		/** `90d`, `1y`, `all`, or a report period's key. */
		range?: string;
	}

	let { range = '1y' }: Props = $props();
	const LENGTHS = ['Under 15 min', '15 to 30', '30 to 60', '1 to 2 h', '2 to 4 h', '4 to 8 h', 'Over 8 h'];
	let o = $state<SessionsOverview | null>(null);
	let failed = $state(false);
	let loadedFor = $state('');

	async function load(r: string) {
		loadedFor = r;
		failed = false;
		try {
			const got = await api.getSessionsOverview(r);
			if (r === range) o = got;
		} catch {
			if (r === range) failed = true;
		}
	}
	$effect.pre(() => {
		if (range !== loadedFor) untrack(() => load(range));
	});
	let link = $derived(['90d', '1y', 'all'].includes(range) ? `/sessions?range=${range}` : '/sessions');
</script>

{#if failed}
	<p class="gap">The sessions overview could not be read.</p>
{:else if o}
	{#if o.takeaways.typical}<p class="take">{o.takeaways.typical}</p>{:else if o.empty.typical}<p class="gap">{o.empty.typical}</p>{/if}
	{#if o.hours}
		{#if o.takeaways.hours}<p class="take sub">{o.takeaways.hours}</p>{/if}
		{@const h = o.hours}
		<Columns label={h.counts_only ? 'Sessions by length' : 'Hours by session length'} columns={h.by_length.map((l, i) => ({
			name: LENGTHS[i], value: h.counts_only ? l.sessions : l.hours,
			said: h.counts_only ? l.sessions.toLocaleString() : `${l.hours < 10 ? l.hours.toFixed(1) : Math.round(l.hours).toLocaleString()} h`,
			title: `${l.sessions.toLocaleString()} sessions, ${l.hours.toFixed(1)} hours`
		}))} />
	{/if}
	<a class="more" href={link}>Rhythm, listening modes and kinds of session</a>
{:else}
	<div style="height:120px;"></div>
{/if}

<style>
	.take { font-size: 15px; margin: 0 0 6px; max-width: 72ch; }
	.take.sub { color: var(--td-muted); margin-bottom: 18px; }
	.gap { color: var(--td-muted); font-size: 13.5px; margin: 0 0 8px; }
	.more { display: inline-block; margin-top: 14px; font-size: 14px; font-weight: 600; color: var(--td-link); text-decoration: none; }
	.more:hover { text-decoration: underline; }
</style>
