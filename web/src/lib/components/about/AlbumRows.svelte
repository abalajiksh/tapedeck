<script lang="ts">
	/** Albums by plays, and how much of each has been heard. */
	import type { StatAboutAlbum } from '#lib/api.js';
	import CoverArt from '#lib/components/CoverArt.svelte';
	import Name from '#lib/components/statistics/Name.svelte';

	let { albums, by = '' }: { albums: StatAboutAlbum[]; by?: string } = $props();
	const FEW = 5;
	let all = $state(false);
	let shown = $derived(all ? albums : albums.slice(0, FEW));
	function heard(a: StatAboutAlbum): string {
		const tracks = (n: number) => `${n.toLocaleString()} ${n === 1 ? 'track' : 'tracks'}`;
		if (!a.tracks) return `${tracks(a.heard)} heard`;
		if (a.tracks === a.heard) return a.tracks === 1 ? 'Its one track heard' : `All ${tracks(a.tracks)} heard`;
		return `${a.heard} of ${tracks(a.tracks)} heard`;
	}
</script>

<ul class="s-list">
	{#each shown as a (`${a.artist}\u001f${a.name}`)}
		<li class="s-row">
			<CoverArt url={a.image_url} seed={a.name} size={44} radius={8} />
			<div class="s-grow">
				<div class="s-b"><Name item={a} kind="album" /></div>
				<span class="s-cut s-mu s-sm">{heard(a)}{a.artist && a.artist !== by ? `, ${a.artist}` : ''}</span>
			</div>
			<span class="s-num s-b">{a.plays.toLocaleString()}</span>
		</li>
	{/each}
</ul>
{#if albums.length > FEW}
	<button class="s-link more" onclick={() => (all = !all)}>{all ? 'Show fewer' : `Show all ${albums.length}`}</button>
{/if}

<style>
	.more { margin-top: 12px; }
</style>
