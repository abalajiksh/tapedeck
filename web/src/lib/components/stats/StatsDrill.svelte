<script lang="ts">
	import { untrack } from 'svelte';
	// The tracks behind one top artist or album, in the range the page shows
	// (#173). Counted as the top list counts, so the plays add up to the row
	// that was opened. The artist or album page is one link away.
	import { api, type StatsPeriodTrack, type SourceScope, type StatsRange } from '#lib/api.js';
	import { openAlbum, openArtist } from '#lib/entities.js';
	import ArtistLinks from '#lib/components/ArtistLinks.svelte';

	interface Props {
		range: StatsRange;
		src?: SourceScope;
		/** What to list: an artist, or an album and who it is filed under. */
		of: { kind: 'artist'; name: string } | { kind: 'album'; name: string; artist: string };
		/** "in the last 7 days" and so on. */
		when?: string;
		onclose?: () => void;
	}

	let {
		range,
		src = {},
		of,
		when = '',
		onclose
	}: Props = $props();

	let tracks = $state<StatsPeriodTrack[]>([]);
	let busy = $state(true);
	let failed = $state(false);
	let key = $state('');

	async function load(k: string) {
		key = k;
		busy = true;
		failed = false;
		try {
			const r = await api.getStatsTracks(
				range,
				of.kind === 'artist' ? { artist: of.name } : { album: of.name, album_artist: of.artist },
				src
			);
			if (key === k) tracks = r.tracks;
		} catch {
			if (key === k) failed = true;
		}
		if (key === k) busy = false;
	}

	function openPage() {
		if (of.kind === 'artist') openArtist(of.name);
		else openAlbum(of.artist, of.name);
	}
	function openTrack(t: StatsPeriodTrack) {
		if (t.album) openAlbum(t.album_artist ?? t.artist, t.album);
		else openArtist(t.artist);
	}
	let want = $derived(`${JSON.stringify(src)}|${range}|${of.kind}|${of.name}|${of.kind === 'album' ? of.artist : ''}`);
	$effect.pre(() => {
		if (want !== key) untrack(() => load(want));
	});
	let total = $derived(tracks.reduce((n, t) => n + t.plays, 0));
	let max = $derived(Math.max(1, ...tracks.map((t) => t.plays)));
</script>

<div class="panel drill">
	<div class="head">
		<div style="min-width:0;">
			<div class="eyebrow">{of.kind === 'artist' ? 'Tracks by' : 'Tracks from'}</div>
			<h3 class="h-display title">
				{of.name}{#if of.kind === 'album'}<span class="by"> — {of.artist}</span>{/if}
			</h3>
			{#if !busy && !failed}
				<div class="sub">
					{tracks.length.toLocaleString()} {tracks.length === 1 ? 'track' : 'tracks'},
					{total.toLocaleString()} {total === 1 ? 'play' : 'plays'} {when}
				</div>
			{/if}
		</div>
		<div class="acts">
			<button class="btn btn-secondary" onclick={openPage}>Open {of.kind === 'artist' ? 'artist' : 'album'} →</button>
			<button class="x" onclick={() => onclose?.()} aria-label="Close" title="Close">
				<svg viewBox="0 0 24 24" width="16" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round"><path d="M18 6L6 18"/><path d="M6 6l12 12"/></svg>
			</button>
		</div>
	</div>
	{#if busy}
		<p class="dim">Reading…</p>
	{:else if failed}
		<p class="dim">Couldn’t read these tracks.</p>
	{:else if !tracks.length}
		<p class="dim">Nothing played {when}.</p>
	{:else}
		<div class="list">
			{#each tracks as t, i (t.title + '|' + t.artist)}
				<button class="row" onclick={() => openTrack(t)} title={t.album ? `Open ${t.album}` : `Open ${t.artist}`}>
					<span class="n">{i + 1}</span>
					<span class="t">
						<span class="tt">{t.title}</span>
						<span class="ta">
							{#if of.kind === 'album'}<ArtistLinks artist={t.artist} credit={t.artist_credit} nested />{:else}{t.album ?? ''}{/if}
						</span>
					</span>
					<span class="bar"><span style="width:{((t.plays / max) * 100).toFixed(0)}%;"></span></span>
					<span class="p">{t.plays.toLocaleString()}</span>
				</button>
			{/each}
		</div>
	{/if}
</div>

<style>
	.drill { border-radius: 22px; padding: 20px 22px; margin-bottom: 24px; }
	.head { display: flex; justify-content: space-between; gap: 14px; align-items: flex-start; margin-bottom: 12px; }
	.eyebrow { font-size: 11px; letter-spacing: 0.14em; text-transform: uppercase; color: var(--td-muted-2); margin-bottom: 4px; }
	.title { font-size: 22px; margin: 0; overflow: hidden; text-overflow: ellipsis; }
	.by { color: var(--td-muted); font-size: 17px; }
	.sub { font-size: 13px; color: var(--td-muted); margin-top: 4px; }
	.acts { display: flex; gap: 8px; align-items: center; flex: none; }
	.x { border: 0; background: none; color: var(--td-muted-2); cursor: pointer; padding: 6px; border-radius: 999px; display: inline-flex; }
	.x:hover { color: var(--td-text); background: var(--td-track); }
	.list { display: flex; flex-direction: column; max-height: 420px; overflow-y: auto; }
	.row {
		display: grid; grid-template-columns: 26px minmax(0, 1fr) minmax(60px, 160px) 44px; gap: 10px; align-items: center;
		border: 0; background: none; color: inherit; text-align: left; cursor: pointer; padding: 7px 6px; border-radius: 10px;
	}
	.row:hover { background: var(--td-track); }
	.n { color: var(--td-muted-3); font-size: 12px; text-align: right; font-variant-numeric: tabular-nums; }
	.t { display: flex; flex-direction: column; min-width: 0; }
	.tt { font-size: 13.5px; font-weight: 600; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
	.ta { font-size: 12px; color: var(--td-muted); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
	.bar { height: 8px; border-radius: 999px; background: var(--td-track); overflow: hidden; }
	.bar > span { display: block; height: 100%; border-radius: 999px; background: linear-gradient(90deg, #c67139, #e07a55); }
	.p { text-align: right; font-size: 13px; font-variant-numeric: tabular-nums; }
	.dim { color: var(--td-muted-2); font-size: 13px; margin: 0; }
</style>
