<script lang="ts">
	/** One genre: who it is, over time, and what borders it. The name is a
	 *  query rather than a path: "r&b/soul" and "j.pop" are both names (#205). */
	import { page } from '$app/state';
	import { api } from '#lib/api.js';
	import type { StatAbout } from '#lib/api.js';
	import Figures from '#lib/components/about/Figures.svelte';
	import Head from '#lib/components/about/Head.svelte';
	import PlaysOver from '#lib/components/about/PlaysOver.svelte';
	import ItemRow from '#lib/components/statistics/ItemRow.svelte';
	import Loads from '#lib/components/statistics/Loads.svelte';
	import { daysAgo } from '#lib/dates.js';
	import { genreHref } from '#lib/entities.js';
	import { errorText } from '#lib/errors.js';
	import { load } from '#lib/statistics.svelte.js';

	let name = $derived(page.url.searchParams.get('name') ?? '');
	const genre = load(() => name, () => api.getStatsAbout('genre', { name }));
	const around = load(() => name, () => api.getGenreAround(name));
	let span = $state('all');
	let crated = $state(new Set<string>());
	let crateMsg = $state('');
	async function crate(artist: string) {
		try {
			await api.addToCrate({ kind: 'artist', artist, because: `Every Noise files them under ${name}` });
			crated = new Set([...crated, artist]);
			crateMsg = '';
		} catch (e) {
			crateMsg = errorText(e);
		}
	}
	const n = (x: number) => x.toLocaleString();
	const one = (x: number, w: string) => (x === 1 ? w : `${w}s`);
	const cap = (s: string) => s[0].toUpperCase() + s.slice(1);
	const figures = (a: StatAbout) => [
		{ value: n(a.all_time.plays), name: one(a.all_time.plays, 'play') },
		{ value: n(a.this_year.plays), name: `${one(a.this_year.plays, 'play')} in ${new Date().getFullYear()}` },
		{ value: `${a.share}%`, name: 'of genre mentions' },
		{ value: n(a.artists), name: one(a.artists, 'artist') },
		{ value: cap(daysAgo(a.last)), name: 'last played' }
	];
</script>

<svelte:head><title>{name ? `${name} — Tapedeck` : 'Genre — Tapedeck'}</title></svelte:head>

<p class="up"><a class="s-link" href="/ranking?kind=genres">All genres</a></p>
<Loads of={genre} what="this genre">
	{#snippet children(a)}
		<Head {a} kind="genre">
			{#snippet what()}Genre{/snippet}
			<p>An artist's genres apply to all of their tracks.</p>
		</Head>
		<Figures figures={figures(a)} />
		<PlaysOver {a} bind:span />
		<div class="s-g2 s-sec">
			<section>
				<div class="s-head"><h2>Your {a.name} artists</h2></div>
				<ul class="s-list">
					{#each a.top_artists.slice(0, 10) as r (r.name)}
						<ItemRow item={r} kind="artist" bar={r.plays / a.top_artists[0].plays}><span class="s-num s-b">{n(r.plays)}</span></ItemRow>
					{/each}
				</ul>
			</section>
			{#if around.data?.on_map}
				<div>
					{#if around.data.near.length}
						<section>
							<div class="s-head"><div><h2>Genres next to it</h2><p class="s-mu">Close by on the Every Noise map, and already in your library.</p></div></div>
							<div class="s-chips">{#each around.data.near as g (g.name)}<a class="s-chip" href={genreHref(g.name)}>{g.name} <span class="s-mu s-num">{n(g.plays)}</span></a>{/each}</div>
						</section>
					{/if}
					{#if around.data.exemplar_artists.length}
						<section class="others">
							<div class="s-head"><div><h2>Similar artists</h2><p class="s-mu">From Every Noise, not from your own history. Put one in the Crate to look for it later.</p></div></div>
							<div class="s-chips">
								{#each around.data.exemplar_artists as x (x)}
									<button class="s-chip" disabled={crated.has(x)} onclick={() => crate(x)} aria-label={crated.has(x) ? `${x} is in the Crate` : `Put ${x} in the Crate`}>{x} <span class="s-mu">{crated.has(x) ? 'in the Crate' : '+'}</span></button>
								{/each}
							</div>
							{#if crateMsg}<p class="s-note" role="alert">{crateMsg}</p>{/if}
						</section>
					{/if}
				</div>
			{/if}
		</div>
	{/snippet}
</Loads>

<style>
	.up { margin: 0 0 20px; }
	p { margin: 14px 0 0; }
	.others { margin-top: 40px; }
	/* Someone else's music: outlined, never filled like the listener's own. */
	.others .s-chip { border-style: dashed; background: none; cursor: pointer; }
	.others .s-chip:disabled { cursor: default; opacity: .7; }
</style>
