<script lang="ts">
	/**
	 * The Sessions card on Insights and in reports (item 22): the typical
	 * session and where the hours go, with the way to the full overview.
	 * Replaces the listens histogram and the Devoted / Mixed / Scattered bar.
	 */
	import { api, type SessionsOverview } from '#lib/api.js';
	import HoursChart from './HoursChart.svelte';

	/** `90d`, `1y`, `all`, or a report period's key. */
	export let range = '1y';
	let o: SessionsOverview | null = null;
	let failed = false;
	let loadedFor = '';

	$: if (range !== loadedFor) load(range);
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
	$: link = ['90d', '1y', 'all'].includes(range) ? `/sessions?range=${range}` : '/sessions';
</script>

{#if failed}
	<p class="gap">The sessions overview could not be read.</p>
{:else if o}
	{#if o.takeaways.typical}<p class="take">{o.takeaways.typical}</p>{:else if o.empty.typical}<p class="gap">{o.empty.typical}</p>{/if}
	{#if o.hours}
		{#if o.takeaways.hours}<p class="take sub">{o.takeaways.hours}</p>{/if}
		<HoursChart hours={o.hours} compact on:pick={(e) => { if (e.detail.ids[0]) location.href = `/session/${e.detail.ids[0]}`; }} />
	{/if}
	<a class="more" href={link}>Rhythm, listening modes, kinds of session and more →</a>
{:else}
	<div style="height:120px;"></div>
{/if}

<style>
	.take { font-size: 14px; margin: 0 0 10px; }
	.take.sub { color: var(--td-muted); font-size: 13px; }
	.gap { color: var(--td-muted); font-size: 13.5px; margin: 0 0 8px; }
	.more { display: inline-block; margin-top: 10px; font-size: 13px; color: var(--td-accent); text-decoration: none; }
	.more:hover { text-decoration: underline; }
</style>
