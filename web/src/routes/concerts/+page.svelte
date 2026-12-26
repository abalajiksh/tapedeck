<script lang="ts">
	// Shows you went to and shows you mean to (#178).
	import { onMount } from 'svelte';
	import { api } from '#lib/api.js';
	import type { ConcertList, ConcertSummary, StatCard } from '#lib/api.js';
	import { billing, countdown, others, place, showDay } from '#lib/concerts.js';
	import { errorText, showError } from '#lib/errors.js';
	import { syncUrl } from '#lib/url.js';
	import StatStrip from '#lib/components/StatStrip.svelte';
	import TicketStub from '#lib/components/TicketStub.svelte';

	type Show = 'all' | 'shows' | 'festivals' | 'missing';
	const SHOWS: { k: Show; label: string }[] = [
		{ k: 'all', label: 'All' },
		{ k: 'shows', label: 'Shows' },
		{ k: 'festivals', label: 'Festivals' },
		{ k: 'missing', label: 'No setlist yet' }
	];

	let data = $state<ConcertList | null>(null);
	let error = $state('');
	let show = $state<Show>('all');

	async function load() {
		try {
			data = await api.concerts();
			error = '';
		} catch (e) {
			error = errorText(e);
		}
	}
	onMount(() => {
		const want = new URLSearchParams(location.search).get('show');
		show = SHOWS.find((s) => s.k === want)?.k ?? 'all';
		void load();
	});
	function pick(k: Show) {
		show = k;
		syncUrl(k === 'all' ? '/concerts' : `/concerts?show=${k}`);
	}

	let now = $derived(data ? Date.now() / 1000 : 0);
	let all = $derived(data?.concerts ?? []);
	let upcoming = $derived(all.filter((c) => c.starts_at > now && c.plan !== 'missed').reverse());
	let past = $derived(all.filter((c) => c.starts_at <= now || c.plan === 'missed'));
	/** Kept as a maybe, and now over: only you know. */
	let unsure = $derived(past.filter((c) => c.plan === 'interested'));
	let been = $derived(past.filter((c) => c.plan !== 'interested'));
	/** The latest one seen in the last month that still has no setlist. */
	let ask = $derived(been.find((c) => c.plan === 'going' && !c.songs && c.starts_at > now - 30 * 86400));
	const keeps: Record<Show, (c: ConcertSummary) => boolean> = {
		all: () => true,
		shows: (c) => c.kind === 'show',
		festivals: (c) => c.kind === 'festival',
		missing: (c) => c.plan === 'going' && !c.songs
	};
	let years = $derived(Object.entries(
		been.filter(keeps[show]).reduce<Record<string, ConcertSummary[]>>((by, c) => {
			(by[c.date.slice(0, 4)] ??= []).push(c);
			return by;
		}, {})
	).sort((a, b) => b[0].localeCompare(a[0])));
	const n = (k: number, one: string, many = `${one}s`) => `${k.toLocaleString()} ${k === 1 ? one : many}`;
	let stats = $derived<StatCard[]>(
		data
			? [
					{ k: 'Shows seen', v: String(data.stats.seen), sub: n(data.stats.artists, 'artist'), tone: 'plain' },
					{ k: 'Concert listens', v: data.stats.listens.toLocaleString(), sub: '', tone: 'plain' },
					{ k: 'Venues', v: String(data.stats.venues), sub: data.stats.cities ? `in ${n(data.stats.cities, 'city', 'cities')}` : '', tone: 'plain' },
					upcoming.length
						? { k: 'Next show', v: countdown(upcoming[0].date, upcoming[0].tz), sub: billing(upcoming[0]), tone: 'dark' }
						: { k: 'Next show', v: '–', sub: 'none planned', tone: 'dark' }
				]
			: []
	);

	async function went(c: ConcertSummary, yes: boolean) {
		try {
			// A save is the whole concert, so read it and send it back.
			const { asSaved } = await import('#lib/concertform.js');
			await api.saveConcert(c.id, { ...asSaved(await api.concert(c.id)), plan: yes ? 'going' : 'missed' });
			await load();
		} catch (e) {
			showError(e);
		}
	}
</script>

<svelte:head><title>Concerts · Tapedeck</title></svelte:head>

<div class="head">
	<div style="flex:1 1 380px;">
		<h1 class="h-display" style="font-size:38px;margin-bottom:6px;">Concerts</h1>
		<p class="lead">Shows you’ve been to and shows you’re going to. Add a setlist and its songs can join your history, linked back to the night.</p>
	</div>
	<div class="acts">
		{#if data?.setlistfm}<a class="btn btn-secondary" href="/concerts/new?from=setlistfm">Import from setlist.fm</a>{/if}
		<a class="btn btn-primary" href="/concerts/new">Log a concert</a>
	</div>
</div>

{#if error}
	<div class="panel empty" role="alert"><p>{error}</p><button class="btn btn-secondary" onclick={load}>Try again</button></div>
{:else if !data}
	<div style="display:flex;justify-content:center;padding:70px;"><div class="spin"></div></div>
{:else if !all.length}
	<div class="panel empty">
		<div class="h-display" style="font-size:22px;">No concerts yet</div>
		<p>A headliner and a date are enough to start with. The setlist and the ticket can come later.</p>
		<a class="btn btn-primary" href="/concerts/new">Log a concert</a>
	</div>
{:else}
	<StatStrip {stats} />

	{#if ask}
		<div class="panel note" role="status">
			<span><b>How was {billing(ask)}?</b> Add the setlist and its songs can join your history.</span>
			<a class="btn btn-secondary" href={`/concerts/${ask.id}/edit#setlist`}>Add the setlist</a>
		</div>
	{/if}
	{#each unsure as c (c.id)}
		<div class="panel note">
			<span><b>Did you go to {billing(c)}?</b> {showDay(c.date)}{place(c) ? ` · ${place(c)}` : ''}</span>
			<span class="acts">
				<button class="btn btn-secondary" onclick={() => went(c, true)}>I went</button>
				<button class="btn btn-ghost" onclick={() => went(c, false)}>I didn’t</button>
			</span>
		</div>
	{/each}

	{#if upcoming.length}
		<section>
			<h2 class="h-display">Upcoming</h2>
			<div class="stubs">
				{#each upcoming as c (c.id)}
					<div>
						<a class="stublink" href={`/concerts/${c.id}`} aria-label={`${billing(c)}, ${showDay(c.date)}`}>
							<TicketStub concert={c} seat={c.seat} admit={c.admit} />
						</a>
						<div class="under">
							<span class="tag tag-accent">{countdown(c.date, c.tz)}</span>
							<span>{c.plan === 'interested' ? 'Interested' : c.has_ticket ? 'Ticket saved' : 'No ticket saved'}</span>
						</div>
					</div>
				{/each}
			</div>
		</section>
	{/if}

	{#if been.length}
		<section>
			<div class="been">
				<h2 class="h-display">Been there</h2>
				<div class="segs" role="group" aria-label="Which concerts">
					{#each SHOWS as s}
						<button class="seg-btn" class:on={show === s.k} aria-pressed={show === s.k} onclick={() => pick(s.k)}>{s.label}</button>
					{/each}
				</div>
			</div>
			{#each years as [year, list] (year)}
				<h3>{year} <span>{n(list.length, 'show')}</span></h3>
				<div class="panel rows">
					{#each list as c (c.id)}
						<a class="row" href={`/concerts/${c.id}`}>
							<span class="day">{showDay(c.date).replace(/ \d{4}$/, '')}</span>
							<span class="who">
								<b>{billing(c)}</b>
								<span>{[others(c), place(c)].filter(Boolean).join(' · ')}</span>
							</span>
							{#if c.plan === 'missed'}<span class="tag tag-neutral">Missed</span>
							{:else if c.listens}<span class="tag tag-concert">{n(c.listens, 'listen')}</span>
							{:else if c.songs}<span class="tag tag-neutral">{n(c.songs, 'song')}</span>
							{:else}<span class="dim">No setlist yet</span>{/if}
						</a>
					{/each}
				</div>
			{:else}
				<p class="dim">None like that.</p>
			{/each}
		</section>
	{/if}
{/if}

<style>
	.head { display: flex; align-items: flex-end; gap: 16px; flex-wrap: wrap; margin-bottom: 24px; }
	.lead { margin: 0; color: var(--td-muted); max-width: 62ch; }
	.acts { display: flex; gap: 10px; flex-wrap: wrap; }
	.btn { text-decoration: none; }
	section { margin-bottom: 34px; }
	h2 { font-size: 26px; margin: 0 0 14px; }
	h3 { font-size: 15px; font-weight: 700; margin: 20px 0 8px; }
	.seg-btn {
		border: none; background: transparent; cursor: pointer; color: var(--td-nav-fg);
		font: inherit; font-size: 12.5px; padding: 6px 14px; border-radius: 999px;
	}
	.seg-btn.on { background: var(--td-panel); color: var(--td-label); }
	h3 span, .dim { color: var(--td-muted); font-weight: 400; font-size: 13px; }
	.empty { padding: 44px; text-align: center; display: grid; gap: 12px; justify-items: center; color: var(--td-muted); }
	.empty .h-display { color: var(--td-text); }
	.empty p { margin: 0; max-width: 48ch; }
	.note { display: flex; align-items: center; justify-content: space-between; gap: 12px; flex-wrap: wrap; padding: 14px 18px; margin-bottom: 16px; }
	.stubs { display: grid; grid-template-columns: repeat(auto-fill, minmax(min(400px, 100%), 1fr)); gap: 22px; }
	.stublink { display: block; color: inherit; text-decoration: none; border-radius: 22px; }
	.under { display: flex; align-items: center; gap: 10px; padding: 10px 6px 0; font-size: 13px; color: var(--td-muted); }
	.been { display: flex; align-items: center; gap: 16px; flex-wrap: wrap; }
	.been h2 { margin: 0; }
	.segs { display: inline-flex; flex-wrap: wrap; background: var(--td-sidebar); border-radius: 999px; padding: 3px; gap: 2px; }
	.rows { overflow: hidden; }
	.row { display: flex; align-items: center; gap: 16px; padding: 13px 18px; color: inherit; text-decoration: none; }
	.row + .row { border-top: 1px solid var(--td-border); }
	.row:hover { background: color-mix(in srgb, var(--td-text) 4%, transparent); }
	.day { width: 58px; flex: none; color: var(--td-muted); font-size: 13px; font-variant-numeric: tabular-nums; }
	.who { flex: 1; min-width: 0; display: grid; }
	.who span { color: var(--td-muted); font-size: 13px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
</style>
