<script lang="ts">
	/** Everything of one kind, most played first, as pictures and to the last
	 *  one: the list every "#3" on an artist, album, track, genre or label
	 *  page is a place in (#229). */
	import { tick } from 'svelte';
	import { page } from '$app/state';
	import { api } from '#lib/api.js';
	import type { StatKind, StatRanking, StatSubject } from '#lib/api.js';
	import { PAGE, PLURAL } from '#lib/components/about/words.js';
	import CoverArt from '#lib/components/CoverArt.svelte';
	import Seg from '#lib/components/insights/Seg.svelte';
	import Pager from '#lib/components/Pager.svelte';
	import Loads from '#lib/components/statistics/Loads.svelte';
	import Name from '#lib/components/statistics/Name.svelte';
	import ShareBars from '#lib/components/statistics/ShareBars.svelte';
	import { windowPhrase, windowTitle } from '#lib/dates.js';
	import { genreHref, labelHref } from '#lib/entities.js';
	import { load, WINDOWS } from '#lib/statistics.svelte.js';
	import { syncUrl } from '#lib/url.js';

	const KINDS = Object.entries(PLURAL).map(([k, many]) => ({ k: many, label: many[0].toUpperCase() + many.slice(1) }));
	const q = $derived(page.url.searchParams);
	let many = $derived(KINDS.some((k) => k.k === q.get('kind')) ? q.get('kind')! : 'artists');
	let kind = $derived(many.slice(0, -1) as StatSubject);
	let range = $derived(q.get('range') || 'all');
	let by: 'plays' | 'hours' = $derived(q.get('by') === 'hours' ? 'hours' : 'plays');
	let at = $derived(Math.max(1, Math.floor(Number(q.get('page')) || 1)));
	let windows = $derived(WINDOWS.some((w) => w.k === range) ? WINDOWS : [...WINDOWS, { k: range, label: windowTitle(range) }]);

	/** Only what differs from the usual is in the address; a new list starts on page one. */
	function set(change: Record<string, string>) {
		const next: Record<string, string> = { kind: many, range, by, page: '1', ...change };
		const usual: Record<string, string> = { kind: '', range: 'all', by: 'plays', page: '1' };
		syncUrl(`/ranking?${new URLSearchParams(Object.entries(next).filter(([k, v]) => v !== usual[k]))}`);
	}

	const list = load(
		() => [kind, range, by, at].join('|'),
		async () => ({ kind, by, ...(await api.getStatsRanking(kind, { range, by, limit: PAGE, offset: (at - 1) * PAGE })) })
	);
	// "#212" opens its page of the list; this brings it into view.
	$effect(() => {
		const place = page.url.hash;
		if (list.data && !list.loading && place) void tick().then(() => document.querySelector(place)?.scrollIntoView({ block: 'center' }));
	});
	function go(p: number) {
		set({ page: String(p) });
		window.scrollTo({ top: 0 });
	}
	const said = (r: StatRanking['rows'][number], how: string) =>
		how === 'hours' ? `${r.hours.toLocaleString()} h` : `${r.plays.toLocaleString()} ${r.plays === 1 ? 'play' : 'plays'}`;
</script>

<svelte:head><title>All your {many} — Tapedeck</title></svelte:head>

<div class="s-head">
	<div>
		<h1 class="h-display">Your {many}, ranked</h1>
		<p class="s-mu">{list.data ? `${list.data.total.toLocaleString()} ${list.data.total === 1 ? kind : many}` : `Your ${many}`} {windowPhrase(range)}, by {by}. Classical music and scores are counted here too, which <a href="/charts">Top Charts</a> leaves to their own pages.</p>
	</div>
	<Seg options={[{ k: 'plays', label: 'Plays' }, { k: 'hours', label: 'Hours' }]} value={by} label="Rank by" onchange={(v) => set({ by: v })} />
</div>
<div class="picks">
	<Seg chips options={KINDS} value={many} label="What to rank" onchange={(v) => set({ kind: v })} />
	<Seg options={windows} value={range} label="Period" onchange={(v) => set({ range: v })} />
</div>

<Loads of={list} what="your ranking">
	{#snippet children(d)}
		{#if !d.rows.length}
			<p class="s-mu">{d.kind === 'label' && !d.total ? 'No labels are known yet. Tapedeck asks MusicBrainz about each release you play, a few at a time.' : 'Nothing here.'}</p>
		{:else if d.kind === 'genre'}
			<ShareBars wide={230} rows={d.rows.map((r) => ({ name: `${r.place}. ${r.name}`, value: d.by === 'hours' ? r.hours : r.plays, said: said(r, d.by), href: genreHref(r.name) }))} />
		{:else}
			<ol class="s-list wall">
				{#each d.rows as r (r.mbid ?? `${r.artist}\u001f${r.name}`)}
					<li id="place-{r.place}">
						<div class="pic" class:round={d.kind === 'artist'}><CoverArt url={r.image_url} seed={r.name} size={180} radius={0} /></div>
						<div class="line"><span class="s-num s-mu">{r.place}</span>
							<div class="s-grow s-b">
								{#if d.kind === 'label'}<a class="s-name s-cut" href={labelHref(r.mbid ?? '')} title={r.name}>{r.name}</a>
								{:else}<Name item={r} kind={d.kind as StatKind} />{/if}
							</div></div>
						{#if r.artist}<span class="s-cut s-mu s-sm">{r.artist}</span>{/if}
						<span class="s-sm s-num">{said(r, d.by)}</span>
					</li>
				{/each}
			</ol>
		{/if}
		{#if d.total > PAGE}<Pager page={at} size={PAGE} total={d.total} noun={many} busy={list.loading} words={['Higher', 'Lower']} ongo={go} />{/if}
	{/snippet}
</Loads>

<style>
	h1 { font-size: 38px; margin: 0; }
	p a { color: var(--td-link); }
	.picks { display: flex; gap: 12px 18px; flex-wrap: wrap; justify-content: space-between; margin: 18px 0 28px; }
	.wall { display: grid; grid-template-columns: repeat(auto-fill, minmax(150px, 1fr)); gap: 24px 20px; }
	li { min-width: 0; scroll-margin: 80px; }
	li:target .pic { outline: 3px solid var(--td-accent); outline-offset: 3px; }
	.pic { aspect-ratio: 1; border-radius: 10px; overflow: hidden; margin-bottom: 9px; }
	.pic.round { border-radius: 50%; }
	.pic > :global(*) { width: 100% !important; height: 100% !important; }
	.line { display: flex; gap: 7px; align-items: baseline; }
	@media (max-width: 800px) { h1 { font-size: 30px; } .wall { grid-template-columns: repeat(2, minmax(0, 1fr)); gap: 20px 16px; } }
</style>
