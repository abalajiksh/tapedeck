<script lang="ts">
	// What a listen becomes before it is recorded (#207): your own edits, how
	// a joined artist credit is split, and which listens wait for a look.
	// Everything is one document, saved whole and tried before it is saved.
	import { onMount } from 'svelte';
	import { api } from '#lib/api.js';
	import type { HeldListen, PreprocessingPreview, PreprocessingRules } from '#lib/api.js';
	import { errorText } from '#lib/errors.js';
	import { timeAgo } from '#lib/utils.js';

	const FIELDS = [
		{ k: 'title', label: 'Title' }, { k: 'artist', label: 'Artist' }, { k: 'album', label: 'Album' }
	] as const;
	const ABOUT = [
		...FIELDS, { k: 'player', label: 'Player' }, { k: 'service', label: 'Service' }, { k: 'source', label: 'Source' }
	] as const;

	let rules = $state<PreprocessingRules | null>(null);
	let builtin = $state<string[]>([]);
	/** Lists are typed one to a line. */
	let extra = $state('');
	let only = $state('');
	let ignore = $state('');
	let saved = $state('');
	let held = $state<HeldListen[]>([]);
	let heldTotal = $state(0);
	let preview = $state<PreprocessingPreview | null>(null);
	let busy = $state(false);
	let msg = $state('');
	let err = $state('');

	/** Not trimmed: the spaces around " & " are part of the delimiter. */
	const lines = (s: string) => s.split('\n').filter((l) => l.trim());
	let doc = $derived(rules && {
		...rules,
		artists: { ...rules.artists, delimiters: lines(only), delimiters_extra: lines(extra), ignore: lines(ignore).map((l) => l.trim()) }
	});
	let changed = $derived(!!doc && JSON.stringify(doc) !== saved);
	// A preview is of the rules as they were when it ran.
	let previewed = $state('');
	$effect.pre(() => {
		if (preview && doc && JSON.stringify(doc) !== previewed) preview = null;
	});

	onMount(load);
	async function load() {
		try {
			const r = await api.getPreprocessing();
			rules = r.rules;
			builtin = r.builtin_delimiters;
			extra = r.rules.artists.delimiters_extra.join('\n');
			only = r.rules.artists.delimiters.join('\n');
			ignore = r.rules.artists.ignore.join('\n');
			saved = JSON.stringify(r.rules);
			await loadHeld();
		} catch (e) {
			err = errorText(e);
		}
	}
	async function loadHeld() {
		const h = await api.getHeldListens();
		held = h.listens;
		heldTotal = h.total;
	}
	async function run(what: () => Promise<void>) {
		busy = true; msg = ''; err = '';
		try { await what(); } catch (e) { err = errorText(e); }
		busy = false;
	}
	const tryIt = () => run(async () => {
		const sent = JSON.stringify(doc);
		preview = await api.previewPreprocessing(doc!);
		previewed = sent;
	});
	const save = () => run(async () => {
		await api.savePreprocessing(doc!);
		saved = JSON.stringify(doc);
		msg = 'Saved. New listens go through these from now on.';
	});
	const release = (l: HeldListen, forward: boolean) => run(async () => {
		const d = drafts[l.scrobble_id];
		// Only what was changed: an unchanged artist is not a correction.
		const fixed = Object.fromEntries(Object.entries(d ?? {}).filter(([k, v]) => v !== ((l as any)[k] ?? '')));
		if (Object.keys(fixed).length) await api.patchScrobble(l.scrobble_id, fixed);
		await api.releaseHeldListen(l.scrobble_id, forward);
		delete drafts[l.scrobble_id];
		await loadHeld();
	});
	const remove = (l: HeldListen) => run(async () => {
		await api.deleteScrobble(l.scrobble_id);
		confirming = null;
		await loadHeld();
	});
	let confirming = $state<number | null>(null);
	/** The listens being corrected, by id. */
	let drafts = $state<Record<number, { title: string; artist: string; album: string }>>({});
	function edit(l: HeldListen) {
		drafts[l.scrobble_id] = { title: l.title, artist: l.artist, album: l.album ?? '' };
	}

	function addEdit() {
		rules!.edits = [...rules!.edits, { field: 'title', search: '', replace: '', when: [] }];
	}
	function addReview() {
		rules!.review = [...rules!.review, { name: '', when: [{ field: 'title', matches: '' }], heard_under: null }];
	}
	const without = <T,>(list: T[], i: number) => list.filter((_, n) => n !== i);
	const said = (n: { title: string; artists: string[]; album?: string | null }) =>
		`${n.title} — ${n.artists.join('; ')}${n.album ? ` · ${n.album}` : ''}`;
	const listens = (n: number) => `${n.toLocaleString()} listen${n === 1 ? '' : 's'}`;
</script>

{#if heldTotal}
	<div class="panel box" id="held">
		<h3 class="h-display">Held for review · {heldTotal.toLocaleString()}</h3>
		<p class="hint">
			Your rules below held these. They are recorded and counted; only forwarding waits. Last.fm refuses a listen more
			than two weeks old.
		</p>
		<ul aria-label="Held for review">
			{#each held as l (l.scrobble_id)}
				<li>
					<div class="what">
						{#if drafts[l.scrobble_id]}
							<div class="fields">
								<input class="input" bind:value={drafts[l.scrobble_id].title} aria-label="Title" />
								<input class="input" bind:value={drafts[l.scrobble_id].artist} aria-label="Artist" />
								<input class="input" bind:value={drafts[l.scrobble_id].album} aria-label="Album" placeholder="No album" />
							</div>
						{:else}
							<strong>{l.title}</strong>
							<span>{l.artist}{l.album ? ` · ${l.album}` : ''}</span>
						{/if}
						<span class="sub">
							{timeAgo(l.timestamp)}{l.media_player ? ` on ${l.media_player}` : ''}{l.listened_ms != null
								? `, heard for ${Math.round(l.listened_ms / 1000)} s` : ''}{l.rule ? ` · held by “${l.rule}”` : ''}
						</span>
					</div>
					<span class="acts">
						{#if confirming === l.scrobble_id}
							<button class="btn btn-secondary sm" disabled={busy} onclick={() => remove(l)}>Delete it for good</button>
							<button class="btn btn-ghost sm" onclick={() => (confirming = null)}>Cancel</button>
						{:else}
							{#if !drafts[l.scrobble_id]}<button class="btn btn-ghost sm" onclick={() => edit(l)}>Edit</button>{/if}
							{#if l.forwards}<button class="btn btn-primary sm" disabled={busy} onclick={() => release(l, true)}>Forward</button>{/if}
							<button class="btn btn-secondary sm" disabled={busy} onclick={() => release(l, false)}>{l.forwards ? 'Keep here only' : 'Keep'}</button>
							<button class="btn btn-ghost sm" onclick={() => (confirming = l.scrobble_id)}>Delete</button>
						{/if}
					</span>
				</li>
			{/each}
		</ul>
	</div>
{/if}

<div class="panel box" id="preprocessing">
	<h3 class="h-display">Before a listen is recorded</h3>
	<p class="hint">
		Your own rules, run on every new listen and import. What was sent is kept on the listen, and history you already have
		stays as it is. Plain text matches exactly; <code>/like this/i</code> is a regular expression.
	</p>

	{#if rules}
		<h4>Edits</h4>
		<p class="hint">Find something in a field and replace it, or leave the replacement empty to remove it. These run first, top to bottom.</p>
		{#each rules.edits as e, i}
			<div class="rule" role="group" aria-label="Edit {i + 1}">
				<select class="input" bind:value={e.field} aria-label="Field">
					{#each FIELDS as f}<option value={f.k}>{f.label}</option>{/each}
				</select>
				<input class="input grow" bind:value={e.search} placeholder="Find" aria-label="Find" />
				<input class="input grow" bind:value={e.replace} placeholder="Replace with nothing" aria-label="Replace with" />
				<button class="btn btn-ghost sm" aria-label="Remove edit {i + 1}" onclick={() => (rules!.edits = without(rules!.edits, i))}>Remove</button>
				{#each e.when as c, j}
					<div class="when">
						<span>only if</span>
						<select class="input" bind:value={c.field} aria-label="Condition on">
							{#each ABOUT as f}<option value={f.k}>{f.label}</option>{/each}
						</select>
						<span>has</span>
						<input class="input grow" bind:value={c.matches} aria-label="Condition text" />
						<button class="btn btn-ghost sm" aria-label="Remove condition" onclick={() => (e.when = without(e.when, j))}>Remove</button>
					</div>
				{/each}
				<button class="btn btn-ghost sm" onclick={() => (e.when = [...e.when, { field: 'artist', matches: '' }])}>+ Condition</button>
			</div>
		{/each}
		<button class="btn btn-secondary sm" onclick={addEdit}>+ Edit</button>

		<h4>Splitting artists</h4>
		<label class="check"><input type="checkbox" bind:checked={rules.artists.from_artist} /> Split a joined artist into everyone it credits</label>
		<label class="check"><input type="checkbox" bind:checked={rules.artists.from_title} /> Also credit guests named in the title, like “(feat. …)”</label>
		<label class="check"><input type="checkbox" bind:checked={rules.artists.split_lists} /> Split even when the player sent a proper list of artists</label>
		<div class="cols">
			<label>Also split on
				<textarea class="input" rows="4" bind:value={extra} placeholder={'&\nx'}></textarea>
				<span class="sub">One to a line, used with the built-in ones: {builtin.map((b) => b.trim()).join('  ')}</span>
			</label>
			<label>Never split
				<textarea class="input" rows="4" bind:value={ignore} placeholder={'Simon & Garfunkel\nCrosby, Stills, Nash & Young'}></textarea>
				<span class="sub">One name to a line, in any case.</span>
			</label>
			<label>Split only on
				<textarea class="input" rows="4" bind:value={only}></textarea>
				<span class="sub">Replaces the built-in ones. Usually empty.</span>
			</label>
		</div>

		<h4>Hold for review</h4>
		<p class="hint">A matching listen is recorded, then waits here until you forward it, correct it or delete it. Imports are never held.</p>
		{#each rules.review as r, i}
			<div class="rule" role="group" aria-label="Review rule {i + 1}">
				<input class="input grow" bind:value={r.name} placeholder="Name (optional)" aria-label="Rule name" maxlength="100" />
				<button class="btn btn-ghost sm" aria-label="Remove review rule {i + 1}" onclick={() => (rules!.review = without(rules!.review, i))}>Remove</button>
				{#each r.when as c, j}
					<div class="when">
						<span>{j ? 'and' : 'if'}</span>
						<select class="input" bind:value={c.field} aria-label="Condition on">
							{#each ABOUT as f}<option value={f.k}>{f.label}</option>{/each}
						</select>
						<span>has</span>
						<input class="input grow" bind:value={c.matches} aria-label="Condition text" />
						<button class="btn btn-ghost sm" aria-label="Remove condition" onclick={() => (r.when = without(r.when, j))}>Remove</button>
					</div>
				{/each}
				<div class="when">
					<label>{r.when.length ? 'and' : 'if'} heard for less than
						<input class="input secs" type="number" min="1" bind:value={r.heard_under} aria-label="Seconds" placeholder="any" /> seconds</label>
				</div>
				<button class="btn btn-ghost sm" onclick={() => (r.when = [...r.when, { field: 'artist', matches: '' }])}>+ Condition</button>
			</div>
		{/each}
		<button class="btn btn-secondary sm" onclick={addReview}>+ Review rule</button>

		<div class="bar">
			<button class="btn btn-secondary" disabled={busy} onclick={tryIt}>Try on my history</button>
			<button class="btn btn-primary" disabled={busy || !changed} onclick={save}>Save rules</button>
			{#if msg && !changed}<span class="ok" role="status">✓ {msg}</span>{/if}
		</div>
		{#if err}<p role="alert" class="err">{err}</p>{/if}

		{#if preview}
			<div class="preview" role="status">
				<p class="hint">
					{#if preview.affected}
						Of your latest {listens(preview.listens)}, {preview.affected.toLocaleString()} would have been recorded differently or
						held{preview.changes.length === 100 ? '. The first 100:' : ':'}
					{:else}
						None of your latest {listens(preview.listens)} would have been recorded differently.
					{/if}
				</p>
				<ul aria-label="What would change">
					{#each preview.changes as c}
						<li>
							<div class="what">
								<span class="sub">{said(c.before)}</span>
								<strong>{said(c.after)}</strong>
							</div>
							<span class="sub acts">{listens(c.plays)}{c.held ? ', held' : ''}</span>
						</li>
					{/each}
				</ul>
			</div>
		{/if}
	{:else if err}
		<p role="alert" class="err">{err}</p>
	{/if}
</div>

<style>
	.box { border-radius: 22px; padding: 24px; margin-bottom: 18px; }
	h3 { font-size: 19px; margin: 0 0 4px; }
	h4 { font-size: 14px; font-weight: 600; margin: 24px 0 6px; }
	.hint { font-size: 13px; color: var(--td-muted); margin: 0 0 12px; max-width: 72ch; line-height: 1.45; }
	.rule { display: flex; flex-wrap: wrap; gap: 8px; align-items: center; padding: 10px 0; border-bottom: 1px solid var(--td-border); margin-bottom: 8px; }
	.rule .input, .when .input { width: auto; min-width: 0; }
	.grow { flex: 1 1 160px; }
	.when { flex-basis: 100%; display: flex; flex-wrap: wrap; gap: 8px; align-items: center; font-size: 13px; color: var(--td-muted); padding-left: 14px; }
	.secs { max-width: 90px; }
	.check { display: flex; gap: 8px; align-items: center; font-size: 13.5px; margin: 6px 0; }
	.cols { display: grid; grid-template-columns: repeat(auto-fit, minmax(200px, 1fr)); gap: 14px; margin-top: 12px; font-size: 13px; }
	.cols label { display: flex; flex-direction: column; gap: 6px; }
	textarea { font: inherit; font-size: 13px; resize: vertical; border-radius: 14px; }
	.sm { font-size: 12.5px; padding: 4px 11px; }
	.sub { font-size: 12.5px; color: var(--td-muted-2); white-space: pre-wrap; }
	.bar { display: flex; flex-wrap: wrap; gap: 10px; align-items: center; margin-top: 24px; }
	.ok { font-size: 13px; color: var(--td-good-fg); }
	.err { margin: 10px 0 0; font-size: 13px; color: var(--td-bad-fg); overflow-wrap: anywhere; }
	.preview { margin-top: 18px; }
	ul { list-style: none; margin: 0; padding: 0; }
	li { display: flex; flex-wrap: wrap; gap: 10px; align-items: center; padding: 9px 0; border-bottom: 1px solid var(--td-border); font-size: 13.5px; }
	li:last-child { border-bottom: 0; }
	.what { flex: 1 1 260px; min-width: 0; display: flex; flex-direction: column; gap: 2px; overflow-wrap: anywhere; }
	.fields { display: flex; flex-direction: column; gap: 6px; }
	.acts { margin-left: auto; display: inline-flex; flex-wrap: wrap; gap: 6px; }
</style>
