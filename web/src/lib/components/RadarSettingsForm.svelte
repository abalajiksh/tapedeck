<script lang="ts">
	import { untrack } from 'svelte';
	import type { RadarSettings } from '#lib/api.js';

	interface Props {
		settings: RadarSettings;
		saving?: boolean;
		onsave?: (detail: RadarSettings) => void;
		oncancel?: () => void;
	}

	let { settings, saving = false, onsave, oncancel }: Props = $props();

	// A copy: nothing changes until it is saved.
	let s = $state<RadarSettings>(untrack(() => $state.snapshot(settings)));
	let town = $state('');

	const KINDS: { k: 'albums' | 'eps' | 'singles' | 'live' | 'compilations' | 'remixes'; label: string }[] = [
		{ k: 'albums', label: 'Albums' },
		{ k: 'eps', label: 'EPs' },
		{ k: 'singles', label: 'Singles' },
		{ k: 'live', label: 'Live records' },
		{ k: 'compilations', label: 'Compilations' },
		{ k: 'remixes', label: 'Remixes' }
	];

	function add() {
		const name = town.trim();
		if (name && !s.places.some((p) => p.name.toLowerCase() === name.toLowerCase()))
			s.places = [...s.places, { name, latitude: null, longitude: null, km: null }];
		town = '';
	}
	/** Three numbers or none: half a distance means nothing. */
	const half = (p: RadarSettings['places'][number]) => {
		const n = [p.latitude, p.longitude, p.km].filter((v) => v !== null && v !== undefined).length;
		return n > 0 && n < 3;
	};
	let bad = $derived(s.places.some(half));
</script>

<form onsubmit={(e) => { e.preventDefault(); add(); onsave?.(s); }}>
	<fieldset>
		<legend>Artists</legend>
		<div class="row">
			<label>Your most played <input class="input num" type="number" min="0" max="200" required bind:value={s.top}></label>
			<label>over
				<select class="input" bind:value={s.top_days}>
					<option value={90}>3 months</option>
					<option value={365}>a year</option>
					<option value={1825}>5 years</option>
					<option value={0}>all time</option>
					{#if ![90, 365, 1825, 0].includes(s.top_days)}<option value={s.top_days}>{s.top_days} days</option>{/if}
				</select>
			</label>
			<label>with at least <input class="input num" type="number" min="1" max="10000" required bind:value={s.min_plays}> plays</label>
		</div>
		<label class="check"><input type="checkbox" bind:checked={s.loved}> Artists you love</label>
		<label class="check"><input type="checkbox" bind:checked={s.shelf}> Artists on your shelf</label>
	</fieldset>

	<fieldset>
		<legend>Records</legend>
		<div class="row">
			{#each KINDS as k}<label class="check"><input type="checkbox" bind:checked={s[k.k]}> {k.label}</label>{/each}
		</div>
		<label>Keep them for <input class="input num" type="number" min="1" max="365" required bind:value={s.days}> days once they’re out</label>
	</fieldset>

	<fieldset>
		<legend>Concerts</legend>
		<label class="check"><input type="checkbox" bind:checked={s.concerts}> Show concerts</label>
		{#if s.concerts}
			<p class="small">Name the towns you’d go to. With none, every concert is shown. A distance catches the towns around, and nothing you enter leaves this server.</p>
			{#each s.places as p, i (p.name)}
				<div class="place">
					<b>{p.name}</b>
					<label>within <input class="input num" type="number" min="1" max="2000" step="any" aria-label={`Kilometres around ${p.name}`} bind:value={p.km}> km of</label>
					<input class="input deg" type="number" min="-90" max="90" step="any" placeholder="Latitude" aria-label={`Latitude of ${p.name}`} bind:value={p.latitude}>
					<input class="input deg" type="number" min="-180" max="180" step="any" placeholder="Longitude" aria-label={`Longitude of ${p.name}`} bind:value={p.longitude}>
					<button type="button" class="btn btn-ghost" aria-label={`Remove ${p.name}`} onclick={() => (s.places = s.places.filter((_, j) => j !== i))}>Remove</button>
					{#if half(p)}<span class="small bad">A distance needs all three numbers.</span>{/if}
				</div>
			{/each}
			<div class="row">
				<input class="input" placeholder="Mannheim" aria-label="Add a town" maxlength="100" bind:value={town}
					onkeydown={(e) => { if (e.key === 'Enter') { e.preventDefault(); add(); } }}>
				<button type="button" class="btn btn-secondary" disabled={!town.trim() || s.places.length >= 20} onclick={add}>Add town</button>
			</div>
		{/if}
	</fieldset>

	<div class="row">
		<button class="btn btn-primary" disabled={saving || bad}>{saving ? 'Saving…' : 'Save'}</button>
		<button type="button" class="btn btn-ghost" onclick={() => oncancel?.()}>Cancel</button>
		<button type="button" class="btn btn-ghost off" disabled={saving} onclick={() => onsave?.({ ...settings, enabled: false })}>Turn off the radar</button>
	</div>
</form>

<style>
	form { display: flex; flex-direction: column; gap: 20px; }
	fieldset { border: none; margin: 0; padding: 0; min-width: 0; display: flex; flex-direction: column; gap: 10px; }
	legend { font-family: Caprasimo, serif; font-size: 18px; padding: 0; margin-bottom: 8px; }
	label { display: inline-flex; align-items: center; gap: 8px; font-size: 14px; flex-wrap: wrap; }
	.row, .place { display: flex; align-items: center; gap: 10px 16px; flex-wrap: wrap; }
	.place { gap: 8px 12px; }
	.row > .input { max-width: 260px; }
	.input { width: auto; }
	.num { width: 88px; }
	.deg { width: 120px; }
	.small { font-size: 12.5px; color: var(--td-muted); margin: 0; }
	.bad { color: var(--td-bad-fg); }
	.off { margin-left: auto; }
</style>
