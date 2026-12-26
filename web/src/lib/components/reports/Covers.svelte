<script lang="ts">
	/** The same tapes as a wall of pictures, newest first: whoever was played
	 *  most. The picture opens the period and the name opens the artist (#215). */
	import type { ReportTape } from '#lib/api.js';
	import CoverArt from '#lib/components/CoverArt.svelte';
	import Name from '#lib/components/statistics/Name.svelte';
	import { longMonth, parseKey, reportTitle, shortMonth } from '#lib/dates.js';

	interface Props {
		tapes: ReportTape[];
		years: ReportTape[];
		unit: 'month' | 'week';
	}
	let { tapes, years, unit }: Props = $props();
	const n = (x: number) => x.toLocaleString();
	/** A week belongs to its ISO year, so the last days of December can be in the next. */
	let shelves = $derived([...new Set(tapes.map((t) => t.key.slice(0, 4)))].reverse().map((key) => ({
		key, year: years.find((y) => y.key === key),
		tapes: tapes.filter((t) => t.key.startsWith(key)).reverse()
	})));
	const when = (t: ReportTape) => (unit === 'month' ? longMonth(t.key, false) : `${parseKey(t.start).getUTCDate()} ${shortMonth(t.start)}`);
</script>

{#each shelves as s (s.key)}
	<section>
		<div class="s-head">
			<div class="title"><h2>{s.key}</h2>
				{#if s.year}<span class="s-mu">{n(s.year.plays)} {s.year.plays === 1 ? 'play' : 'plays'}{#if s.year.hours >= 1}, {n(Math.round(s.year.hours))} hours{/if}{#if s.year.top}, mostly {s.year.top.name}{/if}</span>{/if}</div>
			{#if s.year}<a class="s-link" href="/reports/{s.key}">Read {s.key} as one chapter</a>{/if}
		</div>
		<ol class="s-list wall">
			{#each s.tapes as t (t.key)}
				<li class="jc">
					<a href="/reports/{t.key}" class="pic" aria-label="Read {reportTitle(t.key, t.start)}">
						<CoverArt url={t.top?.image_url} seed={t.top?.name ?? '?'} size={150} radius={0} />
					</a>
					<div class="spine t-{t.family}">
						<div class="line"><b>{when(t)}</b><span class="s-num">{n(t.plays)}</span></div>
						{#if t.top}<Name item={t.top} kind="artist" />{/if}
					</div>
				</li>
			{/each}
		</ol>
	</section>
{/each}

<style>
	section { margin-top: 28px; }
	section + section { margin-top: 48px; }
	.title { display: flex; align-items: baseline; gap: 4px 18px; flex-wrap: wrap; }
	.title h2 { font-size: 28px; }
	.wall { display: grid; grid-template-columns: repeat(auto-fill, minmax(150px, 1fr)); gap: 18px 16px; }
	.jc { border-radius: 7px; overflow: hidden; background: var(--td-label); color: var(--td-label-ink); box-shadow: 0 1px 0 rgb(32 30 29 / .25); min-width: 0; }
	.pic { display: block; aspect-ratio: 1; }
	.pic > :global(*) { width: 100% !important; height: 100% !important; }
	.pic:focus-visible { outline: 3px solid var(--td-accent); outline-offset: -3px; }
	.spine { padding: 9px 11px 10px; border-top: 5px solid var(--family); line-height: 1.3; font-size: 14px; }
	.spine :global(.s-name) { color: inherit; font-size: 14px; }
	.line { display: flex; justify-content: space-between; gap: 8px; font-size: 13px; }
	.t-french { --family: var(--td-tape-french); }
	.t-pop { --family: var(--td-tape-pop); }
	.t-tamil { --family: var(--td-tape-tamil); }
	.t-rock { --family: var(--td-tape-rock); }
	.t-other { --family: var(--td-tape-other); }
	@media (max-width: 800px) { .wall { grid-template-columns: repeat(2, minmax(0, 1fr)); gap: 14px 12px; } }
</style>
