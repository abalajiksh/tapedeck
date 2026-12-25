<script lang="ts">
	import { untrack } from 'svelte';
	// Genres with how many artists each covers, and the artists behind one
	// (#173). Shares are of tag mentions, not listens: a track carries several
	// tags. A genre's artists are read when it is opened, for the same range.
	import { api, type GenreDetail, type SourceScope, type StatsRange } from '#lib/api.js';
	import { openArtist } from '#lib/entities.js';

	interface Props {
		range: StatsRange;
		src?: SourceScope;
	}

	let { range, src = {} }: Props = $props();

	let genres = $state<GenreDetail[]>([]);
	let loadedFor = $state('');
	let failed = $state(false);
	let open = $state<string | null>(null);
	let artists = $state<{ name: string; plays: number }[]>([]);
	let artistsBusy = $state(false);
	let showAll = $state(false);
	const COLLAPSED = 12;

	async function load(r: string) {
		loadedFor = r;
		open = null;
		failed = false;
		try {
			const g = await api.getStatsGenres(range, src);
			if (loadedFor === r) genres = g.genres;
		} catch {
			if (loadedFor === r) failed = true;
		}
	}

	async function toggle(name: string) {
		if (open === name) {
			open = null;
			return;
		}
		open = name;
		artists = [];
		artistsBusy = true;
		const r = want;
		try {
			const a = await api.getStatsGenreArtists(range, name, src);
			if (open === name && want === r) artists = a.artists;
		} catch {
			/* the list stays empty; the row says so */
		}
		artistsBusy = false;
	}

	const artistsWord = (n: number) => `${n.toLocaleString()} ${n === 1 ? 'artist' : 'artists'}`;
	let want = $derived(JSON.stringify([range, src]));
	$effect.pre(() => {
		if (want !== loadedFor) untrack(() => load(want));
	});
	let shown = $derived(showAll ? genres : genres.slice(0, COLLAPSED));
</script>

{#if genres.length}
	<div class="panel box">
		{#each shown as g (g.name)}
			<button class="g" class:on={open === g.name} onclick={() => toggle(g.name)} aria-expanded={open === g.name}>
				<div class="line">
					<span class="name">{g.name}</span>
					<span class="meta">{artistsWord(g.artists)} · {g.pct}%</span>
				</div>
				<div class="bar"><div style="width:{g.pct}%;"></div></div>
			</button>
			{#if open === g.name}
				<div class="artists">
					{#if artistsBusy}
						<span class="dim">Reading…</span>
					{:else if artists.length}
						{#each artists as a (a.name)}
							<button class="chip" onclick={() => openArtist(a.name)} title={`Open ${a.name}`}>
								{a.name} <span class="dim">{a.plays.toLocaleString()}</span>
							</button>
						{/each}
					{:else}
						<span class="dim">Couldn’t read this genre’s artists.</span>
					{/if}
				</div>
			{/if}
		{/each}
		{#if genres.length > COLLAPSED}
			<button class="more" onclick={() => (showAll = !showAll)}>
				{showAll ? 'Show fewer' : `Show all ${genres.length}`}
			</button>
		{/if}
		<p class="note">
			A track usually carries several tags, so these are shares of tag mentions rather than of
			listens. Open a genre for its artists, with their plays in this range.
		</p>
	</div>
{:else if failed}
	<p class="note">Couldn’t read your genres.</p>
{:else if loadedFor}
	<p class="note">Genres fill in as listens are enriched from MusicBrainz.</p>
{/if}

<style>
	.box { border-radius: 22px; padding: 18px 22px; }
	.g {
		display: block; width: 100%; border: 0; background: none; color: inherit; text-align: left;
		cursor: pointer; padding: 6px 6px 8px; border-radius: 10px;
	}
	.g:hover, .g.on { background: var(--td-track); }
	.line { display: flex; justify-content: space-between; gap: 10px; font-size: 13px; margin-bottom: 5px; }
	.name { font-weight: 600; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
	.meta { color: var(--td-muted-2); flex: none; font-variant-numeric: tabular-nums; }
	.bar { height: 10px; border-radius: 999px; background: var(--td-track); overflow: hidden; }
	.g:hover .bar, .g.on .bar { background: var(--td-surface); }
	.bar > div { height: 100%; border-radius: 999px; background: linear-gradient(90deg, var(--td-accent-2), var(--td-accent)); }
	.artists { display: flex; flex-wrap: wrap; gap: 6px; padding: 8px 6px 12px; }
	.chip {
		border: 1px solid var(--td-border); background: var(--td-surface); color: var(--td-text);
		border-radius: 999px; padding: 3px 10px; font-size: 12.5px; cursor: pointer;
	}
	.chip:hover { border-color: var(--td-accent); }
	.dim { color: var(--td-muted-2); font-size: 12px; }
	.more { border: 0; background: none; color: var(--td-accent); cursor: pointer; font-size: 13px; font-weight: 600; padding: 6px; }
	.note { color: var(--td-muted-3); font-size: 12px; margin: 8px 0 0; }
</style>
