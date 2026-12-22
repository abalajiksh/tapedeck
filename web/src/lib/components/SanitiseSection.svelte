<script lang="ts">
	// One sanitiser section's own controls (#199): tick, clear and apply this
	// section without touching what is ticked in the others.
	import { createEventDispatcher } from 'svelte';

	/** What the section is, for a screen reader: "Several artists stored as one". */
	export let name: string;
	export let picked: number;
	export let busy = false;

	const dispatch = createEventDispatcher<{ apply: void; all: void; none: void }>();
</script>

<div class="bar" role="group" aria-label={name}>
	<button class="btn btn-ghost small" on:click={() => dispatch('all')}>Select all</button>
	<button class="btn btn-ghost small" disabled={!picked} on:click={() => dispatch('none')}>None</button>
	<span class="gap"></span>
	<button class="btn btn-secondary small" disabled={busy || !picked} on:click={() => dispatch('apply')}>
		{busy ? 'Sanitising…' : picked ? `Apply these ${picked}` : 'Nothing selected'}
	</button>
</div>

<style>
	.bar { display: flex; flex-wrap: wrap; gap: 8px; align-items: center; margin: 8px 0 4px; }
	.gap { flex: 1; }
	.small { font-size: 12.5px; }
</style>
