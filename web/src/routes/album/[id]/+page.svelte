<script lang="ts">
	import ScriptBadge from '#lib/components/ScriptBadge.svelte';
	import { onMount, untrack } from 'svelte';
	import { page } from '#lib/page.js';
	import { api } from '#lib/api.js';
	import DubDialog from '#lib/components/DubDialog.svelte';
	let dubOpen = $state(false);
	import type { AlbumView, AlbumTracklist, StatAbout, TracklistTrack } from '#lib/api.js';
	import { formatDuration, qualityLabel, tierTagClass } from '#lib/utils.js';
	import { genreHref, openArtist, openTrack } from '#lib/entities.js';
	import OriginLink from '#lib/components/OriginLink.svelte';
	import ArtistLinks from '#lib/components/ArtistLinks.svelte';
	import { lovedKeys, isLovedNamed, toggleLoveByName, toggleEntityLove, loadLoves } from '#lib/loves.js';
	import CoverArt from '#lib/components/CoverArt.svelte';
	import Figures from '#lib/components/about/Figures.svelte';
	import LookUp from '#lib/components/about/LookUp.svelte';
	import Marks from '#lib/components/about/Marks.svelte';
	import PlaysOver from '#lib/components/about/PlaysOver.svelte';
	import Rank from '#lib/components/about/Rank.svelte';
	import RepeatRate from '#lib/components/about/RepeatRate.svelte';
	import { daysAgo, onDay } from '#lib/dates.js';
	import { load as loadAbout } from '#lib/statistics.svelte.js';
	import BioCard from '#lib/components/BioCard.svelte';
	import AlbumCard from '#lib/components/AlbumCard.svelte';
	import { ApiError, showError, errorText } from '#lib/errors.js';

	let album = $state<AlbumView | null>(null);
	/** Its figures and place, read beside the page itself (#229). */
	const about = loadAbout(() => String(album?.id ?? ''), async () =>
		album ? api.getStatsAbout('album', { name: album.title, artist: album.artist }) : null);
	let a = $derived(about.loading ? null : about.data);
	let span = $state('all');
	const figures = (a: StatAbout) => [
		{ value: a.all_time.plays.toLocaleString(), name: a.all_time.plays === 1 ? 'play' : 'plays' },
		{ value: a.hours < 10 ? a.hours.toFixed(1) : Math.round(a.hours).toLocaleString(), name: 'hours' },
		{ value: a.tracks.toLocaleString(), name: a.tracks === 1 ? 'track heard' : 'tracks heard' },
		{ value: onDay(a.first), name: 'first played' },
		{ value: daysAgo(a.last).replace(/^./, (c) => c.toUpperCase()), name: 'last played' },
		...(album?.stats.filter((s) => s.k === 'Share').map((s) => ({ value: s.v, name: s.sub })) ?? [])
	];
	let loading = $state(true);
	let error = $state('');
	let loveBusy = $state(false);
	/** Marked "not for me" (#171): kept, and nothing else. */
	let notForMe = $state(false);
	let nfmBusy = $state(false);
	let nfmFor = $state<number | null>(null);

	// Same override the artist page offers for a portrait. An album otherwise
	// wears whatever artwork the newest listen of it carries — right most of the
	// time, and unfixable when it's the compilation's cover or the wrong edition.
	let editingCover = $state(false);
	let coverUrl = $state('');
	let coverMsg = $state('');

	/** Upload rather than paste — the same override, reached from a file on
	 *  this device. Replaces the derived cover exactly as a URL does, so Reset
	 *  still means "back to whatever the listens carry". */
	function openPlayed(t: { title: string; track_artist?: string | null } | null | undefined) {
		if (album && t) void openTrack({ name: t.title, artist: t.track_artist ?? album.artist, album: album.title, album_artist: album.artist });
	}

	let coverBusy = $state(false);
	async function uploadCover(e: Event) {
		const input = e.target as HTMLInputElement;
		const file = input.files?.[0];
		if (!file || !album) return;
		coverBusy = true;
		coverMsg = '';
		try {
			const r = await api.uploadAlbumCover(album.id, file);
			album = { ...album, artwork_url: r.artwork_url, cover_override: true };
			coverMsg = 'Cover uploaded.';
			setTimeout(() => (coverMsg = ''), 2500);
		} catch (err) {
			coverMsg = errorText(err);
		}
		coverBusy = false;
		// Cleared so re-picking the same file fires `change` again.
		input.value = '';
	}

	async function saveCover(url: string) {
		if (!album) return;
		coverMsg = '';
		try {
			const r = await api.setAlbumCover(album.id, url);
			album = { ...album, artwork_url: r.artwork_url, cover_override: !!r.artwork_url };
			coverUrl = '';
			editingCover = false;
			coverMsg = url ? 'Cover updated.' : 'Cover reset.';
			// Clearing puts the derived cover back, which the server picks — so
			// the page has to ask again rather than guess at it here.
			if (!url) await load();
			setTimeout(() => (coverMsg = ''), 2500);
		} catch (e) {
			coverMsg = errorText(e);
		}
	}

	// Two ways to read a tracklist: what you play most, and the record's own
	// running order. The server sorts by plays; sequence is a client-side
	// re-sort. Tracks with no track number sink to the end rather than
	// pretending to be track zero.
	let sort = $state<'plays' | 'sequence'>('plays');

	function formatRuntime(seconds: number): string {
		if (!seconds) return '';
		const m = Math.round(seconds / 60);
		return m >= 60 ? `${Math.floor(m / 60)}h ${m % 60}m` : `${m} min`;
	}

	// ── The record's own tracklist ──
	// Everything else on this page is built from listens, which means a record
	// you have played twice renders as a two-track record. Pulling the real
	// tracklist is what turns the page from a picture of your listening into a
	// picture of the object — so it is opt-in, costs a rate-limited call to
	// MusicBrainz, and is never stored: writing these into `scrobbles` would be
	// inventing listens that never happened.
	let full = $state<AlbumTracklist | null>(null);
	let fullLoading = $state(false);
	let fullError = $state('');
	let showFull = $state(false);

	async function loadTracklist() {
		if (!album || fullLoading) return;
		if (full) { showFull = !showFull; return; }
		fullLoading = true;
		fullError = '';
		try {
			full = await api.getAlbumTracklist(album.id);
			showFull = true;
		} catch (e) {
			// "MusicBrainz has no release matching this record" is an answer,
			// not a failure — it stays a line under the button. Anything else
			// (MusicBrainz down, a proxy timing out on a 150-track box set) is
			// a failure of the thing just asked for, so it gets the dialog
			// rather than whatever the proxy sent being printed on the page.
			if (e instanceof ApiError && e.status === 404) fullError = e.reason;
			else showError(e, 'Couldn’t pull the whole record');
		}
		fullLoading = false;
	}

	/** Light fold for matching a played title against the record's own. Not
	 *  `normalise_artist`'s aggression — that answers "same performer?", where
	 *  over-folding invents a merge. Here a miss only costs a row appearing as
	 *  unplayed, so punctuation and case are folded and nothing else. */
	function titleKey(t: string): string {
		return t.trim().toLowerCase().replace(/[^\p{L}\p{N}]+/gu, '');
	}

	interface Row {
		title: string;
		artist: string;
		position: number | null;
		side: string | null;
		duration: number | null;
		plays: number;
		/** Which disc of the set, from the lookup. Null for a played track the
		 *  listing does not have — it shows under All. */
		disc: number | null;
		/** Running number within its disc, for media without sides. */
		n: number | null;
		/** Present only for tracks you have actually played — it carries the
		 *  quality columns the badge is built from. */
		played: AlbumView['tracks'][number] | null;
	}

	/** The record's running order, with your plays attached to the tracks that
	 *  have any. A played track the lookup does not list is kept and appended:
	 *  it is evidence of something you actually heard, and MusicBrainz being
	 *  short a bonus track is not a reason to hide it. */
	function mergeTracklist(listed: TracklistTrack[], played: AlbumView['tracks']): Row[] {
		const byKey = new Map(played.map((t) => [titleKey(t.title), t]));
		const claimed = new Set<string>();

		const rows: Row[] = listed.map((t) => {
			const key = titleKey(t.title);
			const hit = byKey.get(key);
			if (hit) claimed.add(key);
			return {
				title: t.title,
				artist: t.artist ?? album?.artist ?? '',
				position: t.position,
				side: t.side,
				duration: hit?.duration ?? t.duration_secs ?? null,
				plays: hit?.plays ?? 0,
				disc: t.disc ?? null,
				n: null,
				played: hit ?? null
			};
		});

		for (const t of played) {
			if (claimed.has(titleKey(t.title))) continue;
			rows.push({
				title: t.title,
				artist: album?.artist ?? '',
				position: t.track_number ?? null,
				side: null,
				duration: t.duration ?? null,
				plays: t.plays,
				disc: null,
				n: null,
				played: t
			});
		}
		// Numbered per disc, counting rather than trusting `position`: off a
		// lettered side the lookup restarts it per side, and a digital release
		// gets sides it does not have (see `showSides`).
		const perDisc = new Map<number, number>();
		for (const r of rows) {
			if (r.disc == null) continue;
			const k = (perDisc.get(r.disc) ?? 0) + 1;
			perDisc.set(r.disc, k);
			r.n = k;
		}
		return rows;
	}

	// ── Discs ──
	// A box set or a three-part soundtrack is one long list otherwise; the
	// lookup already knows which medium each track is on. Tabs only when there
	// is more than one, and "All" keeps the running order with a heading per
	// disc. The tab is page state, not URL state: it resets with the record.
	let discTab = $state<number | 'all'>(1);
	function discCount(d: number): number {
		return fullRows.filter((r) => r.disc === d).length;
	}
	function rowNumber(r: Row): string {
		if (showSides && r.side) return `${r.side}${r.position ?? ''}`;
		return String(r.n ?? r.position ?? '—');
	}

	// ── Where this record is ranked ──
	// The artist page's switch, one record wide. For the album no rule can
	// place: a concert suite of film music (*A Symphonic Celebration*), typed a
	// plain Album in MusicBrainz, with no work data — not classical by any
	// listed composer, not a soundtrack by its release type, so it ranks in
	// Top Charts until somebody says otherwise. Keyed the way `album_key` keys
	// an album: folded name and who it is filed under.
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

	async function loadRouting(key: string) {
		routingNote = '';
		try {
			const o = (await api.getFacetOverrides('album', key)).overrides;
			const v = (f: string) => o.find((x) => x.facet === f)?.value;
			routing = v('classical') === true ? 'classical'
				: v('score') === true ? 'scores'
				: v('classical') === false && v('score') === false ? 'top'
				: 'auto';
		} catch {
			routing = 'auto';
		}
	}
	let routedFor = $state('');

	async function setRouting(r: Routing) {
		if (!album || r === routing) return;
		const key = routeKey;
		const set = (f: 'classical' | 'score' | 'ambient', v: boolean | null) => api.setFacetOverride('album', key, f, v);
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
			showError(e, 'Couldn’t move this record');
		}
		routingBusy = false;
	}

	async function toggleLove() {
		if (!album || loveBusy) return;
		loveBusy = true;
		// Every key the heart can be lit by, not only the exact one (#100).
		await toggleEntityLove(album.id, 'album', album.artist, album.title);
		// A love takes the mark back, on the server as here.
		if (isLovedNamed($lovedKeys, 'album', album.artist, album.title)) notForMe = false;
		loveBusy = false;
	}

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
		if (!album || nfmBusy) return;
		nfmBusy = true;
		const wanted = !notForMe;
		notForMe = wanted;
		try {
			const res = await api.setNotForMe({ entity_id: album.id }, wanted);
			// Marking takes back the love; refresh the hearts that showed it.
			if (res.unloved) await loadLoves(true);
		} catch (e) {
			notForMe = !wanted;
			showError(e);
		}
		nfmBusy = false;
	}

	async function load() {
		// Album → "more from this artist" → another album, clicked quickly:
		// a slow answer for the first must not land under the second's URL,
		// where love and cover upload would act on the wrong record (#77).
		const want = id;
		loading = true;
		error = '';
		try {
			const a = await api.getAlbum(want);
			if (want !== id) return;
			album = a;
		} catch (e) {
			if (want !== id) return;
			error = errorText(e) || 'Could not load this album';
		}
		loading = false;
	}

	// Re-fetch when navigating album → "more from artist" → album without an
	// unmount in between.
	let lastId = $state<number | null>(null);

	onMount(() => {
		// Populate the loved set if this page was the entry point.
		import('#lib/loves.js').then((m) => m.loadLoves());
	});
	let id = $derived(Number($page.params.id));
	// The tracklist bars are relative to the album's own most-played track, not
	// to anything global — the shape of *this* record is what's being shown.
	let topPlays = $derived(album?.tracks.reduce((m, t) => Math.max(m, t.plays), 0) ?? 0);
	let tracks = $derived.by(() => {
		const list = [...(album?.tracks ?? [])];
		if (sort === 'plays') return list;
		return list.sort((a, b) => {
			const an = a.track_number ?? Number.MAX_SAFE_INTEGER;
			const bn = b.track_number ?? Number.MAX_SAFE_INTEGER;
			return an === bn ? a.title.localeCompare(b.title) : an - bn;
		});
	});
	// The album's own runtime, summed over its distinct tracks — `listening_seconds`
	// from the API is how long *you* have spent on it, which the Hours stat says.
	let runtime = $derived(album ? formatRuntime(album.tracks.reduce((n, t) => n + (t.duration ?? 0), 0)) : '');
	let fullRows = $derived(full && showFull ? mergeTracklist(full.tracks, album?.tracks ?? []) : []);
	let unplayedCount = $derived(fullRows.filter((r) => !r.plays).length);
	/** Sides only mean something on a record pressed with them — a CD comes back
	 *  as one side and labelling every row "A" would be noise. Judged by the
	 *  format too: the lookup splits anything that is not a disc into sides by
	 *  playing time, which is right for an LP and invents A–F on a three-part
	 *  digital release. */
	let sidedFormat = $derived(/vinyl|\blp\b|cassette|shellac|"/i.test(full?.format ?? ''));
	let showSides = $derived(sidedFormat && new Set(fullRows.map((r) => r.side).filter(Boolean)).size > 1);
	let discs = $derived([...new Set(fullRows.map((r) => r.disc).filter((d): d is number => d != null))].sort((a, b) => a - b));
	let multiDisc = $derived(discs.length > 1);
	$effect.pre(() => {
		if (multiDisc && discTab !== 'all' && !discs.includes(discTab)) discTab = discs[0];
	});
	let shownRows = $derived(!multiDisc || discTab === 'all' ? fullRows : fullRows.filter((r) => r.disc === discTab));
	let shownUnplayed = $derived(shownRows.filter((r) => !r.plays).length);
	let unlistedPlayed = $derived(fullRows.filter((r) => r.disc == null).length);
	let routeKey = $derived(album ? `${album.title.trim().toLowerCase()}\u001f${album.artist.trim().toLowerCase()}` : '');
	$effect.pre(() => {
		if (routeKey && routeKey !== routedFor) {
			routedFor = routeKey;
			untrack(() => void loadRouting(routeKey));
		}
	});
	// The love state lives in the shared store so a heart toggled here matches
	// the one on the history rows without either refetching.
	let loved = $derived(album ? isLovedNamed($lovedKeys, 'album', album.artist, album.title) : false);
	// Read once per album; the list is short, and a failure just leaves the
	// button unlit rather than blocking the page.
	$effect.pre(() => {
		const shown = album?.id;
		if (shown != null && shown !== nfmFor) untrack(() => readMark(shown));
	});
	$effect.pre(() => {
		if (id && id !== lastId) {
			lastId = id;
			untrack(() => load());
		}
	});
</script>

<svelte:head><title>{album ? `${album.title} — Tapedeck` : 'Album — Tapedeck'}</title></svelte:head>

{#if loading}
	<div style="display:flex;justify-content:center;padding:80px;"><div class="spin"></div></div>
{:else if error}
	<div class="panel" style="border-radius:22px;padding:44px;text-align:center;">
		<div class="h-display" style="font-size:20px;margin-bottom:6px;">Nothing on this side</div>
		<div style="color:var(--td-muted);font-size:14px;margin-bottom:18px;">{error}</div>
		<a class="btn btn-secondary" href="/history" style="text-decoration:none;">Back to history</a>
	</div>
{:else if album}
	<button class="back" onclick={() => history.back()}>
		<svg viewBox="0 0 24 24" width="16" fill="none" stroke="currentColor" stroke-width="2.75" stroke-linecap="round" stroke-linejoin="round"><path d="M15 5l-7 7 7 7"/></svg>Back
	</button>

	<div class="hero">
		<div class="cover">
			<CoverArt
				url={album.artwork_url}
				caaId={album.caa_id}
				releaseMbid={album.caa_release_mbid}
				seed={album.title}
				size={260}
				radius={22}
			/>
			<!-- Quiet until you go looking for it — a correction, not a call to
			     action. Same treatment as the artist portrait's. -->
			<button class="pic-edit" onclick={() => (editingCover = !editingCover)}>
				{album.cover_override ? 'Change cover' : 'Set the cover'}
			</button>
		</div>
		<div style="flex:1;min-width:260px;">
			<div class="eyebrow">Album</div>
			<h1 class="h-display" style="font-size:40px;margin:0 0 6px;line-height:1.04;overflow-wrap:anywhere;">{album.title} {#if a}<Marks {a} kind="album" />{/if}</h1>
			<p style="margin:0 0 16px;color:var(--td-muted);font-size:16px;">
				<ArtistLinks artist={album.artist} names={album.credited} max={6} />
				{album.year ? ` · ${album.year}` : ''}
				{album.track_count ? ` · ${album.track_count} track${album.track_count === 1 ? '' : 's'}` : ''}{a?.all_time.rank ? ' · ' : ''}
				{#if a}<Rank {a} kind="album" />{/if}
			</p>
			{#if a?.genres.length}<div class="s-chips" style="margin-bottom:16px;">{#each a.genres as g}<a class="s-chip" href={genreHref(g)}>{g}</a>{/each}</div>{/if}
			<div style="display:flex;gap:8px;flex-wrap:wrap;align-items:center;">
				{#if runtime}<span class="tag tag-neutral">{runtime}</span>{/if}
				{#if album.custom}<ScriptBadge {...album.custom} full />{/if}
				<button class="love" class:on={loved} onclick={toggleLove} disabled={loveBusy}
					aria-pressed={loved} aria-label={loved ? 'Remove love' : 'Love this album'}>
					<svg viewBox="0 0 24 24" width="16" fill={loved ? 'currentColor' : 'none'} stroke="currentColor" stroke-width="2.1" stroke-linecap="round" stroke-linejoin="round"><path d="M20.8 4.6a5.5 5.5 0 0 0-7.8 0L12 5.7l-1-1.1a5.5 5.5 0 0 0-7.8 7.8l1.1 1L12 21l7.7-7.6 1.1-1a5.5 5.5 0 0 0 0-7.8z"/></svg>
					{loved ? 'Loved' : 'Love'}
				</button>
				<button class="love nfm" class:on={notForMe} onclick={toggleNotForMe} disabled={nfmBusy}
					aria-pressed={notForMe}
					title={notForMe ? 'Not for you — kept, and nothing else' : 'Not for me'}
					aria-label={notForMe ? 'Take back “not for me”' : 'Not for me'}>
					<svg viewBox="0 0 24 24" width="15" fill={notForMe ? 'currentColor' : 'none'} stroke="currentColor" stroke-width="2.1" stroke-linecap="round" stroke-linejoin="round"><path d="M10 15v4a3 3 0 0 0 3 3l4-9V2H5.7a2 2 0 0 0-2 1.7l-1.4 9a2 2 0 0 0 2 2.3z"/><path d="M17 2h2.7A2.3 2.3 0 0 1 22 4.3v7A2.3 2.3 0 0 1 19.7 13H17"/></svg>
					Not for me
				</button>
				<a class="btn btn-secondary" style="font-size:12.5px;text-decoration:none;"
					href={`/notes?entity=${album.id}`}>Liner notes</a>
				<!-- Passing a record to somebody. The endpoint has existed since
				     v0.80.0 with nothing calling it, so dubs could be received and
				     never sent. -->
				<button class="btn btn-secondary" style="font-size:12.5px;" onclick={() => (dubOpen = true)}>
					Dub to a deck
				</button>
			</div>
		</div>
	</div>

	{#if editingCover}
		<div class="panel" style="border-radius:18px;padding:16px;margin-bottom:14px;">
			<div style="display:flex;gap:10px;flex-wrap:wrap;align-items:center;">
				<input class="input" style="flex:1;min-width:240px;" bind:value={coverUrl}
					placeholder="https://… or /api/v1/art/<listen id>">
				<button class="btn btn-primary" onclick={() => saveCover(coverUrl)}>Save</button>
				<label class="btn btn-secondary" style="cursor:pointer;">
					{coverBusy ? 'Uploading…' : 'Upload…'}
					<input type="file" accept="image/*" hidden disabled={coverBusy}
						onchange={uploadCover} />
				</label>
				{#if album.cover_override}
					<button class="btn btn-secondary" onclick={() => saveCover('')}>Reset</button>
				{/if}
				<button class="btn btn-secondary" onclick={() => (editingCover = false)}>Cancel</button>
			</div>
			<p style="font-size:12.5px;color:var(--td-muted);margin:10px 0 0;">
				Paste any image URL, or <strong>Upload…</strong> a file from this device
				(up to 8&nbsp;MB) — a photograph of your own copy, say. Without one, the
				cover is whichever artwork the newest listen of this record carries, and
				Reset goes back to that.
			</p>
			<!-- Entities carry no user column, so this is not a per-account
			     preference. Said rather than left to be found out. -->
			<p style="font-size:12.5px;color:var(--td-muted-2);margin:8px 0 0;">
				Album covers are shared by everyone on this instance.
			</p>
		</div>
	{/if}
	{#if coverMsg}
		<p style="font-size:13px;color:var(--td-good-fg);margin:0 0 12px;">{coverMsg}</p>
	{/if}

	{#if a}
		<Figures figures={figures(a)} />
		<PlaysOver {a} bind:span />
		<div class="s-sec rate"><RepeatRate {a} {span} /></div>
	{/if}
	<div style="height:56px;"></div>

	<BioCard bio={album.bio} heading="About this release" />

	<div class="panel route">
		<div style="min-width:0;flex:1;">
			<div class="route-title">Where this record is ranked</div>
			<div class="route-sub">
				{#if routing === 'auto'}Tapedeck decides, track by track.{:else}Your choice, for every track on it. It wins over the artist's setting.{/if}
				{#if routingNote}<span class="route-done">{routingNote}</span>{/if}
			</div>
		</div>
		<div class="route-seg">
			{#each ROUTES as o}
				<button class="seg-btn" class:on={routing === o.k} disabled={routingBusy} onclick={() => setRouting(o.k)}>{o.label}</button>
			{/each}
		</div>
	</div>

	<div class="sec-head">
		<h3 class="h-display" style="font-size:20px;margin:0;">Tracks</h3>
		<div style="display:flex;gap:8px;align-items:center;flex-wrap:wrap;">
			{#if !showFull && album.tracks.length}
				<div style="display:inline-flex;background:var(--td-sidebar);border-radius:999px;padding:3px;gap:2px;">
					<button class="seg-btn" class:on={sort === 'plays'} onclick={() => (sort = 'plays')}>By plays</button>
					<button class="seg-btn" class:on={sort === 'sequence'} onclick={() => (sort = 'sequence')}>Track order</button>
				</div>
			{/if}
			<!-- Opt-in, because it is a call to somebody else's rate-limited
			     server. Once pulled it is held for the life of the page, so the
			     button becomes a plain toggle. -->
			<button class="btn btn-secondary" style="font-size:12.5px;" onclick={loadTracklist} disabled={fullLoading}>
				{#if fullLoading}Looking it up…
				{:else if !full}Whole record
				{:else if showFull}Only what I've played
				{:else}Whole record{/if}
			</button>
		</div>
	</div>

	{#if fullError}
		<p style="font-size:13px;color:var(--td-muted);margin:0 0 12px;">{fullError}</p>
	{/if}

	{#if showFull && full}
		<p style="font-size:12.5px;color:var(--td-muted);margin:0 0 10px;">
			The record as MusicBrainz has it{full.year ? `, ${full.year}` : ''}{full.format ? ` · ${full.format}` : ''}
			{#if unplayedCount} — {unplayedCount} track{unplayedCount === 1 ? '' : 's'} you haven't played{/if}.
			Nothing here is stored as a listen.
		</p>
		{#if multiDisc}
			<div class="discs" role="tablist" aria-label="Discs">
				{#each discs as d}
					<button class="disc-tab" class:on={discTab === d} role="tab" aria-selected={discTab === d} onclick={() => (discTab = d)}>
						Disc {d}<span class="disc-n">{discCount(d)}</span>
					</button>
				{/each}
				<button class="disc-tab" class:on={discTab === 'all'} role="tab" aria-selected={discTab === 'all'} onclick={() => (discTab = 'all')}>
					All<span class="disc-n">{fullRows.length}</span>
				</button>
			</div>
			{#if discTab !== 'all' && (shownUnplayed || unlistedPlayed)}
				<p class="disc-note">
					{#if shownUnplayed}{shownUnplayed} of {shownRows.length} on this disc you haven't played.{/if}
					{#if unlistedPlayed}{unlistedPlayed} played track{unlistedPlayed === 1 ? '' : 's'} the listing doesn't have — under All.{/if}
				</p>
			{/if}
		{/if}
		<div class="panel" style="border-radius:22px;overflow:hidden;">
			{#each shownRows as r, i}
				{#if multiDisc && discTab === 'all' && (i === 0 || shownRows[i - 1].disc !== r.disc)}
					<div class="disc-head">{r.disc == null ? 'Not on the listing' : `Disc ${r.disc}`}</div>
				{/if}
				{@const q = r.played ? qualityLabel(r.played) : null}
				{@const isLoved = isLovedNamed($lovedKeys, 'track', r.artist, r.title)}
				<div class="track" class:unplayed={!r.plays}>
					<span class="n">{rowNumber(r)}</span>
					<div style="flex:1;min-width:0;">
						{#if r.played}<button class="t-title s-name" onclick={() => openPlayed(r.played)}>{r.title}</button>{:else}<div class="t-title">{r.title}</div>{/if}
						{#if r.played?.artist_credit?.includes(';')}
							<div class="t-credit"><ArtistLinks artist={r.artist} credit={r.played.artist_credit} /></div>
						{/if}
						<div class="bar"><div class="fill" style="width:{topPlays ? (r.plays / topPlays) * 100 : 0}%"></div></div>
					</div>
					<button class="t-love" class:on={isLoved}
						onclick={() => toggleLoveByName('track', r.artist, r.title)}
						aria-pressed={isLoved} aria-label={isLoved ? 'Remove love' : 'Love this track'}
						title={isLoved ? 'Loved — click to remove' : 'Love this track'}>
						<svg viewBox="0 0 24 24" width="15" fill={isLoved ? 'currentColor' : 'none'} stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><path d="M20.8 4.6a5.5 5.5 0 0 0-7.8 0L12 5.7l-1-1.1a5.5 5.5 0 0 0-7.8 7.8l1.1 1L12 21l7.7-7.6 1.1-1a5.5 5.5 0 0 0 0-7.8z"/></svg>
					</button>
					{#if q?.text}<span class={tierTagClass(q.tier)} style="flex:none;">{q.text}</span>{/if}
					<span class="plays">{r.plays || '—'}</span>
					<span class="dur">{formatDuration(r.duration)}</span>
				</div>
			{/each}
		</div>
	{:else if album.tracks.length}
		<div class="panel" style="border-radius:22px;overflow:hidden;">
			{#each tracks as t, i}
				{@const q = qualityLabel(t)}
				{@const isLoved = isLovedNamed($lovedKeys, 'track', album.artist, t.title)}
				<div class="track">
					<span class="n">{sort === 'sequence' ? (t.track_number ?? '—') : i + 1}</span>
					<div style="flex:1;min-width:0;">
						<button class="t-title s-name" onclick={() => openPlayed(t)}>{t.title}</button>
						{#if t.artist_credit?.includes(';')}
							<div class="t-credit"><ArtistLinks artist={album.artist} credit={t.artist_credit} /></div>
						{/if}
						<div class="bar"><div class="fill" style="width:{topPlays ? (t.plays / topPlays) * 100 : 0}%"></div></div>
					</div>
					<button class="t-love" class:on={isLoved}
						onclick={() => album && toggleLoveByName('track', album.artist, t.title)}
						aria-pressed={isLoved} aria-label={isLoved ? 'Remove love' : 'Love this track'}
						title={isLoved ? 'Loved — click to remove' : 'Love this track'}>
						<svg viewBox="0 0 24 24" width="15" fill={isLoved ? 'currentColor' : 'none'} stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><path d="M20.8 4.6a5.5 5.5 0 0 0-7.8 0L12 5.7l-1-1.1a5.5 5.5 0 0 0-7.8 7.8l1.1 1L12 21l7.7-7.6 1.1-1a5.5 5.5 0 0 0 0-7.8z"/></svg>
					</button>
					<OriginLink url={t.origin_url} />
					{#if q.text}<span class={tierTagClass(q.tier)} style="flex:none;">{q.text}</span>{/if}
					<span class="plays">{t.plays}</span>
					<span class="dur">{formatDuration(t.duration)}</span>
				</div>
			{/each}
		</div>
	{:else}
		<div class="panel" style="border-radius:22px;padding:36px;text-align:center;color:var(--td-muted);">
			No listens of this record yet — pull the whole record to see what's on it.
		</div>
	{/if}

	{#if album.more.length}
		<div class="sec-head" style="margin-top:30px;">
			<h3 class="h-display" style="font-size:20px;margin:0;">More from {album.artist}</h3>
			<button class="linkish" onclick={() => album && openArtist(album.artist)}>Artist page →</button>
		</div>
		<div class="grid">
			{#each album.more as m}
				<AlbumCard album={m} artist={album.artist} />
			{/each}
		</div>
	{/if}
	<LookUp kind="album" name={album.title} artist={album.artist} mbid={album.mbid ?? a?.mbid} />
{/if}

{#if album}
	<DubDialog bind:open={dubOpen} kind="album" artist={album.artist} name={album.title} />
{/if}

<style>
	/* Nothing to chart in a single month, and then no gap either. */
	.rate:empty { display: none; }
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
	.cover {
		width: 260px; max-width: 100%; flex: none;
		display: flex; flex-direction: column; gap: 8px; align-items: center;
	}
	.pic-edit {
		border: none; background: none; padding: 0; cursor: pointer;
		font: inherit; font-size: 12px; color: var(--td-muted-2);
		text-decoration: underline; text-underline-offset: 3px;
	}
	.pic-edit:hover { color: var(--td-accent); }
	.eyebrow {
		font-size: 11px; letter-spacing: .16em; text-transform: uppercase;
		color: #c67139; font-weight: 600; margin-bottom: 8px;
	}
	/* A button that reads as a link — these navigate via a resolve round-trip,
	   so they can't be anchors. */
	.linkish {
		border: none; background: transparent; padding: 0; cursor: pointer;
		font: inherit; font-weight: 600; color: #c67139;
	}
	.linkish:hover { color: #e07a55; text-decoration: underline; }
	.love {
		display: inline-flex; align-items: center; gap: 7px;
		border: 1px solid var(--td-border); background: var(--td-surface);
		border-radius: 999px; padding: 6px 14px; cursor: pointer;
		font-size: 12.5px; font-weight: 600; color: var(--td-nav-fg);
	}
	.love:hover { color: #b2622d; }
	.love.on { color: #b2622d; }
	/* Muted, as the deck's thumbs-down is: a mark, not a verdict on show. */
	/* The equaliser's green, against Love's orange (#184). */
	.love.nfm:hover, .love.nfm.on { color: var(--td-accent-2); }
	.love.nfm.on { border-color: var(--td-accent-2); }
	.sec-head {
		display: flex; align-items: center; justify-content: space-between;
		gap: 12px; margin-bottom: 12px;
	}
	/* Same segmented control as the Statistics range picker. Styles are scoped
	   per page in this codebase, so it's repeated rather than shared. */
	.seg-btn {
		border: none; background: transparent; cursor: pointer; color: var(--td-nav-fg);
		font-size: 12.5px; padding: 6px 14px; border-radius: 999px; font-family: inherit;
	}
	.seg-btn.on { background: var(--td-panel); color: var(--td-label); }
	.route { display: flex; align-items: center; gap: 16px; flex-wrap: wrap; border-radius: 18px; padding: 14px 18px; margin: 0 0 26px; }
	.route-title { font-size: 14px; font-weight: 600; }
	.route-sub { font-size: 12.5px; color: var(--td-muted); margin-top: 2px; }
	.route-done { color: var(--td-good-fg); margin-left: 6px; }
	.route-seg { display: inline-flex; flex-wrap: wrap; background: var(--td-sidebar); border-radius: 999px; padding: 3px; gap: 2px; }
	.route-seg .seg-btn:disabled { opacity: 0.5; }
	.discs {
		display: flex; gap: 6px; flex-wrap: wrap; margin: 0 0 12px;
		border-bottom: 1px solid var(--td-border); padding-bottom: 10px;
	}
	.disc-tab {
		border: 1px solid var(--td-border); background: transparent; cursor: pointer;
		color: var(--td-nav-fg); font: inherit; font-size: 13px; font-weight: 600;
		padding: 6px 14px; border-radius: 999px;
		display: inline-flex; align-items: center; gap: 8px;
	}
	.disc-tab:hover { color: var(--td-text); }
	.disc-tab.on { background: var(--td-panel); border-color: transparent; color: var(--td-label); }
	.disc-n { font-size: 11.5px; font-weight: 500; opacity: 0.75; font-variant-numeric: tabular-nums; }
	.disc-note { font-size: 12.5px; color: var(--td-muted); margin: 0 0 10px; }
	.disc-head {
		padding: 10px 18px; font-size: 11px; letter-spacing: .14em; text-transform: uppercase;
		font-weight: 600; color: var(--td-muted); background: var(--td-sidebar);
		border-bottom: 1px solid var(--td-border);
	}
	.track {
		display: flex; align-items: center; gap: 14px;
		padding: 12px 18px; border-bottom: 1px solid var(--td-border);
	}
	.track:last-child { border-bottom: none; }
	/* A track on the record you have never played. Dimmed rather than hidden or
	   badged — it is part of the object, and the whole reason for pulling the
	   tracklist is to see the shape of what you have been skipping. */
	.track.unplayed { opacity: .55; }
	.track.unplayed .t-title { font-weight: 500; }

	/* Revealed on hover like the history row's, not always-on like the deck's:
	   there are a dozen of these on a page and a column of filled outlines would
	   read as decoration. Always visible once loved, and always visible on touch,
	   where there is no hover to reveal it. */
	.t-love {
		flex: none; border: none; background: transparent; padding: 4px; cursor: pointer;
		color: var(--td-muted-3); border-radius: 8px; display: flex;
		opacity: 0; transition: opacity .15s, color .15s, transform .15s;
	}
	.track:hover .t-love, .t-love:focus-visible, .t-love.on { opacity: 1; }
	.t-love.on { color: #c67139; }
	.t-love:hover { color: #b2622d; transform: scale(1.1); }
	@media (hover: none) { .t-love { opacity: 1; } }
	.n {
		width: 26px; flex: none; text-align: center;
		font-variant-numeric: tabular-nums; font-size: 13px; color: var(--td-muted-3);
	}
	.t-title {
		font-size: 14.5px; font-weight: 600;
		white-space: nowrap; overflow: hidden; text-overflow: ellipsis;
	}
	/* Only on a track credited to more than the record's artist. */
	.t-credit {
		font-size: 12.5px; color: var(--td-muted);
		white-space: nowrap; overflow: hidden; text-overflow: ellipsis;
		margin-top: 2px;
	}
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
	.grid {
		display: grid;
		grid-template-columns: repeat(auto-fill, minmax(150px, 1fr));
		gap: 16px;
	}
</style>
