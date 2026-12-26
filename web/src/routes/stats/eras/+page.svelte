<script lang="ts">
	import { api, type StatsEras } from '#lib/api.js';
	import ChartTip from '#lib/components/charts/ChartTip.svelte';
	import CoverArt from '#lib/components/CoverArt.svelte';
	import Bands from '#lib/components/statistics/Bands.svelte';
	import Columns from '#lib/components/statistics/Columns.svelte';
	import ItemRow from '#lib/components/statistics/ItemRow.svelte';
	import Loads from '#lib/components/statistics/Loads.svelte';
	import Name from '#lib/components/statistics/Name.svelte';
	import { inMonth, windowPhrase } from '#lib/dates.js';
	import { load, scope } from '#lib/statistics.svelte.js';

	const answer = load(() => scope.key, () => api.getStatsEras(scope.range, scope.src));
	const n = (x: number) => x.toLocaleString();
	const NAMES = ['Before 1980', '1980s', '1990s', '2000s', '2010s', '2020s'];
	const ERAS = NAMES.map((name, i) => ({ name, colour: `var(--td-era-${i + 1})`, ink: `var(--td-heat-ink-${i < 3 ? 'hi' : 'lo'})` }));
	const eraOf = (year: number) => Math.min(5, Math.max(0, Math.floor((year - 1970) / 10)));

	const AGES = ['Release day', 'First week', 'First month', 'First year', '1 to 5 years', '5 to 10', '10 to 20', '20 to 40', 'Over 40'];
	const FRESH = ['First month', 'First year', '1 to 5 years', '5 to 20 years', 'Over 20 years'].map((name, i) => ({
		name, colour: `var(--td-era-${5 - i})`, ink: `var(--td-heat-ink-${i < 2 ? 'lo' : 'hi'})`
	}));
	const after = (days: number) => (days === 0 ? 'Release day' : days === 1 ? '1 day' : `${days} days`);

	const years = (days: number) => { const y = Math.max(1, Math.floor(days / 365.25)); return y === 1 ? '1 year' : `${y} years`; };

	/** One bar a year. A lone play of something from 1905 would squeeze the rest,
	 *  so the axis starts where the first hundredth of the plays ends. */
	const bars = (d: StatsEras) => {
		const last = new Date().getFullYear();
		const by = new Map(d.years.map((y) => [y.year, y.plays]));
		const earliest = d.years[0]?.year ?? last;
		let from = Math.floor(earliest / 10) * 10;
		if (last - from > 80) {
			let seen = 0;
			const at = d.years.find((y) => (seen += y.plays) >= d.known / 100)?.year ?? earliest;
			from = Math.min(last - 40, Math.floor(at / 10) * 10);
		}
		const list = Array.from({ length: last - from + 1 }, (_, i) => ({ year: from + i, plays: by.get(from + i) ?? 0 }));
		return { list, from, peak: Math.max(1, ...list.map((b) => b.plays)), before: d.years.filter((y) => y.year < from).reduce((a, y) => a + y.plays, 0) };
	};
	let width = $state(0);
	let at = $state(-1);
</script>

<Loads of={answer}>
	{#snippet children(d)}
		{#if !d.known}
			<p class="s-mu">No release year is known for anything you played {windowPhrase(scope.range)}{scope.filtered ? ' under this filter' : ''}.</p>
		{:else}
			{@const b = bars(d)}
			<section>
				<div class="s-head"><div><h2>When your music came out</h2>
					<p class="s-mu">Plays by release year. Known for {n(d.known)} of {n(d.plays)} plays.{b.before ? ` ${n(b.before)} from before ${b.from} are not drawn.` : ''}</p></div>
					<div class="s-key">{#each ERAS as e}<span><i style="background:{e.colour}"></i>{e.name}</span>{/each}</div></div>
				<div class="wrap" bind:clientWidth={width}>
					<div class="plot" role="group" aria-label="Plays by release year" onpointerleave={() => (at = -1)}>
						{#each b.list as y, i}<div class="slot" role="presentation" onpointerenter={() => (at = i)}><i style="height:{(y.plays / b.peak) * 100}%;background:{ERAS[eraOf(y.year)].colour}" class:some={y.plays > 0}></i><span class="sr-only">{y.year}: {n(y.plays)}</span></div>{/each}
					</div>
					<div class="years s-mu" aria-hidden="true">{#each b.list as y, i}{#if y.year % 10 === 0}<span style="left:{(i / b.list.length) * 100}%">{y.year}</span>{/if}{/each}</div>
					<ChartTip show={at >= 0} x={((at + 0.5) / b.list.length) * width} y={8} {width}>{#if b.list[at]}<strong>{b.list[at].year}</strong><br />{n(b.list[at].plays)} plays{/if}</ChartTip>
				</div>
			</section>

			{#if d.shift.length > 1}
				<section class="s-sec">
					<div class="s-head"><div><h2>How that has shifted</h2><p class="s-mu">Each era’s share of plays in each year you listened.</p></div></div>
					<Bands rows={d.shift.map((s) => ({ label: String(s.year), parts: s.plays }))} parts={ERAS} />
				</section>
			{/if}

			<section class="s-sec">
				<div class="s-head"><h2>Era by era</h2></div>
				<div class="s-g3 eras">
					{#each d.eras as e (e.name)}
						<section>
							<div class="covers">{#each e.albums as a}<div><CoverArt url={a.image_url} seed={a.name} size={110} radius={0} /></div>{/each}</div>
							<div class="side"><h3 class="s-h3">{e.name}</h3><span class="s-num">{e.pct < 1 ? 'under 1' : e.pct}%</span></div>
							<p class="s-mu s-sm s-num">{n(e.plays)} {e.plays === 1 ? 'play' : 'plays'}</p>
							<ol class="s-list s-sm">{#each e.albums as a}<li><Name item={a} kind="album" /></li>{/each}</ol>
						</section>
					{/each}
				</div>
			</section>
		{/if}

		{#if d.found.known}
			{@const f = d.found}
			<section class="s-sec">
				<div class="s-head"><div><h2>How old it was when you found it</h2>
					<p class="s-mu">The gap between an album’s release and your first play of it, for {n(f.known)} of the {n(f.albums)} albums you first heard {windowPhrase(scope.range)}.</p></div></div>
				<div class="s-scroll"><div class="ages"><Columns label="Albums by their age when you first played them" columns={f.ages.map((x, i) => ({ name: AGES[i], value: x, said: n(x) }))} /></div></div>
			</section>
			{#if f.years.length > 1}
				<section class="s-sec">
					<div class="s-head"><div><h2>Fresh or old, year by year</h2><p class="s-mu">Albums heard for the first time each year, by how old they were.</p></div>
						<div class="s-key">{#each FRESH as e}<span><i style="background:{e.colour}"></i>{e.name}</span>{/each}</div></div>
					<Bands rows={f.years.map((y) => ({ label: String(y.year), parts: y.albums }))} parts={FRESH} />
				</section>
			{/if}
			<div class="s-sec s-g2">
				<section><div class="s-head"><div><h2>Day-one finds</h2><p class="s-mu">First played within a week of release.</p></div></div>
					<ol class="s-list">{#each f.day_one as a}<ItemRow item={a} kind="album" size={44}><div class="fig s-sm"><b>{after(a.days)}</b><span class="s-mu">{n(a.plays)} {a.plays === 1 ? 'play' : 'plays'}</span></div></ItemRow>
						{:else}<li class="s-mu">None {windowPhrase(scope.range)}.</li>{/each}</ol></section>
				<section><div class="s-head"><div><h2>Oldest finds</h2><p class="s-mu">First played longest after release.</p></div></div>
					<ol class="s-list">{#each f.oldest as a}<ItemRow item={a} kind="album" size={44}><div class="fig s-sm"><b>{years(a.days)}</b><span class="s-mu">released {a.released.slice(0, 4)}</span></div></ItemRow>
						{:else}<li class="s-mu">None {windowPhrase(scope.range)}.</li>{/each}</ol></section>
			</div>
		{/if}

		{#if d.oldies.length}
			<section class="s-sec">
				<div class="s-head"><div><h2>Oldies</h2><p class="s-mu">Artists with 50 plays or more whose listening goes furthest back. The date is the average of all their plays.</p></div></div>
				<div class="s-scroll"><table class="s-table old">
					<thead><tr><th>Artist</th><th>Average play</th><th>Last played</th><th class="n">Plays</th></tr></thead>
					<tbody>{#each d.oldies as o}
						<tr><th scope="row"><div class="who"><CoverArt url={o.image_url} seed={o.name} size={34} radius={17} /><Name item={o} kind="artist" /></div></th>
							<td>{inMonth(o.average)}</td><td class="s-mu">{inMonth(o.last)}</td><td class="n">{n(o.plays)}</td></tr>
					{/each}</tbody>
				</table></div>
			</section>
		{/if}
	{/snippet}
</Loads>

<style>
	.wrap { position: relative; }
	.plot { display: flex; gap: 3px; height: 200px; }
	.slot { flex: 1; min-width: 0; display: flex; align-items: flex-end; }
	.slot:hover { background: color-mix(in srgb, var(--td-text) 5%, transparent); }
	.slot i { display: block; width: 100%; border-radius: 3px 3px 0 0; }
	.some { min-height: 2px; }
	.years { position: relative; height: 18px; margin-top: 6px; font-size: 12px; }
	.years span { position: absolute; }
	.eras { row-gap: 34px; }
	.covers { display: grid; grid-template-columns: repeat(3, minmax(0, 1fr)); gap: 4px; }
	.covers > div { aspect-ratio: 1; border-radius: 9px; overflow: hidden; }
	.covers > div > :global(*) { width: 100% !important; height: 100% !important; }
	.side { display: flex; align-items: baseline; justify-content: space-between; margin-top: 12px; }
	.side .s-h3 { margin: 0; }
	.eras p { margin: 2px 0 8px; }
	.ages { min-width: 660px; }
	.fig { text-align: right; white-space: nowrap; }
	.fig > * { display: block; }
	.old { min-width: 620px; table-layout: fixed; }
	.old th:first-child { width: 42%; }
	.who { display: flex; align-items: center; gap: 11px; min-width: 0; }
	@media (max-width: 800px) { .plot { gap: 1px; height: 150px; } }
</style>
