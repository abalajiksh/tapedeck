<script lang="ts">
	/** The panel over the shelf: which tape is out, months or weeks, spines or
	 *  covers, and the genre families. */
	import type { ReportTape } from '#lib/api.js';
	import { FAMILIES } from '#lib/rack.js';

	interface Props {
		unit: 'month' | 'week';
		covers: boolean;
		/** Counted from 1; 0 with none out. */
		at: number;
		of: number;
		family: ReportTape['family'] | '';
		/** The families on the shelf. */
		have: Set<string>;
		onunit: (u: 'month' | 'week') => void;
		oncovers: (c: boolean) => void;
		onfamily: (f: ReportTape['family'] | '') => void;
	}
	let { unit, covers, at, of, family, have, onunit, oncovers, onfamily }: Props = $props();
	let played = $derived(of > 1 ? (at - 1) / (of - 1) : 0);
	const FAMILY_KEYS = Object.keys(FAMILIES) as ReportTape['family'][];
</script>

<div class="deck">
	{#if !covers}
		<div class="group count">
			<svg aria-hidden="true" viewBox="0 0 126 46" width="126" height="46">
				<circle class="pack" cx="24" cy="21" r={9 + 12 * (1 - played)} /><circle class="pack" cx="102" cy="21" r={9 + 12 * played} />
				<circle class="hub" cx="24" cy="21" r="8" /><circle class="hub" cx="102" cy="21" r="8" />
				<path d="M24 44 L102 44" />
			</svg>
			<span class="cap">Tape</span>
			<span class="digits">{String(at).padStart(3, '0')}</span>
			<span class="cap">of {of.toLocaleString()}</span>
		</div>
	{/if}
	<div class="group" role="group" aria-label="Tapes">
		<span class="cap" aria-hidden="true">Tapes</span>
		<button class="key" aria-pressed={unit === 'month'} onclick={() => onunit('month')}>Months</button>
		<button class="key" aria-pressed={unit === 'week'} onclick={() => onunit('week')}>Weeks</button>
	</div>
	<div class="group" role="group" aria-label="Show">
		<span class="cap" aria-hidden="true">Show</span>
		<button class="key" aria-pressed={!covers} onclick={() => oncovers(false)}>Spines</button>
		<button class="key" aria-pressed={covers} onclick={() => oncovers(true)}>Covers</button>
	</div>
	{#if !covers}
		<div class="group fams" role="group" aria-label="Genre family of the most played artist">
			{#each FAMILY_KEYS as f}
				<button class="fam" aria-pressed={family === f} disabled={!have.has(f)} onclick={() => onfamily(family === f ? '' : f)}>
					<i class="t-{f}"></i>{FAMILIES[f]}
				</button>
			{/each}
		</div>
	{/if}
</div>

<style>
	.deck {
		background: var(--td-panel); color: var(--td-label); border-radius: 30px; padding: 16px 22px;
		display: flex; align-items: center; gap: 14px 26px; flex-wrap: wrap; margin-bottom: 16px;
		box-shadow: inset 0 -3px 0 rgb(0 0 0 / .35);
	}
	.group { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; }
	.pack { fill: var(--td-key); }
	.hub { fill: none; stroke: var(--td-label); stroke-width: 2.4; }
	path { stroke: var(--td-accent); stroke-width: 2; }
	.cap { font-size: 13px; color: color-mix(in srgb, var(--td-label) 80%, transparent); margin-right: 2px; }
	.digits {
		font: 700 26px/1 ui-monospace, SFMono-Regular, Menlo, monospace; letter-spacing: .12em;
		background: var(--td-panel2); color: var(--td-accent-hi); padding: 5px 10px; border-radius: 10px;
	}
	.key {
		border: 0; cursor: pointer; font: inherit; font-weight: 600; font-size: 13px; padding: 0 14px; min-height: 38px;
		border-radius: 12px; background: var(--td-key); color: var(--td-label); box-shadow: 0 3px 0 var(--td-panel2);
	}
	.key[aria-pressed='true'] { background: var(--td-label); color: var(--td-label-ink); box-shadow: inset 0 2px 0 rgb(0 0 0 / .25); }
	.fams { flex-basis: 100%; }
	.fam {
		display: inline-flex; align-items: center; gap: 7px; cursor: pointer; font: inherit; font-weight: 600; font-size: 13px;
		min-height: 34px; padding: 0 12px; border-radius: 999px; background: none; color: var(--td-label);
		border: 1px solid color-mix(in srgb, var(--td-label) 25%, transparent);
	}
	.fam[aria-pressed='true'] { border-color: var(--td-label); background: color-mix(in srgb, var(--td-label) 14%, transparent); }
	.fam:disabled { opacity: .45; cursor: default; }
	.fam i { width: 11px; height: 11px; border-radius: 3px; box-shadow: 0 0 0 1px color-mix(in srgb, var(--td-label) 35%, transparent); }
	.t-french { background: var(--td-tape-french); }
	.t-pop { background: var(--td-tape-pop); }
	.t-tamil { background: var(--td-tape-tamil); }
	.t-rock { background: var(--td-tape-rock); }
	.t-other { background: var(--td-tape-other); }
	button:focus-visible { outline: 2px solid var(--td-accent-hi); outline-offset: 2px; }
	@media (max-width: 800px) { .deck { border-radius: 24px; padding: 14px 16px; } .count svg { display: none; } }
</style>
