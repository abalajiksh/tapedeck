<script lang="ts">
	import { api, type StatAcross, type StatBack, type StatItem, type StatKind, type StatPeak } from '#lib/api.js';
	import AlbumSpread from '#lib/components/charts/AlbumSpread.svelte';
	import AnchorSongs from '#lib/components/charts/AnchorSongs.svelte';
	import HabitsScatter from '#lib/components/charts/HabitsScatter.svelte';
	import LongTailChart from '#lib/components/charts/LongTailChart.svelte';
	import CoverArt from '#lib/components/CoverArt.svelte';
	import Seg from '#lib/components/insights/Seg.svelte';
	import ItemRow from '#lib/components/statistics/ItemRow.svelte';
	import Loads from '#lib/components/statistics/Loads.svelte';
	import Name from '#lib/components/statistics/Name.svelte';
	import YearWaves from '#lib/components/statistics/YearWaves.svelte';
	import { lasting, onDay, span, windowPhrase } from '#lib/dates.js';
	import { load, scope } from '#lib/statistics.svelte.js';

	const answer = load(() => scope.key, () => api.getStatsReturning(scope.range, scope.src));
	const graphs = load(() => scope.key, () => api.getStatsGraphs(scope.range, scope.src));

	const n = (x: number) => x.toLocaleString();
	type List = 'artists' | 'albums' | 'tracks';
	const KIND: Record<List, StatKind> = { artists: 'artist', albums: 'album', tracks: 'track' };
	const TITLE: Record<List, string> = { artists: 'Artist', albums: 'Album', tracks: 'Track' };
	const LISTS = [{ k: 'artists', label: 'Artists' }, { k: 'albums', label: 'Albums' }, { k: 'tracks', label: 'Tracks' }];
	let every = $state<List>('artists');
	let music = $state<'albums' | 'tracks'>('albums');
	let wave = $state('');

	const WORDS = ['', 'one', 'two', 'three', 'four', 'five', 'six', 'seven', 'eight', 'nine', 'ten'];
	const word = (x: number) => WORDS[x] ?? String(x);
	/** How much of the row's own best year, in three steps. */
	const heat = (v: number, best: number) => {
		const r = Math.sqrt(v / best);
		return r > 0.6 ? 3 : r > 0.3 ? 2 : 1;
	};
	const listed = (l: string[]) => (l.length > 1 ? `${l.slice(0, -1).join(', ')} and ${l[l.length - 1]}` : l[0]);
	const BACKS = 4;
	let more = $state(false);
</script>

{#snippet grid(rows: StatAcross[], years: number[])}
	<div class="s-scroll">
		<table class="s-table across" style="min-width:{260 + years.length * 74 + 70}px">
			<thead><tr><th>{TITLE[every]}</th>{#each years as y}<th class="y">{y}</th>{/each}<th class="n">Plays</th></tr></thead>
			<tbody>
				{#each rows as r}
					{@const best = Math.max(...r.by_year)}
					<tr>
						<th scope="row"><div class="who"><CoverArt url={r.image_url} seed={r.name} size={34} radius={every === 'artists' ? 17 : 8} />
							<div class="s-grow"><Name item={r} kind={KIND[every]} />{#if r.artist}<span class="s-cut s-mu s-sm by">{r.artist}</span>{/if}</div></div></th>
						{#each r.by_year as v}<td class="y"><span class="tile q{v ? heat(v, best) : 0}">{#if v}{n(v)}{:else}<span class="sr-only">none</span>{/if}</span></td>{/each}
						<td class="n">{n(r.plays)}</td>
					</tr>
				{/each}
			</tbody>
		</table>
	</div>
{/snippet}

{#snippet backs(rows: StatBack[], kind: StatKind)}
	<ol class="s-list">
		{#each more ? rows : rows.slice(0, BACKS) as r}
			<li class="back">
				<div class="s-row"><CoverArt url={r.image_url} seed={r.name} size={42} radius={kind === 'artist' ? 21 : 9} />
					<div class="s-grow"><div class="s-b"><Name item={r} {kind} /></div>
						<span class="s-cut s-mu s-sm">{#if kind === 'artist'}{r.with_track ? `Came back with ${r.with_track.name}` : ''}{:else}{r.artist}{/if}</span></div></div>
				<div class="gap s-sm s-num"><span>{onDay(r.left)}</span><i aria-hidden="true"></i><span>{onDay(r.returned)}</span><b>{lasting(r.days)}</b></div>
			</li>
		{:else}<li class="s-mu">None {windowPhrase(scope.range)}.</li>{/each}
	</ol>
{/snippet}

{#snippet peaks(title: string, rows: StatPeak[], kind: StatKind)}
	<section><h3 class="s-h3">{title}</h3>
		<ol class="s-list">{#each rows as r}<ItemRow item={r} {kind} note={span(r.from, r.to)}><span class="s-b s-num">{n(r.plays)}</span></ItemRow>
			{:else}<li class="s-mu">None yet.</li>{/each}</ol></section>
{/snippet}

{#snippet list(title: string, about: string, rows: { item: StatItem; note?: string; value: number }[])}
	<section><h2 class="s-h2">{title}</h2><p class="s-mu s-sm about">{about}</p>
		<ol class="s-list">{#each rows.slice(0, 4) as r}<ItemRow item={r.item} kind="artist" note={r.note}><span class="s-b s-num">{n(r.value)}</span></ItemRow>
			{:else}<li class="s-mu">Nobody yet.</li>{/each}</ol></section>
{/snippet}

<Loads of={answer}>
	{#snippet children(d)}
		{@const g = d[every]}
		<section>
			<div class="s-head"><div><h2>Every year</h2>
				<p class="s-mu">
					{#if d.years.length > 1}Who you have played in each year since {d.years[0]}, and who missed three at most.
					{:else}This starts with a second year of at least 100 plays.{/if}
					{#if d.thin_years.length}{listed(d.thin_years.map((t) => `${t.year} has ${n(t.plays)}`))} plays, too few to count.{/if}
				</p></div>
				{#if d.years.length > 1}<Seg options={LISTS} bind:value={every} label="What to list" />{/if}</div>
			{#if d.years.length > 1}
				<h3 class="s-h3">All {word(d.years.length)} years{g.all_total > g.all.length ? `, the top ${g.all.length} of ${n(g.all_total)}` : ''}</h3>
				{#if g.all.length}{@render grid(g.all, d.years)}{:else}<p class="s-mu">No {TITLE[every].toLowerCase()} was played in every one.</p>{/if}
				{#each [g.missed_one, g.missed_two, g.missed_three] as rows, i}
					{#if rows.length}<h3 class="s-h3 missed">Missed {word(i + 1)} {i ? 'years' : 'year'}</h3>{@render grid(rows, d.years)}{/if}
				{/each}
			{/if}
		</section>

		<section class="s-sec">
			<div class="s-head"><div><h2>Back after a year or more</h2><p class="s-mu">The date each one returned, and how long it had been.</p></div></div>
			<div class="s-g2">
				<section><div class="side"><h3 class="s-h3">Artists</h3></div>{@render backs(d.back_artists, 'artist')}</section>
				<section><div class="side"><h3 class="s-h3">Music</h3><Seg options={LISTS.slice(1)} bind:value={music} label="Albums or tracks" /></div>
					{@render backs(music === 'albums' ? d.back_albums : d.back_tracks, KIND[music])}</section>
			</div>
			{#if Math.max(d.back_artists.length, d.back_albums.length, d.back_tracks.length) > BACKS}
				<button class="s-link more" onclick={() => (more = !more)}>{more ? 'Show fewer' : 'Show more'}</button>{/if}
		</section>

		{#if d.waves.length}
			{@const last = d.waves[d.waves.length - 1]}
			{@const year = d.waves.find((w) => String(w.year) === wave) ?? d.waves.find((w) => scope.range.startsWith(String(w.year))) ?? last}
			<section class="s-sec">
				<div class="s-head"><div><h2>Obsession waves</h2>
					<p class="s-mu">Plays a month for the {word(year.artists.length)} artists you played most in the year. A steep wave is a binge, a long swell is a steady favourite.</p></div>
					<Seg options={d.waves.slice(-6).map((w) => ({ k: String(w.year), label: String(w.year) }))} value={String(year.year)} onchange={(k) => (wave = k)} label="Year" /></div>
				<YearWaves {year} />
			</section>
		{/if}

		<section class="s-sec">
			<div class="s-head"><div><h2>Seven-day peaks</h2><p class="s-mu">The most you have played one thing in any seven days in a row {windowPhrase(scope.range)}.</p></div></div>
			<div class="s-g3">{@render peaks('Artists', d.peak_artists, 'artist')}{@render peaks('Albums', d.peak_albums, 'album')}{@render peaks('Tracks', d.peak_tracks, 'track')}</div>
		</section>

		<div class="s-sec s-g3">
			{@render list('Regulars', `Heard in the most different weeks, out of ${n(d.weeks)}.`, d.regulars.map((r) => ({ item: r, value: r.count })))}
			{@render list('Deep discographies', 'The most different tracks played. A song on several albums counts once.', d.deep.map((r) => ({ item: r, value: r.count })))}
			{@render list('One-hit wonders', 'The most plays from a single song, the only one of theirs you play.', d.one_hit.map((r) => ({ item: r, note: r.track.name, value: r.plays })))}
		</div>
	{/snippet}
</Loads>

{#if answer.data}
	<div class="s-sec">
		<Loads of={graphs} what="the graphs">
			{#snippet children(g)}
				<div class="s-g2">
					<section><div class="s-head"><h2>Habit or burst</h2></div>
						{#if g.habits.length}<HabitsScatter habits={g.habits} />{:else}<p class="s-mu">This needs an artist played on two days or more.</p>{/if}</section>
					<section><div class="s-head"><div><h2>Anchor songs</h2><p class="s-mu">Artists you mostly play one song from.</p></div></div>
						<AnchorSongs anchors={g.anchors} /></section>
				</div>
				{#if g.long_tail.counts.length}
					<section class="s-sec"><div class="s-head"><div><h2>The long tail</h2>
						<p class="s-mu">{n(g.long_tail.once)} of {n(g.long_tail.counts.length)} artists heard once, {n(g.long_tail.hundred_plus)} heard 100 times or more.</p></div></div>
						<LongTailChart counts={g.long_tail.counts} credits={g.long_tail.credits} half={g.long_tail.half} eighty={g.long_tail.eighty} /></section>
				{/if}
				{#if g.albums.length}
					<section class="s-sec"><div class="s-head"><div><h2>Album spread</h2>
						<p class="s-mu">How each artist’s plays split across their albums. One long bar is a one-album favourite.</p></div></div>
						<AlbumSpread artists={g.albums} /></section>
				{/if}
			{/snippet}
		</Loads>
	</div>
{/if}

<style>
	.missed { margin-top: 34px; }
	.across th.y, .across td.y { width: 74px; }
	.across td { padding: 6px 4px 6px 0; vertical-align: middle; }
	.across tbody th { padding: 6px 12px 6px 0; }
	.across tbody th { max-width: 0; width: auto; }
	.who { display: flex; align-items: center; gap: 11px; min-width: 0; }
	.by { font-weight: 400; }
	.tile { display: flex; align-items: center; justify-content: center; height: 34px; border-radius: 6px; font-size: 13px; font-variant-numeric: tabular-nums; }
	.q0 { border: 1px dashed var(--td-border); }
	.q1 { background: var(--td-heat-1); color: var(--td-heat-ink-lo); }
	.q2 { background: var(--td-heat-2); color: var(--td-heat-ink-lo); }
	.q3 { background: var(--td-heat-3); color: var(--td-heat-ink-hi); }
	.side { display: flex; align-items: center; justify-content: space-between; min-height: 36px; border-bottom: 1px solid var(--td-border); padding-bottom: 6px; }
	.side .s-h3 { margin: 0; }
	.back { border-top: 1px solid var(--td-border); padding: 10px 0 12px; }
	.back:first-child { border-top: 0; }
	.back .s-row { padding: 0 0 8px; }
	.gap { display: flex; align-items: center; gap: 10px; }
	.gap i { flex: 1; border-top: 2px dotted var(--td-muted-3); opacity: 0.7; }
	.more { margin-top: 14px; }
	.about { margin: 6px 0 10px; min-height: 38px; }
	@media (max-width: 800px) { .about { min-height: 0; } }
</style>
