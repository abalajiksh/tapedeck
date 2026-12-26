<script lang="ts">
	/** One full-width bar a row, split into named parts, each part's share
	 *  written on it where it fits. */
	interface Props {
		rows: { label: string; parts: number[] }[];
		parts: { name: string; colour: string; ink: string }[];
	}
	let { rows, parts }: Props = $props();
	const sum = (p: number[]) => p.reduce((a, b) => a + b, 0) || 1;
</script>

<div class="bands">
	{#each rows as r}
		{@const all = sum(r.parts)}
		<span class="h-display">{r.label}</span>
		<div class="bar">
			{#each r.parts as n, i}{#if n}
				{@const pct = Math.round((n / all) * 100)}
				<span style="flex:{n};background:{parts[i].colour};color:{parts[i].ink}" title="{parts[i].name}, {r.label}: {n.toLocaleString()}, {pct || 'under 1'}%">
					{#if pct >= 6}<b class:tight={pct < 12}>{pct}%</b>{/if}<span class="sr-only">{parts[i].name} {pct}%</span></span>
			{/if}{/each}
		</div>
	{/each}
</div>

<style>
	.bands { display: grid; grid-template-columns: 50px minmax(0, 1fr); gap: 12px 16px; align-items: center; font-size: 16px; }
	.bar { display: flex; gap: 2px; height: 36px; }
	.bar > span { display: flex; align-items: center; justify-content: center; min-width: 3px; border-radius: 4px; font-size: 13px; overflow: hidden; }
	b { font-weight: 600; font-variant-numeric: tabular-nums; }
	@media (max-width: 800px) { .bands { grid-template-columns: 42px minmax(0, 1fr); gap: 10px; } .tight { display: none; } }
</style>
