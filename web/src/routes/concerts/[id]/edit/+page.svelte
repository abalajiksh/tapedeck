<script lang="ts">
	import { onMount, tick } from 'svelte';
	import { page } from '#lib/page.js';
	import { api } from '#lib/api.js';
	import type { ConcertDetail } from '#lib/api.js';
	import { billing } from '#lib/concerts.js';
	import { errorText } from '#lib/errors.js';
	import ConcertEditor from '#lib/components/ConcertEditor.svelte';

	let concert = $state<ConcertDetail | null>(null);
	let setlistfm = $state(false);
	let error = $state('');
	onMount(async () => {
		try {
			const id = Number($page.params.id);
			[concert, setlistfm] = await Promise.all([api.concert(id), api.concerts().then((c) => c.setlistfm)]);
			await tick();
			if (location.hash === '#setlist') document.getElementById('setlist')?.scrollIntoView();
		} catch (e) {
			error = errorText(e);
		}
	});
</script>

<svelte:head><title>Edit a concert · Tapedeck</title></svelte:head>

{#if error}
	<div class="panel" role="alert" style="padding:40px;text-align:center;"><p>{error}</p><a href="/concerts">Back to concerts</a></div>
{:else if !concert}
	<div style="display:flex;justify-content:center;padding:70px;"><div class="spin"></div></div>
{:else}
	<p style="margin:0 0 14px;font-size:13px;"><a href="/concerts">Concerts</a> › <a href={`/concerts/${concert.id}`}>{billing(concert)}</a></p>
	<h1 class="h-display" style="font-size:36px;margin-bottom:22px;">Edit concert</h1>
	<ConcertEditor {concert} {setlistfm} />
{/if}
