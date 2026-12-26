<script lang="ts">
	/**
	 * Who topped each week of a month, or each month of a year, and their share
	 * of everything played in it. An artist who led more than once keeps one
	 * series colour (most reigns first, at most six); a single win is neutral.
	 */
	import { SERIES, nf } from './graphs';
	import { openArtist } from '#lib/entities.js';

	interface Props {
		parts?: { start: string; label: string; artist?: string; plays: number; listens: number }[];
		/** What one part is: a month's parts are weeks, a year's are months. */
		per?: 'week' | 'month';
	}

	let { parts = [], per = 'month' }: Props = $props();

	let colours = $derived.by(() => {
		const wins = new Map<string, number>();
		for (const p of parts) if (p.artist) wins.set(p.artist, (wins.get(p.artist) ?? 0) + 1);
		const repeat = [...wins.entries()]
			.filter(([, n]) => n > 1)
			.sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0]))
			.slice(0, SERIES.length);
		return new Map(repeat.map(([name], i) => [name, SERIES[i]]));
	});
	const pct = (p: { plays: number; listens: number }) => (p.listens ? (p.plays / p.listens) * 100 : 0);
</script>

{#if parts.some((p) => p.artist)}
	<ol class="s-list">
		{#each parts as p (p.start)}
			<li>
				<span class="s-mu when">{p.label}</span>
				{#if p.artist}
					<div class="who">
						<button class="s-name s-cut" onclick={() => p.artist && openArtist(p.artist)}>{p.artist}</button>
						<i style="width:{Math.max(0.5, pct(p))}%;background:{colours.get(p.artist) ?? 'var(--td-muted)'}"></i>
					</div>
					<span class="s-mu s-sm s-num fig">{nf(p.plays)} of {nf(p.listens)}, {Math.round(pct(p))}%</span>
				{:else}
					<span class="s-mu">Nothing played</span>
				{/if}
			</li>
		{/each}
	</ol>
	<p class="s-note">The bar is their share of everything you played that {per}. An artist who led more than once keeps one colour.</p>
{/if}

<style>
	li { display: grid; grid-template-columns: 150px minmax(0, 1fr) auto; gap: 14px; align-items: center; padding: 8px 0; border-top: 1px solid var(--td-border); }
	.who { min-width: 0; font-weight: 600; }
	i { display: block; height: 8px; border-radius: 0 4px 4px 0; margin-top: 4px; }
	.fig { white-space: nowrap; align-self: start; }
	@media (max-width: 800px) { li { grid-template-columns: 84px minmax(0, 1fr); gap: 2px 12px; } .fig { grid-column: 2; } .when { grid-row: 1 / 3; align-self: start; font-size: 13px; } }
</style>
