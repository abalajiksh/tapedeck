<script lang="ts">
	// The Artist Map (#160): your artists where their genres sit, linked to
	// whoever is most like them. Similarity is from genres alone for now, and
	// "New to you" names are Every Noise's exemplars — never your history,
	// drawn differently and filed only in the Crate.
	import { onMount } from 'svelte';
	import { api } from '#lib/api.js';
	import type { ArtistMapData, ArtistMapNode } from '#lib/api.js';
	import { page } from '#lib/page.js';
	import { syncUrl } from '#lib/url.js';
	import { openArtist } from '#lib/entities.js';
	import { copyText, artistShortcode } from '#lib/copy.js';
	import ArtistMapCanvas from '#lib/components/ArtistMapCanvas.svelte';

	type Scope = 'mine' | 'near' | 'all';
	const SCOPES: { k: Scope; label: string }[] = [
		{ k: 'mine', label: 'Yours only' },
		{ k: 'near', label: 'Yours + bordering' },
		{ k: 'all', label: 'Everything' }
	];
	const ZOOM_STAGES = 4;

	let scope = $state<Scope>('mine');
	let center: string | null = null;
	let data = $state<ArtistMapData | null>(null);
	let loading = $state(true);
	let error = $state('');
	let selected = $state<string | null>(null);
	let zoom = $state(0);
	let search = $state('');
	let isAdmin = $state(false);
	let note = $state('');
	/** Filed on this visit; the rest the server says. */
	let crated = $state(new Set<string>());

	onMount(async () => {
		const q = $page.url.searchParams;
		const s = q.get('scope');
		if (s === 'near' || s === 'all') scope = s;
		center = q.get('center');
		try { isAdmin = (await api.me()).is_admin; } catch { /* optional */ }
		await load();
	});

	async function load() {
		loading = true;
		error = '';
		try {
			data = await api.getArtistMap({ scope, center });
			// As the board does: open on your most played artist, so the side
			// panel has something to say. The URL changes only when you pick.
			const top = data.nodes.filter((n) => n.in_history).sort((x, y) => y.plays - x.plays)[0]?.id ?? null;
			selected = data.center ?? (selected && data.nodes.some((n) => n.id === selected) ? selected : top);
		} catch (e) {
			error = e instanceof Error ? e.message : 'The map could not be read';
		}
		loading = false;
	}

	function writeUrl() {
		const p = new URLSearchParams();
		if (scope !== 'mine') p.set('scope', scope);
		const sel = data?.nodes.find((n) => n.id === selected);
		if (sel?.in_history) p.set('center', sel.name);
		const qs = p.toString();
		syncUrl(qs ? `/artist-map?${qs}` : '/artist-map');
	}

	function setScope(s: Scope) {
		if (s === scope) return;
		scope = s;
		const sel = data?.nodes.find((n) => n.id === selected);
		center = sel?.in_history ? sel.name : null;
		writeUrl();
		void load();
	}

	function select(n: ArtistMapNode | undefined) {
		if (!n) return;
		selected = n.id;
		note = '';
		writeUrl();
	}

	let node = $derived(data?.nodes.find((n) => n.id === selected) ?? null);
	let around = $derived.by(() => {
		if (!data || !selected) return { yours: [] as ArtistMapNode[], fresh: [] as ArtistMapNode[] };
		const byId = new Map(data.nodes.map((n) => [n.id, n]));
		const linked = data.edges
			.filter((e) => e.from === selected || e.to === selected)
			.sort((a, b) => b.score - a.score)
			.map((e) => byId.get(e.from === selected ? e.to : e.from))
			.filter((n): n is ArtistMapNode => !!n);
		return { yours: linked.filter((n) => n.in_history), fresh: linked.filter((n) => !n.in_history) };
	});
	let matches = $derived(search.trim().length >= 2 && data
		? data.nodes.filter((n) => n.name.toLowerCase().includes(search.trim().toLowerCase())).slice(0, 8)
		: []);

	async function copyName(n: ArtistMapNode) {
		note = (await copyText(n.name)) ? `Copied “${n.name}”` : 'Couldn’t reach the clipboard';
	}
	async function copyLink(n: ArtistMapNode) {
		const code = artistShortcode(n.name);
		note = (await copyText(code)) ? `Copied ${code}` : 'Couldn’t reach the clipboard';
	}
	async function crate(n: ArtistMapNode, because: string) {
		try {
			await api.addToCrate({ kind: 'artist', artist: n.name, because: `Artist Map: next to ${because}` });
			crated = new Set([...crated, n.id]);
		} catch (e) {
			note = e instanceof Error ? e.message.replace(/^API \d+: /, '') : 'Not added';
		}
	}
</script>

<svelte:head><title>Artist map · Tapedeck</title></svelte:head>

<h2 class="h-display" style="font-size:26px;margin:0 0 4px;">Artist map</h2>
<p style="font-size:13px;color:var(--td-muted);margin:0 0 16px;max-width:66ch;">
	Your artists, placed where their genres sit on Every Noise at Once and linked to the ones most like
	them. Similarity comes from shared genres and how close they sit, so it's about genre, not sound.
	A position is the artist's, never a single record's.
</p>

<div class="bar">
	<div class="scopes" role="group" aria-label="What to show">
		{#each SCOPES as s}
			<button class="chip" aria-pressed={scope === s.k} onclick={() => setScope(s.k)}>{s.label}</button>
		{/each}
	</div>
	<div class="find">
		<input class="input" placeholder="Find an artist" bind:value={search} aria-label="Find an artist on the map">
		{#if matches.length}
			<div class="matches">
				{#each matches as m (m.id)}
					<button onclick={() => { select(m); search = ''; }}>
						{m.name}{#if !m.in_history}<span class="newtag">new to you</span>{/if}
					</button>
				{/each}
			</div>
		{/if}
	</div>
	<span class="hint">Shift-click, or <kbd>C</kbd> on a focused artist, copies the name</span>
</div>

{#if loading && !data}
	<div style="display:flex;justify-content:center;padding:60px;"><div class="spin"></div></div>
{:else if error}
	<div class="panel" style="border-radius:22px;padding:24px;"><p class="muted">{error}</p></div>
{:else if data && data.status !== 'ready'}
	<div class="panel" style="border-radius:22px;padding:28px;">
		{#if data.status === 'no_map'}
			<div class="h-display" style="font-size:19px;margin-bottom:6px;">No genre map on this instance yet</div>
			<p class="muted">
				The Artist Map places your artists on Every Noise at Once's genre map, which this instance
				hasn't fetched.
				{#if isAdmin}
					Fetch it in <a href="/settings#genremap">Settings → Genre Map</a>.
				{:else}
					Ask your admin to fetch it in Settings → Genre Map.
				{/if}
			</p>
		{:else if data.status === 'pending'}
			<div class="h-display" style="font-size:19px;margin-bottom:6px;">Being drawn</div>
			<p class="muted">Tapedeck works the map out in the background from your history. Check back in a few minutes.</p>
		{:else}
			<div class="h-display" style="font-size:19px;margin-bottom:6px;">None of your listens has a genre on the map yet</div>
			<p class="muted">Genres come from MusicBrainz as your listens are enriched. Once a few artists have one, they appear here.</p>
		{/if}
	</div>
{:else if data}
	<div class="cols">
		<div class="panel mappanel">
			<div class="maptop">
				<span class="muted small">
					{data.nodes.filter((n) => n.in_history).length.toLocaleString()} artists shown of {data.artists.toLocaleString()}
					{#if data.placed < data.artists}· {(data.artists - data.placed).toLocaleString()} have no genre on the map yet{/if}
				</span>
				<div class="seg-zoom">
					<button class="zoom-btn" disabled={zoom === 0} onclick={() => (zoom = Math.max(0, Math.ceil(zoom - 1)))} aria-label="Zoom out">&minus;</button>
					<span class="zoom-label">{zoom === 0 ? 'Everything' : `Zoom ${Number.isInteger(zoom) ? zoom : zoom.toFixed(1)}/${ZOOM_STAGES}`}</span>
					<button class="zoom-btn" disabled={zoom === ZOOM_STAGES} onclick={() => (zoom = Math.min(ZOOM_STAGES, Math.floor(zoom + 1)))} aria-label="Zoom in">+</button>
				</div>
			</div>
			<div class="mapbox">
				<ArtistMapCanvas {data} {selected} bind:zoom maxZoom={ZOOM_STAGES} height={620} onselect={(detail) => select(detail)} />
			</div>
			<div class="legend">
				<span><i class="dot"></i> You’ve played · size = plays</span>
				<span><i class="dot new"></i> Borders your listening, unplayed</span>
				<span class="muted" style="margin-left:auto;">
					{zoom > 0 ? 'Drag to look around · ' : ''}pinch, or Ctrl/⌘ and scroll, to zoom · laid out by Every Noise genre position: left to right dense to spiky, top to bottom organic to mechanical
				</span>
			</div>
			{#if scope !== 'mine' && !data.exemplars_available}
				<p class="muted small" style="margin:8px 4px 0;">
					"New to you" names come from the genre pages, which the deep scrape fetches.
					{#if isAdmin}Run it in <a href="/settings#genremap">Settings → Genre Map</a>.{:else}Your admin can run it in Settings → Genre Map.{/if}
				</p>
			{/if}
		</div>

		<aside class="panel side">
			{#if node}
				<div class="sel-name">{node.name}</div>
				{#if node.in_history}
					<div class="muted small">{node.plays.toLocaleString()} plays</div>
				{:else}
					<span class="newtag">New to you</span>
					<p class="muted small" style="margin:6px 0 0;">An Every Noise exemplar of {node.shared?.join(' · ') || 'a genre you play'}. Not in your history.</p>
				{/if}
				<div class="actions">
					{#if node.in_history}
						<button class="btn btn-primary" onclick={() => node && openArtist(node.name)}>Open artist page</button>
					{:else if node.in_crate || crated.has(node.id)}
						<span class="tag">In your Crate</span>
					{:else}
						<button class="btn btn-primary" onclick={() => node && crate(node, around.yours[0]?.name ?? 'your artists')}>Add to Crate</button>
					{/if}
					<button class="btn btn-secondary" onclick={() => node && copyName(node)}>Copy name</button>
					<button class="btn btn-secondary" onclick={() => node && copyLink(node)}>Copy as liner-note link</button>
				</div>
				{#if note}<p class="small" style="color:var(--td-good-fg);margin:8px 0 0;" role="status">{note}</p>{/if}

				{#if around.yours.length}
					<h4>Yours, next door</h4>
					{#each around.yours as n (n.id)}
						<button class="row" onclick={() => select(n)}>
							<span>{n.name}</span><span class="muted small">{n.plays.toLocaleString()}</span>
						</button>
					{/each}
				{/if}
				{#if around.fresh.length}
					<h4>New to you</h4>
					{#each around.fresh as n (n.id)}
						<div class="row">
							<button class="linkish" onclick={() => select(n)}>{n.name}</button>
							{#if n.in_crate || crated.has(n.id)}
								<span class="tag">In your Crate</span>
							{:else}
								<button class="btn btn-ghost small" onclick={() => node && crate(n, node.name)}>Add to Crate</button>
							{/if}
						</div>
					{/each}
				{:else if node.in_history && scope === 'mine'}
					<p class="muted small" style="margin-top:14px;">Switch to <button class="linkish" onclick={() => setScope('near')}>Yours + bordering</button> for artists you haven't played.</p>
				{/if}
			{:else}
				<div class="h-display" style="font-size:17px;margin-bottom:6px;">Pick an artist</div>
				<p class="muted small">Click one to see who's next door. Their nearest neighbours stay lit.</p>
			{/if}
		</aside>
	</div>
{/if}

<style>
	.muted { color: var(--td-muted); font-size: 13.5px; margin: 0; }
	.small { font-size: 12.5px; }
	.bar { display: flex; align-items: center; gap: 12px; flex-wrap: wrap; margin-bottom: 14px; }
	.scopes { display: flex; gap: 6px; flex-wrap: wrap; }
	.chip {
		display: inline-flex; align-items: center; padding: 8px 14px; border-radius: 999px;
		border: 1px solid var(--td-border); background: var(--td-surface2); color: var(--td-text);
		font: 600 13px Figtree, sans-serif; cursor: pointer;
	}
	.chip[aria-pressed='true'] { background: var(--td-panel); color: var(--td-label); border-color: var(--td-panel); }
	.find { position: relative; min-width: 220px; }
	.matches {
		position: absolute; top: calc(100% + 4px); left: 0; right: 0; z-index: 10;
		background: var(--td-surface); border: 1px solid var(--td-border); border-radius: 12px; padding: 4px;
	}
	.matches button {
		display: flex; justify-content: space-between; gap: 8px; width: 100%; text-align: left;
		background: none; border: 0; padding: 7px 10px; border-radius: 8px; cursor: pointer; color: var(--td-text); font: inherit; font-size: 13px;
	}
	.matches button:hover { background: var(--td-nav-hover); }
	.hint { margin-left: auto; font-size: 12px; color: var(--td-muted-2); }
	kbd { font: 600 11px Figtree, sans-serif; border: 1px solid var(--td-border); border-radius: 4px; padding: 0 4px; }
	.cols { display: flex; gap: 16px; align-items: flex-start; flex-wrap: wrap; }
	.mappanel { flex: 999 1 520px; border-radius: 22px; padding: 14px; min-width: 0; }
	.maptop { display: flex; justify-content: space-between; align-items: center; gap: 10px; margin-bottom: 8px; flex-wrap: wrap; }
	.mapbox { background: var(--td-surface2); border-radius: 14px; overflow: hidden; }
	.side { flex: 1 1 260px; max-width: 380px; border-radius: 22px; padding: 18px; }
	.sel-name { font-family: Caprasimo, serif; font-size: 22px; line-height: 1.1; margin-bottom: 4px; }
	.actions { display: flex; flex-wrap: wrap; gap: 8px; margin-top: 12px; }
	.actions .btn { font-size: 12.5px; }
	h4 { font-size: 12px; letter-spacing: 0.06em; text-transform: uppercase; color: var(--td-muted-2); margin: 18px 0 6px; }
	.row {
		display: flex; justify-content: space-between; align-items: center; gap: 8px; width: 100%;
		background: none; border: 0; border-bottom: 1px solid var(--td-border); padding: 7px 2px;
		font: inherit; font-size: 13.5px; color: var(--td-text); text-align: left; cursor: pointer;
	}
	div.row { cursor: default; }
	.linkish { background: none; border: 0; padding: 0; font: inherit; color: var(--td-text); cursor: pointer; text-decoration: underline dotted; }
	.newtag {
		display: inline-block; font-size: 10.5px; font-weight: 700; letter-spacing: 0.06em; text-transform: uppercase;
		border: 1px solid var(--td-accent-2); color: var(--td-accent-2); border-radius: 999px; padding: 1px 7px; margin-left: 6px;
	}
	.legend { display: flex; flex-wrap: wrap; gap: 14px; align-items: center; font-size: 12px; color: var(--td-muted); margin: 10px 4px 0; }
	.dot { display: inline-block; width: 10px; height: 10px; border-radius: 50%; background: var(--td-accent); vertical-align: -1px; }
	.dot.new { background: var(--td-surface); box-shadow: 0 0 0 2px var(--td-accent-2); }
	.seg-zoom { display: inline-flex; align-items: center; gap: 2px; background: var(--td-sidebar); border-radius: 999px; padding: 3px; }
	.zoom-btn { border: none; background: transparent; color: var(--td-text); cursor: pointer; font: inherit; font-size: 15px; line-height: 1; width: 28px; height: 28px; border-radius: 999px; }
	.zoom-btn:hover:not(:disabled) { background: var(--td-nav-hover); }
	.zoom-btn:disabled { opacity: 0.35; cursor: default; }
	.zoom-label { font-size: 12px; font-weight: 600; color: var(--td-muted); min-width: 74px; text-align: center; }
</style>
