<script lang="ts">
	import { page } from '$app/state';
	import { api, type StatKind, type StatPlayed, type StatsCalendar } from '#lib/api.js';
	import CoverArt from '#lib/components/CoverArt.svelte';
	import Seg from '#lib/components/insights/Seg.svelte';
	import SessionsCard from '#lib/components/sessions/SessionsCard.svelte';
	import ItemRow from '#lib/components/statistics/ItemRow.svelte';
	import Loads from '#lib/components/statistics/Loads.svelte';
	import Name from '#lib/components/statistics/Name.svelte';
	import YearDays from '#lib/components/statistics/YearDays.svelte';
	import { addDays, daysBetween, hourSpan, longDay, onDay, today, WEEKDAYS, weekday } from '#lib/dates.js';
	import { load, scope } from '#lib/statistics.svelte.js';
	import { syncUrl } from '#lib/url.js';

	const answer = load(() => [scope.service, scope.player, scope.heard].join('|'), () => api.getStatsCalendar(scope.range, scope.src));
	const n = (x: number) => x.toLocaleString();
	const now = today();

	/** The years drawn: the one the window is in, or every one on All time. */
	let first = $derived(answer.data?.first_day ?? '');
	let years = $derived.by(() => {
		const last = Number(now.slice(0, 4));
		if (!first) return [];
		if (scope.range !== 'all') return [Math.max(Number(first.slice(0, 4)), Number(scope.range.match(/^\d{4}/)?.[0] ?? last))];
		return Array.from({ length: last - Number(first.slice(0, 4)) + 1 }, (_, i) => last - i);
	});
	const playsOn = (day: string): number | null => {
		if (!answer.data || !first || day < first || day > now) return null;
		return answer.data.daily[daysBetween(first, day)] ?? 0;
	};
	let shown = $derived.by(() => {
		const out: { day: string; n: number }[] = [];
		(answer.data?.daily ?? []).forEach((x, i) => {
			const day = addDays(first, i);
			if (years.includes(Number(day.slice(0, 4)))) out.push({ day, n: x });
		});
		return out;
	});
	let heard = $derived(shown.filter((d) => d.n > 0));
	/** A round number about one day in ten reaches. */
	let top = $derived.by(() => {
		const all = heard.map((d) => d.n).sort((a, b) => a - b);
		const at = all[Math.floor(all.length * 0.9)] ?? 4;
		const ten = 10 ** Math.floor(Math.log10(Math.max(1, at)));
		return Math.max(4, [5, 2.5, 2, 1].map((f) => f * ten).find((x) => x <= at) ?? at);
	});
	let busiest = $derived(heard.reduce((a, d) => (d.n > a.n ? d : a), { day: '', n: 0 }).day);

	const DAY = /^\d{4}-\d{2}-\d{2}$/;
	let asked = $derived(page.url.searchParams.get('day') ?? '');
	let chosen = $derived(DAY.test(asked) && years.includes(Number(asked.slice(0, 4))) ? asked : busiest);
	function pick(day: string) {
		const q = new URLSearchParams(page.url.search);
		q.set('day', day);
		syncUrl(`${page.url.pathname}?${q}`);
	}
	const day = load(() => `${scope.key}|${chosen}`, async () => (chosen ? api.getStatsDay(chosen, scope.src) : null));

	let that = $state(now);
	const onThis = load(() => `${scope.key}|${that}`, () => api.getStatsDay(that, scope.src));

	/** History on one day, with the same filters. */
	const history = (d: string) => {
		const q = new URLSearchParams({ from: d, to: d });
		if (scope.service) q.set('service', scope.service);
		if (scope.player) q.set('player', scope.player);
		if (scope.heard) q.set('heard', scope.heard);
		return `/history?${q}`;
	};
	const KIND: Record<string, string> = { artist: 'Artist', album: 'Album', track: 'Track' };
	/** Four of the day, the kinds taking turns. */
	const tiles = (e: { artists: StatPlayed[]; albums: StatPlayed[]; tracks: StatPlayed[] }) => {
		const lists: [StatKind, StatPlayed[]][] = [['artist', e.artists], ['album', e.albums], ['track', e.tracks]];
		const out: { kind: StatKind; item: StatPlayed }[] = [];
		for (let i = 0; out.length < 4 && i < 4; i++) for (const [kind, l] of lists) if (l[i] && out.length < 4) out.push({ kind, item: l[i] });
		return out;
	};

	let every = $state('');
	const scaleOf = (d: StatsCalendar) => d.milestones.find((m) => String(m.every) === every) ?? d.milestones[0];
	const clock = (h: number[][]) => {
		const peak = Math.max(...h.flat());
		if (!peak) return null;
		const byHour = Array.from({ length: 24 }, (_, i) => h.reduce((a, r) => a + r[i], 0));
		const most = byHour.indexOf(Math.max(...byHour));
		let least = { d: 0, h: 0, n: Infinity };
		h.forEach((r, d) => r.forEach((x, i) => { if (x < least.n) least = { d, h: i, n: x }; }));
		return { peak, most, least };
	};
	let sessions = $derived(scope.range === 'all' ? 'all' : scope.range === 'this_year' ? now.slice(0, 4) : scope.range === 'd7' || scope.range === 'last30' ? '90d' : scope.range);
	const plays = (x: number) => `${n(x)} ${x === 1 ? 'play' : 'plays'}`;
	const LONGDAYS = Array.from({ length: 7 }, (_, i) => weekday(addDays('2024-01-01', i)));
</script>

<Loads of={answer}>
	{#snippet children(d)}
		{#if !d.first_day}
			<p class="s-mu">{scope.filtered ? 'Nothing here matches the filter.' : 'Once you have played something, every day you listen shows up here.'}</p>
		{:else}
			<section>
				<div class="s-head"><div><h2>{years.length > 1 ? 'Every day' : `Every day of ${years[0]}`}</h2>
					<p class="s-mu">You listened on {n(heard.length)} of the {n(shown.length)} days{years.includes(Number(now.slice(0, 4))) ? ' so far' : ''}. Pick a day to see what played.</p></div>
					<div class="s-key heat"><span>No plays</span>{#each [0, 1, 2, 3, 4] as l}<i style="background:var(--td-heat-{l})"></i>{/each}<span>{n(top)} or more</span></div></div>
				{#each years as y (y)}
					{#if years.length > 1}<h3 class="s-h3 y">{y}</h3>{/if}
					<YearDays year={y} plays={playsOn} {top} {chosen} onpick={pick} />
				{/each}
				{#if chosen}
					<div class="s-card day">
						<Loads of={day} what="that day">
							{#snippet children(p)}
								{#if p}
									<div class="cols">
										<div><h3 class="s-h3 when">{longDay(p.day, years.length > 1)}</h3>
											<div class="h-display count">{n(p.plays)}</div>
											<p class="s-mu">{p.plays === 1 ? 'play' : 'plays'} on a {weekday(p.day)}{p.busiest ? ', your busiest day' : ''}</p>
											{#if p.plays}<a class="s-link" href={history(p.day)}>Open in History</a>{/if}</div>
										{#if p.plays}
											{#each [{ t: 'Most played artists', k: 'artist' as StatKind, l: p.artists }, { t: 'Most played tracks', k: 'track' as StatKind, l: p.tracks }] as side}
												<section><h4 class="s-b">{side.t}</h4><ol class="s-list">{#each side.l as r}<ItemRow item={r} kind={side.k}><span class="s-b s-num">{n(r.plays)}</span></ItemRow>{/each}</ol></section>
											{/each}
										{/if}
									</div>
								{/if}
							{/snippet}
						</Loads>
					</div>
				{/if}
			</section>

			<div class="s-sec s-g2">
				{#if d.milestones.length}
					{@const m = scaleOf(d)}
					<section>
						<div class="s-head"><div><h2>Milestones</h2><p class="s-mu">The play that got you to each one.</p></div>
							{#if d.milestones.length > 1}<Seg options={d.milestones.map((x, i) => ({ k: String(x.every), label: i ? n(x.every) : `Every ${n(x.every)}` }))} value={String(m.every)} onchange={(k) => (every = k)} label="How far apart" />{/if}</div>
						<ol class="s-list miles">
							<li><span class="h-display s-mu">{n(m.next)}</span><div class="s-grow"><div class="s-bar"><i style="width:{(1 - m.to_go / m.every) * 100}%"></i></div><span class="s-mu s-sm">{n(m.to_go)} {m.to_go === 1 ? 'play' : 'plays'} to go</span></div></li>
							{#each m.reached as r}
								<li><span class="h-display">{n(r.play)}</span><ItemRow item={r} kind="track" tag="div"><span class="s-mu s-sm s-num">{onDay(r.at)}</span></ItemRow></li>
							{/each}
						</ol>
					</section>
				{/if}
				<section>
					<div class="s-head"><div><h2>On this day</h2><p class="s-mu">{longDay(that, false)} in earlier years.</p></div>
						<div class="turn"><button class="btn btn-secondary" aria-label="The day before" onclick={() => (that = addDays(that, -1))}>‹</button><button class="btn btn-secondary" aria-label="The day after" disabled={that >= now} onclick={() => (that = addDays(that, 1))}>›</button></div></div>
					<Loads of={onThis} what="that day">
						{#snippet children(o)}
							{#each o.earlier as e (e.year)}
								<div class="past">
									<div class="side"><span class="h-display">{e.year}</span>{#if e.plays}<a class="s-link" href={history(`${e.year}${that.slice(4)}`)}>{plays(e.plays)}</a>{:else}<span class="s-mu">Nothing played</span>{/if}</div>
									{#if e.plays > 0 && e.plays < 4}
										<ol class="s-list">{#each e.tracks as t}<ItemRow item={t} kind="track" />{/each}</ol>
									{:else if e.plays}
										<div class="tiles">{#each tiles(e) as t}
											<div class="tile"><div class="pic" class:round={t.kind === 'artist'}><CoverArt url={t.item.image_url} seed={t.item.name} size={110} radius={0} /></div>
												<div class="s-b s-sm"><Name item={t.item} kind={t.kind} /></div><div class="s-mu s-sm">{KIND[t.kind]}, {plays(t.item.plays)}</div></div>
										{/each}</div>
									{/if}
								</div>
							{:else}<p class="s-mu">There is no earlier year to look back on yet.</p>{/each}
						{/snippet}
					</Loads>
				</section>
			</div>

			{#if clock(d.hours)}
				{@const c = clock(d.hours)!}
				<section class="s-sec">
					<div class="s-head"><div><h2>Hours of the week</h2><p class="s-mu">Most often from {hourSpan(c.most)}, and least on a {LONGDAYS[c.least.d]} from {hourSpan(c.least.h)}.</p></div></div>
					<div class="clock" role="img" aria-label="Plays by weekday and hour; the busiest hour is {hourSpan(c.most)}">
						{#each d.hours as row, i}
							<span class="s-sm s-mu">{WEEKDAYS[i]}</span>
							{#each row as x, h}<i title="{LONGDAYS[i]}, {hourSpan(h)}: {plays(x)}" style="background:color-mix(in srgb, var(--td-heat-3) {Math.round((x / c.peak) * 100)}%, var(--td-heat-0))"></i>{/each}
						{/each}
						<span></span>{#each [0, 6, 12, 18] as h}<span class="s-sm s-mu at">{h}</span>{/each}
					</div>
				</section>
			{/if}
		{/if}
	{/snippet}
</Loads>

{#if answer.data?.first_day}
	<section class="s-sec"><div class="s-head"><h2>Sessions</h2></div><SessionsCard range={sessions} /></section>
{/if}

<style>
	.heat { gap: 6px; }
	.heat i { width: 14px; height: 14px; margin: 0; }
	.y { margin: 26px 0 10px; }
	.day { padding: 22px 24px; margin-top: 26px; min-height: 150px; }
	.cols { display: grid; grid-template-columns: minmax(0, 1fr) minmax(0, 1.6fr) minmax(0, 1.6fr); gap: 20px 44px; }
	.cols p { margin: 4px 0 12px; }
	.when { margin: 0; font-size: 21px; line-height: 1.15; }
	.count { font-size: 38px; line-height: 1; margin-top: 12px; }
	h4 { margin: 0 0 4px; font-size: 15px; }
	.miles li { display: grid; grid-template-columns: 86px minmax(0, 1fr); align-items: center; border-top: 1px solid var(--td-border); min-height: 62px; font-size: 19px; }
	.miles li:first-child { border-top: 0; }
	.miles li > :global(:last-child) { font-size: 15px; border: 0; }
	.miles .s-sm { display: block; margin-top: 6px; }
	.miles :global(.s-row > .s-sm) { margin: 0; white-space: nowrap; }
	.turn { display: flex; gap: 6px; }
	.turn button { width: 40px; height: 40px; padding: 0; font-size: 18px; }
	.past { border-top: 1px solid var(--td-border); padding: 14px 0; }
	.side { display: flex; justify-content: space-between; align-items: baseline; font-size: 19px; }
	.side > :last-child { font-size: 14px; }
	.tiles { display: grid; grid-template-columns: repeat(4, minmax(0, 1fr)); gap: 12px; margin-top: 10px; }
	.tile { min-width: 0; }
	.pic { aspect-ratio: 1; border-radius: 10px; overflow: hidden; margin-bottom: 8px; }
	.pic.round { border-radius: 50%; }
	.pic :global(> *) { width: 100% !important; height: 100% !important; }
	.clock { display: grid; grid-template-columns: 40px repeat(24, minmax(0, 1fr)); gap: 3px; align-items: center; }
	.clock i { height: 26px; border-radius: 4px; }
	.at { grid-column: span 6; }
	@media (max-width: 800px) {
		.cols { grid-template-columns: minmax(0, 1fr); }
		.day { padding: 18px; }
		.miles li { grid-template-columns: 72px minmax(0, 1fr); font-size: 17px; }
		.clock { grid-template-columns: 34px repeat(24, minmax(0, 1fr)); gap: 1px; }
		.clock i { border-radius: 2px; }
	}
</style>
