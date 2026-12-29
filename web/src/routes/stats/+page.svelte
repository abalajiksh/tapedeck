<script lang="ts">
	import { api, type StatItem, type StatKind, type StatsOverview, type StatTotals, type StatTrend } from '#lib/api.js';
	import ItemRow from '#lib/components/statistics/ItemRow.svelte';
	import Loads from '#lib/components/statistics/Loads.svelte';
	import Name from '#lib/components/statistics/Name.svelte';
	import PlaysBars from '#lib/components/statistics/PlaysBars.svelte';
	import Seg from '#lib/components/insights/Seg.svelte';
	import {
		addDays, daysBetween, hourSpan, inMonth, lasting, longDay, longMonth, onDay, parseKey, span, windowBefore,
		windowPhrase, windowTitle
	} from '#lib/dates.js';
	import { load, scope } from '#lib/statistics.svelte.js';
	import { formatDuration } from '#lib/utils.js';

	const answer = load(() => scope.key, () => api.getStatsOverview(scope.range, scope.src));
	let metric = $state<'plays' | 'hours'>('plays');

	const n = (x: number) => x.toLocaleString();
	const s = (x: number, word: string) => `${n(x)} ${word}${x === 1 ? '' : 's'}`;
	const part = (a: number, of: number) => (of ? Math.floor((a / of) * 100) : 0);
	const cap = (t: string) => t.charAt(0).toUpperCase() + t.slice(1);

	const TOTALS: [keyof StatTotals, string][] = [
		['plays', 'plays'], ['hours', 'hours'], ['artists', 'artists'], ['albums', 'albums'], ['tracks', 'tracks']
	];
	const TOPS: { kind: StatKind; list: 'artists' | 'albums' | 'tracks' }[] = [
		{ kind: 'artist', list: 'artists' }, { kind: 'album', list: 'albums' }, { kind: 'track', list: 'tracks' }
	];
	function change(now: number, was: number): { text: string; up: boolean } | null {
		if (!was) return now ? { text: 'new', up: true } : null;
		const pct = Math.round(((now - was) / was) * 100);
		return pct ? { text: `${pct > 0 ? '+' : ''}${n(pct)}%`, up: pct > 0 } : null;
	}

	/** A window that has not finished is "so far". */
	let running = $derived(scope.range === 'this_year' || scope.range === String(new Date().getFullYear()));
	let before = $derived(windowBefore(scope.range));
	let compared = $derived(
		`Changes compare ${scope.range === 'd7' || scope.range === 'last30' ? `the ${windowTitle(scope.range).toLowerCase()}` : windowTitle(scope.range)}${running ? ' so far' : ''} with ${before}.`
	);
	function busiest(d: StatsOverview): string {
		const top = d.bars.reduce((a, b) => (b.plays > a.plays ? b : a), d.bars[0]);
		if (!top?.plays) return '';
		const name = d.bar === 'day' ? longDay(top.key, false) : d.bar === 'month' ? longMonth(top.key, false) : top.key;
		return `${name} was the busiest ${d.bar}, with ${s(top.plays, 'play')}.`;
	}
	/** The window in days, for Top Charts, which takes dates. */
	let days = $derived.by((): [string, string] | null => {
		const r = scope.range === 'this_year' ? String(new Date().getFullYear()) : scope.range;
		const week = r.match(/^(\d{4})-W(\d{2})$/);
		if (week) {
			// Week 1 is the one with 4 January in it.
			const fourth = `${week[1]}-01-04`;
			const monday = addDays(fourth, -((parseKey(fourth).getUTCDay() + 6) % 7) + (Number(week[2]) - 1) * 7);
			return [monday, addDays(monday, 6)];
		}
		if (/^\d{4}$/.test(r)) return [`${r}-01-01`, `${r}-12-31`];
		if (/^\d{4}-\d{2}$/.test(r)) {
			const next = addDays(`${r}-28`, 4).slice(0, 7);
			return [`${r}-01`, addDays(`${next}-01`, -1)];
		}
		return null;
	});
	const chart = (list: 'artists' | 'albums' | 'tracks') => scope.charts(list, metric, days?.[0], days?.[1]);
	const line = (i: StatItem) => (i.artist ? `${i.name} by ${i.artist}` : i.name);
</script>

{#snippet trend(title: string, rows: StatTrend[])}
	<section>
		<h3 class="s-h3">{title}</h3>
		{#if rows.length}
			<div class="s-scroll">
				<table class="s-table">
					<thead><tr><th>Artist</th><th class="n">{cap(before)}</th><th class="n">{windowTitle(scope.range)}</th><th class="n">Change</th></tr></thead>
					<tbody>
						{#each rows as r}
							{@const c = r.change_pct === null ? null : `${r.change_pct > 0 ? '+' : ''}${n(r.change_pct)}%`}
							<tr>
								<th scope="row" class="who"><Name item={r} kind="artist" /></th>
								<td class="n s-mu">{n(r.previous)}</td>
								<td class="n">{n(r.plays)}</td>
								<td class="n s-b {r.plays > r.previous ? 's-up' : 's-down'}">{c ?? 'new'}</td>
							</tr>
						{/each}
					</tbody>
				</table>
			</div>
		{:else}<p class="s-mu">Nobody {windowPhrase(scope.range)}.</p>{/if}
	</section>
{/snippet}

<Loads of={answer}>
	{#snippet children(d)}
		{#if !d.totals.plays}
			<p class="s-mu empty">
				{scope.filtered ? 'Nothing here matches the filter.' : `Nothing was played ${windowPhrase(scope.range)}.`}
				{#if scope.range !== 'all'}<button class="s-link" onclick={() => scope.set({ range: 'all' })}>Look at all time</button>{/if}
			</p>
		{:else}
			<section aria-label="Totals">
				<div class="totals">
					{#each TOTALS as [key, word]}
						{@const c = d.previous ? change(d.totals[key], d.previous[key]) : null}
						<div>
							<div class="s-big s-num">{n(key === 'hours' ? Math.round(d.totals.hours) : d.totals[key])}</div>
							<div>{word}{#if c}<span class="s-b s-num change {c.up ? 's-up' : 's-down'}">{c.text}</span>{/if}</div>
						</div>
					{/each}
				</div>
				<p class="s-mu s-sm under">
					{#if d.previous}{compared}{/if}
					Hours count only the listens with a known length, so the real total can be higher.
				</p>
			</section>

			<section class="s-sec">
				<div class="s-head">
					<div><h2>When you listened</h2><p class="s-mu">{busiest(d)}</p></div>
					{#if d.previous}
						<div class="s-key">
							<span><i style="background:var(--td-accent)"></i>{windowTitle(scope.range)}</span>
							<span><i style="background:var(--td-track)"></i>{cap(before)}</span>
						</div>
					{/if}
				</div>
				<PlaysBars bars={d.bars} unit={d.bar} {before} />
			</section>

			<div class="s-sec rank">
				<span class="s-mu">Rank by</span>
				<Seg options={[{ k: 'plays', label: 'Plays' }, { k: 'hours', label: 'Hours' }]} bind:value={metric} label="Rank by" />
			</div>
			<div class="s-g2 tops">
				{#each TOPS as t}
					{@const rows = metric === 'plays' ? d[t.list].by_plays : d[t.list].by_hours}
					{@const most = Math.max(...rows.map((r) => r[metric]), 0.1)}
					<section>
						<div class="s-head top"><h2>Top {t.list}</h2><a class="s-link" href={chart(t.list)}>Full chart</a></div>
						<p class="s-mu s-num hours">{s(Math.round(d.totals.hours), 'hour')} across {s(d.totals[t.list], t.kind)}</p>
						<ol class="s-list">
							{#each rows as r}
								<ItemRow item={r} kind={t.kind} bar={r[metric] / most}>
									{#if metric === 'plays'}
										<span class="s-mu s-sm s-num fig">{r.hours ? `${n(r.hours)} h` : ''}</span><span class="s-b s-num fig">{s(r.plays, 'play')}</span>
									{:else}
										<span class="s-mu s-sm s-num fig">{s(r.plays, 'play')}</span><span class="s-b s-num fig">{n(r.hours)} h</span>
									{/if}
								</ItemRow>
							{:else}<li class="s-mu">None of these has {metric === 'hours' ? 'a known length' : 'one named'}.</li>{/each}
						</ol>
					</section>
				{/each}
				<section>
					<div class="s-head top"><h2>Top genres</h2><a class="s-link" href="/stats/sound{scope.query}">All genres</a></div>
					<p class="s-mu hours">{s(d.genre_total, 'genre')} played. A play can carry several.</p>
					<ol class="s-list">
						{#each d.genres as g}
							<li class="s-row">
								<div class="s-grow"><span class="s-cut s-b">{g.name}</span>
									<div class="s-bar"><i style="width:{Math.max(1, (g.plays / d.genres[0].plays) * 100)}%"></i></div></div>
								<span class="s-b s-num fig">{s(g.plays, 'play')}</span>
							</li>
						{:else}<li class="s-mu">Genres fill in as MusicBrainz and your sources name them.</li>{/each}
					</ol>
				</section>
			</div>

			{#if d.previous && (d.rising.length || d.falling.length)}
				<section class="s-sec">
					<div class="s-head"><div>
						<h2>Rising and falling</h2>
						<p class="s-mu">Plays {windowPhrase(scope.range)} against {before}. Artists with fewer than five plays in both are left out.</p>
					</div></div>
					<div class="s-g2">{@render trend('Rising', d.rising)}{@render trend('Falling', d.falling)}</div>
				</section>
			{/if}

			{#if d.climbers.top.length}
				<section class="s-sec">
					<div class="s-head"><div>
						<h2>Biggest climbers</h2>
						<p class="s-mu">Who gained the most places in your all-time ranking {windowPhrase(d.climbers.range)}. Artists with fewer than five plays in that time are left out.</p>
					</div></div>
					<div class="s-scroll climbers">
						<table class="s-table">
							<thead><tr><th>Artist</th><th class="n">Before</th><th class="n">After</th><th class="n">Places gained</th></tr></thead>
							<tbody>
								{#each d.climbers.top as c}
									<tr>
										<th scope="row" class="who"><Name item={c} kind="artist" /></th>
										<td class="n s-mu">#{n(c.previous)}</td>
										<td class="n">#{n(c.rank)}</td>
										<td class="n s-b s-up">+{n(c.gained)}</td>
									</tr>
								{/each}
							</tbody>
						</table>
					</div>
				</section>
			{/if}

			{@const r = d.rhythm}
			{@const f = d.fresh}
			{@const l = d.library}
			<section class="s-sec">
				<div class="s-head"><h2>The rest of the numbers</h2></div>
				<div class="s-g3">
					<section>
						<h3 class="s-h3">Rhythm</h3>
						<dl class="s-facts">
							<div><dt>A day, on average</dt><dd>{r.per_day < 10 ? r.per_day.toLocaleString() : n(Math.round(r.per_day))} plays</dd></div>
							{#if r.busiest_day}<div><dt>Busiest day</dt><dd>{s(r.busiest_day.plays, 'play')}<span>{longDay(r.busiest_day.day)}</span></dd></div>{/if}
							{#if r.busiest_week}<div><dt>Busiest week</dt><dd>{s(r.busiest_week.plays, 'play')}<span>{span(r.busiest_week.from, r.busiest_week.to)}</span></dd></div>{/if}
							{#if r.longest_streak}<div><dt>Longest streak</dt><dd>{s(r.longest_streak.days, 'day')}<span>to {longDay(r.longest_streak.to)}</span></dd></div>{/if}
							<div><dt>Current streak</dt><dd>{r.current_streak ? s(r.current_streak.days, 'day') : 'None'}<span>{r.current_streak ? `since ${longDay(r.current_streak.from)}` : 'no listen today or yesterday'}</span></dd></div>
							{#if r.peak_hour !== null}<div><dt>Peak hour</dt><dd>{hourSpan(r.peak_hour)}<span>{s(r.peak_hour_plays, 'play')}</span></dd></div>{/if}
						</dl>
					</section>
					<section>
						<h3 class="s-h3">Old and new</h3>
						<dl class="s-facts">
							<div><dt>Heard before</dt><dd>{part(f.repeats, d.totals.plays)}%<span>of plays repeat a track</span></dd></div>
							<div><dt>First plays</dt><dd>{s(f.first_plays, 'track')}<span>played for the first time</span></dd></div>
							<div><dt>New artists</dt><dd>{n(f.new_artists)}<span>{part(f.new_artists, d.totals.artists)}% of everyone you played</span></dd></div>
							{#if f.new_artists}<div><dt>Went back to</dt><dd>{part(f.went_back, f.new_artists)}%<span>of new artists, on another day</span></dd></div>{/if}
							<div><dt>Different tracks</dt><dd>{n(Math.round((d.totals.tracks / d.totals.plays) * 100))}<span>per 100 listens</span></dd></div>
							<div><dt>Different albums</dt><dd>{n(Math.round((d.totals.albums / d.totals.plays) * 100))}<span>per 100 listens</span></dd></div>
						</dl>
					</section>
					<section>
						<h3 class="s-h3">Library and sound</h3>
						<dl class="s-facts">
							{#if l.first_listen}<div><dt>Listening since</dt><dd>{onDay(l.first_listen)}<span>{lasting((Date.now() / 1000 - l.first_listen) / 86400)}</span></dd></div>{/if}
							<div><dt>Loved</dt><dd><a class="s-name" href="/loved">{n(l.loves)}</a><span>tracks, albums and artists</span></dd></div>
							<div><dt>Skipped</dt><dd>{n(l.skipped)}<span>{((l.skipped / (l.skipped + d.totals.plays)) * 100).toFixed(1)}% of everything played</span></dd></div>
							<div><dt>Lossless or DSD</dt><dd>{l.format_known ? n(l.lossless) : 'Unknown'}<span>{l.format_known ? `of the ${n(l.format_known)} with a known format` : 'no source here reports a format'}</span></dd></div>
							{#if l.longest}<div><dt>Longest track</dt><dd>{formatDuration(l.longest.seconds)}<span><Name item={{ ...l.longest, name: line(l.longest) }} kind="track" /></span></dd></div>{/if}
							{#if l.shortest}<div><dt>Shortest track</dt><dd>{formatDuration(l.shortest.seconds)}<span><Name item={{ ...l.shortest, name: line(l.shortest) }} kind="track" /></span></dd></div>{/if}
						</dl>
					</section>
				</div>
			</section>

			{@const c = d.closer}
			<section class="s-sec">
				<div class="s-head"><h2>Look closer</h2></div>
				<ul class="s-list closer">
					<li class="s-row more"><a class="s-name s-h3" href="/stats/discovery{scope.query}">Discovery</a><span>
						{f.new_artists ? `${s(f.new_artists, 'artist')} ${f.new_artists === 1 ? 'was' : 'were'} new to you${c.biggest_new ? `, and ${c.biggest_new.name} became the biggest of them` : ''}.` : 'What was new to you, year by year, and whether it stayed.'}</span></li>
					<li class="s-row more"><a class="s-name s-h3" href="/stats/returning{scope.query}">Returning</a><span>
						{c.back ? `${c.back.name} came back in ${inMonth(c.back.returned)} after ${s(c.back.days, 'day')} away.` : 'Who you play every year, and who came back after one away.'}</span></li>
					<li class="s-row more"><a class="s-name s-h3" href="/stats/calendar{scope.query}">Calendar</a><span>
						{c.milestone ? `Play number ${n(c.milestone.play)} was ${line(c.milestone)}, on ${onDay(c.milestone.at)}.` : 'Every day, and the same date in earlier years.'}</span></li>
					<li class="s-row more"><a class="s-name s-h3" href="/stats/eras{scope.query}">Eras</a><span>
						{c.era ? `${c.era.pct}% of what you played came out ${c.era.name.startsWith('Before') ? c.era.name.toLowerCase() : `in the ${c.era.name}`}.` : 'When your music came out.'}</span></li>
					<li class="s-row more"><a class="s-name s-h3" href="/stats/sound{scope.query}">Sound</a><span>
						{d.genres[0] ? `${cap(d.genres[0].name)} leads, among ${s(d.genre_total, 'genre')}.` : 'Genres, languages, formats and services.'}</span></li>
				</ul>
			</section>
		{/if}
	{/snippet}
</Loads>

<style>
	.empty { padding: 30px 0; display: flex; gap: 14px; flex-wrap: wrap; }
	.totals { display: flex; flex-wrap: wrap; gap: 22px 52px; align-items: flex-end; }
	.change { margin-left: 6px; }
	.under { margin: 12px 0 0; }
	.rank { display: flex; align-items: center; gap: 12px; }
	.tops { margin-top: 26px; }
	.top { margin-bottom: 6px; }
	.hours { margin: 0 0 8px; }
	.fig { flex: none; text-align: right; }
	.who { max-width: 190px; }
	.climbers { max-width: 720px; }
	.climbers .who { max-width: 340px; }
	.s-table .n { padding-left: 8px; }
	.more { gap: 20px; align-items: baseline; }
	.closer { border-block: 1px solid var(--td-border); }
	.more { padding: 12px 0; }
	.more a { flex: none; width: 138px; margin: 0; }
	@media (max-width: 800px) {
		.totals { gap: 18px 34px; }
		.more a { width: 96px; }
		.who, .climbers .who { max-width: 130px; }
	}
</style>
