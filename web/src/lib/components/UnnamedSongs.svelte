<!--
	Imported songs whose artist the export never said (#187). Their plays are not
	listens until somebody is named, so this is the only place they show.
-->
<script lang="ts">
	import { onMount } from 'svelte';
	import { api, type UnnamedSong } from '#lib/api.js';
	import { ApiError } from '#lib/errors.js';
	import { formatDate } from '#lib/utils.js';

	let { onnamed }: { onnamed?: () => void } = $props();

	const say = (e: unknown) => (e instanceof ApiError && e.reason ? e.reason : String(e));
	const PAGE = 20;

	let songs = $state<UnnamedSong[]>([]);
	let shown = $state(PAGE);
	let typed = $state<Record<number, string>>({});
	let msg = $state<Record<number, string>>({});
	let busy = $state<Record<number, boolean>>({});
	/** Named or left out here: kept on screen, saying what happened. */
	let settled = $state<Record<number, boolean>>({});
	let asking = $state(false);
	let askMsg = $state('');

	export async function load() {
		try { songs = (await api.unnamedSongs()).songs; msg = {}; settled = {}; } catch { /* optional */ }
	}
	onMount(load);

	const count = (n: number, what: string) => `${n} ${what}${n === 1 ? '' : 's'}`;
	const summary = (s: UnnamedSong) => {
		const [from, to] = [formatDate(s.first), formatDate(s.last)];
		return [
			s.album,
			count(s.plays, 'play') + (s.skips ? `, ${count(s.skips, 'skip')}` : ''),
			from === to ? from : `${from} to ${to}`
		].filter(Boolean).join(' · ');
	};
	const listens = (n: number) => count(n, 'listen');

	async function act(s: UnnamedSong, what: () => Promise<string | null>) {
		busy = { ...busy, [s.id]: true };
		try {
			const done = await what();
			if (done) { msg = { ...msg, [s.id]: done }; settled = { ...settled, [s.id]: true }; }
		} catch (e) {
			msg = { ...msg, [s.id]: say(e) };
		}
		busy = { ...busy, [s.id]: false };
	}
	const name = (s: UnnamedSong, artist: string) => act(s, async () => {
		const r = await api.nameUnnamedSong(s.id, artist);
		onnamed?.();
		return `By ${artist}: ${listens(r.added)} added${r.already_held ? `, ${r.already_held} already here` : ''}.`;
	});
	const leaveOut = (s: UnnamedSong) => act(s, async () => {
		await api.dismissUnnamedSong(s.id);
		return 'Left out. Importing the export again leaves it out too.';
	});

	/** Ask MusicBrainz about every song it has not been asked about. */
	async function askAll() {
		asking = true; askMsg = '';
		const open = songs.filter((s) => !s.asked && !settled[s.id]);
		let named = 0;
		let asked = 0;
		try {
			for (const [i, s] of open.entries()) {
				askMsg = `Asking MusicBrainz, ${i + 1} of ${open.length}…`;
				if ((await api.lookUpUnnamedSong(s.id)).artist) named++;
				asked++;
			}
			askMsg = `MusicBrainz named ${named} of ${open.length}.`;
		} catch (e) {
			askMsg = say(e);
		}
		asking = false;
		if (named) onnamed?.();
		if (asked) await load();
	}

	let unasked = $derived(songs.filter((s) => !s.asked && !settled[s.id]).length);
</script>

{#if songs.length}
	<section class="panel" style="border-radius:22px;padding:24px;margin-bottom:18px;" aria-labelledby="unnamed-h">
		<h3 id="unnamed-h" class="h-display" style="font-size:19px;margin-bottom:4px;">Waiting for an artist</h3>
		<p class="lede">
			These came from an export that names the song and not who made it, and MusicBrainz wasn't
			sure. Say who it is and the plays join your history.
		</p>
		{#if unasked || askMsg}
			<div class="bar">
				{#if unasked}
					<button class="btn btn-secondary" disabled={asking} onclick={askAll}>
						Look up {unasked} on MusicBrainz
					</button>
				{/if}
				<span class="sub" role="status">{askMsg}</span>
			</div>
		{/if}
		{#each songs.slice(0, shown) as s (s.id)}
			<div class="item">
				<div class="name">{s.title}</div>
				<div class="sub">
					{summary(s)}
				</div>
				{#if msg[s.id]}<p class="sub" role="status">{msg[s.id]}</p>{/if}
				{#if !settled[s.id]}
					<div class="picks">
						{#each s.candidates as c (c.mbid)}
							<button class="btn btn-secondary" disabled={busy[s.id]} onclick={() => name(s, c.artist)}
								title={[c.album && `on ${c.album}`, ...c.why].filter(Boolean).join(' · ')}>{c.artist.replaceAll('; ', ', ')}</button>
						{/each}
					</div>
					<form class="picks" onsubmit={(e) => { e.preventDefault(); name(s, (typed[s.id] ?? '').trim()); }}>
						<input class="input" aria-label={`Artist of ${s.title}`} placeholder={s.candidates.length ? 'Someone else' : 'Artist'} maxlength="500"
							bind:value={typed[s.id]}>
						<button class="btn btn-secondary" disabled={busy[s.id] || !(typed[s.id] ?? '').trim()}>Save</button>
						<button type="button" class="btn btn-ghost" disabled={busy[s.id]} onclick={() => leaveOut(s)}>Leave out</button>
					</form>
				{/if}
			</div>
		{/each}
		{#if songs.length > shown}
			<button class="btn btn-ghost" onclick={() => (shown += PAGE)}>Show more ({songs.length - shown} left)</button>
		{/if}
	</section>
{/if}

<style>
	.lede { font-size: 13px; color: var(--td-muted); margin: 0 0 12px; max-width: 68ch; }
	.bar, .picks { display: flex; gap: 8px; align-items: center; flex-wrap: wrap; margin-top: 8px; }
	.bar { margin-bottom: 14px; }
	.item { padding: 14px 0; border-top: 1px solid var(--td-border); }
	.name { font-weight: 600; font-size: 14.5px; overflow-wrap: anywhere; }
	.sub { font-size: 12.5px; color: var(--td-muted); margin: 2px 0 0; }
	.picks .input { max-width: 240px; }
</style>
