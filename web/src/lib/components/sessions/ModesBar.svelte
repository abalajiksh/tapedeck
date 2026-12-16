<script lang="ts">
	/** Module D: the last 90 days by hours, and the same over time. Modes come
	 *  from ordering: a soundtrack played in order is an album whoever is
	 *  credited. */
	import { createEventDispatcher } from 'svelte';
	import type { SessionsOverview } from '#lib/api.js';
	import { MODES, pct } from './fmt.js';

	export let modes: NonNullable<SessionsOverview['modes']>;
	const dispatch = createEventDispatcher<{ pick: { title: string; ids: number[] } }>();
	$: maxH = Math.max(0.0001, ...modes.series.map((p) => p.hours));
</script>

<div class="k">Last 90 days, by hours</div>
<div class="bar">
	{#each MODES as m}
		{@const v = modes.current[m.key]}
		{#if v > 0}
			<button style="flex:{v};background:{m.fill};color:{m.ink};" title="{m.label}: {pct(v)} of hours"
				on:click={() => dispatch('pick', { title: `${m.label}, last 90 days`, ids: modes.current_ids[m.key] ?? [] })}>
				{#if v >= 0.08}{m.label} {pct(v)}{/if}
			</button>
		{/if}
	{/each}
</div>
<div class="legend">{#each MODES as m}<span><i style="background:{m.fill}"></i>{m.label} {pct(modes.current[m.key])}</span>{/each}</div>

{#if modes.series.length > 1}
	<div class="k" style="margin-top:16px;">Over time, by hours</div>
	<div class="series">
		{#each modes.series as p}
			<div class="col" title="{p.period}: {p.hours.toFixed(1)} h — {MODES.map((m) => `${m.label} ${pct(p.split[m.key])}`).join(', ')}">
				<div class="stack" style="height:{Math.max(4, (p.hours / maxH) * 100)}%">
					{#each MODES as m}<div style="flex:{p.split[m.key]};background:{m.fill};"></div>{/each}
				</div>
				<div class="pl">{p.period.replace(/^\d\d(\d\d)/, "'$1")}</div>
			</div>
		{/each}
	</div>
{/if}

<style>
	.k { font-size: 11.5px; color: var(--td-muted); margin-bottom: 6px; }
	.bar { display: flex; height: 34px; border-radius: 10px; overflow: hidden; gap: 2px; }
	.bar button { border: 0; font-size: 12px; white-space: nowrap; overflow: hidden; cursor: pointer; padding: 0 6px; }
	.bar button:hover { filter: brightness(1.12); }
	.legend { display: flex; flex-wrap: wrap; gap: 12px; font-size: 12px; color: var(--td-muted); margin-top: 6px; }
	.legend i { display: inline-block; width: 10px; height: 10px; border-radius: 2px; margin-right: 5px; vertical-align: -1px; }
	.series { display: flex; align-items: flex-end; gap: 3px; height: 120px; }
	.col { flex: 1; display: flex; flex-direction: column; justify-content: flex-end; height: 100%; min-width: 0; }
	.stack { display: flex; flex-direction: column-reverse; border-radius: 3px; overflow: hidden; }
	.pl { font-size: 9.5px; color: var(--td-muted); text-align: center; white-space: nowrap; overflow: hidden; margin-top: 3px; }
</style>
