<script lang="ts">
	import { untrack } from 'svelte';
	// The names one artist is counted under, on its own page (#172): what the
	// Sanitiser's "Artist names" does (#154), for this artist only. Same
	// endpoints, same rules: a name folded here is undone here or there, and
	// which name the page shows follows the artist-names setting.
	import { api, type AliasSuggestion, type ArtistAlias } from '#lib/api.js';
	import { ApiError } from '#lib/errors.js';
	import ArtistInput from '#lib/components/ArtistInput.svelte';

	interface Props {
		/** The artist the page is about, as the page names it. */
		artist: string;
		onchanged?: () => void;
	}

	let { artist, onchanged }: Props = $props();

	const say = (e: unknown) => (e instanceof ApiError && e.reason ? e.reason : String(e));
	const plays = (n: number) => `${n.toLocaleString()} ${n === 1 ? 'play' : 'plays'}`;

	let aliases = $state<ArtistAlias[]>([]);
	let suggestions = $state<AliasSuggestion[]>([]);
	let loadedFor = $state('');
	let adding = $state(false);
	let typed = $state('');
	let busy = $state<Record<string, boolean>>({});
	let msg = $state('');
	let error = $state('');

	async function load(name: string) {
		loadedFor = name;
		try {
			const r = await api.artistAliases(name);
			if (loadedFor !== name) return;
			aliases = r.aliases;
			suggestions = r.suggestions;
		} catch {
			// Optional part of the page: without it the card just stays empty.
			aliases = [];
			suggestions = [];
		}
	}

	async function act(key: string, run: () => Promise<string>) {
		busy = { ...busy, [key]: true };
		msg = '';
		error = '';
		try {
			msg = await run();
			await load(artist);
			onchanged?.();
		} catch (e) {
			error = say(e);
		}
		busy = { ...busy, [key]: false };
	}

	const add = (name: string) =>
		act(`a:${name}`, async () => {
			const r = await api.confirmArtistAlias(name, artist);
			typed = '';
			adding = false;
			return `“${name}” is counted as ${artist} now (${plays(r.moved)} moved).`;
		});
	const undo = (a: ArtistAlias) =>
		act(`u:${a.alias}`, async () => {
			const r = await api.removeArtistAlias(a.alias);
			return `“${a.alias}” is its own artist again (${plays(r.moved)} moved back).`;
		});
	const reject = (s: AliasSuggestion) =>
		act(`r:${s.alias}`, async () => {
			await api.rejectArtistAlias(s.alias, s.canonical);
			return `“${s.alias}” stays apart.`;
		});

	function submit() {
		const name = typed.trim();
		if (name) add(name);
	}
	$effect.pre(() => {
		if (artist && artist !== loadedFor) untrack(() => load(artist));
	});
</script>

<div class="names">
	<span class="lbl">Also listed as</span>
	{#each aliases as a (a.alias)}
		<span class="chip" title={a.source === 'musicbrainz' ? 'Same MusicBrainz artist' : 'You said so'}>
			{a.alias}
			<button
				class="x"
				disabled={busy[`u:${a.alias}`]}
				onclick={() => undo(a)}
				title={`Count “${a.alias}” as its own artist again`}
				aria-label={`Count “${a.alias}” as its own artist again`}
			>
				<svg viewBox="0 0 24 24" width="11" fill="none" stroke="currentColor" stroke-width="3" stroke-linecap="round"><path d="M18 6L6 18"/><path d="M6 6l12 12"/></svg>
			</button>
		</span>
	{:else}
		<span class="none">no other names</span>
	{/each}
	{#if !adding}
		<button class="add" onclick={() => (adding = true)}>+ Add a name</button>
	{/if}
</div>

{#if suggestions.length}
	<div class="sugs">
		{#each suggestions as s (s.alias)}
			<div class="sug">
				<span>Maybe also <strong>{s.alias}</strong> <span class="dim">· {plays(s.alias_listens)} · {s.because}</span></span>
				<button class="btn btn-secondary" disabled={busy[`a:${s.alias}`]} onclick={() => add(s.alias)}>Count it here</button>
				<button class="btn btn-ghost" disabled={busy[`r:${s.alias}`]} onclick={() => reject(s)}>Not the same</button>
			</div>
		{/each}
	</div>
{/if}

{#if adding}
	<form class="addform" onsubmit={(e) => { e.preventDefault(); submit(); }}>
		<ArtistInput
			label={`A name to count as ${artist}`}
			placeholder="A name your listens use"
			bind:value={typed}
			exclude={[artist, ...aliases.map((a) => a.alias)]}
		/>
		<button class="btn btn-secondary" type="submit" disabled={!typed.trim() || busy[`a:${typed.trim()}`]}>Count as {artist}</button>
		<button class="btn btn-ghost" type="button" onclick={() => { adding = false; typed = ''; }}>Cancel</button>
	</form>
{/if}

{#if error}<p class="bad">{error}</p>{/if}
{#if msg}<p class="ok">{msg}</p>{/if}

<style>
	.names { display: flex; flex-wrap: wrap; gap: 6px; align-items: center; margin: 0 0 12px; font-size: 13px; }
	.lbl { color: var(--td-muted-2); font-size: 12px; letter-spacing: 0.04em; text-transform: uppercase; font-weight: 600; margin-right: 2px; }
	.chip {
		display: inline-flex; align-items: center; gap: 4px;
		border: 1px solid var(--td-border); border-radius: 999px; padding: 3px 6px 3px 11px;
		color: var(--td-text); background: var(--td-surface);
	}
	.x {
		display: inline-flex; border: 0; background: none; cursor: pointer; padding: 3px;
		border-radius: 999px; color: var(--td-muted-2);
	}
	.x:hover { color: var(--td-text); background: var(--td-track); }
	.none { color: var(--td-muted-3); }
	.add { border: 0; background: none; cursor: pointer; color: var(--td-accent); font-size: 13px; font-weight: 600; padding: 3px 4px; }
	.sugs { margin: 0 0 12px; }
	.sug { display: flex; flex-wrap: wrap; gap: 8px; align-items: center; font-size: 13px; padding: 4px 0; }
	.sug > span { flex: 1; min-width: 200px; }
	.dim { color: var(--td-muted-2); }
	.addform { display: flex; gap: 8px; align-items: center; flex-wrap: wrap; margin: 0 0 12px; max-width: 640px; }
	.ok { font-size: 13px; color: var(--td-good-fg); margin: 0 0 12px; }
	.bad { font-size: 13px; color: var(--td-bad-fg); background: var(--td-bad-bg); padding: 8px 10px; border-radius: 10px; margin: 0 0 12px; }
</style>
