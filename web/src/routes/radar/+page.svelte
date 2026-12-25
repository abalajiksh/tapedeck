<script lang="ts">
	// New records and concerts by the artists you play (#189). None of it is
	// yours yet, and the page says so: a record goes to the Crate, a concert
	// to Concerts as a maybe.
	import { onDestroy, onMount } from 'svelte';
	import { api } from '#lib/api.js';
	import type { Radar, RadarArtist, RadarConcert, RadarRelease, RadarSettings } from '#lib/api.js';
	import { errorText, showError } from '#lib/errors.js';
	import { page } from '#lib/page.js';
	import { partialDay } from '#lib/radar.js';
	import { syncUrl } from '#lib/url.js';
	import ArtistInput from '#lib/components/ArtistInput.svelte';
	import CoverArt from '#lib/components/CoverArt.svelte';
	import RadarSettingsForm from '#lib/components/RadarSettingsForm.svelte';

	type Show = 'all' | 'releases' | 'concerts' | 'away';
	const SHOWS: { k: Show; label: string }[] = [
		{ k: 'all', label: 'All' },
		{ k: 'releases', label: 'Records' },
		{ k: 'concerts', label: 'Concerts' },
		{ k: 'away', label: 'Put away' }
	];
	const WHY: Record<RadarArtist['why'], string> = {
		followed: 'followed',
		loved: 'loved',
		played: 'played a lot',
		shelf: 'on your shelf',
		muted: 'muted'
	};

	let radar = $state<Radar | null>(null);
	let artists = $state<RadarArtist[] | null>(null);
	let show = $state<Show>('all');
	let error = $state('');
	let busy = $state('');
	let saving = $state(false);
	let open = $state<'settings' | 'artists' | ''>('');
	let follow = $state('');
	let followError = $state('');
	let filter = $state('');

	async function load() {
		try {
			radar = await api.getRadar(show === 'away');
			error = '';
		} catch (e) {
			error = errorText(e);
		}
	}
	onMount(() => {
		const want = $page.url.searchParams.get('show');
		show = SHOWS.find((s) => s.k === want)?.k ?? 'all';
		void load();
	});
	// While the first round of questions runs, records keep arriving.
	const timer = setInterval(() => {
		if (radar?.settings.enabled && radar.checked < radar.artists && !busy && !document.hidden) void load();
	}, 20_000);
	onDestroy(() => clearInterval(timer));

	function pick(k: Show) {
		const swap = (k === 'away') !== (show === 'away');
		show = k;
		syncUrl(k === 'all' ? '/radar' : `/radar?show=${k}`);
		if (swap) void load();
	}

	async function save(s: RadarSettings) {
		saving = true;
		try {
			const r = await api.saveRadarSettings(s);
			if (show === 'away') await load();
			else radar = r;
			if (open === 'artists') artists = (await api.getRadarArtists()).artists;
			else open = '';
		} catch (e) {
			showError(e);
		}
		saving = false;
	}

	async function act(mbid: string, what: () => Promise<unknown>) {
		busy = mbid;
		try {
			await what();
			await load();
		} catch (e) {
			showError(e);
		}
		busy = '';
	}
	const put = (mbid: string, state: 'dismissed' | 'snoozed' | 'open') => act(mbid, () => api.setRadarItem(mbid, state));
	const crate = (r: RadarRelease) =>
		act(r.mbid, () =>
			api.addToCrate({
				kind: 'album', artist: r.artist, name: r.title, mbid: r.mbid,
				because: `On your radar: ${r.upcoming ? 'out' : 'released'} ${partialDay(r.date)}`
			})
		);
	const bookmark = (c: RadarConcert) =>
		act(c.mbid, () =>
			api.saveConcert(null, {
				kind: c.festival ? 'festival' : 'show',
				title: c.festival ? c.name : undefined,
				date: c.date,
				doors: c.time ?? undefined,
				venue: c.venue ?? undefined,
				city: c.area ?? undefined,
				mbid_event: c.mbid,
				plan: 'interested',
				acts: c.acts.map((name) => ({ name, songs: [] }))
			})
		);

	async function toggle(what: 'settings' | 'artists') {
		open = open === what ? '' : what;
		if (open !== 'artists') return;
		try {
			artists = (await api.getRadarArtists()).artists;
		} catch (e) {
			showError(e);
		}
	}
	async function setArtist(artist: string, mode: 'follow' | 'mute' | 'auto') {
		followError = '';
		try {
			artists = (await api.setRadarArtist(artist, mode)).artists;
			follow = '';
			await load();
		} catch (e) {
			followError = errorText(e);
		}
	}
	async function again(a: RadarArtist) {
		try {
			await api.refreshRadarArtist(a.mbid);
			artists = (artists ?? []).map((x) => (x.mbid === a.mbid ? { ...x, checked_at: null } : x));
			await load();
		} catch (e) {
			showError(e);
		}
	}

	const KIND: Record<string, string> = { album: 'Album', ep: 'EP', single: 'Single' };
	const cap = (s: string) => s.charAt(0).toUpperCase() + s.slice(1);
	const plural = (n: number, one: string, many: string) => `${n.toLocaleString()} ${n === 1 ? one : many}`;

	let releases = $derived(show === 'concerts' ? [] : (radar?.releases ?? []));
	let coming = $derived(releases.filter((r) => r.upcoming));
	let out = $derived(releases.filter((r) => !r.upcoming));
	let concerts = $derived(show === 'releases' ? [] : (radar?.concerts ?? []));
	let waiting = $derived(radar ? radar.artists - radar.checked : 0);
	let shown = $derived((artists ?? []).filter((a) => a.name.toLowerCase().includes(filter.trim().toLowerCase())));
	let groups = $derived([
		{ title: 'Coming out', rows: coming },
		{ title: 'Out now', rows: out }
	].filter((g) => g.rows.length));
</script>

<svelte:head><title>Radar · Tapedeck</title></svelte:head>

<div class="top">
	<div class="intro">
		<h1 class="h-display">Radar</h1>
		<p>New records and concerts by the artists you play. You don’t have these: records you’ve heard or own are left out.</p>
	</div>
	{#if radar?.settings.enabled}
		<div class="acts">
			<button class="btn btn-secondary" aria-expanded={open === 'artists'} onclick={() => toggle('artists')}>
				{plural(radar.artists, 'artist', 'artists')}
			</button>
			<button class="btn btn-secondary" aria-expanded={open === 'settings'} onclick={() => toggle('settings')}>Settings</button>
		</div>
	{/if}
</div>

{#if error}
	<div class="panel box"><p class="muted">{error}</p></div>
{:else if !radar}
	<div style="display:flex;justify-content:center;padding:60px;"><div class="spin"></div></div>
{:else if !radar.settings.enabled}
	<div class="panel box">
		<h2 class="h-display">The radar is off</h2>
		<p class="muted">
			Switched on, Tapedeck asks MusicBrainz once a week about each artist you play most, love or have on
			your shelf. MusicBrainz sees which artists, not who is asking or where you live: places you name are
			compared here.
		</p>
		{#if radar.lookups === 'no_contact'}
			<p class="muted">This instance can’t ask MusicBrainz yet: an admin has to set a contact address in Settings first.</p>
		{/if}
		<div><button class="btn btn-primary" disabled={saving} onclick={() => radar && save({ ...radar.settings, enabled: true })}>Turn on the radar</button></div>
	</div>
{:else}
	{#if radar.lookups === 'no_contact'}
		<div class="panel box warn"><p>This instance can’t ask MusicBrainz: an admin has to set a contact address in Settings. Nothing new arrives until then.</p></div>
	{:else if radar.lookups === 'replica'}
		<div class="panel box warn"><p>This is a copy of another instance, and copies ask MusicBrainz nothing. What you see is what was known when it was made.</p></div>
	{/if}

	{#if open === 'settings'}
		<div class="panel box">
			<RadarSettingsForm settings={radar.settings} {saving} onsave={(detail) => save(detail)} oncancel={() => (open = '')} />
		</div>
	{:else if open === 'artists'}
		<div class="panel box">
			<h2 class="h-display">Who it watches</h2>
			<div class="addrow">
				<ArtistInput label="Follow an artist" placeholder="An artist you play, or a MusicBrainz artist link" bind:value={follow} />
				<button class="btn btn-primary" disabled={!follow.trim()} onclick={() => setArtist(follow, 'follow')}>Follow</button>
			</div>
			{#if followError}<p class="bad" role="alert">{followError}</p>{/if}
			{#if !artists}
				<div class="spin"></div>
			{:else if !artists.length}
				<p class="muted">Nobody yet. An artist can be watched once one of your listens has their MusicBrainz id.</p>
			{:else}
				{#if artists.length > 12}<input class="input" placeholder="Filter" aria-label="Filter artists" bind:value={filter}>{/if}
				<ul class="who">
					{#each shown as a (a.mbid)}
						<li class:quiet={a.why === 'muted'}>
							<span class="nm">{a.name}</span>
							<span class="small">{WHY[a.why]}{#if a.why !== 'muted' && !a.checked_at}, not asked about yet{/if}</span>
							<span class="btns">
								{#if a.why === 'followed'}
									<button class="btn btn-ghost small" onclick={() => setArtist(a.mbid, 'auto')}>Unfollow</button>
								{:else if a.why === 'muted'}
									<button class="btn btn-ghost small" onclick={() => setArtist(a.mbid, 'auto')}>Unmute</button>
								{:else}
									<button class="btn btn-ghost small" onclick={() => setArtist(a.mbid, 'follow')}>Follow</button>
								{/if}
								{#if a.why !== 'muted'}
									<button class="btn btn-ghost small" onclick={() => setArtist(a.mbid, 'mute')}>Mute</button>
									{#if a.checked_at && radar.lookups === 'ok'}
										<button class="btn btn-ghost small" onclick={() => again(a)}>Ask again</button>
									{/if}
								{/if}
							</span>
						</li>
					{/each}
				</ul>
			{/if}
		</div>
	{/if}

	<div class="bar">
		<div class="seg" role="group" aria-label="Show">
			{#each SHOWS as s}
				<button class="seg-btn" class:on={show === s.k} aria-pressed={show === s.k} onclick={() => pick(s.k)}>{s.label}</button>
			{/each}
		</div>
		{#if waiting > 0 && radar.lookups === 'ok'}
			<span class="small" role="status">Asked about {radar.checked.toLocaleString()} of {plural(radar.artists, 'artist', 'artists')} so far</span>
		{/if}
	</div>

	{#each groups as g (g.title)}
		<h2 class="h-display sec">{g.title}</h2>
		<div class="grid">
			{#each g.rows as r (r.mbid)}
				<article class="panel card" aria-label={`${r.title} by ${r.artist}`}>
					<CoverArt url={`https://coverartarchive.org/release-group/${r.mbid}/front-250`} seed={r.artist + r.title} size={92} radius={12} />
					<div class="txt">
						<div class="ti">{r.title}</div>
						<div class="by">{r.artist}</div>
						<div class="small">{[KIND[r.kind] ?? r.kind, ...r.secondary.map(cap)].join(', ')} · {partialDay(r.date)}</div>
						<div class="btns">
							{#if r.state !== 'open'}
								<span class="small">{r.state === 'snoozed' && r.until ? `Back on ${partialDay(r.until)}` : 'Dismissed'}</span>
								<button class="btn btn-ghost small" disabled={busy === r.mbid} onclick={() => put(r.mbid, 'open')}>Bring back</button>
							{:else}
								{#if r.in_crate}
									<a class="tag" href="/crate">In your Crate</a>
								{:else}
									<button class="btn btn-ghost small" disabled={busy === r.mbid} onclick={() => crate(r)}>Add to Crate</button>
								{/if}
								{#if r.upcoming}
									<button class="btn btn-ghost small" disabled={busy === r.mbid} onclick={() => put(r.mbid, 'snoozed')}>Snooze until it’s out</button>
								{/if}
								<button class="btn btn-ghost small" disabled={busy === r.mbid} onclick={() => put(r.mbid, 'dismissed')}>Dismiss</button>
							{/if}
						</div>
					</div>
				</article>
			{/each}
		</div>
	{/each}

	{#if concerts.length}
		<h2 class="h-display sec">Concerts</h2>
		<div class="grid">
			{#each concerts as c (c.mbid)}
				<article class="panel card" aria-label={c.name}>
					<div class="txt">
						<div class="small when">{partialDay(c.date)}{c.end ? ` to ${partialDay(c.end)}` : ''}{c.time ? `, ${c.time}` : ''}</div>
						<div class="ti">{c.name}</div>
						<div class="by">{[c.venue, c.area].filter(Boolean).join(', ') || 'No venue given'}</div>
						<div class="small">{c.acts.slice(0, 6).join(', ')}{c.acts.length > 6 ? ` and ${c.acts.length - 6} more` : ''}</div>
						<div class="btns">
							{#if c.cancelled}<span class="tag tag-bad">Cancelled</span>{/if}
							{#if c.concert_id}
								<a class="btn btn-ghost small" href={`/concerts/${c.concert_id}`}>In your concerts</a>
							{:else if c.state !== 'open'}
								<span class="small">{c.state === 'snoozed' && c.until ? `Back on ${partialDay(c.until)}` : 'Dismissed'}</span>
								<button class="btn btn-ghost small" disabled={busy === c.mbid} onclick={() => put(c.mbid, 'open')}>Bring back</button>
							{:else}
								{#if c.date.length === 10}
									<button class="btn btn-ghost small" disabled={busy === c.mbid} onclick={() => bookmark(c)}>Save to Concerts</button>
								{/if}
								<button class="btn btn-ghost small" disabled={busy === c.mbid} onclick={() => put(c.mbid, 'dismissed')}>Dismiss</button>
							{/if}
						</div>
					</div>
				</article>
			{/each}
		</div>
	{/if}

	{#if !groups.length && !concerts.length}
		<div class="panel box">
			<p class="muted">
				{#if show === 'away'}Nothing put away.
				{:else if radar.artists === 0}Nobody to watch yet. An artist can be watched once one of your listens has their MusicBrainz id.
				{:else if waiting > 0 && radar.lookups === 'ok'}Nothing so far. Artists are asked about one at a time, and this page fills as answers come in.
				{:else}Nothing new right now.{/if}
			</p>
		</div>
	{/if}
	{#if radar.elsewhere > 0 && show !== 'releases' && show !== 'away'}
		<p class="small" style="margin-top:14px;">{plural(radar.elsewhere, 'concert is', 'concerts are')} in none of your places.</p>
	{/if}
{/if}

<style>
	.top { display: flex; align-items: flex-end; gap: 16px; flex-wrap: wrap; margin-bottom: 18px; }
	.intro { flex: 1 1 380px; }
	h1 { font-size: clamp(30px, 4.5vw, 42px); line-height: 1.1; margin: 0 0 6px; }
	h2 { font-size: 20px; margin: 0; }
	.intro p, .muted { margin: 0; color: var(--td-muted); max-width: 70ch; }
	.acts, .btns { display: flex; gap: 4px 8px; flex-wrap: wrap; align-items: center; }
	.box { border-radius: 22px; padding: 22px 24px; margin-bottom: 16px; display: flex; flex-direction: column; gap: 14px; }
	.warn { padding: 14px 20px; }
	.warn p { margin: 0; font-size: 13.5px; }
	.bad { color: var(--td-bad-fg); margin: 0; font-size: 13.5px; }
	.small { font-size: 12.5px; color: var(--td-muted); }
	button.small, a.small { color: var(--td-accent); }
	.bar { display: flex; align-items: center; gap: 10px 16px; flex-wrap: wrap; margin-bottom: 6px; }
	.seg { display: inline-flex; background: var(--td-track); border-radius: 999px; padding: 3px; flex-wrap: wrap; }
	.seg-btn {
		border: none; background: transparent; cursor: pointer; color: var(--td-nav-fg);
		font: inherit; font-size: 12.5px; padding: 6px 14px; border-radius: 999px;
	}
	.seg-btn.on { background: var(--td-accent); color: var(--td-on-accent); }
	.sec { margin: 22px 0 12px; }
	.grid { display: grid; grid-template-columns: repeat(auto-fill, minmax(min(100%, 330px), 1fr)); gap: 14px; }
	.card { border-radius: 22px; padding: 16px; display: flex; gap: 14px; }
	.txt { min-width: 0; flex: 1; display: flex; flex-direction: column; gap: 2px; }
	.txt .btns { margin-top: auto; padding-top: 6px; }
	.ti { font-weight: 700; font-size: 15.5px; line-height: 1.3; overflow-wrap: anywhere; }
	.by { font-size: 13.5px; }
	.when { font-weight: 600; }
	.addrow { display: flex; gap: 10px; flex-wrap: wrap; }
	.who { list-style: none; margin: 0; padding: 0; max-height: 420px; overflow-y: auto; }
	.who li { display: flex; align-items: center; gap: 4px 12px; flex-wrap: wrap; padding: 7px 2px; border-bottom: 1px solid var(--td-border); }
	.who li.quiet { color: var(--td-muted); }
	.nm { font-weight: 600; }
	.who .btns { margin-left: auto; }
</style>
