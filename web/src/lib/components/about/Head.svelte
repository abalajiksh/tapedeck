<script lang="ts">
	/** The top of a page about one thing: picture, name, marks and place. */
	import type { Snippet } from 'svelte';
	import type { StatAbout, StatSubject } from '#lib/api.js';
	import CoverArt from '#lib/components/CoverArt.svelte';
	import Marks from './Marks.svelte';
	import Rank from './Rank.svelte';

	interface Props {
		a: StatAbout;
		kind: StatSubject;
		/** What it is, before its place: "Record label". */
		what?: Snippet;
		children?: Snippet;
	}
	let { a, kind, what, children }: Props = $props();
</script>

<header>
	<div class="pic"><CoverArt url={a.image_url ?? a.top_albums[0]?.image_url} seed={a.name} size={132} radius={10} /></div>
	<div class="s-grow">
		<h1 class="h-display">{a.name} <Marks {a} {kind} /></h1>
		<p class="s-mu">{#if what}{@render what()}{' · '}{/if}<Rank {a} {kind} /></p>
		{@render children?.()}
	</div>
</header>

<style>
	header { display: flex; gap: 26px; align-items: center; }
	h1 { font-size: 44px; line-height: 1.08; margin: 0; overflow-wrap: anywhere; }
	p { margin: 6px 0 0; font-size: 16px; }
	@media (max-width: 800px) {
		header { gap: 16px; align-items: flex-start; }
		.pic > :global(*) { width: 84px !important; height: 84px !important; }
		h1 { font-size: 30px; }
	}
</style>
