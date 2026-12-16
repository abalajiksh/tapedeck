<script lang="ts">
	// Chain rules (#155): new listens from a player, or through a service,
	// filed under one of your chains. A rung of the chain ladder, below the
	// output bindings and above a token's default chain.
	import { onMount } from 'svelte';
	import { api } from '#lib/api.js';
	import type { ChainRule, HistoryFacets, SignalChain } from '#lib/api.js';
	import { ApiError } from '#lib/errors.js';

	export let chains: SignalChain[] = [];

	let rules: ChainRule[] = [];
	let facets: HistoryFacets | null = null;
	let field: 'media_player' | 'music_service' = 'media_player';
	let value = '';
	let chainId = '';
	let busy = false;
	let err = '';

	$: offered = (field === 'media_player' ? facets?.media_player : facets?.music_service) ?? [];
	const label = (f: string) => (f === 'media_player' ? 'Player' : 'Service');

	async function load() {
		try { rules = (await api.chainRules()).rules; } catch { /* the list stays empty */ }
	}
	onMount(() => {
		void load();
		api.historyFacets().then((f) => (facets = f)).catch(() => {});
	});

	async function add() {
		if (!value.trim() || !chainId) return;
		busy = true; err = '';
		try {
			await api.putChainRule(field, value.trim(), Number(chainId));
			value = ''; chainId = '';
			await load();
		} catch (e) { err = e instanceof ApiError && e.reason ? e.reason : 'Could not save the rule'; }
		busy = false;
	}
	async function remove(r: ChainRule) {
		try { await api.deleteChainRule(r.id); await load(); }
		catch (e) { err = e instanceof ApiError && e.reason ? e.reason : 'Could not remove it'; }
	}
</script>

<div class="sechead">
	<h2 class="h-display" style="font-size:20px;margin:0;">Rules · {rules.length}</h2>
</div>
<div class="panel rules">
	<p class="hint">
		File new listens from a player, or through a service, under a chain — for the apps that never say
		what they played through. A rule a player names wins over a service's; an output you mapped wins over
		both, and a rule wins over a token's chain. Listens already saved keep theirs: use History's filters
		and “Select all matching” for those.
	</p>
	{#if rules.length}
		<ul>
			{#each rules as r (r.id)}
				<li>
					<span class="f">{label(r.field)}</span> <strong>{r.value}</strong> → {r.chain_name}
					<button class="btn btn-ghost" style="font-size:12px;padding:2px 8px;" on:click={() => remove(r)}>Remove</button>
				</li>
			{/each}
		</ul>
	{/if}
	<form class="add" on:submit|preventDefault={add}>
		<select class="input" bind:value={field} aria-label="Match on">
			<option value="media_player">Player</option>
			<option value="music_service">Service</option>
		</select>
		<input class="input" bind:value={value} list="rule-values" maxlength="200"
			placeholder={field === 'media_player' ? 'Poweramp' : 'YouTube Music'} aria-label="Name" />
		<datalist id="rule-values">
			{#each offered as f}<option value={f.value}>{f.listens} listens</option>{/each}
		</datalist>
		<select class="input" bind:value={chainId} aria-label="Chain">
			<option value="">Chain…</option>
			{#each chains as c}<option value={String(c.id)}>{c.name}</option>{/each}
		</select>
		<button class="btn btn-primary" disabled={busy || !value.trim() || !chainId}>Add rule</button>
	</form>
	{#if err}<p role="alert" class="err">{err}</p>{/if}
</div>

<style>
	.rules { border-radius: 18px; padding: 16px 18px; margin-bottom: 24px; }
	.hint { font-size: 13px; color: var(--td-muted); margin: 0 0 12px; max-width: 72ch; line-height: 1.45; }
	ul { list-style: none; margin: 0 0 12px; padding: 0; }
	li { display: flex; align-items: center; gap: 8px; padding: 5px 0; font-size: 13.5px; border-bottom: 1px solid var(--td-border); }
	.f { font-size: 11px; letter-spacing: .08em; text-transform: uppercase; color: var(--td-muted-2); }
	.add { display: flex; gap: 8px; flex-wrap: wrap; }
	.add .input { width: auto; min-width: 140px; }
	.err { margin: 8px 0 0; font-size: 13px; color: var(--td-bad-fg); }
</style>
