<script lang="ts">
	/** One ruled row: a cover, a name that opens it, and a figure or two. */
	import type { Snippet } from 'svelte';
	import type { StatItem, StatKind } from '#lib/api.js';
	import ArtistLinks from '#lib/components/ArtistLinks.svelte';
	import CoverArt from '#lib/components/CoverArt.svelte';
	import Name from './Name.svelte';

	interface Props {
		item: StatItem;
		kind: StatKind;
		/** Under the name instead of the artist. */
		note?: string;
		/** 0 to 1: a bar under the name. */
		bar?: number;
		size?: number;
		tag?: 'li' | 'div';
		/** The figures on the right. */
		children?: Snippet;
	}
	let { item, kind, note, bar, size = 38, tag = 'li', children }: Props = $props();
</script>

<svelte:element this={tag} class="s-row">
	<CoverArt url={item.image_url} seed={item.name} {size} radius={kind === 'artist' ? size / 2 : 8} />
	<div class="s-grow">
		<div class="s-b"><Name {item} {kind} /></div>
		{#if note}<span class="s-cut s-mu s-sm">{note}</span>
		{:else if kind !== 'artist' && item.artist}
			<span class="s-cut s-mu s-sm"><ArtistLinks artist={item.artist} credit={item.artist_credit} max={3} /></span>
		{/if}
		{#if bar !== undefined}<div class="s-bar"><i style="width:{Math.max(1, bar * 100)}%"></i></div>{/if}
	</div>
	{@render children?.()}
</svelte:element>
