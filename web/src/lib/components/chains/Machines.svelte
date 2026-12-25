<script lang="ts">
	// Every player that has sent a listen (#206): what to call it, the id it
	// reports as, and the chain its plays fall back to.
	import { api } from '#lib/api.js';
	import type { Device, SignalChain } from '#lib/api.js';
	import { ApiError } from '#lib/errors.js';
	import { copyText } from '#lib/copy.js';
	import { timeAgo } from '#lib/utils.js';
	import { machineName } from './format';

	interface Props {
		devices?: Device[];
		chains?: SignalChain[];
		onchange?: () => void;
	}

	let { devices = [], chains = [], onchange }: Props = $props();


	let editing = $state<number | null>(null);
	let draft = $state('');
	let busy = $state(false);
	let err = $state('');
	let copied = $state<number | null>(null);

	const reports = (d: Device) =>
		[d.custom_name ? d.name : null, d.product, d.platform].filter((x, i, a) => x && a.indexOf(x) === i && x !== machineName(d)).join(' · ');
	const chainName = (id: number | null) => chains.find((c) => c.id === id)?.name ?? null;

	function edit(d: Device) {
		editing = d.id; draft = d.custom_name ?? ''; err = '';
	}
	async function save(d: Device) {
		busy = true; err = '';
		try {
			await api.nameDevice(d.id, draft.trim() || null);
			editing = null;
			onchange?.();
		} catch (e) {
			err = e instanceof ApiError && e.reason ? e.reason : 'Could not save the name';
		}
		busy = false;
	}
	async function copy(d: Device) {
		err = '';
		if (await copyText(d.machine_id)) copied = d.id;
		else err = 'Couldn’t reach the clipboard. The id can be selected and copied by hand.';
	}
	const focus = (el: HTMLInputElement) => el.focus();
</script>

<div class="sechead" id="machines" style="margin-top:24px;">
	<h2 class="h-display" style="font-size:20px;margin:0;">Machines · {devices.length}</h2>
</div>
<div class="panel machines">
	{#if devices.length}
		<p class="hint">
			Every player that has sent you a listen. The name is yours: a listen never changes it. The id is what the
			player sends as its <code>machine_id</code>.
		</p>
		<ul aria-label="Machines">
			{#each devices as d (d.id)}
				<li>
					<div class="who">
						{#if editing === d.id}
							<form onsubmit={(e) => { e.preventDefault(); save(d); }} aria-label="Name this machine">
								<input class="input" bind:value={draft} use:focus maxlength="100" placeholder={d.name ?? d.product ?? d.machine_id}
									aria-label="Machine name" onkeydown={(e) => { if (e.key === 'Escape') editing = null; }} />
								<button class="btn btn-primary sm" disabled={busy}>Save</button>
								<button type="button" class="btn btn-ghost sm" onclick={() => (editing = null)}>Cancel</button>
							</form>
						{:else}
							<strong>{machineName(d) === d.machine_id ? 'Unnamed player' : machineName(d)}</strong>
							{#if reports(d)}<span class="sub">{reports(d)}</span>{/if}
						{/if}
						<code class="id">{d.machine_id}</code>
						<span class="sub">
							{d.total_listens.toLocaleString()} {d.total_listens === 1 ? 'listen' : 'listens'}, last {timeAgo(d.last_seen)}{#if chainName(d.default_chain_id)}
								· falls back to {chainName(d.default_chain_id)}{/if}
						</span>
					</div>
					<span class="acts">
						<button class="btn btn-ghost sm" onclick={() => copy(d)}>{copied === d.id ? 'Copied' : 'Copy id'}</button>
						{#if editing !== d.id}
							<button class="btn btn-ghost sm" aria-label="Rename {machineName(d)}" onclick={() => edit(d)}>{d.custom_name ? 'Rename' : 'Name it'}</button>
						{/if}
					</span>
				</li>
			{/each}
		</ul>
	{:else}
		<p class="hint" style="margin:0;">No player has sent a listen with an id yet. Each one appears here with its first.</p>
	{/if}
	{#if err}<p role="alert" class="err">{err}</p>{/if}
</div>

<style>
	.machines { border-radius: 18px; padding: 16px 18px; margin-bottom: 24px; }
	.hint { font-size: 13px; color: var(--td-muted); margin: 0 0 12px; max-width: 72ch; line-height: 1.45; }
	ul { list-style: none; margin: 0; padding: 0; }
	li { display: flex; align-items: center; gap: 10px; flex-wrap: wrap; padding: 9px 0; border-bottom: 1px solid var(--td-border); font-size: 13.5px; }
	li:last-child { border-bottom: 0; }
	.who { display: flex; flex-direction: column; gap: 2px; min-width: 0; flex: 1 1 260px; }
	.who form { display: flex; gap: 6px; flex-wrap: wrap; }
	.who .input { width: auto; min-width: 180px; }
	.sub { font-size: 12.5px; color: var(--td-muted-2); }
	.id { font-size: 12px; overflow-wrap: anywhere; user-select: all; color: var(--td-muted); }
	.acts { margin-left: auto; display: inline-flex; gap: 4px; }
	.sm { font-size: 12px; padding: 2px 8px; }
	.err { margin: 8px 0 0; font-size: 13px; color: var(--td-bad-fg); }
</style>
