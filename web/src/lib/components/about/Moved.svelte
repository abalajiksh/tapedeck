<script module lang="ts">
	/** The month or the year, kept from one artist to the next. */
	let since = $state<'month' | 'year'>('month');
</script>

<script lang="ts">
	/** How its place moved since this month or this year began (#238). */
	import type { StatAbout } from '#lib/api.js';
	import Seg from '#lib/components/insights/Seg.svelte';

	let { a }: { a: StatAbout } = $props();

	const OPTIONS = [{ k: 'month', label: 'This month' }, { k: 'year', label: 'This year' }];
	const ARROWS = { up: 'M12 20V5M5.5 11.5 12 5l6.5 6.5', down: 'M12 4v15M5.5 12.5 12 19l6.5-6.5', same: 'M4 12h15M12.5 5.5 19 12l-6.5 6.5' };
	let now = $derived(a.all_time.rank);
	let was = $derived(a.rank_before[since]);
	let way = $derived<keyof typeof ARROWS | null>(was === null ? null : was > now ? 'up' : was < now ? 'down' : 'same');
</script>

{#if now}
	<span class="moved">
		<span class="to s-b s-num" class:s-up={way === 'up' || way === null} class:s-down={way === 'down'}>
			{#if way === null}
				<span title="First played this {since}">NEW</span>
			{:else}
				<svg viewBox="0 0 24 24" width="15" fill="none" stroke="currentColor" stroke-width="2.6" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d={ARROWS[way]} /></svg>
				<span>{#if way === 'same'}Still #{now.toLocaleString()}{:else}<span class="sr-only">{way === 'up' ? 'Up' : 'Down'}</span> from #{was?.toLocaleString()}{/if}</span>
			{/if}
		</span>
		<Seg options={OPTIONS} bind:value={since} label="Compare its place with the start of" />
	</span>
{/if}

<style>
	.moved { display: inline-flex; align-items: center; gap: 8px 12px; flex-wrap: wrap; }
	.to { display: inline-flex; align-items: center; gap: 4px; white-space: nowrap; }
</style>
