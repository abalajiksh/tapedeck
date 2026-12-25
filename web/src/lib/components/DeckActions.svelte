<script lang="ts">
	// Two things to do with what is playing (#153): file it under another
	// chain, and jot a line about it. The note is an ordinary liner note on
	// the track, by name; the chain follows the listen when it lands.
	import { api } from '#lib/api.js';
	import { onMount } from 'svelte';
	import type { ListeningProfile, SignalChain } from '#lib/api.js';
	import { ApiError } from '#lib/errors.js';

	interface Props {
		artist: string;
		title: string;
		chainName?: string | null;
	}

	let { artist, title, chainName = $bindable(null) }: Props = $props();

	let open = $state<'' | 'chain' | 'note'>('');
	let chains = $state<SignalChain[]>([]);
	let chainId = $state('');
	let note = $state('');
	let busy = $state(false);
	let msg = $state('');
	let err = $state('');

	// The listening profile (#155): what the player is sending, when it never
	// says. Shown once there is one to switch to.
	let profiles = $state<ListeningProfile[]>([]);
	let on = $derived(profiles.find((p) => p.active_since !== null) ?? null);
	onMount(() => { api.listeningProfiles().then((r) => (profiles = r.profiles)).catch(() => {}); });
	async function switchTo(e: Event) {
		const el = e.currentTarget as HTMLSelectElement;
		err = ''; msg = '';
		try {
			await api.switchListeningProfile(el.value ? Number(el.value) : null);
			profiles = (await api.listeningProfiles()).profiles;
			// Not `on`: that is only worked out once this has run.
			const now = profiles.find((p) => p.active_since !== null);
			msg = now ? `${now.name} is on` : 'Listening profile off';
		} catch (x) {
			err = why(x, 'Could not switch the profile');
			el.value = on ? String(on.id) : '';
		}
	}

	// A new track starts with nothing open and nothing said.
	let forKey = $state('');
	$effect.pre(() => {
		if (`${artist}|${title}` !== forKey) {
			forKey = `${artist}|${title}`;
			open = ''; note = ''; msg = ''; err = '';
		}
	});

	async function show(which: 'chain' | 'note') {
		err = ''; msg = '';
		open = open === which ? '' : which;
		if (open === 'chain' && chains.length === 0) {
			try {
				chains = (await api.getChains()).chains.filter((c) => c.is_active);
			} catch (e) { err = 'Could not load your chains'; }
		}
	}

	function why(e: unknown, fallback: string): string {
		return e instanceof ApiError && e.reason ? e.reason : fallback;
	}

	async function retag() {
		if (!chainId) return;
		busy = true; err = '';
		try {
			const r = await api.retagDeck(Number(chainId));
			chainName = r.chain_name;
			msg = r.applied ? `Filed under ${r.chain_name}` : `Will be filed under ${r.chain_name} when it's saved`;
			open = '';
		} catch (e) { err = why(e, 'Could not change the chain'); }
		busy = false;
	}

	async function saveNote() {
		const body = note.trim();
		if (!body) return;
		busy = true; err = '';
		try {
			// Added to the track's note rather than replacing it.
			const had = await api.noteFor({ kind: 'track', name: title, artist });
			const prior = had.note?.body_md?.trim();
			await api.saveNote({ kind: 'track', name: title, artist, body_md: prior ? `${prior}\n\n${body}` : body });
			msg = 'Noted on the track'; note = ''; open = '';
		} catch (e) { err = why(e, 'Could not save the note'); }
		busy = false;
	}
</script>

<div class="deck-actions">
	<button class="chip" class:on={open === 'chain'} onclick={() => show('chain')} title="File what's playing under another chain">
		<svg viewBox="0 0 24 24" width="13" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><path d="M10 13a5 5 0 0 0 7.5.5l3-3a5 5 0 0 0-7-7l-1.7 1.7"/><path d="M14 11a5 5 0 0 0-7.5-.5l-3 3a5 5 0 0 0 7 7l1.7-1.7"/></svg>
		{chainName ?? 'Chain'}
	</button>
	<button class="chip" class:on={open === 'note'} onclick={() => show('note')} title="Jot a liner note on this track">
		<svg viewBox="0 0 24 24" width="13" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 20h9"/><path d="M16.5 3.5a2.1 2.1 0 0 1 3 3L7 19l-4 1 1-4z"/></svg>
		Note
	</button>
	{#if profiles.length}
		<select class="chip" class:on={!!on} value={on ? String(on.id) : ''} onchange={switchTo}
			aria-label="Listening profile" title="The format to declare while your player sends none">
			<option value="">No profile</option>
			{#each profiles as p (p.id)}<option value={String(p.id)}>{p.name}</option>{/each}
		</select>
	{/if}
	{#if msg}<span class="said">✓ {msg}</span>{/if}
</div>

{#if open === 'chain'}
	<div class="drawer">
		<select bind:value={chainId} aria-label="Chain">
			<option value="">Choose a chain…</option>
			{#each chains as c}<option value={String(c.id)}>{c.name}</option>{/each}
		</select>
		<button class="btn btn-primary" style="font-size:12.5px;padding:6px 14px;" disabled={!chainId || busy} onclick={retag}>File it here</button>
	</div>
{:else if open === 'note'}
	<form class="drawer" onsubmit={(e) => { e.preventDefault(); saveNote(); }}>
		<input bind:value={note} placeholder="A line about this track…" maxlength="2000" aria-label="Note" />
		<button class="btn btn-primary" style="font-size:12.5px;padding:6px 14px;" disabled={!note.trim() || busy}>Save</button>
	</form>
{/if}
{#if err}<p role="alert" class="err">{err}</p>{/if}

<style>
	.deck-actions { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; margin-top: 12px; }
	.chip {
		display: inline-flex; align-items: center; gap: 6px;
		border: 1px solid var(--td-border); background: transparent; color: var(--td-muted);
		border-radius: 999px; padding: 4px 11px; font-size: 12.5px; cursor: pointer;
	}
	.chip:hover, .chip.on { color: var(--td-accent); border-color: var(--td-accent); }
	.said { font-size: 12.5px; color: var(--td-good-fg); }
	.drawer { display: flex; gap: 8px; margin-top: 10px; flex-wrap: wrap; }
	.drawer select, .drawer input {
		flex: 1; min-width: 180px; background: var(--td-sidebar); color: inherit;
		border: 1px solid var(--td-border); border-radius: 9px; padding: 6px 10px; font-size: 13px;
	}
	.err { margin: 8px 0 0; font-size: 12.5px; color: var(--td-bad-fg); }
</style>
