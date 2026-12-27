<script lang="ts">
	/**
	 * The history as a strip of tape: a bar a month, the window framed on it.
	 * It is the range control too. A bar selects its month, a year under it
	 * selects the year, and the buttons are the four windows people ask for.
	 */
	import { api, type HistoryFacets } from '#lib/api.js';
	import { longMonth, onDay, windowTitle } from '#lib/dates.js';
	import { HEARD_ON } from '#lib/medium.js';
	import { load, scope, WINDOWS } from '#lib/statistics.svelte.js';

	const tape = load(() => scope.key, () => api.getStatsTape(scope.range, scope.src));
	let t = $derived(tape.data);
	let peak = $derived(Math.max(1, ...(t?.months ?? []).map((m) => m.plays)));
	let years = $derived([...new Set((t?.months ?? []).map((m) => m.month.slice(0, 4)))]);
	/** Every other year, or fewer, when they would run into each other. */
	let every = $derived(Math.ceil(years.length / 12));

	/** The window as a first and last bar. */
	let frame = $derived.by(() => {
		if (!t?.from || !t.to || !t.months.length) return null;
		if (scope.range === 'all') return { a: 0, b: t.months.length - 1 };
		const at = (m: string) => t.months.findIndex((x) => x.month === m);
		const whole = scope.range === 'this_year' || scope.range.length === 4;
		const a = Math.max(0, at(whole ? `${t.from.slice(0, 4)}-01` : t.from.slice(0, 7)));
		const b = at(whole ? `${t.from.slice(0, 4)}-12` : t.to.slice(0, 7));
		return b < a ? null : { a, b };
	});
	const inside = (i: number) => !!frame && i >= frame.a && i <= frame.b;

	// One tab stop for the whole strip: the arrows walk it.
	let bars = $state<HTMLButtonElement[]>([]);
	let focus = $state(-1);
	let stop = $derived(focus >= 0 ? focus : (frame?.b ?? (t?.months.length ?? 1) - 1));
	function walk(e: KeyboardEvent) {
		const n = t?.months.length ?? 0;
		const step = ({ ArrowLeft: -1, ArrowRight: 1, PageUp: -12, PageDown: 12, Home: -n, End: n } as Record<string, number>)[e.key];
		if (!step) return;
		e.preventDefault();
		focus = Math.min(n - 1, Math.max(0, stop + step));
		bars[focus]?.focus();
	}

	let open = $state(false);
	let facets = $state.raw<HistoryFacets | null>(null);
	async function filters() {
		open = !open;
		// Without them the selects still hold what is chosen, so a failure
		// costs the suggestions and nothing else.
		if (open && !facets) facets = await api.historyFacets().catch(() => null);
	}
	const options = (list: { value: string }[] | undefined, now: string) => {
		const all = (list ?? []).map((f) => f.value);
		return now && !all.includes(now) ? [now, ...all] : all;
	};
	let chosen = $derived([
		scope.service, scope.player, HEARD_ON.find((h) => h.value === scope.heard)?.label
	].filter(Boolean).join(', '));
</script>

<section class="tape" aria-label="Range">
	<div class="r1">
		<div class="what">
			<span class="h-display title">{windowTitle(scope.range)}</span>
			{#if t}<span class="s-num sum">{t.plays.toLocaleString()} plays, {Math.round(t.hours).toLocaleString()} hours{scope.range === 'all' && t.first_listen ? ` since ${onDay(t.first_listen)}` : ''}</span>{/if}
		</div>
		<div class="keys">
			{#each WINDOWS as w}
				<button class:on={scope.range === w.k} aria-pressed={scope.range === w.k} onclick={() => scope.set({ range: w.k })}>{w.label}</button>
			{/each}
			<button class="fl" class:on={scope.filtered} aria-expanded={open} aria-controls="tape-filters" onclick={filters}>
				{chosen ? `Filtered: ${chosen}` : 'Filter by service, player or medium'}
			</button>
		</div>
	</div>
	{#if open}
		<div class="filters" id="tape-filters">
			<label>Service
				<select value={scope.service} onchange={(e) => scope.set({ service: e.currentTarget.value })}>
					<option value="">Any</option>
					{#each options(facets?.music_service, scope.service) as v}<option>{v}</option>{/each}
				</select>
			</label>
			<label>Player
				<select value={scope.player} onchange={(e) => scope.set({ player: e.currentTarget.value })}>
					<option value="">Any</option>
					{#each options(facets?.media_player, scope.player) as v}<option>{v}</option>{/each}
				</select>
			</label>
			<label>Heard on
				<select value={scope.heard} onchange={(e) => scope.set({ heard: e.currentTarget.value })}>
					<option value="">Anything</option>
					{#each HEARD_ON as h}<option value={h.value}>{h.label}</option>{/each}
				</select>
			</label>
			{#if scope.filtered}<button onclick={() => scope.set({ service: '', player: '', heard: '' })}>Clear</button>{/if}
		</div>
	{/if}
	{#if t?.months.length}
		<!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
		<div class="strip" role="group" aria-label="Months, use the arrow keys" onkeydown={walk}>
			{#each t.months as m, i}
				<button bind:this={bars[i]} class="bar" class:in={inside(i)} tabindex={i === stop ? 0 : -1}
					aria-pressed={scope.range === m.month} aria-label="{longMonth(m.month)}: {m.plays.toLocaleString()} plays"
					title="{longMonth(m.month)}: {m.plays.toLocaleString()} plays"
					onclick={() => { focus = i; scope.set({ range: m.month }); }}><i style="height:{Math.max(3, (m.plays / peak) * 100)}%"></i></button>
			{/each}
			{#if frame}
				<div class="frame" aria-hidden="true"
					style="left:{(frame.a / t.months.length) * 100}%;width:{((frame.b - frame.a + 1) / t.months.length) * 100}%"></div>
			{/if}
		</div>
		<div class="years">
			{#each years as y, i}
				<button class:on={scope.range === y || (scope.range === 'this_year' && y === String(new Date().getFullYear()))}
					onclick={() => scope.set({ range: y })} title="All of {y}"
					style:visibility={i % every ? 'hidden' : 'visible'}>{y}</button>
			{/each}
		</div>
		{#if t.capped}<p class="note">Your history is longer than this server reads in one pass, so the oldest listens are left out.</p>{/if}
	{:else if tape.error}
		<p class="note" role="alert">The months could not be read. <button onclick={() => tape.retry()}>Try again</button></p>
	{:else}
		<div class="strip"></div>
	{/if}
</section>

<style>
	.tape {
		background: var(--td-panel); color: var(--td-label); border-radius: 16px;
		padding: 14px 20px 12px; margin-bottom: 44px;
	}
	.r1 { display: flex; align-items: center; justify-content: space-between; gap: 10px 20px; flex-wrap: wrap; margin-bottom: 10px; }
	.what { display: flex; align-items: baseline; gap: 4px 12px; flex-wrap: wrap; }
	.title { font-size: 20px; }
	.sum { color: #d9c9ac; }
	.keys { display: flex; gap: 2px; flex-wrap: wrap; align-items: center; }
	button {
		font: inherit; font-weight: 600; font-size: 13px; color: #d9c9ac; background: none; border: 0;
		padding: 8px 13px; border-radius: 999px; cursor: pointer;
	}
	.keys button:hover { color: var(--td-label); }
	.keys button.on { background: var(--td-label); color: var(--td-label-ink); }
	.keys .fl { border: 1px solid rgba(244, 231, 207, 0.35); margin-left: 8px; }
	.filters { display: flex; gap: 10px 16px; flex-wrap: wrap; align-items: flex-end; margin: 2px 0 14px; }
	.filters label { display: flex; flex-direction: column; gap: 4px; font-size: 12px; color: #d9c9ac; }
	.filters select {
		font: inherit; font-size: 13.5px; color: var(--td-label); background: var(--td-key); color-scheme: dark;
		border: 1px solid rgba(244, 231, 207, 0.25); border-radius: 10px; padding: 8px 10px; min-width: 150px; max-width: 100%;
	}
	.strip { position: relative; display: flex; height: 56px; }
	/* The whole column answers, not only the bar in it. */
	.bar { flex: 1; min-width: 0; padding: 0 1px; height: 100%; display: flex; align-items: flex-end; border-radius: 3px; }
	.bar i { display: block; width: 100%; border-radius: 3px 3px 0 0; background: #6b6050; }
	.bar:hover i { background: #a3947d; }
	.bar.in i { background: var(--td-accent-hi); }
	.bar.in:hover i { background: #f0b98c; }
	.frame { position: absolute; top: -5px; bottom: -3px; border: 2px solid var(--td-label); border-radius: 7px; pointer-events: none; }
	.years { display: flex; margin-top: 5px; }
	.years button { flex: 1; min-width: 0; text-align: left; padding: 3px 0; font-size: 12px; font-weight: 400; color: #c9b99c; border-radius: 4px; }
	.years button:hover, .years button.on { color: var(--td-label); text-decoration: underline; }
	.note { margin: 8px 0 0; font-size: 13px; color: #d9c9ac; }
	.note button { text-decoration: underline; padding: 0; color: var(--td-label); }
	@media (max-width: 800px) {
		.tape { padding: 14px 14px 10px; }
		.keys .fl { margin-left: 0; }
		.filters label, .filters select { width: 100%; }
	}
</style>
