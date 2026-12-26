<script lang="ts">
	import { untrack } from 'svelte';
	// Similar artists and "Around <artist>" on the artist page (#160). Yours
	// come first; "New to you" are Every Noise exemplars, styled apart and
	// offered only to the Crate, never as part of the history.
	import { api } from '#lib/api.js';
	import type { ArtistMapData, ArtistMapNode, SimilarArtist } from '#lib/api.js';
	import { openArtist } from '#lib/entities.js';
	import ArtistMapCanvas from '#lib/components/ArtistMapCanvas.svelte';

	interface Props {
		/** The artist's entity id and name. */
		id: number;
		name: string;
	}

	let { id, name }: Props = $props();

	let similar = $state<SimilarArtist[]>([]);
	let status = $state('');
	let exemplarsAvailable = $state(false);
	let map = $state<ArtistMapData | null>(null);
	let hops = $state<1 | 2>(1);
	/** The embed re-centres on a click without leaving the page. */
	let centre = $state('');
	/** Filed on this visit; the rest the server says. */
	let crated = $state(new Set<string>());
	let crateMsg = $state('');

	async function loadSimilar(forId: number) {
		try {
			const r = await api.getSimilarArtists(forId, 12);
			if (forId !== id) return;
			similar = r.similar;
			status = r.status;
			exemplarsAvailable = r.exemplars_available;
		} catch {
			similar = [];
			status = '';
		}
	}
	async function loadMap(c: string, h: 1 | 2) {
		try {
			const m = await api.getArtistMap({ center: c, hops: h });
			if (c !== centre || h !== hops) return;
			map = m;
		} catch {
			map = null;
		}
	}

	let lastId = $state<number | null>(null);
	$effect.pre(() => {
		if (id !== lastId) {
			lastId = id;
			centre = name;
			hops = 1;
			similar = [];
			map = null;
			untrack(() => void loadSimilar(id));
		}
	});
	$effect.pre(() => {
		void [hops];
		if (centre) untrack(() => void loadMap(centre, hops));
	});

	let yours = $derived(similar.filter((s) => s.in_history));
	let fresh = $derived(similar.filter((s) => !s.in_history));
	let topPlays = $derived(Math.max(1, ...yours.map((s) => s.plays)));
	const initials = (n: string) =>
		n.split(/\s+/).filter(Boolean).slice(0, 2).map((w) => w[0]).join('').toUpperCase();

	async function crate(s: SimilarArtist) {
		try {
			await api.addToCrate({ kind: 'artist', artist: s.name, because: `Similar to ${name}` });
			crated = new Set([...crated, s.name]);
			crateMsg = '';
		} catch (e) {
			crateMsg = e instanceof Error ? e.message.replace(/^API \d+: /, '') : 'Not added';
		}
	}
	function recentre(detail: ArtistMapNode) {
		if (detail.in_history) centre = detail.name;
	}
</script>

{#if yours.length || fresh.length}
	<div class="head">
		<h3 class="h-display" style="font-size:20px;margin:0;">Similar artists</h3>
		<span class="sub">By shared genres, from your own listening</span>
	</div>
	<div class="cards">
		{#each yours as s (s.name)}
			<button class="card" onclick={() => openArtist(s.name)}>
				{#if s.image_url}
					<img class="av" src={s.image_url} alt="" loading="lazy" referrerpolicy="no-referrer" />
				{:else}
					<span class="av">{initials(s.name)}</span>
				{/if}
				<span class="nm">{s.name}</span>
				{#if s.shared.length}<span class="sh">shares {s.shared.slice(0, 2).join(' · ')}</span>{/if}
				<span class="bar"><span style="width:{Math.max(4, (s.plays / topPlays) * 100)}%"></span></span>
				<span class="pl">{s.plays.toLocaleString()} plays</span>
			</button>
		{/each}
		{#each fresh as s (s.name)}
			<div class="card new">
				<span class="av">{initials(s.name)}</span>
				<span class="nm">{s.name}</span>
				{#if s.shared.length}<span class="sh">shares {s.shared.slice(0, 2).join(' · ')}</span>{/if}
				<span class="newtag">New to you</span>
				{#if s.in_crate || crated.has(s.name)}
					<span class="pl">In your Crate</span>
				{:else}
					<button class="linkish" onclick={() => crate(s)}>Add to Crate</button>
				{/if}
			</div>
		{/each}
	</div>
	{#if crateMsg}<p class="sub" role="status">{crateMsg}</p>{/if}
{:else if status === 'unplaced'}
	<p class="sub" style="margin:0 0 24px;">No similar artists yet: none of {name}'s listens has a genre on the genre map.</p>
{/if}

{#if map && map.status === 'ready' && map.nodes.length > 1}
	<div class="head">
		<h3 class="h-display" style="font-size:20px;margin:0;">Around {centre}</h3>
		<span class="sub">The artist map, centred here. Click a node to recentre, Shift-click to copy its name.</span>
		{#if centre !== name}
			<button class="linkish" onclick={() => (centre = name)}>Back to {name}</button>
		{/if}
	</div>
	<div class="panel embed">
		<div class="canvas"><ArtistMapCanvas data={map} layout="radial" selected={map.center} height={440} onselect={recentre} /></div>
		<div class="foot">
			<span><i class="key"></i>You’ve played (size = plays)</span>
			<span><i class="key new"></i>Bordering, unplayed</span>
			{#if hops === 2}<span><i class="key far"></i>Further out</span>{/if}
			<span class="tools">
				<span class="seg" role="group" aria-label="How far out">
					<button aria-pressed={hops === 1} onclick={() => (hops = 1)}>1 hop</button>
					<button aria-pressed={hops === 2} onclick={() => (hops = 2)}>2 hops</button>
				</span>
				<a href={`/artist-map?center=${encodeURIComponent(centre)}`}>Open full map ›</a>
			</span>
		</div>
		{#if !exemplarsAvailable}
			<p class="sub" style="margin:0;padding:0 20px 12px;">Artists you haven't played appear once your admin runs the genre map's deep scrape.</p>
		{/if}
	</div>
{/if}

<style>
	.head { display: flex; align-items: baseline; gap: 12px; flex-wrap: wrap; margin: 0 0 12px; }
	.canvas { border-radius: 22px 22px 0 0; overflow: hidden; background: radial-gradient(circle at 50% 50%, color-mix(in srgb, var(--td-accent) 8%, transparent) 0, transparent 46%), var(--td-surface); }
	.foot { display: flex; align-items: center; gap: 18px; flex-wrap: wrap; padding: 12px 20px; border-top: 1px solid var(--td-border); font-size: 12.5px; color: var(--td-muted); }
	.foot > span { display: inline-flex; align-items: center; gap: 7px; }
	.key { display: inline-block; width: 12px; height: 12px; border-radius: 50%; background: var(--td-accent); box-sizing: border-box; }
	.key.new { background: color-mix(in srgb, var(--td-accent-2) 14%, var(--td-surface)); border: 2.5px solid var(--td-accent-2); }
	.key.far { background: none; border: 2px dashed var(--td-muted-3); }
	.foot .tools { margin-left: auto; }
	.sub { font-size: 12.5px; color: var(--td-muted-2); }
	.cards { display: grid; grid-template-columns: repeat(auto-fill, minmax(160px, 1fr)); gap: 12px; margin-bottom: 30px; }
	.card {
		display: flex; flex-direction: column; align-items: flex-start; gap: 4px; text-align: left;
		background: var(--td-surface); border: 1px solid var(--td-border); border-radius: 16px; padding: 14px;
		font: inherit; color: var(--td-text); cursor: pointer; min-width: 0;
	}
	.card.new { cursor: default; border-style: dashed; border-color: var(--td-accent-2); background: transparent; }
	.av {
		width: 40px; height: 40px; border-radius: 50%; display: grid; place-items: center; margin-bottom: 4px;
		background: var(--td-panel); color: var(--td-label); font-weight: 700; font-size: 14px;
	}
	img.av { object-fit: cover; display: block; }
	.card.new .av { background: transparent; color: var(--td-accent-2); box-shadow: inset 0 0 0 2px var(--td-accent-2); }
	.nm { font-weight: 700; font-size: 14px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; max-width: 100%; }
	.sh { font-size: 12px; color: var(--td-muted); }
	.bar { display: block; width: 100%; height: 4px; border-radius: 2px; background: var(--td-track); margin-top: 6px; }
	.bar span { display: block; height: 100%; border-radius: 2px; background: var(--td-accent); }
	.pl { font-size: 11.5px; color: var(--td-muted-2); }
	.newtag {
		font-size: 10.5px; font-weight: 700; letter-spacing: 0.06em; text-transform: uppercase;
		border: 1px solid var(--td-accent-2); color: var(--td-accent-2); border-radius: 999px; padding: 1px 7px; margin-top: 4px;
	}
	.linkish { background: none; border: 0; padding: 0; font: inherit; font-size: 12.5px; color: var(--td-text); cursor: pointer; text-decoration: underline dotted; }
	.tools { display: flex; align-items: center; gap: 12px; font-size: 13px; }
	.tools a { color: var(--td-text); }
	.seg { display: inline-flex; background: var(--td-sidebar); border-radius: 999px; padding: 3px; }
	.seg button { border: 0; background: transparent; color: var(--td-text); font: 600 12px Figtree, sans-serif; padding: 5px 11px; border-radius: 999px; cursor: pointer; }
	.seg button[aria-pressed='true'] { background: var(--td-panel); color: var(--td-label); }
	.embed { border-radius: 22px; padding: 0; margin-bottom: 30px; }
	.seg button[aria-pressed='true'] { background: var(--td-panel); color: var(--td-label); }
</style>
