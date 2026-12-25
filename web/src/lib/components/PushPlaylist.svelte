<script lang="ts">
	import { onMount } from 'svelte';
	import { api, type PlaylistTarget, type PlaylistPushTrack, type PlaylistPushResult } from '#lib/api.js';
	import {
		hasLibraryChoice, libraryToSend, playlistTargets, startingLibrary, suggestPlaylistName
	} from '#lib/playlists.js';

	interface Props {
		/**
	 * Send a generated list of tracks to a media server as a playlist.
	 *
	 * Deliberately generic: Rediscovery's collections use it today and the
	 * genre-map playlists will use the same component, because the question
	 * ("which of your servers, and what should it be called?") does not change
	 * with what produced the list.
	 *
	 * Two things it will not do. It never appears when the user has no server
	 * connected — a button that can only ever fail is worse than an absent one,
	 * the same call the Rediscovery cards already made about Play and Queue. And
	 * it never claims more than happened: a push that lands nine of twelve says
	 * so and names the three, because a library is not the same set as a
	 * listening history and the gap is normal rather than an error.
	 */
		tracks?: PlaylistPushTrack[];
		/** What the list is called, used to seed the playlist name. */
		title?: string;
		/** The collection's accent, so the button belongs to the card it sits on. */
		accent?: string;
		/** Smaller button, for a card footer rather than a page header. */
		compact?: boolean;
	}

	let {
		tracks = [],
		title = 'Playlist',
		accent = '',
		compact = false
	}: Props = $props();

	let targets = $state<PlaylistTarget[]>([]);
	let open = $state(false);
	let chosen = $state<number | null>(null);
	const target = $derived(targets.find((t) => t.source_id === chosen));
	/** The library the push is limited to (#213); '' for all of them. */
	let library = $state('');
	let name = $state('');
	let pushing = $state(false);
	let result = $state<PlaylistPushResult | null>(null);
	let error = $state('');
	/** Which misses have been settled by hand this session, keyed
	 *  `artist\u0000title`. Local rather than re-fetched: the push result is a
	 *  report of what happened, and re-running it to see one row change would
	 *  cost the far end another thirty searches. */
	let pinned = $state(new Set<string>());
	let pinning = $state('');
	const missKey = (m: { artist: string; title: string }) => `${m.artist}\u0000${m.title}`;

	/**
	 * Take the far end at its word about one track.
	 *
	 * The candidates were always in the response and were always a dead end —
	 * plausible names you could read and then go and fix somewhere else. This
	 * records a *manual* resolution, which never expires and which no later
	 * automatic guess overwrites, so the next push gets it right without being
	 * asked again.
	 */
	async function pin(m: PlaylistPushTrack, cand: { id: string; label: string }) {
		if (chosen == null) return;
		pinning = missKey(m) + cand.id;
		try {
			await api.setPlaylistMatch({
				source_id: chosen,
				library_id: result?.library?.id,
				artist: m.artist,
				title: m.title,
				remote_id: cand.id,
				remote_label: cand.label
			});
			pinned = new Set(pinned).add(missKey(m));
		} catch (e) {
			error = clean(e);
		}
		pinning = '';
	}

	const clean = (e: unknown) => String(e).replace(/^API \d+: /, '');

	function start() {
		result = null;
		error = '';
		name = suggestPlaylistName(title);
		choose(targets[0]);
		open = true;
	}

	function choose(t: PlaylistTarget | undefined) {
		chosen = t?.source_id ?? null;
		library = startingLibrary(t);
	}

	/** "3 from Music, 1 from Live": worth saying only when it is more than one. */
	function spread(r: PlaylistPushResult): string {
		const counts = new Map<string, number>();
		for (const t of r.landed ?? [])
			if (t.library) counts.set(t.library.name, (counts.get(t.library.name) ?? 0) + 1);
		return counts.size > 1 ? [...counts].map(([n, c]) => `${c} from ${n}`).join(', ') : '';
	}

	function close() {
		open = false;
		pushing = false;
	}

	async function send() {
		if (chosen === null || !name.trim() || !tracks.length) return;
		pushing = true;
		error = '';
		try {
			result = await api.pushPlaylist(chosen, name.trim(), tracks, libraryToSend(target, library));
		} catch (e) {
			error = clean(e);
		}
		pushing = false;
	}

	onMount(async () => {
		targets = await playlistTargets();
	});
</script>

{#if targets.length && tracks.length}
	<button
		class="btn btn-secondary"
		style={compact
			? `font-size:13px;padding:8px 15px;${accent ? `color:${accent};` : ''}`
			: accent ? `color:${accent};` : ''}
		onclick={start}
	>
		<!-- A tray with an arrow going out: this sends the list somewhere else,
		     rather than playing it here. Drawn in currentColor like every other
		     glyph in the app, so it takes the card's accent. -->
		<svg width="15" height="15" viewBox="0 0 16 16" fill="none" stroke="currentColor"
			stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
			<path d="M8 10V1.8" />
			<path d="M5 4.6 8 1.6l3 3" />
			<path d="M2.5 9.5v3.2a1.3 1.3 0 0 0 1.3 1.3h8.4a1.3 1.3 0 0 0 1.3-1.3V9.5" />
		</svg>
		Send to…
	</button>
{/if}

{#if open}
	<div class="dialog-backdrop" onclick={close} onkeydown={() => {}} role="presentation">
		<div class="dialog" onclick={(e) => e.stopPropagation()} onkeydown={(e) => e.stopPropagation()} role="presentation">
			{#if result}
				<div class="dialog-title">
					{result.matched === result.requested ? 'Sent' : 'Sent, partly'}
				</div>
				<div class="dialog-body" style="color:var(--td-nav-fg);">
					<!-- Two sentences, not one with a swapped verb: somebody looking at
					     their library needs to know whether they now have one of these
					     or two, and "rewrote the one you already had" is the whole
					     point of v0.76.3. The server has said which since then and
					     nothing here read it. -->
					<p style="margin:0 0 10px;">
						{#if result.updated_existing}
							<strong>{result.matched}</strong> of {result.requested}
							track{result.requested === 1 ? '' : 's'} rewrote “{result.name}”, the
							playlist the last push left on {result.target.label} — you still have
							one of it, not two.
						{:else}
							<strong>{result.matched}</strong> of {result.requested}
							track{result.requested === 1 ? '' : 's'} landed on {result.target.label}
							as “{result.name}”.
						{/if}
						{#if result.library}
							Only the library <strong>{result.library.name}</strong> was used.
						{:else if spread(result)}
							That is {spread(result)}.
						{/if}
					</p>
					<!-- What the resolution cache saved.
					     v0.76.4 built it after three pushes of one playlist matched 24,
					     then 17, then 17 — the far end throttling, and every push asking
					     it the same questions again. Its own note says: "if it is not
					     nearly everything on a second push then the cache is not working
					     and nobody would otherwise find out." Nobody could: the number
					     was in the response and drawn nowhere. -->
					{#if result.from_cache != null && result.matched > 0}
						<p style="margin:0 0 10px;font-size:12.5px;color:var(--td-muted);">
							{#if result.from_cache === 0}
								Every one was looked up fresh — the first push of a list always is.
							{:else if result.from_cache === result.matched}
								<!-- The good case, and the one worth naming plainly: a re-push
								     of an unchanged list should ask the far end nothing at
								     all. "only asked about 0" is the same fact read badly. -->
								All of them came from what the last push learned, so
								{result.target.label} was not asked about any of them.
							{:else}
								{result.from_cache} of them came from what the last push learned,
								so {result.target.label} was asked about
								{result.matched - result.from_cache}.
							{/if}
						</p>
					{/if}
					{#if result.missing.length}
						<p style="margin:0 0 6px;font-size:13px;color:var(--td-muted);">
							{#if result.library}
								Not in {result.library.name} — these may be in another library on this
								server, or filed under a spelling it doesn't share:
							{:else}
								Not on that server — these are in your history but not in its library, or
								filed under a spelling it doesn't share:
							{/if}
						</p>
						<ul class="missing">
							{#each result.missing as m}
								<li>
									<span>{m.title} <span style="color:var(--td-muted-3);">— {m.artist}</span></span>
									<!-- What the far end offered instead. This used to be
									     printed and nothing more, which is how a list of
									     plausible titles becomes something you read and
									     then go and fix by hand elsewhere. Picking one
									     settles it permanently. -->
									{#if m.offered?.length}
										{#if pinned.has(missKey(m))}
											<span class="pinned">✓ set — the next push will use it</span>
										{:else}
											<span class="cands">
												<span class="cands-lead">
													{m.reason === 'artist_mismatch' ? 'it offered' : 'it has'}
												</span>
												{#each m.offered as c}
													<button class="cand" disabled={!!pinning}
														title="Use this for {m.title} from now on"
														onclick={() => pin(m, c)}>
														{pinning === missKey(m) + c.id ? '…' : c.label}
													</button>
												{/each}
											</span>
										{/if}
									{/if}
								</li>
							{/each}
						</ul>
					{/if}
				</div>
				<div class="dialog-actions">
					<button class="btn btn-primary" onclick={close}>Done</button>
				</div>
			{:else}
				<div class="dialog-title">Send to a server</div>
				<div class="dialog-body" style="color:var(--td-nav-fg);">
					<p style="margin:0 0 14px;font-size:13px;color:var(--td-muted);">
						{tracks.length} track{tracks.length === 1 ? '' : 's'}. Tapedeck stores names
						rather than your server's ids, so each one is looked up by artist and title —
						anything it can't find is reported rather than quietly dropped.
					</p>

					<div class="field" style="margin-bottom:14px;">
						<label for="pl-name">Playlist name</label>
						<input id="pl-name" class="input" bind:value={name} />
					</div>

					<div class="field">
						<span class="lbl">Where to</span>
						<div class="targets">
							{#each targets as t (t.source_id)}
								<button
									class="target"
									class:on={chosen === t.source_id}
									onclick={() => choose(t)}
								>
									<span class="t-name">{t.label}</span>
									<span class="t-proto">
										{t.protocol}{t.account ? ` · ${t.account}` : ''}
									</span>
								</button>
							{/each}
						</div>
					</div>

					{#if hasLibraryChoice(target)}
						<div class="field" style="margin-top:14px;">
							<label for="pl-library">Library</label>
							<select id="pl-library" class="input" bind:value={library}>
								<option value="">All libraries</option>
								{#each target?.libraries ?? [] as l (l.id)}
									<option value={l.id}>{l.name}</option>
								{/each}
							</select>
							{#if library}
								<p style="margin:6px 0 0;font-size:12px;color:var(--td-muted-2);">
									A track that is only in another library is reported as missing.
								</p>
							{/if}
						</div>
					{/if}

					{#if error}
						<p style="margin:12px 0 0;font-size:13px;color:#b2622d;">{error}</p>
					{/if}
				</div>
				<div class="dialog-actions">
					<button class="btn btn-secondary" onclick={close}>Cancel</button>
					<button
						class="btn btn-primary"
						disabled={pushing || chosen === null || !name.trim()}
						onclick={send}
					>
						{pushing ? 'Sending…' : 'Send'}
					</button>
				</div>
			{/if}
		</div>
	</div>
{/if}

<style>
	/* `.field > label` is global; this block has a group of buttons rather than
	   one control, so it gets the same look without claiming a `for`. */
	.lbl {
		display: block;
		font-size: 12px;
		color: var(--td-muted-2);
		margin-bottom: 6px;
	}

	.targets { display: flex; flex-direction: column; gap: 6px; }

	.target {
		display: flex;
		flex-direction: column;
		align-items: flex-start;
		gap: 1px;
		width: 100%;
		text-align: left;
		font: inherit;
		cursor: pointer;
		padding: 9px 14px;
		border-radius: 14px;
		border: 1px solid var(--td-border);
		background: transparent;
		color: var(--td-text);
	}
	.target:hover { background: var(--td-nav-hover); }
	.target.on { border-color: var(--td-accent); background: var(--td-surface2); }

	.t-name { font-size: 13.5px; font-weight: 600; }
	.t-proto { font-size: 11.5px; color: var(--td-muted-3); }

	.missing {
		margin: 0;
		padding-left: 18px;
		font-size: 13px;
		/* A long tail scrolls inside the dialog rather than pushing the buttons
		   off the bottom of the screen. */
		max-height: 180px;
		overflow-y: auto;
	}
	.missing li { margin-bottom: 7px; }
	/* The candidates read as a continuation of the row rather than as a control
	   panel under it — there can be five per miss and several misses, and a
	   grid of buttons would bury the list they are annotating. */
	.cands { display: block; margin-top: 2px; }
	.cands-lead { font-size: 11.5px; color: var(--td-muted-3); margin-right: 4px; }
	.cand {
		font: inherit;
		font-size: 12px;
		cursor: pointer;
		border: 1px dashed var(--td-muted-3);
		background: transparent;
		color: var(--td-accent);
		border-radius: 999px;
		padding: 1px 9px;
		margin: 2px 4px 0 0;
	}
	.cand:hover:not(:disabled) { background: color-mix(in srgb, var(--td-accent) 12%, transparent); }
	.cand:disabled { opacity: .5; cursor: default; }
	.pinned { display: block; margin-top: 2px; font-size: 11.5px; color: var(--td-good-fg); }
</style>
