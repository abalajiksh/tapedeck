<script lang="ts">
	import { onMount } from 'svelte';
	import { api } from '#lib/api.js';
	import ConcertEditor from '#lib/components/ConcertEditor.svelte';

	let setlistfm = $state(false);
	let importOpen = $state(false);
	onMount(async () => {
		importOpen = new URLSearchParams(location.search).get('from') === 'setlistfm';
		// Without the answer the form still works, just without the import.
		setlistfm = await api.concerts().then((c) => c.setlistfm).catch(() => false);
	});
</script>

<svelte:head><title>Log a concert · Tapedeck</title></svelte:head>

<p style="margin:0 0 14px;font-size:13px;"><a href="/concerts">Concerts</a></p>
<h1 class="h-display" style="font-size:36px;margin-bottom:6px;">Log a concert</h1>
<p style="margin:0 0 22px;color:var(--td-muted);max-width:62ch;">Only the headliner and the date are needed. Everything else can wait, and the setlist can come after the show.</p>
<ConcertEditor {setlistfm} {importOpen} />
