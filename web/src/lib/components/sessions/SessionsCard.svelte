<script lang="ts">
	import { untrack } from 'svelte';
	/**
	 * The Sessions card on Insights and in reports (item 22): the typical
	 * session and where the hours go, with the way to the full overview.
	 * Replaces the listens histogram and the Devoted / Mixed / Scattered bar.
	 */
	import { api, type SessionsOverview } from '#lib/api.js';
	import HoursChart from './HoursChart.svelte';

	interface Props {
		/** `90d`, `1y`, `all`, or a report period's key. */
		range?: string;
	}

	let { range = '1y' }: Props = $props();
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
		<HoursChart hours={o.hours} compact onpick={(detail) => { if (detail.ids[0]) location.href = `/session/${detail.ids[0]}`; }} />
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
