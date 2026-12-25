<script lang="ts">
	// One artist under several names (#154): 이문세 and "Lee Moon Sae". Spellings
	// that share a MusicBrainz artist ID fold by themselves; a spelling with no
	// ID is only suggested here, and folds once you say so. Undo puts back what
	// each source sent.
	import { onMount } from 'svelte';
	import { api, type AliasSuggestion, type ArtistAlias } from '#lib/api.js';
	import { ApiError } from '#lib/errors.js';
	import ArtistInput from '#lib/components/ArtistInput.svelte';

	const say = (e: unknown) => (e instanceof ApiError && e.reason ? e.reason : String(e));
	const plays = (n: number) => `${n.toLocaleString()} ${n === 1 ? 'play' : 'plays'}`;

	let aliases = $state<ArtistAlias[]>([]);
	let suggestions = $state<AliasSuggestion[]>([]);
	let loaded = $state(false);
	let busy = $state<Record<string, boolean>>({});
	let msg = $state('');
	let error = $state('');
	let alias = $state('');
	let canonical = $state('');
	let showAll = $state(false);

	async function load() {
		try {
			const r = await api.artistAliases();
			aliases = r.aliases;
			suggestions = r.suggestions;
			error = '';
		} catch (e) {
			error = say(e);
		}
		loaded = true;
	}
	onMount(load);

	async function act(key: string, run: () => Promise<string>) {
		busy = { ...busy, [key]: true };
		msg = '';
		error = '';
		try {
			msg = await run();
			await load();
		} catch (e) {
			error = say(e);
		}
		busy = { ...busy, [key]: false };
	}
	const merge = (a: string, c: string) =>
		act(`m:${a}`, async () => {
			const r = await api.confirmArtistAlias(a, c);
			return `“${a}” is counted as ${c} now (${plays(r.moved)} moved).`;
		});
	const reject = (s: AliasSuggestion) =>
		act(`r:${s.alias}`, async () => {
			await api.rejectArtistAlias(s.alias, s.canonical);
			return `“${s.alias}” and ${s.canonical} stay apart.`;
		});
	const undo = (a: ArtistAlias) =>
		act(`u:${a.alias}`, async () => {
			const r = await api.removeArtistAlias(a.alias);
			return `“${a.alias}” is its own artist again (${plays(r.moved)} moved back).`;
		});
	async function mergeTyped() {
		if (!alias.trim() || !canonical.trim()) return;
		await merge(alias.trim(), canonical.trim());
		if (!error) { alias = ''; canonical = ''; }
	}

	let shown = $derived(showAll ? aliases : aliases.slice(0, 12));
</script>

<div class="panel" style="border-radius:22px;padding:24px;margin-bottom:18px;">
	<h3 class="h-display" style="font-size:19px;margin-bottom:4px;">Artist names</h3>
	<p class="lede">
		One artist can arrive under several names — 이문세 from one player, “Lee Moon Sae” from another.
		Names that share a MusicBrainz artist ID are counted together by themselves, but only names
		MusicBrainz lists for that artist. A name with no ID is counted together only once you say so.
		Your listens keep the name each source sent, so anything here can be undone.
	</p>

	{#if error}<p class="bad">{error}</p>{/if}
	{#if msg}<p class="ok">{msg}</p>{/if}

	{#if suggestions.length}
		<div class="group">Maybe the same artist · {suggestions.length}</div>
		{#each suggestions as s (s.alias)}
			<div class="item row">
				<div class="what">
					<div class="name">{s.alias} <span class="dim">· {plays(s.alias_listens)}</span></div>
					<div class="name"><span class="dim">same as</span> {s.canonical} <span class="dim">· {plays(s.canonical_listens)}</span></div>
					<div class="sub">{s.because}</div>
				</div>
				<div class="actions">
					<button
						class="btn btn-secondary"
						disabled={busy[`m:${s.alias}`]}
						aria-label={`Count ${s.alias} as ${s.canonical}`}
						onclick={() => merge(s.alias, s.canonical)}>Same artist</button>
					<button
						class="btn btn-ghost"
						disabled={busy[`r:${s.alias}`]}
						aria-label={`${s.alias} and ${s.canonical} are not the same`}
						onclick={() => reject(s)}>Not the same</button>
				</div>
			</div>
		{/each}
	{:else if loaded}
		<p class="lede small">No suggestions right now. MusicBrainz's names for your artists arrive in the background.</p>
	{/if}

	<div class="group">Count one name as another</div>
	<form class="row typed" onsubmit={(e) => { e.preventDefault(); mergeTyped(); }}>
		<ArtistInput label="The name to fold away" placeholder="Lee Moon Sae" bind:value={alias} />
		<span class="dim">as</span>
		<ArtistInput label="The artist to count it as" placeholder="이문세" bind:value={canonical} exclude={[alias]} />
		<button class="btn btn-secondary" type="submit" disabled={!alias.trim() || !canonical.trim() || busy[`m:${alias.trim()}`]}>Count together</button>
	</form>

	{#if aliases.length}
		<div class="group">Counted together · {aliases.length}</div>
		{#each shown as a (a.alias)}
			<div class="item row">
				<div style="flex:1;min-width:0;">
					<div class="name">{a.alias} <span class="dim">→</span> {a.canonical}</div>
					<div class="sub">{a.source === 'musicbrainz' ? 'Same MusicBrainz artist' : 'You said so'}</div>
				</div>
				<button class="btn btn-ghost" disabled={busy[`u:${a.alias}`]} onclick={() => undo(a)}>Undo</button>
			</div>
		{/each}
		{#if aliases.length > 12}
			<button class="btn btn-ghost" onclick={() => (showAll = !showAll)}>{showAll ? 'Show fewer' : `Show all ${aliases.length}`}</button>
		{/if}
	{/if}
</div>

<style>
	.lede { font-size: 13px; color: var(--td-muted); margin: 0 0 10px; max-width: 64ch; }
	.lede.small { font-size: 12.5px; color: var(--td-muted-3); }
	.group { font-size: 12px; font-weight: 600; letter-spacing: 0.04em; text-transform: uppercase; color: var(--td-muted-2); margin: 16px 0 4px; }
	.item { padding: 10px 0; border-top: 1px solid var(--td-border); }
	.row { display: flex; flex-direction: row; gap: 12px; align-items: center; flex-wrap: wrap; }
	.name { font-size: 14px; font-weight: 600; }
	.sub { font-size: 12.5px; color: var(--td-muted); }
	.what { flex: 1 1 260px; min-width: 0; overflow-wrap: anywhere; }
	.dim { color: var(--td-muted-2); font-weight: 400; }
	.actions { display: flex; gap: 10px; align-items: center; flex-wrap: wrap; }
	.ok { font-size: 13px; color: var(--td-good-fg); margin: 0 0 8px; }
	.bad { font-size: 13px; color: var(--td-bad-fg); background: var(--td-bad-bg); padding: 8px 10px; border-radius: 10px; }
</style>
