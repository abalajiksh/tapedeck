<script lang="ts">
	/** A month or a year, read from top to bottom. */
	import { api, type ReportPeriod, type ReportTrack, type StatKind } from '#lib/api.js';
	import LongTailChart from '#lib/components/charts/LongTailChart.svelte';
	import ThroneChart from '#lib/components/charts/ThroneChart.svelte';
	import CoverArt from '#lib/components/CoverArt.svelte';
	import SessionsCard from '#lib/components/sessions/SessionsCard.svelte';
	import Columns from '#lib/components/statistics/Columns.svelte';
	import ItemRow from '#lib/components/statistics/ItemRow.svelte';
	import Loads from '#lib/components/statistics/Loads.svelte';
	import Name from '#lib/components/statistics/Name.svelte';
	import ShareBars from '#lib/components/statistics/ShareBars.svelte';
	import { hourSpan, longMonth, onDay } from '#lib/dates.js';
	import { genreHref, openAlbum, openArtist } from '#lib/entities.js';
	import { load } from '#lib/statistics.svelte.js';
	import { ordinal } from './bits';
	import GenreBands from './GenreBands.svelte';
	import Heard from './Heard.svelte';
	import Personality from './Personality.svelte';
	import Shape from './Shape.svelte';
	import YearParts from './YearParts.svelte';

	let { p, unit }: { p: ReportPeriod; unit: 'month' | 'year' } = $props();
	const n = (x: number) => x.toLocaleString();
	const plays = (x: number) => `${n(x)} ${x === 1 ? 'play' : 'plays'}`;

	const graphs = load(() => p.key, () => api.getReportGraphs(unit, p.key));
	const born = load(() => p.key, async () => (unit === 'year' ? (await api.getAnniversaries(Number(p.key))).items.slice(0, 5) : []));
	const passed = load(() => p.key, async () => (unit === 'year' ? reached(await api.getStatsCalendar(p.key)) : []));
	/** Of the round numbers passed this year, the biggest steps there were. */
	function reached(c: Awaited<ReturnType<typeof api.getStatsCalendar>>) {
		const mine = c.milestones.map((m) => m.reached.filter((r) => r.at >= p.start && r.at <= p.end));
		return (mine.findLast((r) => r.length > 1) ?? mine.findLast((r) => r.length) ?? []).slice(0, 5);
	}

	const track = (t: ReportTrack) => ({ ...t, name: t.title });
	let lists = $derived<{ title: string; kind: StatKind; rows: { name: string; plays: number }[] }[]>([
		{ title: 'Artists', kind: 'artist', rows: p.top_artists },
		{ title: 'Albums', kind: 'album', rows: p.top_albums },
		{ title: 'Tracks', kind: 'track', rows: p.top_tracks.map(track) }
	]);
	/** Weeks of a month by their dates; the last is as short as the month is. */
	let last = $derived(new Date(Date.UTC(Number(p.key.slice(0, 4)), Number(p.key.slice(5, 7)), 0)).getUTCDate());
	let subs = $derived(p.sub.map((value, i) => ({
		name: unit === 'year' ? p.sub_labels[i] : i === 4 && last === 29 ? '29' : `${i * 7 + 1} to ${Math.min(i * 7 + 7, last)}`,
		value, said: n(value)
	})).filter((_, i) => unit === 'year' || i * 7 < last));
	let busiest = $derived(p.sub.indexOf(Math.max(...p.sub)));
	let hour = $derived(p.clock.indexOf(Math.max(...p.clock)));
	let fresh = $derived.by(() => {
		const at = p.fingerprint.axes.indexOf('Discovery');
		return p.fingerprint.usual_periods > 1 && at >= 0 ? Math.round(p.fingerprint.usual[at] * 100) : null;
	});
</script>

{#if p.personality}
	<Personality of={p.personality} year={p.key} loyal={(graphs.data?.graphs.habits ?? []).toSorted((a, b) => b.loyalty - a.loyalty).slice(0, 6)} />
{/if}

<section class="s-sec">
	<div class="s-head"><div><h2>{unit === 'year' ? 'Month by month' : 'Week by week'}</h2>
		{#if p.sub.filter(Boolean).length > 1}<p class="s-mu">{unit === 'year' ? `${longMonth(`${p.key}-${String(busiest + 1).padStart(2, '0')}`, false)} was the busiest.` : `The busiest stretch was from the ${ordinal(busiest * 7 + 1)}${Math.min(busiest * 7 + 7, last) > busiest * 7 + 1 ? ` to the ${ordinal(Math.min(busiest * 7 + 7, last))}` : ''}.`}</p>{/if}</div></div>
	<div class="s-scroll"><div class:many={unit === 'year'}><Columns label="Plays by {unit === 'year' ? 'month' : 'week'}" columns={subs} /></div></div>
</section>

<section class="s-sec">
	<div class="s-head"><h2>What you played</h2></div>
	<div class="s-g3">
		{#each lists as l}{#if l.rows.length}
			<div><h3 class="s-h3">{l.title}</h3>
				<ol class="s-list">{#each l.rows.slice(0, 4) as r}<ItemRow item={r} kind={l.kind}><span class="s-b s-num">{n(r.plays)}</span></ItemRow>{/each}</ol></div>
		{/if}{/each}
	</div>
</section>

<div class="s-sec s-g2">
	<section>
		<div class="s-head"><div><h2>What was new</h2>
			<p class="s-mu">{n(p.new_artists)} of your {n(p.artists)} artists, or {Math.round((p.new_artists / Math.max(1, p.artists)) * 100)}%.{fresh !== null ? ` Your usual is ${fresh}%.` : ''}</p></div></div>
		{#if p.crush}
			<div class="find">
				<CoverArt url={p.crush.image_url} seed={p.crush.name} size={84} radius={42} />
				<div><div class="h-display name"><Name item={p.crush} kind="artist" /></div>
					<p>The find of the {unit}. First heard on {onDay(p.crush.since)}, and played {p.crush.plays === 1 ? 'once' : `${n(p.crush.plays)} times`} by the end of it.</p></div>
			</div>
		{/if}
		{#if p.new_artists}<a class="s-link more" href="/stats/discovery?range={p.key}">See everything you discovered</a>{/if}
	</section>
	<section>
		<div class="s-head"><div><h2>On repeat</h2><p class="s-mu">The most plays of one track in a single day.</p></div></div>
		{#if p.on_repeat.length}<ol class="s-list">{#each p.on_repeat.slice(0, 3) as r}<ItemRow item={track(r)} kind="track"><span class="s-b s-num">{n(r.plays)}</span></ItemRow>{/each}</ol>
		{:else}<p class="s-mu none">No track was on more than once in a day.</p>{/if}
	</section>
</div>

{#if unit === 'year' && p.genre_bands.names.length}
	<section class="s-sec"><GenreBands names={p.genre_bands.names} shares={p.genre_bands.shares} /></section>
{/if}

<div class="s-sec s-g2">
	<section>
		<div class="s-head"><div><h2>Top genres</h2>
			<p class="s-mu">Shares of genre tags. A track can carry several.{#if p.colour} This {unit}’s colour <i class="colour" style="background:{p.colour}"></i>{/if}</p></div></div>
		{#if p.genres.length}<ShareBars rows={p.genres.slice(0, 6).map((g) => ({ name: g.name, value: g.pct, said: `${g.pct}%`, href: genreHref(g.name) }))} />
		{:else}<p class="s-mu none">None of these plays has a genre yet.</p>{/if}
	</section>
	<section>
		<div class="s-head"><h2>Off the shelf</h2></div>
		{#if p.shelf.sides}
			<p class="sides"><b class="h-display">{n(p.shelf.sides)}</b> <span class="s-mu">{p.shelf.sides === 1 ? 'side' : 'sides'} played by hand</span></p>
			<ol class="s-list">
				{#each p.shelf.rows.slice(0, 5) as r}
					<li class="s-row"><CoverArt seed={r.title} size={38} radius={8} />
						<div class="s-grow"><button class="s-name s-cut s-b" onclick={() => openAlbum(r.artist, r.title)}>{r.title}</button>
							<span class="s-cut s-mu s-sm">{r.artist}, side {r.side}</span></div>
						<span class="s-b s-num">{n(r.spins)} {r.spins === 1 ? 'spin' : 'spins'}</span></li>
				{/each}
			</ol>
		{:else}<p class="s-mu none">No vinyl, tape or disc played by hand this {unit}.</p>{/if}
		{#if p.top_chain}<p class="s-mu through">Mostly heard through <b>{p.top_chain}</b></p>{/if}
	</section>
</div>

<div class="s-sec s-g2">
	<section>
		<div class="s-head"><div><h2>When you listened</h2><p class="s-mu">Busiest from {hourSpan(hour)}.</p></div></div>
		<div class="day" role="img" aria-label="Plays by hour of the day, busiest from {hourSpan(hour)}">
			{#each p.clock as x, h}<i style="height:{(x / Math.max(1, ...p.clock)) * 100}%" title="{hourSpan(h)}: {plays(x)}"></i>{/each}
		</div>
		<div class="hours s-mu" aria-hidden="true"><span>midnight</span><span>6</span><span>noon</span><span>18</span></div>
	</section>
	<section><Heard {p} {unit} part="through" /></section>
</div>

{#if unit === 'year' && graphs.data}
	<section class="s-sec"><YearParts g={graphs.data.graphs} {p} part="days" /></section>
{/if}

<div class="s-sec s-g2">
	<section><Heard {p} {unit} part="gear" /></section>
	<section><Heard {p} {unit} part="company" /></section>
</div>

<Loads of={graphs} what="this {unit}’s graphs">
	{#snippet children(d)}
		{#if unit === 'year' && d.graphs.waves.length}
			<section class="s-sec"><YearParts g={d.graphs} {p} part="waves" /></section>
		{/if}
		{#if d.throne.some((t) => t.artist)}
			<section class="s-sec">
				<div class="s-head"><div><h2>Who held the throne</h2><p class="s-mu">Your most played artist each {unit === 'year' ? 'month' : 'week'}.</p></div></div>
				<ThroneChart parts={d.throne} per={unit === 'year' ? 'month' : 'week'} />
			</section>
		{/if}
		{#if unit === 'year'}
			{@const t = d.graphs.long_tail}
			<section class="s-sec">
				<div class="s-head"><div><h2>The long tail</h2><p class="s-mu">{n(t.once)} of {n(t.counts.length)} artists heard once this year{t.hundred_plus ? `, ${n(t.hundred_plus)} heard 100 times or more` : ''}.</p></div></div>
				<LongTailChart counts={t.counts} credits={t.credits} half={t.half} eighty={t.eighty} height={240} />
			</section>
		{/if}
	{/snippet}
</Loads>

{#if unit === 'month'}
	<section class="s-sec"><div class="s-head"><h2>Sessions</h2></div><SessionsCard range={p.key} /></section>
{/if}
<section class="s-sec"><Shape of={p.fingerprint} {unit} /></section>

{#if born.data?.length || passed.data?.length}
	<div class="s-sec s-g2">
		{#if born.data?.length}<section>
			<div class="s-head"><h2>Anniversaries in {p.key}</h2></div>
			<ol class="s-list">
				{#each born.data as a}
					<li class="s-row"><b class="h-display years">{a.years}</b>
						<div class="s-grow"><button class="s-name s-cut s-b" onclick={() => (a.kind === 'released' && a.artist ? openAlbum(a.artist, a.name) : openArtist(a.name))}>{a.label}</button>
							{#if a.artist}<span class="s-cut s-mu s-sm">{a.artist}</span>{/if}</div>
						<span class="s-mu s-sm s-num">{plays(a.plays)}</span></li>
				{/each}
			</ol>
		</section>{/if}
		{#if passed.data?.length}<section>
			<div class="s-head"><h2>Milestones</h2></div>
			<ol class="s-list">{#each passed.data as r}<ItemRow item={r} kind="track" note={[r.artist, onDay(r.at)].filter(Boolean).join(', ')}><span class="s-b s-num">{n(r.play)}th</span></ItemRow>{/each}</ol>
		</section>{/if}
	</div>
{:else if unit === 'month' && p.milestones.length}
	<p class="s-note">This month held your {p.milestones.join(' and your ')}.</p>
{/if}

<style>
	.none { margin: 0; }
	.find { display: flex; gap: 18px; align-items: center; }
	.find p { margin: 4px 0 0; }
	.name { font-size: 22px; }
	.name :global(.s-name) { font: inherit; }
	.more { display: inline-block; margin-top: 16px; }
	.colour { display: inline-block; width: 14px; height: 14px; border-radius: 4px; vertical-align: -2px; margin-left: 4px; }
	.sides { margin: 0 0 10px; }
	.sides b { font-size: 28px; font-weight: 400; }
	.through { margin: 14px 0 0; }
	.through b { color: var(--td-text); }
	.day { display: flex; align-items: flex-end; gap: 2px; height: 150px; }
	.day i { flex: 1; min-height: 2px; border-radius: 3px 3px 0 0; background: var(--td-accent); }
	.hours { display: grid; grid-template-columns: repeat(4, 1fr); font-size: 12px; margin-top: 8px; }
	.years { width: 38px; flex: none; font-size: 20px; font-weight: 400; }
	@media (max-width: 800px) { .many { min-width: 560px; } }
</style>
