<script lang="ts">
	import { untrack } from 'svelte';
	// An album's or artist's plays over time, read after the page itself.
	import { api } from '#lib/api.js';
	import type { Timeline } from '#lib/api.js';
	import TimelineChart from './charts/TimelineChart.svelte';

	interface Props {
		kind: 'album' | 'artist';
		id: number;
	}

	let { kind, id }: Props = $props();

	let t = $state<Timeline | null>(null);
	let wanted = '';
	function load(k: typeof kind, i: number) {
		const key = `${k}/${i}`;
		wanted = key; t = null;
		// An optional part of the page: without it there is no chart.
		api.getTimeline(k, i).then((r) => { if (wanted === key) t = r; }).catch((e) => console.warn('timeline', e));
	}
	$effect.pre(() => {
		void [kind, id];
		untrack(() => load(kind, id));
	});
</script>

{#if t && t.days.length > 1}
	<h3 class="h-display" style="font-size:20px;margin:0 0 12px;">Plays over time</h3>
	<div class="panel" style="border-radius:22px;padding:18px 20px;margin-bottom:22px;"><TimelineChart {t} /></div>
{/if}
