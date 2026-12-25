<script lang="ts">
	import ScriptBadge from '#lib/components/ScriptBadge.svelte';
	import { onMount, untrack } from 'svelte';
	import { page } from '#lib/page.js';
	import { api } from '#lib/api.js';
	import DubDialog from '#lib/components/DubDialog.svelte';
	import ArtistPictures from '#lib/components/ArtistPictures.svelte';
	import type { ArtistDeck } from '#lib/api.js';
	let dubOpen = $state(false);
	import type { ArtistView } from '#lib/api.js';
	import { formatDuration, qualityLabel, tierTagClass } from '#lib/utils.js';
	import { openAlbum } from '#lib/entities.js';
	import OriginLink from '#lib/components/OriginLink.svelte';
	import ArtistLinks from '#lib/components/ArtistLinks.svelte';
	import { lovedKeys, isLovedNamed, toggleEntityLove, loadLoves } from '#lib/loves.js';
	import { showDay } from '#lib/concerts.js';
	import StatStrip from '#lib/components/StatStrip.svelte';
	import BioCard from '#lib/components/BioCard.svelte';
	import EntityTimeline from '#lib/components/EntityTimeline.svelte';
	import ArtistDossier from '#lib/components/ArtistDossier.svelte';
	import ArtistOtherNames from '#lib/components/ArtistOtherNames.svelte';
	import AlbumCard from '#lib/components/AlbumCard.svelte';
	import AlbumSpread from '#lib/components/charts/AlbumSpread.svelte';
	import ArtistNeighbours from '#lib/components/ArtistNeighbours.svelte';

	let artist = $state<ArtistView | null>(null);
	let picsOpen = $state(false);
	let picMsg = $state('');
	/** A stored URL can rot — a library server goes off, a CDN link expires.
	 *  Tracked rather than removing the node, so the edit control survives. */
	let imgFailed = $state(false);

	function picturesSaved(detail: { portrait?: string | null; wide?: string | null }) {
		if (!artist) return;
		const { portrait, wide } = detail;
		if (portrait !== undefined) {
			artist = { ...artist, image_url: portrait };
			imgFailed = false;
		}
		if (wide !== undefined) artist = { ...artist, landscape_url: wide };
		picMsg = 'Picture updated — only you see it.';
		setTimeout(() => (picMsg = ''), 2500);
	}
	let loading = $state(true);
	let error = $state('');
	let loveBusy = $state(false);

	/** Marked "not for me" (#184): kept, and nothing else. */
	let notForMe = $state(false);
	let nfmBusy = $state(false);
	let nfmFor = $state(-1);
	async function readMark(entityId: number) {
		nfmFor = entityId;
		notForMe = false;
		try {
			const { items } = await api.getNotForMe();
			if (nfmFor === entityId) notForMe = items.some((i) => i.id === entityId);
		} catch {
			/* unlit */
		}
	}
	async function toggleNotForMe() {
		if (!artist || nfmBusy) return;
		nfmBusy = true;
		const wanted = !notForMe;
		notForMe = wanted;
		try {
			const res = await api.setNotForMe({ entity_id: artist.id }, wanted);
			if (res.unloved) await loadLoves(true);
		} catch {
			notForMe = !wanted;
		}
		nfmBusy = false;
	}

	async function toggleLove() {
		if (!artist || loveBusy) return;
		loveBusy = true;
		await toggleEntityLove(artist.id, 'artist', artist.name, artist.name);
		// A love takes the mark back, on the server as here.
		if (isLovedNamed($lovedKeys, 'artist', artist.name, artist.name)) notForMe = false;
		loveBusy = false;
	}

	// Who else on this instance plays them, and which of your own chains you
	// hear them on. Loaded after the artist rather than beside it: the name is
	// what it keys on, and a failure here must not take the page down — an
	// instance with nobody else on it simply has no panel.
	let otherDecks = $state<ArtistDeck[]>([]);
	let myChains = $state<{ name: string; plays: number }[]>([]);

	async function loadPatchContext(name: string) {
		otherDecks = [];
		myChains = [];
		asked = new Set();
		try {
			const r = await api.getPatchArtistContext(name);
			if (name !== artist?.name) return;
			otherDecks = r.decks;
			myChains = r.chains;
		} catch {
			/* the panels simply do not render */
		}
	}

	// Tracked beside the rows rather than folded onto them: `patched` is the
	// server's answer and stays the server's, and a patch is *pending* until
	// they say yes — writing `patched: true` here would claim it was accepted.
	let asked = $state(new Set<string>());
	async function askPatch(username: string) {
		try {
			await api.requestPatch(username);
			asked = new Set([...asked, username]);
		} catch (e) {
			alert(e instanceof Error ? e.message : 'Could not ask');
		}
	}

	// Your history with them. Loaded after the page rather than with it: it
	// walks the whole history, and the page should not wait on that to show
	// the artist's name.
	let dossier = $state<import('#lib/api.js').ArtistDossier | null>(null);
	async function loadDossier(forId: number) {
		try {
			const d = await api.getArtistDossier(forId);
			if (forId === id) dossier = d;
		} catch {
			if (forId === id) dossier = null;
		}
	}

	// Where this artist's listens are ranked: Tapedeck's call, or yours. For
	// the artists no rule can place — neoclassical piano with no work data,
	// a composer MusicBrainz knows little about — one switch covers every
	// record, and a single piece can still be moved back from its own tab.
	type Routing = 'auto' | 'top' | 'classical' | 'scores';
	const ROUTES: { k: Routing; label: string }[] = [
		{ k: 'auto', label: 'Automatic' },
		{ k: 'top', label: 'Top Charts' },
		{ k: 'classical', label: 'Classical' },
		{ k: 'scores', label: 'Scores & Ambient' }
	];
	let routing = $state<Routing>('auto');
	let routingBusy = $state(false);
	let routingNote = $state('');

	async function loadRouting(name: string) {
		try {
			const o = (await api.getFacetOverrides('artist', name)).overrides;
			if (name !== artist?.name) return;
			const v = (f: string) => o.find((x) => x.facet === f)?.value;
			routing = v('classical') === true ? 'classical'
				: v('score') === true ? 'scores'
				: v('classical') === false && v('score') === false ? 'top'
				: 'auto';
		} catch {
			if (name === artist?.name) routing = 'auto';
		}
	}

	async function setRouting(r: Routing) {
		if (!artist || r === routing) return;
		const name = artist.name;
		const set = (f: 'classical' | 'score' | 'ambient', v: boolean | null) => api.setFacetOverride('artist', name, f, v);
		routingBusy = true;
		routingNote = '';
		try {
			const plan: Record<Routing, [boolean | null, boolean | null, boolean | null]> = {
				auto: [null, null, null],
				top: [false, false, false],
				classical: [true, false, false],
				scores: [false, true, null]
			};
			const [c, sc, am] = plan[r];
			await set('classical', c);
			await set('score', sc);
			const res = await set('ambient', am);
			routing = r;
			routingNote = `${res.listens.toLocaleString()} listens moved.`;
		} catch (e) {
			routingNote = e instanceof Error ? e.message : 'That could not be changed';
		}
		routingBusy = false;
	}

	async function load() {
		loading = true;
		error = '';
		dossier = null;
		// A slow answer for the artist clicked before this one must not land
		// here (#77); nor must its side panels, below.
		const want = id;
		try {
			const a = await api.getArtist(want);
			if (want !== id) return;
			artist = a;
			void loadPatchContext(a.name);
			void loadDossier(want);
			void loadRouting(a.name);
		} catch (e) {
			if (want !== id) return;
			error = e instanceof Error ? e.message : 'Could not load this artist';
		}
		loading = false;
	}

	let lastId = $state<number | null>(null);

	onMount(() => {
		import('#lib/loves.js').then((m) => m.loadLoves());
	});
	let id = $derived(Number($page.params.id));
	let topPlays = $derived(artist?.top_tracks.reduce((m, t) => Math.max(m, t.plays), 0) ?? 0);
	let loved = $derived(artist ? isLovedNamed($lovedKeys, 'artist', artist.name, artist.name) : false);
	$effect.pre(() => {
		const shown = artist?.id;
		if (shown != null && shown !== nfmFor) untrack(() => readMark(shown));
	});
	$effect.pre(() => {
		if (id && id !== lastId) {
			lastId = id;
			untrack(() => load());
		}
	});
</script>

<svelte:head><title>{artist ? `${artist.name} — Tapedeck` : 'Artist — Tapedeck'}</title></svelte:head>

{#if loading}
	<div style="display:flex;justify-content:center;padding:80px;"><div class="spin"></div></div>
{:else if error}
	<div class="panel" style="border-radius:22px;padding:44px;text-align:center;">
		<div class="h-display" style="font-size:20px;margin-bottom:6px;">Nothing on this side</div>
		<div style="color:var(--td-muted);font-size:14px;margin-bottom:18px;">{error}</div>
		<a class="btn btn-secondary" href="/history" style="text-decoration:none;">Back to history</a>
	</div>
{:else if artist}
	<button class="back" onclick={() => history.back()}>
		<svg viewBox="0 0 24 24" width="16" fill="none" stroke="currentColor" stroke-width="2.75" stroke-linecap="round" stroke-linejoin="round"><path d="M15 5l-7 7 7 7"/></svg>Back
	</button>

	<div class="hero">
		<!-- A stack of cassettes rather than a photo: Tapedeck has no artist
		     imagery of its own and inventing one from a provider is UX 4's next
		     step, not this one. -->
		<div class="stack">
			<div class="sheet a"></div>
			<div class="sheet b"></div>
			<div class="face">
				<svg viewBox="0 0 198 130" style="width:100%;height:auto;display:block;">
					<rect x="14" y="10" width="170" height="30" rx="7" fill="#f4e7cf"/>
					<rect x="30" y="52" width="138" height="62" rx="9" fill="#1b1712"/>
					<rect x="70" y="72" width="58" height="20" rx="2" fill="#3a3128"/>
					{#each [70, 128] as cx}
						<g>
							<circle {cx} cy="83" r="21" fill="none" stroke="#e9dcc4" stroke-width="2.4"/>
							<circle {cx} cy="83" r="6" fill="#e9dcc4"/>
							<line x1={cx - 19} y1="83" x2={cx + 19} y2="83" stroke="#e9dcc4" stroke-width="2"/>
							<line x1={cx - 9} y1="66" x2={cx + 9} y2="100" stroke="#e9dcc4" stroke-width="2"/>
							<line x1={cx - 9} y1="100" x2={cx + 9} y2="66" stroke="#e9dcc4" stroke-width="2"/>
						</g>
					{/each}
				</svg>
			</div>
		</div>

		<div style="flex:1;min-width:260px;">
			<div class="eyebrow">Artist</div>
			<h1 class="h-display" style="font-size:44px;margin:0 0 6px;line-height:1.02;">{artist.name}</h1>
			<p style="margin:0 0 16px;color:var(--td-muted);font-size:16px;">
				{artist.album_count} album{artist.album_count === 1 ? '' : 's'} ·
				{artist.track_count} track{artist.track_count === 1 ? '' : 's'} in your history
			</p>
			<!-- Its other names (#172): moving one changes what this page
			     counts, so the page reads itself again. -->
			<ArtistOtherNames artist={artist.name} onchanged={load} />
			{#if artist.anniversaries?.length}
				<div class="anniv">
					{#each artist.anniversaries as a}<span>{a}</span>{/each}
				</div>
			{/if}
			{#if artist.member_of?.length || artist.members?.length}
				<!-- Linked, never counted: a group's listens are the group's and a
				     member's are theirs. Only artists already in your history. -->
				<p class="band">
					{#if artist.member_of?.length}Member of <ArtistLinks names={artist.member_of} />{/if}
					{#if artist.member_of?.length && artist.members?.length}{' · '}{/if}
					{#if artist.members?.length}Members: <ArtistLinks names={artist.members} />{/if}
				</p>
			{/if}
			<div style="display:flex;gap:10px;flex-wrap:wrap;align-items:center;">
				{#if artist.rank > 0}
					<span class="rank">
						<svg viewBox="0 0 24 24" width="14" fill="none" stroke="currentColor" stroke-width="2.6" stroke-linecap="round" stroke-linejoin="round"><path d="M5 12l4 4L19 6"/></svg>
						#{artist.rank} of {artist.artist_total} most played
					</span>
				{/if}
				{#if artist.custom}<ScriptBadge {...artist.custom} full />{/if}
				<button class="love" class:on={loved} onclick={toggleLove} disabled={loveBusy}
					aria-pressed={loved} aria-label={loved ? 'Remove love' : 'Love this artist'}>
					<svg viewBox="0 0 24 24" width="16" fill={loved ? 'currentColor' : 'none'} stroke="currentColor" stroke-width="2.1" stroke-linecap="round" stroke-linejoin="round"><path d="M20.8 4.6a5.5 5.5 0 0 0-7.8 0L12 5.7l-1-1.1a5.5 5.5 0 0 0-7.8 7.8l1.1 1L12 21l7.7-7.6 1.1-1a5.5 5.5 0 0 0 0-7.8z"/></svg>
					{loved ? 'Loved' : 'Love'}
				</button>
				<button class="love nfm" class:on={notForMe} onclick={toggleNotForMe} disabled={nfmBusy}
					aria-pressed={notForMe}
					title={notForMe ? 'Not for you — kept, and nothing else' : 'Not for me'}
					aria-label={notForMe ? 'Take back “not for me”' : 'Not for me'}>
					<svg viewBox="0 0 24 24" width="15" fill={notForMe ? 'currentColor' : 'none'} stroke="currentColor" stroke-width="2.1" stroke-linecap="round" stroke-linejoin="round"><path d="M10 15v4a3 3 0 0 0 3 3l4-9V2H5.7a2 2 0 0 0-2 1.7l-1.4 9a2 2 0 0 0 2 2.3z"/><path d="M17 2h2.7A2.3 2.3 0 0 1 22 4.3v7A2.3 2.3 0 0 1 19.7 13H17"/></svg>
				</button>
				<a class="btn btn-secondary" style="font-size:12.5px;text-decoration:none;"
					href={`/notes?entity=${artist.id}`}>Liner notes</a>
				<a class="btn btn-secondary" style="font-size:12.5px;text-decoration:none;"
					href={`/artist-map?center=${encodeURIComponent(artist.name)}`}>Explore in Artist Map</a>
				<!-- Passing a record to somebody. The endpoint has existed since
				     v0.80.0 with nothing calling it, so dubs could be received and
				     never sent. -->
				<button class="btn btn-secondary" style="font-size:12.5px;" onclick={() => (dubOpen = true)}>
					Dub to a deck
				</button>
			</div>
		</div>

		<!-- Portrait sits on the right like a CV photo, and only when the
		     metadata chain actually found one — the cassette stack is the
		     identity when it hasn't, not a placeholder to fill. -->
		<div class="portrait-slot">
			{#if artist.image_url && !imgFailed}
				<img class="portrait" src={artist.image_url} alt="" loading="lazy" referrerpolicy="no-referrer"
					onerror={() => (imgFailed = true)}>
			{/if}
			<!-- Tapedeck is a listening journal, so the last word on what an
			     artist looks like belongs to whoever keeps it — not to whichever
			     provider answered first. Since v0.124.0 that word is per person. -->
			{#if artist.artist_row_id}
				<button class="pic-edit" onclick={() => (picsOpen = true)}>
					{artist.image_url ? 'Change picture' : 'Add a picture'}
				</button>
			{/if}
		</div>
	</div>

	{#if artist.artist_row_id}
		<ArtistPictures bind:open={picsOpen} artistRowId={artist.artist_row_id} artistName={artist.name}
			onsaved={picturesSaved} />
	{/if}
	{#if picMsg}
		<p style="font-size:13px;color:var(--td-good-fg);margin:0 0 12px;">{picMsg}</p>
	{/if}

	<StatStrip stats={artist.stats} />

	{#if artist.seen_live.length}
		<div class="panel live">
			<b>Seen live {artist.seen_live.length === 1 ? 'once' : artist.seen_live.length === 2 ? 'twice' : `${artist.seen_live.length} times`}</b>
			{#each artist.seen_live.slice(0, 4) as c (c.id)}
				<a href={`/concerts/${c.id}`}>{showDay(c.date)}{c.city || c.venue ? `, ${c.city ?? c.venue}` : ''}</a>
			{/each}
			{#if artist.seen_live.length > 4}<a href="/concerts">and {artist.seen_live.length - 4} more</a>{/if}
		</div>
	{/if}

	<BioCard bio={artist.bio} heading="About this artist" />

	<ArtistNeighbours id={artist.id} name={artist.name} />

	<!-- "Plays by year" was a chart of its own; Year is a choice on this one. -->
	<EntityTimeline kind="artist" id={artist.id} />

	{#if dossier && dossier.plays >= 3}
		<ArtistDossier d={dossier} name={artist.name} />
	{/if}

	<!--
		The Patch half of the design's artist screen. Not a separate page: its
		stats are the ones this page already computes, and a second copy would
		drift — so only the part that is genuinely about *other decks* is new.
	-->
	{#if otherDecks.length || myChains.length}
		<div class="pcols">
			{#if otherDecks.length}
				<div class="panel pcard">
					<h3 class="h-display" style="font-size:19px;margin:0 0 4px;">Who else here plays them</h3>
					<p class="psub">From decks on this instance with shared chains.</p>
					{#each otherDecks as d (d.user_id)}
						<div class="prow2">
							<span class="pav">
								{#if d.avatar_url}<img src={d.avatar_url} alt="" />{:else}{(d.display_name || d.username).slice(0, 2).toUpperCase()}{/if}
							</span>
							<div style="min-width:0;flex:1;">
								<div class="pname2">{d.display_name || d.username}</div>
								<div class="pmeta2">
									{d.plays} play{d.plays === 1 ? '' : 's'}
									{#if d.patched}· patched{/if}
								</div>
							</div>
							<!--
								A patch is what makes a deck readable, so the button
								says which of the two situations this is rather than
								offering a link that would 404.
							-->
							{#if d.patched}
								<a class="btn btn-secondary pbtn" href="/users/{d.username}">Open deck</a>
							{:else if asked.has(d.username)}
								<span class="tag">Asked</span>
							{:else}
								<button class="btn btn-secondary pbtn" onclick={() => askPatch(d.username)}>
									Ask to patch
								</button>
							{/if}
						</div>
					{/each}
				</div>
			{/if}

			{#if myChains.length}
				<div class="panel pcard">
					<h3 class="h-display" style="font-size:19px;margin:0 0 4px;">Chains you hear them on</h3>
					<p class="psub">Your own listening — every chain, shared or not.</p>
					{#each myChains as c (c.name)}
						<div class="crow">
							<div style="flex:1;min-width:0;">
								<div class="pname2">{c.name}</div>
								<div class="cbar">
									<div style="width:{Math.min(100, (c.plays / (myChains[0]?.plays || 1)) * 100)}%"></div>
								</div>
							</div>
							<span class="pmeta2">{c.plays}</span>
						</div>
					{/each}
				</div>
			{/if}
		</div>
	{/if}

	<div class="panel route">
		<div style="min-width:0;flex:1;">
			<div class="route-title">Where their listens are ranked</div>
			<div class="route-sub">
				{#if routing === 'auto'}Tapedeck decides, piece by piece.{:else}Your choice, for everything they're credited on. A single piece can still be moved from its tab.{/if}
				{#if routingNote}<span class="route-done">{routingNote}</span>{/if}
			</div>
		</div>
		<div class="route-seg">
			{#each ROUTES as o}
				<button class="seg-btn" class:on={routing === o.k} disabled={routingBusy} onclick={() => setRouting(o.k)}>{o.label}</button>
			{/each}
		</div>
	</div>

	{#if artist.album_spread && artist.album_spread.album_count > 1}
		<h3 class="h-display" style="font-size:20px;margin:0 0 4px;">Album spread</h3>
		<p style="margin:0 0 12px;font-size:13px;color:var(--td-muted);">
			How your listening to them splits across their records — many slices is a catalogue explorer, one long one an album you can't leave alone.
		</p>
		<div class="panel" style="border-radius:22px;padding:18px 20px;margin-bottom:30px;">
			<AlbumSpread artists={[artist.album_spread]} single />
		</div>
	{/if}

	{#if artist.albums.length}
		<h3 class="h-display" style="font-size:20px;margin:0 0 12px;">Top albums</h3>
		<div class="grid" style="margin-bottom:30px;">
			{#each artist.albums as a}
				<AlbumCard album={a} artist={artist.name} />
			{/each}
		</div>
	{/if}

	{#if artist.top_tracks.length}
		<div class="sec-head">
			<h3 class="h-display" style="font-size:20px;margin:0;">Top tracks</h3>
			<span style="font-size:12.5px;color:var(--td-muted-3);">by plays</span>
		</div>
		<div class="panel" style="border-radius:22px;overflow:hidden;">
			{#each artist.top_tracks as t, i}
				{@const q = qualityLabel(t)}
				<div class="track">
					<span class="n">{i + 1}</span>
					<div style="flex:1;min-width:0;">
						<div class="t-title">{t.title}</div>
						{#if t.artist_credit?.includes(';')}
							<div class="t-credit"><ArtistLinks artist={t.artist ?? artist.name} credit={t.artist_credit} /></div>
						{/if}
						{#if t.album}
							<!-- Opened under the artist it is filed under: a soloist's concerto
							     lives on the composer's record, not on one of the soloist's. -->
							<button class="t-album" onclick={() => artist && t.album && openAlbum(t.artist ?? artist.name, t.album)}>{t.album}</button>
						{/if}
						<div class="bar"><div class="fill" style="width:{topPlays ? (t.plays / topPlays) * 100 : 0}%"></div></div>
					</div>
					<OriginLink url={t.origin_url} />
					{#if q.text}<span class={tierTagClass(q.tier)} style="flex:none;">{q.text}</span>{/if}
					<span class="plays">{t.plays}</span>
					<span class="dur">{formatDuration(t.duration)}</span>
				</div>
			{/each}
		</div>
	{/if}
{/if}

{#if artist}
	<DubDialog bind:open={dubOpen} kind="artist" artist={artist.name} name={null} />
{/if}

<style>
	.live { display: flex; flex-wrap: wrap; gap: 6px 16px; align-items: baseline; padding: 14px 20px; margin: -12px 0 24px; font-size: 14px; }
	.pcols {
		display: grid;
		grid-template-columns: repeat(auto-fit, minmax(300px, 1fr));
		gap: 18px;
		margin-bottom: 30px;
	}
	.pcard { border-radius: 22px; padding: 20px; }
	.psub { margin: 0 0 14px; font-size: 12.5px; color: var(--td-muted-2); }
	.prow2, .crow { display: flex; align-items: center; gap: 11px; padding: 9px 0; min-width: 0; }
	.prow2 + .prow2, .crow + .crow { border-top: 1px solid var(--td-border); }
	.pav {
		width: 34px;
		height: 34px;
		border-radius: 50%;
		background: var(--td-surface2);
		color: var(--td-muted-2);
		display: flex;
		align-items: center;
		justify-content: center;
		font: 700 11px ui-monospace, SFMono-Regular, Menlo, monospace;
		flex: none;
		overflow: hidden;
	}
	.pav img { width: 100%; height: 100%; object-fit: cover; }
	.pname2 { font-size: 13.5px; font-weight: 600; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
	.pmeta2 { font-size: 12px; color: var(--td-muted-2); font-variant-numeric: tabular-nums; }
	.pbtn { font-size: 12.5px; padding: 7px 14px; white-space: nowrap; flex: none; text-decoration: none; }
	.cbar { height: 5px; border-radius: 999px; background: var(--td-track); overflow: hidden; margin-top: 5px; }
	.cbar > div { height: 100%; border-radius: 999px; background: linear-gradient(90deg, var(--td-accent-2), var(--td-accent)); }

	.spin {
		width: 22px; height: 22px; border: 2px solid var(--td-track);
		border-top-color: var(--td-accent); border-radius: 50%;
		animation: td-spin 0.7s linear infinite;
	}
	.back {
		display: inline-flex; align-items: center; gap: 7px;
		border: none; background: transparent; cursor: pointer;
		font-size: 13.5px; font-weight: 600; color: var(--td-nav-fg);
		padding: 0; margin-bottom: 18px;
	}
	.back:hover { color: var(--td-text); }
	.hero {
		display: flex; gap: 30px; flex-wrap: wrap;
		align-items: center; margin-bottom: 30px;
	}
	.stack { width: 230px; max-width: 100%; flex: none; position: relative; }
	.portrait {
		width: 168px; height: 168px; flex: none; object-fit: cover;
		border-radius: 20px; background: var(--td-track);
		border: 1px solid var(--td-border);
	}
	.portrait-slot { display: flex; flex-direction: column; gap: 8px; align-items: center; flex: none; }
	/* Quiet until you go looking for it — this is a correction, not a
	   call to action. */
	.pic-edit {
		border: none; background: none; padding: 0; cursor: pointer;
		font: inherit; font-size: 12px; color: var(--td-muted-2);
		text-decoration: underline; text-underline-offset: 3px;
	}
	.pic-edit:hover { color: var(--td-accent); }
	.sheet { position: absolute; inset: 0; border-radius: 24px; }
	.sheet.a { transform: rotate(-7deg) translateY(6px); background: var(--td-track); opacity: .5; }
	.sheet.b { transform: rotate(4deg) translateY(2px); background: var(--td-surface2); border: 1px solid var(--td-border); }
	.face { position: relative; border-radius: 24px; background: #2b2721; padding: 16px; }
	.eyebrow {
		font-size: 11px; letter-spacing: .16em; text-transform: uppercase;
		color: #c67139; font-weight: 600; margin-bottom: 8px;
	}
	.rank {
		display: inline-flex; align-items: center; gap: 8px;
		font-size: 12.5px; color: var(--td-good-fg); background: var(--td-good-bg);
		padding: 7px 14px; border-radius: 999px;
	}
	.love {
		display: inline-flex; align-items: center; gap: 7px;
		border: 1px solid var(--td-border); background: var(--td-surface);
		border-radius: 999px; padding: 6px 14px; cursor: pointer;
		font-size: 12.5px; font-weight: 600; color: var(--td-nav-fg);
	}
	.love:hover, .love.on { color: #b2622d; }
	.love.nfm:hover, .love.nfm.on { color: var(--td-accent-2); }
	.love.nfm.on { border-color: var(--td-accent-2); }
	.sec-head {
		display: flex; align-items: center; justify-content: space-between;
		gap: 12px; margin-bottom: 12px;
	}
	.grid {
		display: grid;
		grid-template-columns: repeat(auto-fill, minmax(150px, 1fr));
		gap: 16px;
	}
	.track {
		display: flex; align-items: center; gap: 14px;
		padding: 12px 18px; border-bottom: 1px solid var(--td-border);
	}
	.track:last-child { border-bottom: none; }
	.n {
		width: 26px; flex: none; text-align: center;
		font-variant-numeric: tabular-nums; font-size: 13px; color: var(--td-muted-3);
	}
	.t-title {
		font-size: 14.5px; font-weight: 600;
		white-space: nowrap; overflow: hidden; text-overflow: ellipsis;
	}
	.t-album {
		border: none; background: transparent; padding: 0; cursor: pointer;
		font: inherit; font-size: 12.5px; color: var(--td-muted);
		display: block; margin-top: 1px;
	}
	.band { margin: -8px 0 16px; color: var(--td-muted); font-size: 14px; }
	/* Only on a track credited to more than one artist. */
	.t-credit {
		font-size: 12.5px; color: var(--td-muted);
		white-space: nowrap; overflow: hidden; text-overflow: ellipsis;
		margin-top: 1px;
	}
	.t-album:hover { color: var(--td-accent); text-decoration: underline; }
	.bar {
		height: 5px; border-radius: 999px; background: var(--td-track);
		overflow: hidden; margin-top: 6px; max-width: 220px;
	}
	.fill {
		height: 100%; border-radius: 999px;
		background: linear-gradient(90deg, var(--td-accent-2), var(--td-accent-hi));
	}
	.plays {
		font-size: 12.5px; color: var(--td-muted-2); width: 54px;
		text-align: right; flex: none; font-variant-numeric: tabular-nums;
	}
	.dur {
		font-size: 12px; color: var(--td-muted-3); width: 46px;
		text-align: right; flex: none; font-variant-numeric: tabular-nums;
	}
	.anniv { display: flex; flex-wrap: wrap; gap: 8px; margin: -6px 0 14px; }
	.anniv span { font-size: 12.5px; padding: 4px 12px; border-radius: 999px; background: var(--td-surface); border: 1px solid var(--td-accent); color: var(--td-text); }
	.route { display: flex; align-items: center; gap: 16px; flex-wrap: wrap; border-radius: 18px; padding: 14px 18px; margin-bottom: 26px; }
	.route-title { font-size: 14px; font-weight: 600; }
	.route-sub { font-size: 12.5px; color: var(--td-muted); margin-top: 2px; }
	.route-done { color: var(--td-good-fg); margin-left: 6px; }
	.route-seg { display: inline-flex; flex-wrap: wrap; background: var(--td-sidebar); border-radius: 999px; padding: 3px; gap: 2px; }
	.route-seg .seg-btn { border: none; background: transparent; cursor: pointer; color: var(--td-nav-fg); font-size: 12.5px; padding: 6px 12px; border-radius: 999px; font-family: inherit; }
	.route-seg .seg-btn.on { background: var(--td-accent); color: var(--td-on-accent); }
	.route-seg .seg-btn:disabled { opacity: 0.5; }
</style>
