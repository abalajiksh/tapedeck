<script lang="ts">
	/** The tapes as spines: a shelf a year, or a quarter of weeks, newest shelf
	 *  first and read downwards. Arrow keys walk them. */
	import { tick } from 'svelte';
	import type { ReportTape } from '#lib/api.js';
	import { addDays, MONTHS, parseKey, shortMonth, weekStart } from '#lib/dates.js';
	import { thickness } from '#lib/rack.js';

	interface Props {
		tapes: ReportTape[];
		years: ReportTape[];
		unit: 'month' | 'week';
		chosen: string;
		/** Tapes of any other family fade. */
		family: string;
		onpick: (key: string) => void;
	}
	let { tapes, years, unit, chosen, family, onpick }: Props = $props();

	interface Slot { key: string; when: string; tape?: ReportTape }
	interface Row { title: string; year: string; plays: number; slots: Slot[] }

	const weekday = (day: string) => `${parseKey(day).getUTCDate()} ${shortMonth(day)}`;
	/** A 53rd week is the year's own when its Thursday is. */
	const weeksIn = (year: string) => (addDays(weekStart(`${year}-W53`), 3).startsWith(year) ? 53 : 52);
	let byKey = $derived(new Map(tapes.map((t) => [t.key, t])));
	let shelves = $derived.by((): Row[] => {
		if (unit === 'month') {
			return years.toReversed().map((y) => ({
				title: y.key, year: y.key, plays: y.plays,
				slots: MONTHS.map((when, m) => {
					const key = `${y.key}-${String(m + 1).padStart(2, '0')}`;
					return { key, when, tape: byKey.get(key) };
				})
			}));
		}
		const out: Row[] = [];
		const seen = new Set(tapes.map((t) => t.key.slice(0, 4)));
		for (const year of [...seen].sort().reverse()) {
			const last = weeksIn(year);
			for (let q = 3; q >= 0; q--) {
				const slots = Array.from({ length: q === 3 ? last - 39 : 13 }, (_, i) => {
					const key = `${year}-W${String(q * 13 + i + 1).padStart(2, '0')}`;
					return { key, when: weekday(weekStart(key)), tape: byKey.get(key) };
				});
				if (!slots.some((s) => s.tape)) continue;
				out.push({
					title: `${MONTHS[q * 3]} to ${MONTHS[q * 3 + 2]} ${year}`, year,
					plays: slots.reduce((n, s) => n + (s.tape?.plays ?? 0), 0), slots
				});
			}
		}
		return out;
	});
	let most = $derived(Math.max(1, ...tapes.map((t) => t.plays)));
	let least = $derived(Math.min(...tapes.map((t) => t.plays)));

	let wall = $state<HTMLDivElement>();
	async function keyed(e: KeyboardEvent, s: number, i: number) {
		// Down and up run on into the next month, which is on the shelf before.
		const all = shelves.map((x) => x.slots.map((t) => t.tape?.key));
		let to: string | undefined;
		if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
			const at = tapes.findIndex((t) => t.key === all[s][i]);
			to = tapes[at + (e.key === 'ArrowDown' ? 1 : -1)]?.key;
		} else if (e.key === 'ArrowLeft' || e.key === 'ArrowRight') {
			const by = e.key === 'ArrowRight' ? 1 : -1;
			for (let c = s + by; c >= 0 && c < all.length && !to; c += by) to = all[c][i];
		} else return;
		e.preventDefault();
		if (!to) return;
		onpick(to);
		await tick();
		wall?.querySelector<HTMLElement>(`[data-key="${to}"]`)?.focus();
	}
</script>

<div class="wall" bind:this={wall} role="group" aria-label={unit === 'month' ? 'Months' : 'Weeks'}>
	<div class="run">
		{#each shelves as s, si (s.title)}
			<section class="shelf" class:weeks={unit === 'week'}>
				<div class="head">
					{#if unit === 'month'}<h2><a href="/reports/{s.year}" title="Read {s.year} as one chapter">{s.title}</a></h2>{:else}<h2>{s.title}</h2>{/if}
					<span class="s-mu s-sm">{s.plays.toLocaleString()}{unit === 'month' ? ' plays' : ''}</span>
				</div>
				{#each s.slots as x, i (x.key)}
					<div class="slot">
						{#if x.tape}
							{@const t = x.tape}
							<button class="tape t-{t.family}" class:out={chosen === t.key} class:dim={family !== '' && family !== t.family}
								style="height:{thickness(t.plays, least, most)}px" data-key={t.key}
								aria-pressed={chosen === t.key} tabindex={chosen === t.key ? 0 : -1}
								aria-label="{x.when}: {t.top?.name ?? 'nobody credited'}, {t.plays.toLocaleString()} {t.plays === 1 ? 'play' : 'plays'}"
								onclick={() => onpick(t.key)} onkeydown={(e) => keyed(e, si, i)}>
								<span class="dot"></span>
								<span class="label"><span class="when">{x.when}</span><span class="s-cut">{t.top?.name ?? ''}</span></span>
							</button>
						{:else}
							<span class="blank" title="Nothing played">{x.when}</span>
						{/if}
					</div>
				{/each}
			</section>
		{/each}
	</div>
</div>
<div class="foot">
	<span>{unit === 'month' ? 'One shelf per year. Read across to compare the same month.' : 'One shelf per quarter, by the Monday each week starts on.'}</span>
	<span class="legend">Thicker spine, more plays<i style="height:5px"></i><i style="height:9px"></i><i style="height:14px"></i></span>
</div>

<style>
	.wall {
		overflow-x: auto; border-radius: 30px; background: var(--td-wall); padding: 16px; scroll-padding: 16px;
		scroll-snap-type: x proximity; box-shadow: inset 0 2px 8px rgb(46 43 37 / .18);
	}
	.run { display: flex; gap: 14px; width: max-content; }
	.shelf { width: 214px; box-sizing: border-box; background: var(--td-shelf); border-radius: 22px; padding: 12px 10px; scroll-snap-align: start; }
	.head { display: flex; align-items: baseline; justify-content: space-between; gap: 8px; padding: 0 6px 6px; white-space: nowrap; }
	h2 { font: 400 17px/1.3 'Caprasimo', serif; margin: 0; }
	.weeks h2 { font-size: 15px; }
	h2 a { color: inherit; text-decoration: none; }
	h2 a:hover { color: var(--td-link); text-decoration: underline; }
	.slot { height: 41px; display: flex; align-items: center; }
	.weeks .slot { height: 39px; }
	.tape {
		position: relative; display: flex; align-items: center; gap: 6px; width: 100%; box-sizing: border-box; padding: 3px 6px 3px 5px;
		border: 0; border-radius: 8px; cursor: pointer; font: 700 12px/1.3 'Figtree', sans-serif; box-shadow: 0 1px 0 rgb(0 0 0 / .25);
		transition: transform .18s ease, opacity .18s ease;
	}
	.tape:hover { transform: translateX(5px); }
	.tape.dim { opacity: .28; }
	.tape.out { transform: translateX(13px); z-index: 1; opacity: 1; outline: 2px solid var(--td-text); outline-offset: 2px; box-shadow: 0 8px 16px rgb(46 43 37 / .35); }
	.tape:focus-visible { outline: 3px solid var(--td-accent); outline-offset: 2px; }
	.t-french { background: var(--td-tape-french); }
	.t-pop { background: var(--td-tape-pop); }
	.t-tamil { background: var(--td-tape-tamil); }
	.t-rock { background: var(--td-tape-rock); }
	.t-other { background: var(--td-tape-other); }
	.dot { width: 8px; height: 8px; flex: none; border-radius: 50%; background: color-mix(in srgb, var(--td-label) 60%, transparent); }
	.label {
		flex: 1; min-width: 0; height: 100%; display: flex; align-items: center; gap: 7px; border-radius: 5px; padding: 0 7px;
		background: var(--td-label); color: var(--td-label-ink); text-align: left;
	}
	.when { flex: none; min-width: 27px; font-weight: 500; opacity: .75; }
	.weeks .when { min-width: 41px; }
	.blank {
		width: 100%; height: 24px; box-sizing: border-box; border-radius: 8px; padding-left: 26px; font-size: 12px; line-height: 22px;
		color: var(--td-muted); border: 1px dashed color-mix(in srgb, var(--td-muted) 50%, transparent);
	}
	.foot { display: flex; align-items: center; justify-content: space-between; gap: 6px 18px; flex-wrap: wrap; padding: 12px 8px 0; font-size: 13px; color: var(--td-muted); }
	.legend { display: inline-flex; align-items: center; gap: 5px; }
	.legend i { width: 22px; border-radius: 3px; background: var(--td-muted); }
	@media (prefers-reduced-motion: reduce) { .tape { transition: none; } }
</style>
