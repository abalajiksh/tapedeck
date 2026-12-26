<script lang="ts">
	/** One year, a square a day: a column a week, Monday at the top, with a gap
	 *  between months. On a phone the months wrap, so a square stays big enough
	 *  to press. */
	import { longDay, MONTHS, parseKey } from '#lib/dates.js';

	interface Props {
		year: number;
		/** Plays on a day, or null for one that has not been, or was before the first listen. */
		plays: (day: string) => number | null;
		/** Plays from which a day is the darkest. */
		top: number;
		chosen: string;
		onpick: (day: string) => void;
	}
	let { year, plays, top, chosen, onpick }: Props = $props();

	const level = (n: number) => (n <= 0 ? 0 : n >= top ? 4 : Math.min(3, 1 + Math.floor((n / top) * 3)));
	let months = $derived(MONTHS.map((name, m) => {
		const pad = String(m + 1).padStart(2, '0');
		const count = new Date(Date.UTC(year, m + 1, 0)).getUTCDate();
		const lead = (parseKey(`${year}-${pad}-01`).getUTCDay() + 6) % 7;
		return {
			name, lead, weeks: Math.ceil((lead + count) / 7),
			days: Array.from({ length: count }, (_, d) => {
				const day = `${year}-${pad}-${String(d + 1).padStart(2, '0')}`;
				return { day, n: plays(day) };
			})
		};
	}));
</script>

<div class="year">
	{#each months as m}
		<div class="month" style="flex:{m.weeks} 0 0">
			<div class="s-mu name">{m.name}</div>
			<div class="days" style="--w:{m.weeks}">
				{#each m.days as d, i}
					{#if d.n === null}<i class="none" style={i ? '' : `grid-row:${m.lead + 1}`}></i>
					{:else}<button class="l{level(d.n)}" class:on={d.day === chosen} style={i ? '' : `grid-row:${m.lead + 1}`} aria-pressed={d.day === chosen}
						title="{longDay(d.day)}: {d.n.toLocaleString()} plays" aria-label="{longDay(d.day)}, {d.n.toLocaleString()} plays" onclick={() => onpick(d.day)}></button>{/if}
				{/each}
			</div>
		</div>
	{/each}
</div>

<style>
	.year { display: flex; gap: 12px; }
	.month { min-width: 0; }
	.name { font-size: 12px; margin-bottom: 7px; }
	.days { display: grid; grid-template: repeat(7, auto) / repeat(var(--w), minmax(0, 1fr)); grid-auto-flow: column; gap: 3px; }
	button, .none { display: block; width: 100%; aspect-ratio: 1; padding: 0; border: 0; border-radius: 3px; }
	button { cursor: pointer; }
	.none { border: 1px solid color-mix(in srgb, var(--td-border) 60%, transparent); }
	.l0 { background: var(--td-heat-0); } .l1 { background: var(--td-heat-1); } .l2 { background: var(--td-heat-2); }
	.l3 { background: var(--td-heat-3); } .l4 { background: var(--td-heat-4); }
	button:hover, .on { outline: 2px solid var(--td-text); outline-offset: 1px; }
	@media (max-width: 800px) {
		.year { display: grid; grid-template-columns: repeat(3, minmax(0, 1fr)); gap: 18px 14px; }
		.days { grid-template-columns: repeat(6, minmax(0, 1fr)); }
	}
</style>
