<script lang="ts">
	import { api, type StatKind, type StatNewOf, type StatsDiscovery } from '#lib/api.js';
	import CoverArt from '#lib/components/CoverArt.svelte';
	import CuriosityChart from '#lib/components/statistics/CuriosityChart.svelte';
	import ItemRow from '#lib/components/statistics/ItemRow.svelte';
	import Loads from '#lib/components/statistics/Loads.svelte';
	import Name from '#lib/components/statistics/Name.svelte';
	import { inMonth, longMonth, onDay, windowPhrase } from '#lib/dates.js';
	import { load, scope } from '#lib/statistics.svelte.js';

	const answer = load(() => scope.key, () => api.getStatsDiscovery(scope.range, scope.src));
	const n = (x: number) => x.toLocaleString();
	const part = (a: number, of: number) => (of ? Math.round((a / of) * 100) : 0);
	const YEARS = 5;
	let allYears = $state(false);

	const KINDS: { kind: StatKind; list: 'artists' | 'albums' | 'tracks' }[] = [
		{ kind: 'artist', list: 'artists' }, { kind: 'album', list: 'albums' }, { kind: 'track', list: 'tracks' }
	];
	const steps = (s: StatsDiscovery['stuck']): [string, number][] => [
		['Played at least once', s.new], ['Played again on another day', s.again], ['Played 10 times or more', s.ten_plays],
		['Played 50 times or more', s.fifty_plays], ['Played 100 times or more', s.hundred_plays]
	];
	/** Arrivals sit between the first January and now. */
	const line = (list: StatsDiscovery['arrived']) => {
		const start = new Date(new Date(list[0].first * 1000).getFullYear(), 0, 1).getTime() / 1000;
		const end = Date.now() / 1000;
		const at = (t: number) => ((t - start) / (end - start)) * 100;
		const from = new Date(start * 1000).getFullYear();
		const all = Array.from({ length: new Date().getFullYear() - from + 1 }, (_, i) => from + i);
		const every = Math.ceil(all.length / 8);
		return {
			at,
			top: Math.max(...list.map((a) => a.plays)),
			years: all.filter((_, i) => i % every === 0).map((y) => ({ y, at: at(new Date(y, 0, 1).getTime() / 1000) }))
		};
	};
</script>

{#snippet found(f: StatNewOf, kind: StatKind, list: string)}
	{#if f.total}
		<div class="share"><span class="h-display pct">{part(f.new, f.total)}%</span> <span class="s-mu s-sm s-num">{n(f.new)} of {n(f.total)} {list}</span></div>
		<div class="s-bar"><i style="width:{part(f.new, f.total)}%"></i></div>
		{#if f.top}
			<div class="top">
				<CoverArt url={f.top.image_url} seed={f.top.name} size={34} radius={kind === 'artist' ? 17 : 8} />
				<div class="s-grow"><Name item={f.top} {kind} /><span class="s-cut s-mu s-sm s-num">{n(f.top.plays)} {f.top.plays === 1 ? 'play' : 'plays'}</span></div>
			</div>
		{/if}
	{:else}<span class="s-mu">None named</span>{/if}
{/snippet}

<Loads of={answer}>
	{#snippet children(d)}
		{#if !d.years.length}
			<p class="s-mu">{scope.filtered ? 'Nothing here matches the filter.' : 'Once you have played something, this is where what was new to you collects.'}</p>
		{:else}
			<section>
				<div class="s-head"><div><h2>New to you, year by year</h2>
					<p class="s-mu">How many of the artists, albums and tracks you played were first heard that year, and the new one you played most.</p></div></div>
				<div class="s-scroll">
					<table class="s-table years">
						<thead><tr><th>Year</th><th>Artists</th><th>Albums</th><th>Tracks</th></tr></thead>
						<tbody>
							{#each allYears ? d.years : d.years.slice(0, YEARS) as y (y.year)}
								<tr><th scope="row"><button class="s-name h-display yr" onclick={() => scope.set({ range: String(y.year) })}>{y.year}</button></th>
									{#each KINDS as k}<td>{@render found(y[k.list], k.kind, k.list)}</td>{/each}</tr>
							{/each}
						</tbody>
					</table>
				</div>
				{#if d.years.length > YEARS}<button class="s-link more" onclick={() => (allYears = !allYears)}>{allYears ? 'Show fewer' : `Show all ${d.years.length} years`}</button>{/if}
			</section>

			<section class="s-sec">
				<div class="s-head"><div><h2>Curiosity meter</h2>
					<p class="s-mu">Different artists for every 100 listens. A high month roamed, a low month stayed with a few.</p></div>
					<div class="s-key"><span><i style="background:var(--td-heat-3)"></i>New to you</span><span><i style="background:var(--td-heat-1)"></i>Heard before</span><span><i class="ln"></i>Six-month average</span></div></div>
				{#if d.most_curious.length}
					<CuriosityChart months={d.curiosity} />
					<div class="s-g2 months">
						{#each [{ title: 'Most curious months', rows: d.most_curious }, { title: 'Most loyal months', rows: d.most_loyal }] as side}
							<section><h3 class="s-h3">{side.title}</h3>
								<ol class="s-list">{#each side.rows as m}
									<li class="s-row"><CoverArt url={m.mostly.image_url} seed={m.mostly.name} size={38} radius={19} />
										<div class="s-grow"><button class="s-name s-b" onclick={() => scope.set({ range: m.month })}>{longMonth(m.month)}</button>
											<span class="s-cut s-mu s-sm flat">Mostly <Name item={m.mostly} kind="artist" /></span></div>
										<span class="s-b s-num" title="Different artists for every 100 listens">{m.per_hundred}</span></li>
								{/each}</ol></section>
						{/each}
					</div>
				{:else}<p class="s-mu">This needs a month with at least 100 plays.</p>{/if}
			</section>

			{#if d.fresh.length}
				<section class="s-sec">
					<div class="s-head"><div><h2>Fresh finds</h2><p class="s-mu">The months with the most first-time artists, and who you played most among them.</p></div></div>
					<div class="s-g4">
						{#each d.fresh.slice(0, 4) as f}
							<section><button class="s-name s-b" onclick={() => scope.set({ range: f.month })}>{longMonth(f.month)}</button>
								<div><span class="h-display num">{n(f.new)}</span> <span class="s-mu s-sm">new {f.new === 1 ? 'artist' : 'artists'}</span></div>
								<ol class="s-list">{#each f.top as a}<ItemRow item={a} kind="artist" size={34}><span class="s-b s-num" title="Plays that month">{n(a.plays)}</span></ItemRow>{/each}</ol></section>
						{/each}
					</div>
				</section>
			{/if}

			<section class="s-sec">
				<div class="s-head"><div><h2>Did they stick?</h2>
					<p class="s-mu">{d.stuck.new ? `What became of the ${n(d.stuck.new)} ${d.stuck.new === 1 ? 'artist' : 'artists'} you first heard ${windowPhrase(scope.range)}.` : `Nobody was new to you ${windowPhrase(scope.range)}.`}</p></div></div>
				{#if d.stuck.new}
					<dl class="steps">
						{#each steps(d.stuck) as [label, x]}
							<dt>{label}</dt><dd><i style="width:{(x / d.stuck.new) * 100}%"></i><span class="s-num"><b>{n(x)}</b> <span class="s-mu">{part(x, d.stuck.new)}%</span></span></dd>
						{/each}
					</dl>
				{/if}
			</section>

			{#if d.arrived.length}
				{@const l = line(d.arrived)}
				<section class="s-sec">
					<div class="s-head"><div><h2>When they arrived</h2>
						<p class="s-mu">Your most-played artists {windowPhrase(scope.range)}, in the order you first heard them. A bigger dot means more plays.</p></div></div>
					<ol class="s-list arrive">
						{#each d.arrived as a}
							{@const size = 11 + 15 * Math.sqrt(a.plays / l.top)}
							<li><span class="s-cut s-b"><Name item={a} kind="artist" /></span>
								<span class="lane" title="First heard {onDay(a.first)}, {n(a.plays)} plays"><i class="thread" style="left:{l.at(a.first)}%"></i><i class="dot" style="left:{l.at(a.first)}%;width:{size}px;height:{size}px"></i><span class="sr-only">First heard in {inMonth(a.first)}, {n(a.plays)} plays</span></span></li>
						{/each}
						<li class="axis" aria-hidden="true"><span></span><span class="lane">{#each l.years as y}<span style="left:{y.at}%">{y.y}</span>{/each}</span></li>
					</ol>
				</section>
			{/if}
		{/if}
	{/snippet}
</Loads>

<style>
	.years { min-width: 720px; table-layout: fixed; }
	.years th:first-child { width: 9%; }
	.years td { padding-right: 24px; }
	.yr { font-size: 19px; }
	.pct { font-size: 24px; margin-right: 4px; }
	.top { display: flex; align-items: center; gap: 10px; margin-top: 12px; min-width: 0; }
	.more { margin-top: 14px; }
	.ln { height: 3px !important; width: 14px !important; background: var(--td-text); vertical-align: 3px !important; }
	.months { margin-top: 34px; }
	.flat :global(.s-name) { display: inline; }
	.num { font-size: 27px; }
	.steps { display: grid; grid-template-columns: 215px minmax(0, 1fr); gap: 11px 16px; align-items: center; margin: 0; }
	.steps dd { margin: 0; display: flex; align-items: center; gap: 12px; padding-right: 110px; }
	.steps i { display: block; height: 24px; min-width: 3px; border-radius: 0 5px 5px 0; background: var(--td-accent); }
	.steps dd > span { flex: none; margin-right: -110px; width: 98px; white-space: nowrap; }
	.arrive li { display: grid; grid-template-columns: 170px minmax(0, 1fr); gap: 16px; align-items: center; height: 44px; border-top: 1px solid var(--td-border); }
	.arrive .axis { height: 28px; font-size: 12px; color: var(--td-muted); }
	.lane { position: relative; height: 100%; margin: 0 14px; }
	.lane > * { position: absolute; }
	.thread { top: 50%; right: 0; height: 2px; margin-top: -1px; background: var(--td-track); }
	.dot { top: 50%; border-radius: 50%; background: var(--td-accent); transform: translate(-50%, -50%); }
	.axis .lane span { top: 6px; transform: translateX(-50%); }
	@media (max-width: 800px) {
		.steps { grid-template-columns: 1fr; gap: 4px; }
		.steps dd { margin-bottom: 8px; }
		.arrive li { grid-template-columns: 112px minmax(0, 1fr); gap: 8px; }
	}
</style>
