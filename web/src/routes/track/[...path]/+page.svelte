<script lang="ts">
	/** One track and every time it was played, newest first (#229). The address
	 *  is `/track/{artist}/{album}/{track}`, each an ID and a name for reading;
	 *  only the last ID counts. */
	import { page } from '$app/state';
	import { api } from '#lib/api.js';
	import type { StatAbout } from '#lib/api.js';
	import AlbumRows from '#lib/components/about/AlbumRows.svelte';
	import Figures from '#lib/components/about/Figures.svelte';
	import Head from '#lib/components/about/Head.svelte';
	import LookUp from '#lib/components/about/LookUp.svelte';
	import PlaysOver from '#lib/components/about/PlaysOver.svelte';
	import ArtistLinks from '#lib/components/ArtistLinks.svelte';
	import DubDialog from '#lib/components/DubDialog.svelte';
	import Pager from '#lib/components/Pager.svelte';
	import ScrobbleRow from '#lib/components/ScrobbleRow.svelte';
	import Loads from '#lib/components/statistics/Loads.svelte';
	import { daysAgo, onDay } from '#lib/dates.js';
	import { genreHref } from '#lib/entities.js';
	import { isLovedNamed, loadLoves, lovedKeys, toggleLoveByName } from '#lib/loves.js';
	import { load } from '#lib/statistics.svelte.js';

	const SIZE = 50;
	let id = $derived(Number.parseInt((page.params.path ?? '').split('/').pop() ?? '', 10));
	const track = load(() => String(id), async () => {
		const { entity } = await api.getEntity(id);
		if (entity.kind !== 'recording') throw new Error('This is not a track.');
		return { entity, about: await api.getStatsAbout('track', { name: entity.name, artist: entity.artist_name }) };
	});
	let at = $state(1);
	let of = $derived(track.data?.entity);
	const plays = load(() => `${of?.id ?? ''}|${at}`, async () =>
		of ? api.getScrobbles({ artist: of.artist_name, track: of.name, exact: true, limit: SIZE, offset: (at - 1) * SIZE }) : null);
	let shown = 0;
	$effect.pre(() => {
		if (id !== shown) [shown, at] = [id, 1];
	});
	$effect(() => void loadLoves());

	let span = $state('all');
	let dubOpen = $state(false);
	let loved = $derived(!!of && isLovedNamed($lovedKeys, 'track', of.artist_name, of.name));
	const n = (x: number) => x.toLocaleString();
	const cap = (s: string) => s[0].toUpperCase() + s.slice(1);
	const figures = (a: StatAbout) => [
		{ value: n(a.all_time.plays), name: a.all_time.plays === 1 ? 'play' : 'plays' },
		{ value: n(a.this_year.plays), name: `in ${new Date().getFullYear()}` },
		{ value: a.hours < 10 ? a.hours.toFixed(1) : n(Math.round(a.hours)), name: 'hours' },
		{ value: onDay(a.first), name: 'first played' },
		{ value: cap(daysAgo(a.last)), name: 'last played' }
	];
</script>

<svelte:head><title>{of ? `${of.name} — Tapedeck` : 'Track — Tapedeck'}</title></svelte:head>

<Loads of={track} what="this track">
	{#snippet children({ entity, about: a })}
		<Head {a} kind="track">
			{#snippet what()}Track by <ArtistLinks artist={a.artist ?? entity.artist_name} credit={a.artist_credit} />{/snippet}
			{#if a.genres.length}<div class="s-chips tags">{#each a.genres as g}<a class="s-chip" href={genreHref(g)}>{g}</a>{/each}</div>{/if}
			<div class="s-chips tags">
				<button class="btn btn-secondary" aria-pressed={loved} onclick={() => toggleLoveByName('track', entity.artist_name, entity.name)}>{loved ? 'Loved' : 'Love'}</button>
				<a class="btn btn-secondary" href="/notes?entity={entity.id}">Liner notes</a>
				<button class="btn btn-secondary" onclick={() => (dubOpen = true)}>Dub to a deck</button>
			</div>
		</Head>
		<Figures figures={figures(a)} />
		<PlaysOver {a} bind:span />
		{#if a.top_albums.length}
			<section class="s-sec">
				<div class="s-head"><h2>{a.top_albums.length === 1 ? 'The album' : 'Albums'} you played it on</h2></div>
				<AlbumRows albums={a.top_albums} by={entity.artist_name} />
			</section>
		{/if}
		<section class="s-sec" id="history">
			<div class="s-head"><div><h2>Every time you played it</h2><p class="s-mu">Most recent first.</p></div></div>
			<Loads of={plays} what="its listens">
				{#snippet children(p)}
					{#if p}
					{#each p.scrobbles as s (s.id)}<ScrobbleRow scrobble={s} showLove={false} />{/each}
					{#if p.total > SIZE}<Pager page={at} size={SIZE} total={p.total} busy={plays.loading} ongo={(to) => (at = to)} />{/if}
					{/if}
				{/snippet}
			</Loads>
		</section>
		<LookUp kind="track" name={entity.name} artist={entity.artist_name} mbid={a.mbid} />
		<DubDialog bind:open={dubOpen} kind="track" artist={entity.artist_name} name={entity.name} />
	{/snippet}
</Loads>

<style>
	.tags { margin-top: 14px; }
</style>
