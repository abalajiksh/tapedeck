<script lang="ts">
	// "Delete my last N listens" (#153). The server deletes nothing until it
	// has shown exactly which listens would go, and then deletes only those.
	import { api } from '#lib/api.js';
	import type { DeleteLastAnswer } from '#lib/api.js';
	import { ApiError } from '#lib/errors.js';
	import { createEventDispatcher } from 'svelte';

	const dispatch = createEventDispatcher<{ deleted: number }>();
	let count = 1;
	let preview: DeleteLastAnswer | null = null;
	let busy = false;
	let msg = '';
	let err = '';

	const when = (t: number) => new Date(t * 1000).toLocaleString();

	async function look() {
		busy = true; err = ''; msg = '';
		try { preview = await api.deleteLast(count); }
		catch (e) { err = e instanceof ApiError && e.reason ? e.reason : 'Could not list them'; }
		busy = false;
	}
	async function confirm() {
		if (!preview?.confirm) return;
		busy = true; err = '';
		try {
			const r = await api.deleteLast(count, preview.confirm);
			msg = `Deleted ${r.deleted} listen${r.deleted === 1 ? '' : 's'}.`;
			dispatch('deleted', r.deleted ?? 0);
			preview = null;
		} catch (e) {
			err = e instanceof ApiError && e.reason ? e.reason : 'Delete failed';
			preview = null;
		}
		busy = false;
	}
</script>

<div class="dl">
	<label>Delete my last
		<input type="number" min="1" max="200" bind:value={count} on:input={() => (preview = null)} aria-label="How many listens" />
		listens</label>
	<button class="btn btn-secondary" disabled={busy || !(count >= 1 && count <= 200)} on:click={look}>Show which</button>
	{#if msg}<span class="ok">✓ {msg}</span>{/if}
</div>
{#if preview?.listens}
	{#if preview.listens.length === 0}
		<p class="hint">There are no listens to delete.</p>
	{:else}
		<p class="hint">These {preview.listens.length} will be deleted, with any notes written on them. This can't be undone, and Last.fm and ListenBrainz keep their copies.</p>
		<ol>
			{#each preview.listens as l}
				<li><strong>{l.title}</strong> — {l.artist}{#if l.album} · {l.album}{/if} <span>{when(l.timestamp)}</span></li>
			{/each}
		</ol>
		<div style="display:flex;gap:8px;">
			<button class="btn btn-secondary" on:click={() => (preview = null)}>Cancel</button>
			<button class="btn btn-primary" style="background:#b2622d;" disabled={busy} on:click={confirm}>Delete these {preview.listens.length}</button>
		</div>
	{/if}
{/if}
{#if err}<p role="alert" class="err">{err}</p>{/if}

<style>
	.dl { display: flex; align-items: center; gap: 10px; flex-wrap: wrap; }
	.dl input { width: 64px; margin: 0 6px; background: var(--td-sidebar); color: inherit; border: 1px solid var(--td-border); border-radius: 8px; padding: 5px 8px; }
	.dl label { font-size: 13.5px; }
	.ok { font-size: 13px; color: var(--td-good-fg); }
	.hint { font-size: 13px; color: var(--td-muted); margin: 12px 0 6px; max-width: 64ch; }
	ol { margin: 0 0 12px; padding-left: 22px; font-size: 13px; max-height: 240px; overflow: auto; }
	ol li { padding: 2px 0; }
	ol span { color: var(--td-muted-2); font-size: 12px; margin-left: 6px; }
	.err { margin: 8px 0 0; font-size: 13px; color: var(--td-bad-fg); }
</style>
