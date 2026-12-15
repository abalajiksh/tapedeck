<script lang="ts">
	// One Sanitiser group's place: "26–50 of 112", Previous / Next 25.
	import { createEventDispatcher } from 'svelte';

	/** The group's `pages` entry; nothing renders without one. */
	export let page: { total: number; next?: string } | undefined;
	/** Where this page starts (0-based). */
	export let from = 0;
	/** Rows on this page. */
	export let shown = 0;
	export let canBack = false;

	const dispatch = createEventDispatcher<{ next: string; prev: void }>();
	const nf = (n: number) => n.toLocaleString();
</script>

{#if page && (page.next || canBack)}
	<div class="gp">
		<span>{nf(from + 1)}–{nf(from + shown)} of {nf(page.total)}</span>
		<span style="flex:1;"></span>
		<button class="btn btn-secondary" disabled={!canBack} on:click={() => dispatch('prev')}>‹ Previous 25</button>
		<button class="btn btn-secondary" disabled={!page.next} on:click={() => page?.next && dispatch('next', page.next)}>Next 25 ›</button>
	</div>
{/if}

<style>
	.gp { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; margin: 8px 0 4px; font-size: 12.5px; color: var(--td-muted); }
</style>
