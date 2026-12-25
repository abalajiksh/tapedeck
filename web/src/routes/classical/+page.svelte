<script lang="ts">
	/**
	 * Classical: pieces, composers, performances and who played them, kept out
	 * of Top Charts (Settings → "Keep classical in its own tab").
	 *
	 * Filters stack — Bach → Partita No. 2 → violinists — and every one is in
	 * the URL through `syncUrl`, so a view can be bookmarked and Back works.
	 */
	import { onMount } from 'svelte';
	import { syncUrl } from '#lib/url.js';
	import { api, humanError, type ClassicalChart, type ClassicalMetric, type ClassicalRank, type ChartRange, type InsightRow, type ClassicalStats as Stats, type ClassicalTimeline as TimelineData } from '#lib/api.js';
	import ClassicalStats from '#lib/components/insights/ClassicalStats.svelte';
	import ClassicalTimeline from '#lib/components/insights/ClassicalTimeline.svelte';
	import { openAlbum } from '#lib/entities.js';
	import Seg from '#lib/components/insights/Seg.svelte';
	import RankedRows from '#lib/components/insights/RankedRows.svelte';
	import ToTop from '#lib/components/ToTop.svelte';

	const ranks: { k: ClassicalRank; label: string; noun: string }[] = [
		{ k: 'pieces', label: 'Pieces', noun: 'pieces' },
		{ k: 'composers', label: 'Composers', noun: 'composers' },
		{ k: 'performances', label: 'Performances', noun: 'performances' },
		{ k: 'conductor', label: 'Conductors', noun: 'conductors' },
		{ k: 'orchestra', label: 'Orchestras', noun: 'orchestras' },
		{ k: 'ensemble', label: 'Ensembles', noun: 'ensembles' },
		{ k: 'soloist', label: 'Soloists', noun: 'soloists' }
	];
	const timeframes: { k: ChartRange; label: string; word: string }[] = [
		{ k: 'today', label: 'Today', word: 'today' },
		{ k: 'd7', label: '7 Days', word: 'in the last 7 days' },
		{ k: 'month', label: '30 Days', word: 'in the last 30 days' },
		{ k: 'year', label: 'This Year', word: 'this year' },
		{ k: 'all', label: 'All Time', word: 'all time' }
	];

	type View = 'rankings' | 'stats' | 'timeline';
	const views = [
		{ k: 'rankings', label: 'Rankings' },
		{ k: 'stats', label: 'Statistics' },
		{ k: 'timeline', label: 'Timeline' }
	];
	let view = $state<View>('rankings');
	let stats = $state<Stats | null>(null);
	let timeline = $state<TimelineData | null>(null);
	let rank = $state<ClassicalRank>('pieces');
	let range = $state<ChartRange>('all');
	let metric = $state<ClassicalMetric>('hours');
	/** Each filter keeps the name it was picked by, for its chip. */
	let composer = $state<{ key: string; name: string } | null>(null);
	let piece = $state<{ key: string; name: string } | null>(null);
	let performer = $state<{ key: string; name: string } | null>(null);
	let instrument = $state<string | null>(null);

	let data = $state<ClassicalChart | null>(null);
	let loading = $state(true);
	let error = $state('');
	let expanded = $state<Record<string, InsightRow[] | 'loading'>>({});

	let performerRank = $derived(['conductor', 'orchestra', 'ensemble', 'soloist'].includes(rank));
	$effect.pre(() => {
		if (performerRank && metric === 'hearings') metric = 'hours';
	});
	let metrics = $derived([
		{ k: 'hours', label: 'Hours' },
		{ k: 'plays', label: 'Plays' },
		{ k: 'hearings', label: 'Hearings', disabled: !['pieces', 'composers'].includes(rank),
			hint: 'Complete hearings: every movement of a piece in one sitting' }
	]);
	let rangeWord = $derived(timeframes.find((t) => t.k === range)?.word ?? '');
	let noun = $derived(ranks.find((r) => r.k === rank)?.noun ?? 'pieces');
	let rows = $derived(data?.rows ?? []);
	let hours = $derived(Math.round(rows.reduce((n, r) => n + r.seconds, 0) / 360) / 10);

	function url() {
		const q = new URLSearchParams({ view, rank, range, metric });
		if (composer) q.set('composer', `${composer.key}|${composer.name}`);
		if (piece) q.set('piece', `${piece.key}|${piece.name}`);
		if (performer) q.set('performer', `${performer.key}|${performer.name}`);
		if (instrument) q.set('instrument', instrument);
		return `/classical?${q}`;
	}

	async function load() {
		loading = true;
		error = '';
		expanded = {};
		try {
			if (view === 'stats') {
				stats = await api.getClassicalStats(range);
				loading = false;
				syncUrl(url());
				return;
			}
			if (view === 'timeline') {
				timeline = await api.getClassicalTimeline(range);
				loading = false;
				syncUrl(url());
				return;
			}
			data = await api.getClassical({
				rank, range, metric,
				composer: composer?.key, piece: piece?.key, performer: performer?.key,
				instrument: rank === 'soloist' ? instrument : null
			});
		} catch (e) {
			error = humanError(e, 'Classical could not be loaded');
			data = null;
		}
		loading = false;
		syncUrl(url());
	}

	/** A row narrows the view rather than leaving it: a composer opens their
	 *  pieces, a piece its performances, a performer what they played. */
	function open(detail: InsightRow) {
		const r = detail;
		if (rank === 'composers') {
			composer = { key: r.key, name: r.name };
			rank = 'pieces';
		} else if (rank === 'pieces') {
			piece = { key: r.key, name: r.name };
			rank = 'performances';
		} else if (rank === 'performances') {
			if (r.album) return openAlbum(r.album_artist ?? r.sub ?? '', r.album);
			return;
		} else if (rank === 'movements') {
			return;
		} else {
			performer = { key: r.key, name: r.name };
			rank = 'pieces';
		}
		load();
	}

	/** An opera, a symphony, a suite: its movements and numbers in place. */
	async function toggle(detail: InsightRow) {
		const r = detail;
		if (expanded[r.key]) {
			const { [r.key]: _, ...rest } = expanded;
			expanded = rest;
			return;
		}
		expanded = { ...expanded, [r.key]: 'loading' };
		try {
			const m = await api.getClassical({ rank: 'movements', range, metric: 'plays', piece: r.key, limit: 60 });
			expanded = { ...expanded, [r.key]: m.rows };
		} catch {
			const { [r.key]: _, ...rest } = expanded;
			expanded = rest;
		}
	}

	async function action(detail: { id: string; row: InsightRow }) {
		if (detail.id !== 'not') return;
		try {
			await api.setFacetOverride('work', detail.row.key, 'classical', false);
			await load();
		} catch (err) {
			error = humanError(err, 'That could not be changed');
		}
	}

	function toComposer(detail: { key: string; name: string }) {
		composer = { key: detail.key, name: detail.name };
		view = 'rankings';
		rank = 'pieces';
		load();
	}
	function toPiece(detail: { key: string; title: string }) {
		piece = { key: detail.key, name: detail.title };
		view = 'rankings';
		rank = 'performances';
		load();
	}

	function clear(which: 'composer' | 'piece' | 'performer') {
		if (which === 'composer') composer = null;
		if (which === 'piece') piece = null;
		if (which === 'performer') performer = null;
		load();
	}

	function parse(v: string | null): { key: string; name: string } | null {
		if (!v) return null;
		const i = v.lastIndexOf('|');
		return i < 0 ? { key: v, name: v } : { key: v.slice(0, i), name: v.slice(i + 1) };
	}

	onMount(() => {
		const q = new URLSearchParams(window.location.search);
		const v = q.get('view');
		if (v === 'stats' || v === 'timeline') view = v;
		const r = q.get('rank') as ClassicalRank | null;
		if (r && ranks.some((x) => x.k === r)) rank = r;
		const t = q.get('range') as ChartRange | null;
		if (t && timeframes.some((x) => x.k === t)) range = t;
		const m = q.get('metric');
		if (m === 'hours' || m === 'plays' || m === 'hearings') metric = m;
		composer = parse(q.get('composer'));
		piece = parse(q.get('piece'));
		performer = parse(q.get('performer'));
		instrument = q.get('instrument');
		load();
	});

	function extra(r: InsightRow): string {
		if (rank === 'pieces' && r.versions && r.versions > 1) return `${r.versions} recordings`;
		if (rank === 'composers' && r.versions) return `${r.versions} ${r.versions === 1 ? 'piece' : 'pieces'}`;
		if (performerRank && r.versions) return `${r.versions} ${r.versions === 1 ? 'piece' : 'pieces'}`;
		if (metric !== 'hearings' && r.hearings) return `${r.hearings} complete ${r.hearings === 1 ? 'hearing' : 'hearings'}`;
		return '';
	}
	const pct = (n: number, of: number) => (of > 0 ? Math.round((n / of) * 100) : 0);
</script>

<svelte:head><title>Classical — Tapedeck</title></svelte:head>

<div class="head">
	<div style="min-width:0;">
		<div class="eyebrow">Classical</div>
		<h1 class="h-display" style="font-size:38px;margin:0;">{view === 'stats' ? 'Your classical, in numbers' : view === 'timeline' ? 'Your classical, in time' : `Your ${ranks.find((r) => r.k === rank)?.label ?? 'Pieces'}`}</h1>
		<p class="lede">
			{#if view === 'stats' && stats}{Math.round(stats.seconds / 360) / 10} hours of classical {rangeWord}
			{:else if view === 'timeline' && timeline}{timeline.pieces.length} pieces {rangeWord}
			{:else if rows.length}{rows.length} {noun} · {hours.toLocaleString()} hours {rangeWord}{:else}Nothing classical {rangeWord}{/if}
		</p>
	</div>
	<div style="display:flex;gap:10px;flex-wrap:wrap;">
		<Seg options={views} value={view} onchange={(detail) => { view = detail as View; load(); }} />
		{#if view === 'rankings'}
			<Seg options={metrics} value={metric} onchange={(detail) => { metric = detail as ClassicalMetric; load(); }} />
		{/if}
	</div>
</div>

{#if view === 'rankings'}
<div style="margin-bottom:12px;">
	<Seg chips options={ranks} value={rank} onchange={(detail) => { rank = detail as ClassicalRank; load(); }} />
</div>

{/if}

{#if view === 'rankings' && rank === 'soloist' && data?.instruments.length}
	<div style="margin-bottom:12px;">
		<Seg chips small value={instrument ?? ''} onchange={(detail) => { instrument = detail || null; load(); }}
			options={[{ k: '', label: 'Every instrument' }, ...data.instruments.map((i) => ({ k: i.name, label: i.name[0].toUpperCase() + i.name.slice(1) }))]} />
	</div>
{/if}

<div style="margin-bottom:18px;">
	<Seg options={timeframes} value={range} onchange={(detail) => { range = detail as ChartRange; load(); }} />
</div>

{#if view === 'rankings' && (composer || piece || performer)}
	<div class="filters">
		{#if composer}<button class="filter" onclick={() => clear('composer')}>Composer: {composer.name} <span aria-hidden="true">×</span></button>{/if}
		{#if piece}<button class="filter" onclick={() => clear('piece')}>Piece: {piece.name} <span aria-hidden="true">×</span></button>{/if}
		{#if performer}<button class="filter" onclick={() => clear('performer')}>Played by {performer.name} <span aria-hidden="true">×</span></button>{/if}
	</div>
{/if}

{#if view === 'rankings' && data?.coverage && data.coverage.seconds > 0}
	<p class="note">
		Roles stated by MusicBrainz for {pct(data.coverage.stated, data.coverage.seconds)}% of these hours,
		inferred for {pct(data.coverage.inferred, data.coverage.seconds)}% (marked •), unknown for the rest.
		A concerto counts in full for its soloist, conductor and orchestra.
	</p>
{/if}

{#if view === 'stats'}
	{#if loading && !stats}
		<div class="centre"><div class="spin"></div></div>
	{:else if error}
		<div class="panel empty">{error}</div>
	{:else if stats && stats.seconds > 0}
		<ClassicalStats {stats} oncomposer={toComposer} />
	{:else}
		<div class="panel empty">Nothing classical {rangeWord} yet.</div>
	{/if}
{:else if view === 'timeline'}
	{#if loading && !timeline}
		<div class="centre"><div class="spin"></div></div>
	{:else if error}
		<div class="panel empty">{error}</div>
	{:else if timeline && timeline.pieces.length}
		<ClassicalTimeline {timeline} onpiece={toPiece} />
	{:else}
		<div class="panel empty">Nothing classical {rangeWord} to place on the timeline yet.</div>
	{/if}
{:else if loading}
	<div class="centre"><div class="spin"></div></div>
{:else if error}
	<div class="panel empty">{error}</div>
{:else if !rows.length}
	<div class="panel empty">
		Nothing classical {rangeWord} yet.
		{#if data?.pending}Tapedeck is still sorting {data.pending.toLocaleString()} listens — they appear here as it reaches them.{/if}
	</div>
{:else}
	<RankedRows {rows} metric={metric} round={performerRank || rank === 'composers'} {expanded} {extra}
		expandable={(r) => rank === 'pieces' && r.key.startsWith('w:')}
		actions={rank === 'pieces' ? [{ id: 'not', label: 'Not classical' }] : []}
		onopen={open} ontoggle={toggle} onaction={action} />
	{#if data?.pending}
		<p class="foot">Still sorting {data.pending.toLocaleString()} listens; until then they stay in Top Charts.</p>
	{/if}
	<ToTop />
{/if}

<style>
	.head { display: flex; align-items: flex-end; justify-content: space-between; gap: 16px; flex-wrap: wrap; margin-bottom: 18px; }
	.eyebrow { font-size: 11px; letter-spacing: .16em; text-transform: uppercase; color: var(--td-accent); font-weight: 600; margin-bottom: 8px; }
	.lede { margin: 6px 0 0; color: var(--td-muted); font-size: 15px; }
	.filters { display: flex; gap: 8px; flex-wrap: wrap; margin-bottom: 14px; }
	.filter {
		border: 1px solid var(--td-accent); background: var(--td-surface); color: var(--td-text);
		font: inherit; font-size: 12.5px; padding: 5px 12px; border-radius: 999px; cursor: pointer;
	}
	.note { font-size: 12.5px; color: var(--td-muted); margin: 0 0 14px; max-width: 760px; }
	.foot { text-align: center; margin-top: 18px; font-size: 12.5px; color: var(--td-muted-3); }
	.empty { border-radius: 22px; padding: 44px; text-align: center; color: var(--td-muted); }
	.centre { display: flex; justify-content: center; padding: 70px; }
	.spin { width: 22px; height: 22px; border: 2px solid var(--td-track); border-top-color: var(--td-accent); border-radius: 50%; animation: td-spin 0.7s linear infinite; }
</style>
