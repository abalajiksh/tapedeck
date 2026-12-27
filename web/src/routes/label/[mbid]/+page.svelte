<script lang="ts">
	/** One record label: what it put out, its editions as one album (#224). */
	import { page } from '$app/state';
	import { api } from '#lib/api.js';
	import type { StatAbout } from '#lib/api.js';
	import Figures from '#lib/components/about/Figures.svelte';
	import Head from '#lib/components/about/Head.svelte';
	import LookUp from '#lib/components/about/LookUp.svelte';
	import PlaysOver from '#lib/components/about/PlaysOver.svelte';
	import CoverArt from '#lib/components/CoverArt.svelte';
	import Seg from '#lib/components/insights/Seg.svelte';
	import ItemRow from '#lib/components/statistics/ItemRow.svelte';
	import Loads from '#lib/components/statistics/Loads.svelte';
	import Name from '#lib/components/statistics/Name.svelte';
	import { daysAgo } from '#lib/dates.js';
	import { load } from '#lib/statistics.svelte.js';

	let mbid = $derived(page.params.mbid ?? '');
	const label = load(() => mbid, () => api.getStatsAbout('label', { mbid }));
	let show = $state('albums');
	const FEW = 12;
	let all = $state(false);
	let span = $state('all');
	const n = (x: number) => x.toLocaleString();
	const one = (x: number, w: string) => (x === 1 ? w : `${w}s`);
	const cap = (s: string) => s[0].toUpperCase() + s.slice(1);
	const figures = (a: StatAbout) => [
		{ value: n(a.all_time.plays), name: one(a.all_time.plays, 'play') },
		{ value: n(a.this_year.plays), name: `${one(a.this_year.plays, 'play')} in ${new Date().getFullYear()}` },
		{ value: n(a.albums), name: one(a.albums, 'album') },
		{ value: n(a.artists), name: one(a.artists, 'artist') },
		{ value: cap(daysAgo(a.last)), name: 'last played' }
	];
</script>

<svelte:head><title>{label.data ? `${label.data.name} — Tapedeck` : 'Label — Tapedeck'}</title></svelte:head>

<p class="up"><a class="s-link" href="/ranking?kind=labels">All labels</a></p>
<Loads of={label} what="this label">
	{#snippet children(a)}
		<Head {a} kind="label">
			{#snippet what()}Record label{/snippet}
			<p>Editions of one album are grouped, so a remaster counts towards the original.</p>
		</Head>
		<Figures figures={figures(a)} />
		<section class="s-sec">
			<div class="s-head"><h2>{show === 'albums' ? 'Albums' : 'Artists'}</h2>
				<Seg options={[{ k: 'albums', label: 'Albums' }, { k: 'artists', label: 'Artists' }]} bind:value={show} label="Show" /></div>
			{#if show === 'albums'}
				<ul class="s-list wall">
					{#each all ? a.top_albums : a.top_albums.slice(0, FEW) as r (`${r.artist}\u001f${r.name}`)}
						<li>
							<div class="pic"><CoverArt url={r.image_url} seed={r.name} size={250} radius={0} /></div>
							<div class="s-b"><Name item={r} kind="album" /></div>
							<span class="s-cut s-mu s-sm">{r.artist}{r.released ? `, ${r.released.slice(0, 4)}` : ''}</span>
							<span class="s-sm"><b>{n(r.plays)} {one(r.plays, 'play')}</b>{r.editions > 1 ? ` across ${r.editions} editions` : ''}</span>
						</li>
					{/each}
				</ul>
				{#if a.top_albums.length > FEW}<p class="more"><button class="s-link" onclick={() => (all = !all)}>{all ? 'Show fewer' : `Show the ${a.top_albums.length} most played`}</button></p>{/if}
			{:else}
				<ul class="s-list">
					{#each a.top_artists as r (r.name)}
						<ItemRow item={r} kind="artist" bar={r.plays / a.top_artists[0].plays}><span class="s-num s-b">{n(r.plays)}</span></ItemRow>
					{/each}
				</ul>
			{/if}
		</section>
		<PlaysOver {a} bind:span />
		<LookUp kind="label" name={a.name} mbid={a.mbid} />
	{/snippet}
</Loads>

<style>
	.up { margin: 0 0 20px; }
	p { margin: 14px 0 0; }
	.more { margin-top: 22px; }
	.wall { display: grid; grid-template-columns: repeat(4, minmax(0, 1fr)); gap: 30px 32px; }
	.pic { aspect-ratio: 1; border-radius: 10px; overflow: hidden; margin-bottom: 9px; }
	.pic > :global(*) { width: 100% !important; height: 100% !important; }
	@media (max-width: 800px) { .wall { grid-template-columns: repeat(2, minmax(0, 1fr)); gap: 22px 16px; } }
</style>
