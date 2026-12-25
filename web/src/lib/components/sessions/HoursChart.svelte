<script lang="ts">
	/**
	 * Module B: share of sittings (outline, above) against share of listening
	 * hours (filled, below) over log-spaced lengths, with the latest sitting
	 * marked. Equal widths are equal log widths, so the shape is honest.
	 */
	import type { SessionsOverview } from '#lib/api.js';
	import { dur, pct } from './fmt.js';

	interface Props {
		hours: NonNullable<SessionsOverview['hours']>;
		compact?: boolean;
		onpick?: (detail: { title: string; ids: number[] }) => void;
	}

	let { hours, compact = false, onpick }: Props = $props();

	const W = 600;
	let H = $derived(compact ? 150 : 200);
	let mid = $derived(H / 2);
	const PADB = 18;
	let n = $derived(hours.sessions.length);
	let bw = $derived(W / Math.max(1, n));
	let max = $derived(Math.max(0.0001, ...hours.sessions, ...hours.hours));
	let lo = $derived(Math.log(hours.bins_min[0]));
	let hi = $derived(Math.log(hours.bins_min[hours.bins_min.length - 1]));
	const xOf = (m: number) => ((Math.log(Math.max(m, 0.01)) - lo) / (hi - lo)) * W;
	const TICKS: [number, string][] = [[5, '5 min'], [15, '15 min'], [30, '30 min'], [60, '1 h'], [120, '2 h'], [240, '4 h'], [480, '8 h']];
	let half = $derived(mid - 10);
	let latestX = $derived(hours.latest ? Math.min(W - 1, Math.max(1, xOf(hours.latest.wall_s / 60))) : null);
	let hover = $state<number | null>(null);
	const label = (i: number) => `${dur(hours.bins_min[i] * 60)}–${dur(hours.bins_min[i + 1] * 60)}`;
</script>

<div class="wrap">
	<svg viewBox="0 0 {W} {H + PADB}" role="img" aria-label="Sittings and listening hours by length">
		{#each hours.sessions as s, i}
			{@const h = hours.hours[i]}
			<g class="bin" role="button" tabindex="0"
				onmouseenter={() => (hover = i)} onmouseleave={() => (hover = null)}
				onclick={() => hours.session_ids[i].length && onpick?.({ title: `Sittings of ${label(i)}`, ids: hours.session_ids[i] })}
				onkeydown={(e) => e.key === 'Enter' && hours.session_ids[i].length && onpick?.({ title: `Sittings of ${label(i)}`, ids: hours.session_ids[i] })}>
				<rect x={i * bw} y="0" width={bw} height={H} fill="transparent" />
				<rect class="sess" x={i * bw + 2} y={mid - 2 - (s / max) * half} width={bw - 4} height={(s / max) * half} />
				{#if !hours.counts_only}
					<rect class="hrs" x={i * bw + 2} y={mid + 2} width={bw - 4} height={(h / max) * half} />
				{/if}
				<title>{label(i)}: {pct(s)} of sittings{hours.counts_only ? '' : `, ${pct(h)} of hours`} · {hours.session_ids[i].length} sittings</title>
			</g>
		{/each}
		<line x1="0" x2={W} y1={mid} y2={mid} class="axis" />
		{#each TICKS as [m, t]}
			{#if m >= hours.bins_min[0] && m <= hours.bins_min[hours.bins_min.length - 1]}
				<text x={xOf(m)} y={H + 13} class="tick">{t}</text>
			{/if}
		{/each}
		{#if latestX != null && hours.latest}
			<line x1={latestX} x2={latestX} y1="4" y2={H} class="latest" />
		{/if}
	</svg>
	<div class="legend">
		<span><i class="k-sess"></i>share of sittings</span>
		{#if !hours.counts_only}<span><i class="k-hrs"></i>share of listening hours</span>{/if}
		{#if hours.latest}<span class="lt"><i class="k-lt"></i>latest · {dur(hours.latest.wall_s)} · longer than {pct(hours.latest.pct)}</span>{/if}
		{#if hover != null}<span class="hv">{label(hover)}: {pct(hours.sessions[hover])} of sittings{hours.counts_only ? '' : ` · ${pct(hours.hours[hover])} of hours`}</span>{/if}
	</div>
	{#if hours.excluded_no_duration && !hours.counts_only}
		<p class="foot">{hours.excluded_no_duration} sittings left out: missing track lengths (mostly imported history).</p>
	{/if}
	{#if hours.counts_only}<p class="foot">Hours appear once 30 sittings have known track lengths.</p>{/if}
</div>

<style>
	svg { width: 100%; height: auto; display: block; }
	.bin { cursor: pointer; outline: none; }
	.sess { fill: none; stroke: var(--td-accent); stroke-width: 1.5; }
	.hrs { fill: var(--td-accent); opacity: 0.85; }
	.bin:hover .sess, .bin:focus .sess { stroke-width: 2.5; }
	.bin:hover .hrs, .bin:focus .hrs { opacity: 1; }
	.axis { stroke: var(--td-border); }
	.tick { font-size: 11px; fill: var(--td-muted); text-anchor: middle; }
	.latest { stroke: var(--td-text); stroke-width: 2; stroke-dasharray: 3 3; }
	.legend { display: flex; flex-wrap: wrap; gap: 14px; font-size: 12px; color: var(--td-muted); margin-top: 6px; }
	.legend i { display: inline-block; width: 10px; height: 10px; border-radius: 2px; margin-right: 5px; vertical-align: -1px; }
	.k-sess { border: 1.5px solid var(--td-accent); }
	.k-hrs { background: var(--td-accent); }
	.k-lt { border-left: 2px dashed var(--td-text); width: 2px !important; }
	.hv { color: var(--td-text); }
	.foot { font-size: 12px; color: var(--td-muted-2); margin: 6px 0 0; }
</style>
