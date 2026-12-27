<script lang="ts">
	/** One chapter, by its name: `/reports/2026-08`, `/reports/2026-W31`, `/reports/2026`. */
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import { api, type ReportPeriod } from '#lib/api.js';
	import CoverArt from '#lib/components/CoverArt.svelte';
	import Seg from '#lib/components/insights/Seg.svelte';
	import { change, ordinal } from '#lib/components/reports/bits.js';
	import Chapter from '#lib/components/reports/Chapter.svelte';
	import MixdownPlayer from '#lib/components/reports/MixdownPlayer.svelte';
	import PeriodNote from '#lib/components/reports/PeriodNote.svelte';
	import ShareChapter from '#lib/components/reports/ShareChapter.svelte';
	import Week from '#lib/components/reports/Week.svelte';
	import Loads from '#lib/components/statistics/Loads.svelte';
	import Name from '#lib/components/statistics/Name.svelte';
	import ToTop from '#lib/components/ToTop.svelte';
	import { addDays, onDay, reportTitle, shortMonth, today, weekStart } from '#lib/dates.js';
	import { load } from '#lib/statistics.svelte.js';

	let key = $derived(page.params.key ?? '');
	let unit = $derived<'week' | 'month' | 'year'>(key.includes('W') ? 'week' : key.length === 4 ? 'year' : 'month');
	const answer = load(() => key, () => api.getReport(key));
	/** A week is picked from its year. */
	const weeks = load(() => (unit === 'week' ? 'weeks' : ''), async () => (unit === 'week' ? (await api.getReportTapes('week')).tapes : []));

	let playing = $state(false);
	let sharing = $state(false);
	let note = $state<PeriodNote>();
	const n = (x: number) => x.toLocaleString();

	/** The day after its last. */
	const ends = (p: ReportPeriod) => {
		if (unit === 'week') return addDays(weekStart(p.key), 7);
		if (unit === 'year') return `${Number(p.key) + 1}-01-01`;
		return addDays(`${p.key}-01`, 31).slice(0, 7) + '-01';
	};
	/** Part of a month against a whole one would only say that it is young. */
	const running = (p: ReportPeriod) => today() < ends(p);
	const stats = (p: ReportPeriod) => {
		const was = running(p) ? null : p.prev;
		return [
			{ k: 'plays', v: n(p.plays), d: change(p.plays, was?.plays) },
			...(unit === 'week' ? [{ k: 'a day', v: n(p.avg_daily), d: change(p.avg_daily, was?.avg_daily) }] : []),
			{ k: 'hours', v: n(Math.round(p.hours)), d: change(p.hours, was?.hours) },
			{ k: 'artists', v: n(p.artists), d: change(p.artists, was?.artists) },
			{ k: 'tracks', v: n(p.tracks), d: change(p.tracks, was?.tracks) }
		];
	};
	const line = (p: ReportPeriod) => {
		const rank = p.rank_of > 1 ? `your ${p.rank === 1 ? '' : `${ordinal(p.rank)} `}biggest ${unit} of ${n(p.rank_of)}${running(p) ? ' so far' : ''}` : '';
		if (!p.top_artist) return rank ? `${rank[0].toUpperCase()}${rank.slice(1)}.` : '';
		const found = p.crush?.name === p.top_artist.name && unit !== 'week' ? `, who you first heard on ${onDay(p.crush.since)}` : '';
		return `Mostly ${p.top_artist.name}${found}${rank ? `${found ? '. It was' : ', and'} ${rank}` : ''}.`;
	};
	let title = $derived(reportTitle(key));
</script>

<svelte:head><title>{title} · Reports · Tapedeck</title></svelte:head>

{#if unit === 'week'}
	<div class="s-head top"><h1 class="h-display">Reports</h1>
		<Seg label="Tapes" value="week" options={[{ k: 'month', label: 'Months' }, { k: 'week', label: 'Weeks' }]} onchange={(k) => goto(k === 'month' ? '/reports' : '/reports?tapes=weeks')} /></div>
	{@const mine = (weeks.data ?? []).filter((t) => t.key.startsWith(key.slice(0, 4)))}
	{#if mine.length > 1}
		{@const most = Math.max(...mine.map((t) => t.plays))}
		<nav class="strip" aria-label="Weeks of {key.slice(0, 4)}">
			{#each mine as t, i (t.key)}
				{@const month = shortMonth(t.start)}
				<a href="/reports/{t.key}" aria-current={t.key === key ? 'page' : undefined} aria-label="{reportTitle(t.key, t.start)}, {n(t.plays)} plays" title="{reportTitle(t.key, t.start)}: {n(t.plays)} plays">
					<i style="height:{Math.max(3, (t.plays / most) * 64)}px"></i><span aria-hidden="true">{(i === 0 || shortMonth(mine[i - 1].start) !== month) && (!mine[i + 1] || shortMonth(mine[i + 1].start) === month) ? month : ''}</span></a>
			{/each}
		</nav>
		<p class="s-mu s-sm every">Every week of {key.slice(0, 4)}. Pick one to read it.</p>
	{/if}
{/if}

<Loads of={answer} what="this chapter">
	{#snippet children(d)}
		{@const p = d.periods[0]}
		{#if !p}
			<div class="ways"><a class="s-link" href="/reports">All reports</a></div>
			<h1 class="h-display title">{title}</h1>
			<p class="s-mu">Nothing was played in it.</p>
		{:else}
			{@const said = reportTitle(p.key)}
			<div class="ways">
				<a class="s-link" href={unit === 'week' ? '/reports?tapes=weeks' : '/reports'}>All reports</a>
				<span>
					{#if p.prev}<a class="s-link" href="/reports/{p.prev.key}" aria-label="Before: {reportTitle(p.prev.key)}">‹ {reportTitle(p.prev.key)}</a>{/if}
					{#if p.newer}<a class="s-link" href="/reports/{p.newer.key}" aria-label="After: {reportTitle(p.newer.key)}">{reportTitle(p.newer.key)} ›</a>{/if}
				</span>
			</div>
			<header>
				{#if unit !== 'week' && p.top_artists[0]}
					{@const a = p.top_artists[0]}
					<div class="who"><CoverArt url={a.image_url} seed={a.name} size={250} radius={0} />
						<div><span class="s-mu s-sm">Most played artist</span><div class="h-display name"><Name item={a} kind="artist" /></div>
							<span class="s-sm">{n(a.plays)} plays{a.hours ? `, ${n(Math.round(a.hours * 10) / 10)} hours` : ''}</span></div></div>
				{/if}
				<div class="s-grow">
					{#if unit === 'week'}<h2 class="h-display title week">{said}</h2>{:else}<h1 class="h-display title">{said}</h1>{/if}
					<p class="line">{line(p)}</p>
					<dl>{#each stats(p) as s}<div><dd class="h-display">{s.v}</dd><dt class="s-mu">{s.k} {#if s.d}<b class={s.d.startsWith('−') ? 's-down' : 's-up'} title="Against {p.prev ? reportTitle(p.prev.key) : ''}">{s.d}</b>{/if}</dt></div>{/each}</dl>
					<div class="acts">
						<button class="btn play" onclick={() => (playing = true)}>Play the Mixdown</button>
						<button class="btn btn-secondary" onclick={() => (sharing = true)}>Share</button>
						<button class="btn btn-secondary" onclick={() => note?.write()}>Write a note</button>
					</div>
				</div>
			</header>
			{#if d.capped}<p class="s-note">Your history is longer than this server reads at once, so older periods may be missing from what this is held against.</p>{/if}
			{#key p.key}
				{#if unit === 'week'}<Week {p} />{:else}<Chapter {p} {unit} />{/if}
				<PeriodNote bind:this={note} {unit} periodKey={p.key} label={said} />
				<MixdownPlayer {unit} offset={d.offset} label={said} bind:open={playing} />
				<ShareChapter endpoint="/api/v1/reports/image?unit={unit}&offset={d.offset}" label={said} bind:open={sharing} />
			{/key}
		{/if}
	{/snippet}
</Loads>
<ToTop />

<style>
	.top h1 { font-size: 38px; margin: 0; }
	.ways { display: flex; justify-content: space-between; gap: 8px 20px; flex-wrap: wrap; margin-bottom: 20px; }
	.ways span { display: flex; gap: 4px 22px; flex-wrap: wrap; }
	header { display: flex; gap: 44px; align-items: flex-end; }
	.who { flex: 0 0 250px; border-radius: 8px; overflow: hidden; background: var(--td-label); color: var(--td-label-ink); box-shadow: 0 1px 0 rgb(32 30 29 / .25); }
	.who > div { padding: 12px 12px 14px; border-top: 5px solid var(--td-accent); }
	.who .s-mu { color: inherit; opacity: .75; }
	.name { font-size: 21px; }
	.name :global(.s-name) { font: inherit; color: inherit; white-space: normal; overflow-wrap: anywhere; }
	.title { font-size: 48px; line-height: 1.08; margin: 0; }
	.week { font-size: 38px; }
	.line { font-size: 18px; margin: 12px 0 22px; max-width: 60ch; }
	dl { display: flex; flex-wrap: wrap; gap: 14px 46px; margin: 0; }
	dl > div { display: flex; flex-direction: column; }
	dd { margin: 0; font-size: 28px; line-height: 1.15; }
	dt b { font-weight: 600; font-variant-numeric: tabular-nums; }
	.acts { display: flex; gap: 10px; flex-wrap: wrap; margin-top: 26px; }
	.play { background: var(--td-panel); color: var(--td-label); }
	.strip { display: flex; gap: 3px; align-items: flex-end; margin-top: 4px; }
	.strip a { flex: 1; min-width: 0; height: 84px; display: flex; flex-direction: column; justify-content: flex-end; color: var(--td-muted); text-decoration: none; }
	.strip i { display: block; border-radius: 3px 3px 0 0; background: var(--td-track); }
	.strip a:hover i { background: var(--td-muted); }
	.strip [aria-current] i { background: var(--td-accent); }
	.strip a:focus-visible { outline: 2px solid var(--td-accent); outline-offset: 2px; }
	.strip span { height: 18px; font-size: 12px; line-height: 20px; white-space: nowrap; overflow: visible; }
	.every { margin: 8px 0 44px; }
	@media (max-width: 800px) {
		header { flex-direction: column; align-items: stretch; gap: 24px; }
		.who { flex: none; display: flex; align-items: center; }
		.who > div { border-top: 0; min-width: 0; }
		.who > :global(img), .who > :global(div:first-child) { width: 120px !important; height: 120px !important; }
		.title { font-size: 36px; }
		.week { font-size: 28px; }
		.strip { gap: 1px; }
	}
</style>
