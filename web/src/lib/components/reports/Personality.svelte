<script lang="ts">
	/** What kind of listener a year heard: four leanings, each a share out of
	 *  100 with a tick where the other years average, and who came back most. */
	import type { ReportPeriod } from '#lib/api.js';
	import { openArtist } from '#lib/entities.js';

	interface Props {
		of: NonNullable<ReportPeriod['personality']>;
		year: string;
		/** Name and score out of 100, most loyal first. */
		loyal: { name: string; loyalty: number }[];
	}
	let { of, year, loyal }: Props = $props();
</script>

<section class="panel2 s-sec">
	<h2>{of.headline}</h2>
	<p class="sub">Your musical personality in {year}{#if of.leanings.some((l) => l.usual !== null)}. The tick is the average of your other years{/if}.</p>
	<div class="grid2">
		{#each of.leanings as l}
			<div>
				<div class="ends"><span>{l.low}</span><span>{l.high}</span></div>
				<div class="lane" role="img" aria-label="{l.said}{l.usual === null ? '' : `, usually ${l.usual} out of 100`}">
					{#if l.usual !== null}<i class="tick" style="left:{l.usual}%"></i>{/if}<i class="dot" style="left:{l.score}%"></i>
				</div>
				<p>{l.said}</p>
			</div>
		{/each}
	</div>
	{#if loyal.length}
		<div class="loyal"><span>Most loyal to</span>
			{#each loyal as a}<button onclick={() => openArtist(a.name)} title="{a.name}: {Math.round(a.loyalty)} out of 100 for coming back steadily">{a.name} <b>{Math.round(a.loyalty)}</b></button>{/each}
		</div>
	{/if}
</section>

<style>
	.panel2 { background: var(--td-panel); color: var(--td-label); border-radius: 20px; padding: 26px 30px; }
	h2 { font: 400 28px/1.15 'Caprasimo', serif; margin: 0; }
	p { margin: 0; font-size: 13px; color: color-mix(in srgb, var(--td-label) 78%, transparent); }
	.sub { margin: 5px 0 20px; }
	.grid2 { display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); gap: 20px 48px; }
	.ends { display: flex; justify-content: space-between; gap: 12px; font-size: 14px; font-weight: 600; }
	.lane { position: relative; height: 4px; border-radius: 2px; margin: 12px 0 10px; background: color-mix(in srgb, var(--td-label) 26%, transparent); }
	.dot { position: absolute; width: 14px; height: 14px; border-radius: 50%; top: -5px; margin-left: -7px; background: var(--td-accent-hi); }
	.tick { position: absolute; width: 2px; height: 14px; top: -5px; margin-left: -1px; background: var(--td-label); }
	.loyal { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; margin-top: 22px; font-size: 14px; font-weight: 600; }
	.loyal > span { margin-right: 6px; }
	button { border: 0; border-radius: 999px; min-height: 34px; padding: 4px 14px; font: inherit; font-weight: 500; cursor: pointer; background: var(--td-key); color: inherit; }
	button:hover { text-decoration: underline; }
	button:focus-visible { outline: 2px solid var(--td-accent-hi); outline-offset: 2px; }
	b { font-variant-numeric: tabular-nums; }
	@media (max-width: 800px) { .panel2 { padding: 20px 18px; } .grid2 { grid-template-columns: minmax(0, 1fr); } }
</style>
