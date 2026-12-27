<script lang="ts">
	/** The tape pulled out of the shelf: whose it was, and the way in. */
	import type { ReportTape } from '#lib/api.js';
	import CoverArt from '#lib/components/CoverArt.svelte';
	import Name from '#lib/components/statistics/Name.svelte';
	import { reportTitle } from '#lib/dates.js';
	import { ordinal } from './bits';

	interface Props {
		tape: ReportTape;
		unit: 'month' | 'week';
		/** Its place on the shelf, counted from 1. */
		no: number;
		of: number;
		onmixdown: () => void;
	}
	let { tape, unit, no, of, onmixdown }: Props = $props();
	const n = (x: number) => x.toLocaleString();
	let line = $derived([
		of > 1 ? (tape.rank === 1 ? `Your biggest ${unit} of ${n(of)}.` : `Your ${ordinal(tape.rank)} biggest ${unit} of ${n(of)}.`) : '',
		tape.new_artists ? `You played ${n(tape.new_artists)} ${tape.new_artists === 1 ? 'artist' : 'artists'} for the first time.` : ''
	].filter(Boolean).join(' '));
</script>

<aside class="card" aria-label={reportTitle(tape.key, tape.start)}>
	<div class="spine t-{tape.family}"><span class="s-cut">{reportTitle(tape.key, tape.start)}</span><small>No. {no}</small></div>
	<div class="body">
		{#if tape.top}
			<a class="pic" href="/reports/{tape.key}" tabindex="-1" aria-hidden="true"><CoverArt url={tape.top.image_url} seed={tape.top.name} size={230} radius={0} /></a>
		{/if}
		<div class="text">
			{#if tape.top}
				<div class="who"><span class="s-mu s-sm cap">Most played artist</span>
					<div class="name"><Name item={tape.top} kind="artist" /></div>
					<span class="s-sm">{n(tape.top.plays)} {tape.top.plays === 1 ? 'play' : 'plays'}</span></div>
			{/if}
			<dl>
				<div><dt>Plays</dt><dd>{n(tape.plays)}</dd></div>
				<div><dt>Hours</dt><dd>{tape.hours ? n(tape.hours < 10 ? tape.hours : Math.round(tape.hours)) : 'None'}</dd></div>
				<div><dt>Artists</dt><dd>{n(tape.artists)}</dd></div>
			</dl>
			{#if line}<p class="s-mu">{line}</p>{/if}
			<div class="acts">
				<a class="btn btn-primary" href="/reports/{tape.key}">Read the chapter</a>
				<button class="btn btn-secondary mix" onclick={onmixdown}>Mixdown</button>
			</div>
		</div>
	</div>
</aside>

<style>
	.card { border-radius: 28px; filter: drop-shadow(0 12px 22px rgb(46 43 37 / .18)); }
	.spine {
		display: flex; justify-content: space-between; align-items: center; gap: 10px; padding: 12px 20px;
		border-radius: 28px 28px 0 0; font: 400 16px 'Caprasimo', serif; color: var(--td-label-ink);
	}
	.spine small { font: 600 12px 'Figtree', sans-serif; flex: none; }
	.t-french { background: var(--td-tape-french); }
	.t-pop { background: var(--td-tape-pop); }
	.t-tamil { background: var(--td-tape-tamil); }
	.t-rock { background: var(--td-tape-rock); color: var(--td-label); }
	.t-other { background: var(--td-tape-other); color: var(--td-label); }
	.body { background: var(--td-surface); border-radius: 0 0 28px 28px; overflow: hidden; }
	.pic { display: block; height: 190px; }
	.pic > :global(*) { width: 100% !important; height: 100% !important; }
	.text { padding: 18px 20px 20px; display: flex; flex-direction: column; gap: 14px; }
	.name { font: 400 26px/1.15 'Caprasimo', serif; }
	.name :global(.s-name) { font: inherit; white-space: normal; overflow-wrap: anywhere; }
	dl { display: grid; grid-template-columns: repeat(3, minmax(0, 1fr)); gap: 8px; margin: 0; }
	dl div { background: var(--td-surface2); border-radius: 14px; padding: 9px 11px; }
	dt { font-size: 12px; color: var(--td-muted); }
	dd { margin: 0; font: 400 19px/1.3 'Caprasimo', serif; }
	p { margin: 0; }
	.acts { display: flex; gap: 8px; flex-wrap: wrap; }
	@media (max-width: 1000px) {
		.spine { padding: 9px 16px; border-radius: 20px 20px 0 0; }
		.body { display: flex; border-radius: 0 0 20px 20px; }
		.pic { flex: 0 0 104px; height: auto; }
		.text { flex: 1; min-width: 0; padding: 12px 14px 14px; gap: 10px; }
		.name { font-size: 20px; }
		.cap, p, .mix { display: none; }
		dl div { background: none; padding: 0; }
		dd { font-size: 16px; }
	}
</style>
