<script lang="ts">
	import { api, type StatShares } from '#lib/api.js';
	import CompositionChart from '#lib/components/charts/CompositionChart.svelte';
	import LabelCard from '#lib/components/statistics/LabelCard.svelte';
	import Loads from '#lib/components/statistics/Loads.svelte';
	import ShareBars from '#lib/components/statistics/ShareBars.svelte';
	import { windowPhrase } from '#lib/dates.js';
	import { genreHref } from '#lib/entities.js';
	import { load, scope } from '#lib/statistics.svelte.js';

	const answer = load(() => scope.key, () => api.getStatsSound(scope.range, scope.src));
	const made = load(() => scope.key, () => api.getComposition(scope.range, scope.src));
	const n = (x: number) => x.toLocaleString();
	const TOP = 10;
	let ranked = $derived(scope.range === 'all' ? '' : `&range=${scope.range}`);
	let allGenres = $state(false);

	/** Languages arrive named, except the rarer ones, which are their ISO code. */
	const codes = new Intl.DisplayNames(undefined, { type: 'language', fallback: 'none' });
	const language = (name: string) => {
		if (name === 'English/Other') return 'Probably English';
		if (name === 'Mul') return 'Several languages';
		if (name.length !== 3) return name;
		try { return codes.of(name.toLowerCase()) ?? 'Other'; } catch { return 'Other'; }
	};
	const languages = (s: StatShares) => {
		const by = new Map<string, number>();
		for (const r of s.rows) by.set(language(r.name), (by.get(language(r.name)) ?? 0) + r.plays);
		return [...by].map(([name, plays]) => ({ name, value: plays, said: `${pct(plays, s.known)}%`, title: `${n(plays)} plays` })).sort((a, b) => b.value - a.value);
	};
	const pct = (a: number, of: number) => { const p = (a / of) * 100; return p < 1 ? '<1' : String(Math.round(p)); };
	const known = (s: { known: number }, plays: number) => (s.known === plays ? '' : `Known for ${n(s.known)} of ${n(plays)} plays.`);
	/** A rule or a listening profile said so where the player did not. */
	const declared = (x: number) => (x ? `${n(x)} more ${x === 1 ? 'has' : 'have'} a format you declared, which is not counted here.` : '');
	const counted = (s: StatShares) => s.rows.slice(0, 6).map((r) => ({ name: r.name, value: r.plays, said: n(r.plays) }));
	const hours = (s: StatShares) => s.rows.slice(0, 6).map((r) => ({ name: r.name, value: r.hours, said: `${r.hours < 10 ? r.hours.toFixed(1) : n(Math.round(r.hours))} h` }));
</script>

<Loads of={answer}>
	{#snippet children(d)}
		{#if !d.plays}
			<p class="s-mu">Nothing played {windowPhrase(scope.range)}{scope.filtered ? ' under this filter' : ''}.</p>
		{:else}
			<div class="s-g2">
				<section>
					<div class="s-head"><div><h2>Genres</h2><p class="s-mu">Plays that carry each genre. A play can carry several.</p></div>
						{#if d.genres.length > TOP}<button class="s-link" onclick={() => (allGenres = !allGenres)}>{allGenres ? `Top ${TOP}` : d.genre_total > d.genres.length ? `Top ${d.genres.length} of ${n(d.genre_total)}` : `All ${n(d.genre_total)}`}</button>{/if}</div>
					{#if d.genres.length}<ShareBars strong rows={(allGenres ? d.genres : d.genres.slice(0, TOP)).map((g) => ({ name: g.name, value: g.plays, said: n(g.plays), href: genreHref(g.name) }))} />
						{#if allGenres || d.genre_total <= TOP}<a class="s-link see" href="/ranking?kind=genres{ranked}">Every genre, ranked</a>{/if}
					{:else}<p class="s-mu">No genre is known for these plays.</p>{/if}
				</section>
				<div>
					{#if d.breadth}
						<section class="breadth">
							<div class="s-head"><div><h2>Breadth</h2><p class="s-mu">As varied as playing {n(Math.round(d.breadth.effective_genres ?? 0))} genres in equal measure.</p></div></div>
							<dl class="s-facts"><div><dt>Genres played</dt><dd>{n(d.breadth.genres_played)}</dd></div>
								{#if d.breadth.reach != null}<div><dt>Reach across the genre map</dt><dd>{Math.round(d.breadth.reach * 100)}%</dd></div>{/if}</dl>
							<a class="s-link see" href="/map">See it on the Genre Map</a>
						</section>
					{/if}
					{#if d.languages.rows.length}<section><div class="s-head"><h2>Languages</h2></div><ShareBars rows={languages(d.languages).slice(0, 6)} /></section>{/if}
				</div>
			</div>

			{#if made.data?.months.length}
				<section class="s-sec"><div class="s-head"><h2>What your listening is made of</h2></div><CompositionChart months={made.data.months} /></section>
			{/if}

			{#if d.labels.rows.length}
				<section class="s-sec">
					<div class="s-head"><div><h2>Record labels</h2><p class="s-mu">Who released what you play. {known(d.labels, d.plays)}</p></div><a class="s-link" href="/ranking?kind=labels{ranked}">All labels</a></div>
					<div class="labels">{#each d.labels.rows as l (l.mbid)}<LabelCard label={l} />{/each}</div>
				</section>
			{/if}

			<div class="s-sec s-g3">
				{#each [
					{ title: 'Format', about: [known(d.formats, d.plays), declared(d.declared)].filter(Boolean).join(' '), rows: counted(d.formats) },
					{ title: 'Service', about: known(d.services, d.plays), rows: counted(d.services) },
					{ title: 'Player', about: known(d.players, d.plays), rows: counted(d.players) },
					{ title: 'Heard through', about: 'Hours on your signal chains.', rows: hours(d.chains) }
				].filter((s) => s.rows.length || (s.title === 'Format' && d.declared)) as s}
					<section><h2 class="s-h2">{s.title}</h2><p class="s-mu s-sm">{s.about}</p><ShareBars rows={s.rows} wide={130} /></section>
				{/each}
			</div>
		{/if}
	{/snippet}
</Loads>

<style>
	.breadth { margin-bottom: 44px; }
	.labels { display: grid; grid-template-columns: repeat(auto-fill, minmax(min(210px, 100%), 1fr)); gap: 24px; }
	.see { display: inline-block; margin-top: 10px; }
	.s-g3 p { margin: 4px 0 8px; min-height: 18px; }
</style>
