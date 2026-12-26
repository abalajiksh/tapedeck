<script lang="ts">
	/** The liner note on a week, a month or a year. It hangs off the period's
	 *  key, which never changes shape, so the note stays with what it is about. */
	import { onMount } from 'svelte';
	import { api, type Note } from '#lib/api.js';
	import { errorText } from '#lib/errors.js';

	interface Props {
		unit: 'week' | 'month' | 'year';
		periodKey: string;
		/** "August 2026". */
		label: string;
	}
	let { unit, periodKey, label }: Props = $props();

	let note = $state<Note | null>(null);
	let ready = $state(false);
	let editing = $state(false);
	let draft = $state('');
	let busy = $state(false);
	let error = $state('');
	let box = $state<HTMLTextAreaElement>();

	onMount(async () => {
		try {
			note = (await api.noteFor({ period_unit: unit, period_key: periodKey })).note;
			editing = !note;
			ready = true;
		} catch (e) {
			error = `Could not read your note. ${errorText(e)}`;
		}
	});

	/** Open for writing, and bring it into view. */
	export function write() {
		if (!ready) return;
		if (!editing) edit();
		requestAnimationFrame(() => {
			box?.scrollIntoView({ block: 'center' });
			box?.focus({ preventScroll: true });
		});
	}
	function edit() {
		draft = note?.body_md ?? '';
		editing = true;
	}
	async function act(work: () => Promise<void>) {
		busy = true;
		error = '';
		try {
			await work();
		} catch (e) {
			error = errorText(e);
		}
		busy = false;
	}
	const save = () => act(async () => {
		note = await api.saveNote({ period_unit: unit, period_key: periodKey, body_md: draft });
		editing = false;
	});
	const remove = () => act(async () => {
		if (!note) return;
		await api.deleteNote(note.id);
		note = null;
		draft = '';
		editing = true;
	});
</script>

<section class="s-sec">
	<div class="s-head"><div><h2>Your note on {label}</h2><p class="s-mu">Kept in your <a class="s-link" href="/notes">Liner Notes</a>.</p></div></div>
	{#if error}<p class="bad" role="alert">{error}</p>{/if}
	{#if ready && editing}
		<textarea class="input" rows="5" bind:this={box} bind:value={draft} aria-label="Your note on {label}" placeholder="What was going on?"></textarea>
		<p class="s-note">Markdown works, and so do links like [[album:…]], [[artist:…]] and [[gear:…]].</p>
		<div class="acts">
			<button class="btn btn-primary" onclick={save} disabled={busy || !draft.trim()}>{busy ? 'Saving…' : 'Save note'}</button>
			{#if note}<button class="btn btn-secondary" onclick={() => (editing = false)} disabled={busy}>Cancel</button>{/if}
		</div>
	{:else if note}
		<!-- Rendered and cleaned on the server. -->
		<div class="body">{@html note.body_html ?? ''}</div>
		<div class="acts">
			<button class="btn btn-secondary" onclick={edit}>Edit</button>
			<button class="btn btn-secondary" onclick={remove} disabled={busy}>Delete</button>
		</div>
	{/if}
</section>

<style>
	textarea { width: 100%; box-sizing: border-box; font: inherit; line-height: 1.6; resize: vertical; }
	.acts { display: flex; gap: 8px; margin-top: 14px; }
	.bad { color: var(--td-bad-fg); }
	.body { line-height: 1.65; max-width: 72ch; }
	.body :global(p) { margin: 0 0 10px; }
</style>
