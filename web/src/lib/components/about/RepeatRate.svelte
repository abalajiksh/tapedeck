<script lang="ts">
	/** How much of each month was tracks already heard. */
	import type { StatAbout } from '#lib/api.js';
	import { longMonth, shortMonth } from '#lib/dates.js';

	let { a, span }: { a: StatAbout; span: string } = $props();
	let months = $derived(a.repeats.filter((m) => span === 'all' || m.month.startsWith(span)));
	let points = $derived(months.flatMap((m, i) => (m.plays ? [{ ...m, i, rate: m.again / m.plays }] : [])));
	const x = (i: number) => (months.length > 1 ? (i / (months.length - 1)) * 100 : 50);
	let line = $derived(points.map((p, k) => `${k ? 'L' : 'M'}${x(p.i).toFixed(2)},${((1 - p.rate) * 100).toFixed(2)}`).join(''));
	let step = $derived(Math.max(1, Math.ceil(months.length / 4)));
	const pct = (r: number) => `${Math.round(r * 100)}%`;
</script>

{#if points.length > 1}
	<section>
		<div class="s-head"><div><h2>Repeat rate</h2>
			<p class="s-mu">Plays of a track you had already heard, by month{span === 'all' ? '' : ` of ${span}`}.</p></div></div>
		<div class="plot" role="img" aria-label="{pct(points[0].rate)} in {longMonth(points[0].month)}, {pct(points[points.length - 1].rate)} in {longMonth(points[points.length - 1].month)}">
			<span class="full s-mu">100%</span>
			<svg viewBox="0 0 100 100" preserveAspectRatio="none" aria-hidden="true">
				<path d={line} fill="none" stroke="var(--td-accent)" stroke-width="2.4" stroke-linejoin="round" stroke-linecap="round" vector-effect="non-scaling-stroke" />
			</svg>
			{#each points as p}<i style="left:{x(p.i)}%" title="{longMonth(p.month)}: {pct(p.rate)} of {p.plays.toLocaleString()}"></i>{/each}
		</div>
		<div class="axis s-mu" aria-hidden="true">
			{#each months as m, i}{#if i % step === 0 && (i === 0 || i <= months.length - step / 2)}<span style="left:{x(i)}%" class:mid={i > 0}>{shortMonth(m.month)}{span === 'all' ? ` ${m.month.slice(0, 4)}` : ''}</span>{/if}{/each}
		</div>
	</section>
{/if}

<style>
	.plot { position: relative; height: 150px; margin-top: 26px; border: solid var(--td-border); border-width: 0 0 1px; }
	.plot::before { content: ''; position: absolute; inset: 0 0 auto; border-top: 1px dashed var(--td-border); }
	svg { position: absolute; inset: 0; width: 100%; height: 100%; overflow: visible; }
	i { position: absolute; top: 0; bottom: 0; width: 16px; margin-left: -8px; }
	.full { position: absolute; right: 0; top: -21px; font-size: 12px; }
	.axis { position: relative; height: 20px; margin-top: 6px; font-size: 12px; }
	.axis span { position: absolute; white-space: nowrap; }
	.mid { transform: translateX(-50%); }
</style>
