<script lang="ts">
	// Same tracks, two chains (#166).
	//
	// A reviewer plays one playlist through two chains (two headphones, two
	// DAPs) and wants the listens side by side. Every listen already carries
	// its track and its chain, so this only lays them out: the tracks played
	// through both, when, how far each got, what each chain received, and the
	// notes written on either side. Sittings play no part, and nothing here
	// says which side is better.
	import { onMount, untrack } from 'svelte';
	import { api, type AbCompare, type AbListen, type Equipment, type SignalChain, type SavedPlaylist } from '#lib/api.js';
	import { formatDateTime, toDateInput } from '#lib/utils.js';
	import { syncUrl } from '#lib/url.js';
	import { isGone, goneLabel } from '#lib/gear.js';
	import ArtistLinks from '#lib/components/ArtistLinks.svelte';

	let chains = $state<SignalChain[]>([]);
	let gear = $state<Equipment[]>([]);
	let playlists = $state<SavedPlaylist[]>([]);
	let a = $state('');
	let b = $state('');
	let from = $state('');
	let to = $state('');
	let playlist = $state<number | null>(null);
	let result = $state<AbCompare | null>(null);
	let loading = $state(false);
	let error = $state('');
	let ready = $state(false);

	onMount(async () => {
		const q = new URLSearchParams(window.location.search);
		a = q.get('a') ?? '';
		b = q.get('b') ?? '';
		const since = Number(q.get('since'));
		const until = Number(q.get('until'));
		if (since) from = toDateInput(since);
		// `until` is exclusive: the day shown is the last one inside it.
		if (until) to = toDateInput(until - 1);
		const p = Number(q.get('playlist'));
		playlist = p || null;
		try {
			const [c, g] = await Promise.all([api.getChains(), api.getEquipment()]);
			chains = c.chains;
			gear = g.equipment;
		} catch (e) {
			error = 'Could not load your chains: ' + e;
		}
		if (playlist != null) {
			try { playlists = (await api.getSavedPlaylists()).playlists; } catch { playlists = []; }
		}
		ready = true;
	});

	/** Local midnight of a `YYYY-MM-DD`, unix seconds. */
	function dayStart(v: string): number | null {
		if (!v) return null;
		const [y, m, d] = v.split('-').map(Number);
		if (!y || !m || !d) return null;
		return Math.floor(new Date(y, m - 1, d).getTime() / 1000);
	}

	// The arguments are what it reads, named so Svelte re-runs it when any
	// of them changes.
	function keep(..._deps: unknown[]) {
		const p = new URLSearchParams();
		if (a) p.set('a', a);
		if (b) p.set('b', b);
		if (since != null) p.set('since', String(since));
		if (until != null) p.set('until', String(until));
		if (playlist != null) p.set('playlist', String(playlist));
		syncUrl(`/chains/compare${p.size ? `?${p}` : ''}`);
	}

	let asked = $state('');

	async function run(key: string) {
		asked = key;
		loading = true;
		error = '';
		try {
			const r = await api.getChainCompare({ a, b, since, until, playlist });
			if (asked === key) result = r;
		} catch (e) {
			if (asked === key) {
				result = null;
				error = String(e);
			}
		}
		if (asked === key) loading = false;
	}

	// The lists are arguments so the names re-run once they arrive: a side
	// read from the URL is set before the chains have loaded.
	function nameOf(side: string, chains: SignalChain[], gear: Equipment[]): string {
		const [kind, id] = side.split(':');
		const n = Number(id);
		if (kind === 'chain') return chains.find((c) => c.id === n)?.name ?? 'A chain';
		const g = gear.find((e) => e.id === n);
		return g ? g.name : 'A piece of gear';
	}

	function swap() {
		[a, b] = [b, a];
	}

	/** "FLAC 24/96", "DSD128", "AAC": the server's labels, for one listen. */
	function formatOf(l: AbListen): string {
		if (l.format_type === 'dsd' || l.dsd_rate) return l.dsd_rate ? `DSD${Math.round(l.dsd_rate / 44_100)}` : 'DSD';
		const codec = l.codec?.trim().toUpperCase();
		if (!codec) return 'format not said';
		if (l.bit_depth && l.sample_rate) {
			const khz = l.sample_rate / 1000;
			return `${codec} ${l.bit_depth}/${Number.isInteger(khz) ? khz : khz.toFixed(1)}`;
		}
		return l.sample_rate ? `${codec} ${(l.sample_rate / 1000).toFixed(1)} kHz` : codec;
	}
	/** How far it got, when the source said. */
	function reach(l: AbListen): string | null {
		if (l.listened_ms == null || !l.duration) return null;
		return `${Math.min(100, Math.round(l.listened_ms / 10 / l.duration))}%`;
	}
	const share = (n: number, of: number) => (of ? `${Math.round((n / of) * 100)}%` : '—');
	const day = (ts: number) => formatDateTime(ts);
	let since = $derived(dayStart(from));
	// Through the end of the last day chosen.
	let until = $derived(to ? (dayStart(to) ?? 0) + 86_400 : null);
	let wanted = $derived(ready && a && b && a !== b ? JSON.stringify([a, b, since, until, playlist]) : '');
	$effect.pre(() => {
		if (wanted && wanted !== asked) untrack(() => run(wanted));
	});
	$effect.pre(() => {
		void [a, b, since, until, playlist];
		if (ready) untrack(() => keep(a, b, since, until, playlist));
	});
	let nameA = $derived(a ? nameOf(a, chains, gear) : 'A');
	let nameB = $derived(b ? nameOf(b, chains, gear) : 'B');
	let playlistName = $derived(playlists.find((p) => p.id === playlist)?.name ?? 'a playlist');
</script>

<svelte:head><title>Same tracks, two chains — Tapedeck</title></svelte:head>

<a class="back" href="/chains">← Signal Chains</a>
<header class="head">
	<h1 class="h-display">Same tracks, two chains</h1>
	<p class="lede">
		The tracks you played through both, side by side: when, how far each got, and what each chain received. It lays out what happened; you decide which you prefer.
	</p>
</header>

<section class="panel pick" aria-label="What to compare">
	<div class="sides">
		<label class="side">
			<span class="sk">A</span>
			<select class="input" bind:value={a} aria-label="Side A">
				<option value="">Pick a chain or gear…</option>
				<optgroup label="Chains">
					{#each chains as c (c.id)}<option value="chain:{c.id}" disabled={b === `chain:${c.id}`}>{c.name}</option>{/each}
				</optgroup>
				<optgroup label="Gear">
					{#each gear as g (g.id)}<option value="gear:{g.id}" disabled={b === `gear:${g.id}`}>{g.name}{isGone(g) ? ` (${goneLabel(g).toLowerCase()})` : ''}</option>{/each}
				</optgroup>
			</select>
		</label>
		<button class="btn btn-ghost swap" onclick={swap} disabled={!a && !b} title="Swap A and B" aria-label="Swap A and B">⇄</button>
		<label class="side">
			<span class="sk b">B</span>
			<select class="input" bind:value={b} aria-label="Side B">
				<option value="">Pick a chain or gear…</option>
				<optgroup label="Chains">
					{#each chains as c (c.id)}<option value="chain:{c.id}" disabled={a === `chain:${c.id}`}>{c.name}</option>{/each}
				</optgroup>
				<optgroup label="Gear">
					{#each gear as g (g.id)}<option value="gear:{g.id}" disabled={a === `gear:${g.id}`}>{g.name}{isGone(g) ? ` (${goneLabel(g).toLowerCase()})` : ''}</option>{/each}
				</optgroup>
			</select>
		</label>
	</div>
	<div class="span">
		<label>From <input class="input" type="date" bind:value={from} max={to || undefined} /></label>
		<label>To <input class="input" type="date" bind:value={to} min={from || undefined} /></label>
		{#if from || to}<button class="linkish" onclick={() => { from = ''; to = ''; }}>All time</button>{/if}
		{#if playlist != null}
			<span class="chip">Only the tracks of {playlistName}
				<button class="x" aria-label="Every track, not only the playlist's" onclick={() => (playlist = null)}>×</button></span>
		{/if}
	</div>
	<p class="hint">A piece of gear counts a listen when it was in that listen's path, so two headphones swapped at one step of one chain compare as two sides.</p>
</section>

{#if error}
	<p class="panel empty">{error}</p>
{:else if !a || !b}
	<p class="panel empty">Pick two sides to lay the same tracks out beside each other.</p>
{:else if loading && !result}
	<div class="center"><div class="spin"></div></div>
{:else if result}
	<div class="summary" class:dim={loading}>
		{#each [{ k: 'A', name: nameA, s: result.a }, { k: 'B', name: nameB, s: result.b }] as side (side.k)}
			<section class="panel sum">
				<div class="sumhead"><span class="sk" class:b={side.k === 'B'}>{side.k}</span><h2>{side.name}</h2></div>
				<dl>
					<div><dt>Listens</dt><dd>{side.s.listens}</dd></div>
					<div><dt>On tracks in common</dt><dd>{side.s.listens_in_common}</dd></div>
					<div><dt>Skips</dt><dd>{side.s.skips}</dd></div>
					<div><dt>Lossless</dt><dd>{share(side.s.lossless, side.s.known)}<small>{side.s.known ? ` of ${side.s.known} with a known format` : ' no format known'}</small></dd></div>
				</dl>
				{#if side.s.formats.length}
					<p class="formats">{#each side.s.formats.slice(0, 5) as f, i}{i ? ' · ' : ''}{f.label} <span class="n">×{f.listens}</span>{/each}</p>
				{/if}
				{#if side.s.notes.length}
					<div class="notes">
						<h3>Liner notes</h3>
						{#each side.s.notes as n (n.scrobble_id)}
							<article class="note">
								<p class="nwho">{n.title} — {n.artist} · <span class="when">{day(n.timestamp)}</span></p>
								<div class="nbody">{@html n.body_html}</div>
							</article>
						{/each}
					</div>
				{/if}
			</section>
		{/each}
	</div>

	<section class="tracks" class:dim={loading}>
		<h2 class="h-display">In common · {result.tracks.length}{result.truncated ? '+' : ''}</h2>
		{#if !result.tracks.length}
			<p class="panel empty">No track was played through both{since != null || until != null ? ' in these dates' : ''}{playlist != null ? ' from that playlist' : ''}. A skip alone does not count as played.</p>
		{:else}
			{#if result.truncated}<p class="hint">The 500 most recent are listed.</p>{/if}
			<div class="panel tlist">
				<div class="trow thead"><span>Track</span><span>{nameA}</span><span>{nameB}</span></div>
				{#each result.tracks as t (`${t.artist}\u0000${t.title}`)}
					<div class="trow">
						<div class="tname">
							<b>{t.title}</b>
							<small><ArtistLinks artist={t.artist} credit={t.artist_credit} />{t.album ? ` · ${t.album}` : ''}</small>
						</div>
						{#each [t.a, t.b] as ls}
							<ul class="ls">
								{#each ls as l (l.id)}
									<li class:skip={l.skipped}>
										<span class="when">{day(l.timestamp)}</span>
										<span class="fmt">{formatOf(l)}</span>
										{#if reach(l)}<span class="reach" title="How far it got">{reach(l)}</span>{/if}
										{#if l.skipped}<span class="tag skiptag">skipped</span>{/if}
										{#if l.note_html}<span class="noted" title="A liner note on this listen, under the summary">✎</span>{/if}
									</li>
								{/each}
							</ul>
						{/each}
					</div>
				{/each}
			</div>
		{/if}
	</section>
{/if}

<style>
	.back { display: inline-block; margin-bottom: 10px; font-size: 13.5px; }
	.head h1 { font-size: 30px; margin: 0 0 6px; }
	.lede { margin: 0 0 18px; color: var(--td-muted); max-width: 70ch; }
	.pick { border-radius: 20px; padding: 16px 20px; margin-bottom: 20px; }
	.sides { display: flex; align-items: center; gap: 10px; flex-wrap: wrap; }
	.side { flex: 1 1 260px; display: flex; align-items: center; gap: 10px; }
	.side select { flex: 1; min-width: 0; }
	.sk { display: inline-grid; place-items: center; width: 26px; height: 26px; border-radius: 50%; font-weight: 700; font-size: 13px; background: var(--td-accent); color: var(--td-on-accent); flex: none; }
	.sk.b { background: var(--td-accent-2); }
	.swap { padding: 6px 12px; }
	.span { display: flex; align-items: center; gap: 14px; flex-wrap: wrap; margin-top: 12px; font-size: 13.5px; color: var(--td-muted); }
	.span label { display: flex; align-items: center; gap: 8px; }
	.chip { display: inline-flex; align-items: center; gap: 6px; padding: 3px 6px 3px 12px; border-radius: 999px; border: 1px solid var(--td-border); color: var(--td-text); }
	.x { border: none; background: none; color: var(--td-muted); cursor: pointer; font-size: 16px; line-height: 1; }
	.hint { margin: 10px 0 0; font-size: 12.5px; color: var(--td-muted-2); }
	.linkish { border: none; background: none; padding: 0; color: var(--td-accent); cursor: pointer; font: inherit; text-decoration: underline; text-underline-offset: 3px; }
	.empty { padding: 28px; text-align: center; color: var(--td-muted); border-radius: 20px; }
	.center { display: grid; place-items: center; padding: 40px; }
	.dim { opacity: 0.6; }
	.summary { display: grid; grid-template-columns: repeat(auto-fit, minmax(300px, 1fr)); gap: 16px; margin-bottom: 24px; }
	.sum { border-radius: 20px; padding: 16px 20px; }
	.sumhead { display: flex; align-items: center; gap: 10px; margin-bottom: 10px; }
	.sumhead h2 { margin: 0; font-size: 18px; font-weight: 700; }
	dl { display: grid; grid-template-columns: repeat(2, 1fr); gap: 10px 16px; margin: 0; }
	dt { font-size: 11px; letter-spacing: 0.1em; text-transform: uppercase; color: var(--td-muted-2); }
	dd { margin: 2px 0 0; font-size: 22px; font-weight: 700; }
	dd small { display: block; font-size: 11.5px; font-weight: 400; color: var(--td-muted); }
	.formats { margin: 12px 0 0; font-size: 13px; color: var(--td-muted); }
	.n { color: var(--td-muted-2); }
	.notes { margin-top: 14px; border-top: 1px solid var(--td-border); padding-top: 10px; }
	.notes h3 { margin: 0 0 6px; font-size: 12px; letter-spacing: 0.1em; text-transform: uppercase; color: var(--td-muted-2); }
	.note { margin-bottom: 10px; }
	.nwho { margin: 0; font-size: 12.5px; color: var(--td-muted); }
	.nbody { font-size: 14px; }
	.nbody :global(p) { margin: 2px 0; }
	.tracks h2 { font-size: 20px; margin: 0 0 10px; }
	.tlist { border-radius: 20px; overflow: hidden; }
	.trow { display: grid; grid-template-columns: minmax(180px, 1.2fr) 1fr 1fr; gap: 12px; padding: 10px 16px; border-top: 1px solid var(--td-border); align-items: start; }
	.thead { border-top: none; font-size: 11px; letter-spacing: 0.1em; text-transform: uppercase; color: var(--td-muted-2); }
	.tname { display: flex; flex-direction: column; min-width: 0; }
	.tname small { color: var(--td-muted); font-size: 12px; }
	.ls { list-style: none; margin: 0; padding: 0; display: flex; flex-direction: column; gap: 3px; font-size: 12.5px; }
	.ls li { display: flex; flex-wrap: wrap; gap: 6px; align-items: baseline; }
	.ls li.skip { color: var(--td-muted-2); }
	.when { color: var(--td-muted); }
	.fmt { font-weight: 600; }
	.reach { color: var(--td-muted); }
	.skiptag { font-size: 10.5px; }
	.noted { color: var(--td-accent); }
	@media (max-width: 640px) {
		.trow { grid-template-columns: 1fr; }
		.thead { display: none; }
	}
</style>
