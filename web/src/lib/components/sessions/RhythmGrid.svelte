<script lang="ts">
	/** Module C: sittings started per weekday and local hour (shade), with
	 *  their median length (dot size), and the recurring slots as chips. */
	import { createEventDispatcher } from 'svelte';
	import type { SessionsOverview } from '#lib/api.js';
	import { dur } from './fmt.js';

	export let rhythm: NonNullable<SessionsOverview['rhythm']>;
	const dispatch = createEventDispatcher<{ pick: { title: string; ids: number[] } }>();
	const DAYS = ['Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat', 'Sun'];
	const DAYS_LONG = ['Monday', 'Tuesday', 'Wednesday', 'Thursday', 'Friday', 'Saturday', 'Sunday'];
	$: maxStarts = Math.max(1, ...rhythm.grid.flat().map((c) => c.starts));
	$: maxWall = Math.max(1, ...rhythm.grid.flat().map((c) => c.median_wall_s ?? 0));
	const hh = (h: number) => String(h).padStart(2, '0');
</script>

{#if rhythm.rituals.length}
	<div class="chips">
		{#each rhythm.rituals as r}
			<button class="chip" on:click={() => dispatch('pick', { title: r.label, ids: r.session_ids })}>
				<strong>{r.label}</strong> · {r.weeks_hit} of the last {r.weeks} weeks · median {dur(r.median_wall_s)}
			</button>
		{/each}
	</div>
{/if}
<div class="grid" role="grid" aria-label="Sittings by weekday and hour">
	<div></div>
	{#each Array(24) as _, h}<div class="hl">{h % 3 === 0 ? hh(h) : ''}</div>{/each}
	{#each rhythm.grid as row, d}
		<div class="dl">{DAYS[d]}</div>
		{#each row as c, h}
			<button class="cell" class:none={!c.starts} disabled={!c.starts}
				style="--a:{c.starts / maxStarts}"
				title={c.starts ? `${DAYS_LONG[d]} ${hh(h)}:00 · ${c.starts} sitting${c.starts === 1 ? '' : 's'} · median ${dur(c.median_wall_s ?? 0)}` : ''}
				on:click={() => dispatch('pick', { title: `${DAYS_LONG[d]}s at ${hh(h)}:00`, ids: rhythm.session_ids[d][h] })}>
				{#if c.median_wall_s}<i style="--s:{0.25 + 0.55 * Math.sqrt(c.median_wall_s / maxWall)}"></i>{/if}
			</button>
		{/each}
	{/each}
</div>
<p class="foot">Shade: sittings started. Dot: their median length. Local time.{#if rhythm.latest_unusual_hour} Your latest sitting started at an hour you rarely do.{/if}</p>

<style>
	.chips { display: flex; flex-wrap: wrap; gap: 8px; margin-bottom: 12px; }
	.chip { font-size: 12.5px; padding: 6px 12px; border-radius: 999px; border: 1px solid var(--td-border); background: var(--td-surface2); color: var(--td-text); cursor: pointer; }
	.chip:hover { border-color: var(--td-accent); }
	.grid { display: grid; grid-template-columns: 34px repeat(24, 1fr); gap: 2px; }
	.hl { font-size: 10px; color: var(--td-muted); text-align: left; }
	.dl { font-size: 11px; color: var(--td-muted); align-self: center; }
	.cell { aspect-ratio: 1; border: 0; border-radius: 3px; padding: 0; cursor: pointer; display: grid; place-items: center;
		background: color-mix(in srgb, var(--td-accent) calc(10% + var(--a) * 80%), var(--td-surface)); }
	.cell.none { background: var(--td-track); opacity: 0.45; cursor: default; }
	.cell:not(.none):hover { outline: 2px solid var(--td-text); }
	.cell i { display: block; width: calc(var(--s) * 100%); height: calc(var(--s) * 100%); border-radius: 50%; background: var(--td-text); opacity: 0.55; }
	.foot { font-size: 12px; color: var(--td-muted-2); margin: 8px 0 0; }
	@media (max-width: 640px) { .hl { font-size: 0; } }
</style>
