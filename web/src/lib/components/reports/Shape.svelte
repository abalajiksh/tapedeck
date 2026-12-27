<script lang="ts">
	/** Five measures of a period out of 100, against the average of your own. */
	import type { ReportPeriod } from '#lib/api.js';

	let { of, unit }: { of: ReportPeriod['fingerprint']; unit: 'week' | 'month' | 'year' } = $props();
	const MEANS: Record<string, string> = {
		Variety: 'Many artists, or a few on rotation',
		Repeat: 'Tracks you had heard before',
		Discovery: 'Artists you had never played',
		Spread: 'How evenly it filled the day',
		Runs: 'Three or more in a row from one album'
	};
	/** One period is no habit to compare with. */
	let usual = $derived(of.usual_periods > 1);
	const out = (x: number) => Math.round(x * 100);
</script>

<div class="s-head">
	<div><h2>The shape of it</h2><p class="s-mu">Each measure out of 100{usual ? `, against your usual ${unit}` : ''}.</p></div>
	{#if usual}<div class="key"><span><i class="dot"></i>This {unit}</span><span><i class="tick"></i>Your usual</span></div>{/if}
</div>
<ul class="s-list">
	{#each of.axes as a, i}
		<li>
			<div><b>{a}</b><span class="s-mu s-sm">{MEANS[a] ?? ''}</span></div>
			<div class="lane">
				{#if usual}<i class="tick" style="left:{out(of.usual[i])}%"></i>{/if}<i class="dot" style="left:{out(of.you[i])}%"></i>
			</div>
			<b class="s-num fig">{out(of.you[i])}{#if usual}<span class="sr-only">, usually {out(of.usual[i])}</span>{/if}</b>
		</li>
	{/each}
</ul>

<style>
	li { display: grid; grid-template-columns: 250px minmax(0, 1fr) 40px; gap: 18px; align-items: center; padding: 12px 0; border-top: 1px solid var(--td-border); }
	li b { font-weight: 600; display: block; }
	.lane { position: relative; height: 6px; border-radius: 3px; background: var(--td-track); }
	.lane .dot, .lane .tick { position: absolute; }
	.dot { width: 14px; height: 14px; border-radius: 50%; top: -4px; margin-left: -7px; background: var(--td-accent); }
	.tick { width: 3px; height: 18px; top: -6px; margin-left: -1px; background: var(--td-text); }
	.fig { text-align: right; }
	.key { display: flex; gap: 6px 18px; font-size: 13px; color: var(--td-muted); }
	.key span { display: inline-flex; align-items: center; gap: 7px; }
	.key i { margin: 0; }
	.key .dot { width: 11px; height: 11px; }
	.key .tick { height: 12px; }
	@media (max-width: 800px) { li { grid-template-columns: minmax(0, 1fr) 34px; gap: 10px 12px; } .lane { grid-column: 1 / -1; grid-row: 2; margin: 4px 7px 6px; } }
</style>
