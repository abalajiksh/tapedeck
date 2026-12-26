<script lang="ts">
	/** Its place among all of its kind, which opens the whole ranking. */
	import type { StatAbout, StatSubject } from '#lib/api.js';
	import { PLURAL, rankingHref } from './words.js';

	let { a, kind }: { a: StatAbout; kind: StatSubject } = $props();
	let { rank, of } = $derived(a.all_time);
</script>

{#if rank}
	<a class="s-link" href={rankingHref(kind, rank)}>{#if rank === 1}Your most played {kind}{:else}#{rank.toLocaleString()} of your {of.toLocaleString()} {PLURAL[kind]}{/if}</a>
{/if}
