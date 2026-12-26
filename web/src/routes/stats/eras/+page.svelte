<script lang="ts">
	import { api, type StatsEras } from '#lib/api.js';
	import ChartTip from '#lib/components/charts/ChartTip.svelte';
	import CoverArt from '#lib/components/CoverArt.svelte';
	import Bands from '#lib/components/statistics/Bands.svelte';
	import Loads from '#lib/components/statistics/Loads.svelte';
	import Name from '#lib/components/statistics/Name.svelte';
	import { inMonth, windowPhrase } from '#lib/dates.js';
	import { load, scope } from '#lib/statistics.svelte.js';

	const answer = load(() => scope.key, () => api.getStatsEras(scope.range, scope.src));
	const n = (x: number) => x.toLocaleString();
	const NAMES = ['Before 1980', '1980s', '1990s', '2000s', '2010s', '2020s'];
	const ERAS = NAMES.map((name, i) => ({ name, colour: `var(--td-era-${i + 1})`, ink: `var(--td-heat-ink-${i < 3 ? 'hi' : 'lo'})` }));
	const eraOf = (year: number) => Math.min(5, Math.max(0, Math.floor((year - 1970) / 10)));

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
	.old { min-width: 620px; table-layout: fixed; }
	.old th:first-child { width: 42%; }
	.who { display: flex; align-items: center; gap: 11px; min-width: 0; }
	@media (max-width: 800px) { .plot { gap: 1px; height: 150px; } }
</style>
