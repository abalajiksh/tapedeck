<script lang="ts" generics="T">
	/** A `load()` on the page: the ring, a failure you can retry, or its answer. */
	import type { Snippet } from 'svelte';
	import type { Loaded } from '#lib/statistics.svelte.js';

	interface Props {
		of: Loaded<T>;
		/** What could not be read: "your statistics". */
		what?: string;
		children: Snippet<[T]>;
	}
	let { of, what = 'your statistics', children }: Props = $props();
</script>

{#if of.data}
	<div class="held" class:old={of.loading} aria-busy={of.loading}>{@render children(of.data)}</div>
{:else if of.error}
	<div class="failed" role="alert">
		<p>Could not read {what}. {of.error}</p>
		<button class="btn btn-secondary" onclick={() => of.retry()}>Try again</button>
	</div>
{:else}
	<div class="wait"><div class="spin" role="status" aria-label="Loading"></div></div>
{/if}

<style>
	.held { transition: opacity 0.15s; }
	.old { opacity: 0.55; }
	.wait { display: flex; justify-content: center; padding: 80px 0; }
	.failed { padding: 40px 0; }
	.failed p { margin: 0 0 14px; color: var(--td-muted); }
	@media (prefers-reduced-motion: reduce) { .held { transition: none; } }
</style>
