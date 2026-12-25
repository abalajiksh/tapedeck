<script lang="ts">
	import { api, type Scrobble, type ListenAnnotations } from '#lib/api.js';
	import { mbidFromInput, tidyMbid } from '#lib/mbid.js';
	import { ApiError } from '#lib/errors.js';
	import { groupListen, highlightJson } from '#lib/listen-shape.js';
	import { serviceLink, serviceName } from '#lib/service.js';
	import { onMount } from 'svelte';

	interface Props {
		scrobble: Scrobble;
		onclose?: () => void;
		onupdated?: (detail: Scrobble) => void;
	}

	let { scrobble = $bindable(), onclose, onupdated }: Props = $props();


	// Liner notes for this listen and for the things it's *of*. Read-only: the
	// entities behind track/album/artist are only created when you write or love
	// something, so inspecting a row costs nothing.
	let ann = $state<ListenAnnotations | null>(null);
	let loveBusy = $state(false);

	onMount(async () => {
		try { ann = await api.listenAnnotations(scrobble.id); } catch { /* notes are optional */ }
	});

	const noteTargets = ['track', 'album', 'artist'] as const;

	/** Open the notes page on a target, resolving (and creating) its entity. */
	async function writeAbout(kind: (typeof noteTargets)[number]) {
		const existing = ann?.[kind]?.entity_id;
		if (existing) {
			window.location.href = `/notes?entity=${existing}`;
			return;
		}
		try {
			const r = await api.noteFor({ from_scrobble: scrobble.id, kind });
			const id = r.target.entity?.id;
			window.location.href = id ? `/notes?entity=${id}` : '/notes';
		} catch {
			window.location.href = '/notes';
		}
	}

	async function toggleLove(kind: (typeof noteTargets)[number]) {
		if (loveBusy) return;
		loveBusy = true;
		try {
			const current = ann?.[kind]?.loved ?? false;
			await api.setLove({ from_scrobble: scrobble.id, kind }, !current);
			ann = await api.listenAnnotations(scrobble.id);
		} catch { /* leave the state as it was */ }
		loveBusy = false;
	}

	// Two views of one row. Grouped is laid out the way ListenBrainz's Inspect
	// listen lays out a listen (track_metadata → additional_info, mbid_mapping)
	// and leaves out what is empty. Stored row is everything the row carries,
	// nulls included, exactly as the list endpoint returned it — nothing there
	// is a second guess at what the database holds. Copy copies what is shown.
	let view = $state<'grouped' | 'stored'>('grouped');
	let pretty = $derived(JSON.stringify(
		view === 'grouped' ? groupListen(scrobble as unknown as Record<string, unknown>) : scrobble,
		null,
		2
	));
	let highlighted = $derived(highlightJson(pretty));

	// What the client said about where this played: the service and player it
	// named, and the page it sent, checked to be http(s) before it is a link.
	let service = $derived(serviceLink(scrobble));
	let serviceLabel = $derived(serviceName(scrobble));
	let player = $derived(scrobble.media_player
		? `${scrobble.media_player}${scrobble.media_player_version ? ` ${scrobble.media_player_version}` : ''}`
		: null);

	// MBIDs are the thing you actually want to click through on when a listen
	// looks mismatched.
	let links = $derived([
		['Recording', scrobble.mbid_recording, 'recording'],
		['Release', scrobble.mbid_release, 'release'],
		['Cover art release', scrobble.caa_release_mbid, 'release']
	].filter(([, id]) => !!id) as [string, string, string][]);

	// ── Fixing MBIDs after the fact ──
	// The cover is what makes a bad release MBID visible (one track showing a
	// compilation's art), and this dialog is where you land when you go looking.
	// Saving a release also clears the resolved artwork so the right cover is
	// fetched — see `update_scrobble` in db.rs.
	let editing = $state(false);
	let saving = $state(false);
	let saveMsg = $state('');
	let editRec = $state('');
	let editRel = $state('');
	/** The server's word that the recording id is another song (a 409). */
	let mismatch = $state('');

	function startEdit() {
		editRec = scrobble.mbid_recording ?? '';
		editRel = scrobble.mbid_release ?? '';
		saveMsg = '';
		mismatch = '';
		editing = true;
	}

	// A bare id or a musicbrainz.org link of the right kind (#163).
	// A pasted link shows as the id it stands for (#173).
	$effect.pre(() => {
		editRec = tidyMbid(editRec, 'recording');
	});
	$effect.pre(() => {
		editRel = tidyMbid(editRel, 'release');
	});
	let rec = $derived(mbidFromInput(editRec, 'recording'));
	let rel = $derived(mbidFromInput(editRel, 'release'));
	let recValid = $derived(!rec.error);
	let relValid = $derived(!rel.error);

	async function saveMbids(confirmMismatch = false) {
		if (!recValid || !relValid) return;
		saving = true;
		saveMsg = '';
		mismatch = '';
		const patch: Record<string, string | boolean> = {};
		if (rec.mbid && rec.mbid !== scrobble.mbid_recording) patch.mbid_recording = rec.mbid;
		if (rel.mbid && rel.mbid !== scrobble.mbid_release) patch.mbid_release = rel.mbid;
		if (!Object.keys(patch).length) {
			editing = false;
			saving = false;
			return;
		}
		if (confirmMismatch) patch.confirm_mismatch = true;
		try {
			const updated = await api.patchScrobble(scrobble.id, patch);
			scrobble = updated;
			onupdated?.(updated);
			saveMsg = patch.mbid_release
				? 'Saved. The cover will re-resolve in the background.'
				: 'Saved.';
			editing = false;
		} catch (e) {
			// MusicBrainz says that id is another song: say which, and let the
			// person keep it anyway — they may know better (Tapedeck #110).
			if (e instanceof ApiError && e.status === 409) mismatch = e.reason;
			else saveMsg = 'Failed: ' + String(e).replace(/^API \d+: /, '');
		}
		saving = false;
	}

	let copied = $state(false);
	async function copy() {
		try {
			await navigator.clipboard.writeText(pretty);
			copied = true;
			setTimeout(() => (copied = false), 1800);
		} catch { /* clipboard blocked — the JSON is selectable anyway */ }
	}
</script>

<div class="dialog-backdrop" onclick={() => onclose?.()} onkeydown={() => {}} role="presentation">
	<div class="dialog inspect" style="width:min(680px,100%);" onclick={(e) => e.stopPropagation()} onkeydown={(e) => e.stopPropagation()} role="presentation">
		<div class="dialog-title">Inspect listen</div>
		<div class="dialog-body">
			<p style="margin:0 0 12px;font-size:12.5px;color:var(--td-muted);">
				Everything Tapedeck holds about this listen, including what no other screen shows.
			</p>

			{#if ann}
				<div class="notes-block">
					<div class="notes-head">Liner notes</div>
					<div class="notes-rows">
						{#each noteTargets as kind}
							{#if ann[kind]}
								<div class="notes-row">
									<span class="notes-kind">{kind}</span>
									<span class="notes-name">{ann[kind].name}</span>
									<button class="btn btn-ghost notes-btn" style="color:{ann[kind].loved ? '#b2622d' : ''};"
										onclick={() => toggleLove(kind)} disabled={loveBusy}>
										{ann[kind].loved ? '♥' : '♡'}
									</button>
									<button class="btn btn-secondary notes-btn" onclick={() => writeAbout(kind)}>
										{ann[kind].note_id ? 'Read note' : 'Write note'}
									</button>
								</div>
							{/if}
						{/each}
						<div class="notes-row">
							<span class="notes-kind">this playing</span>
							<span class="notes-name" style="color:var(--td-muted-2);">a note about this listen alone</span>
							<a class="btn btn-secondary notes-btn" style="text-decoration:none;" href={`/notes?listen=${scrobble.id}`}>
								{ann.listen_note_id ? 'Read note' : 'Write note'}
							</a>
						</div>
					</div>
				</div>
			{/if}

			{#if service || serviceLabel || player}
				<div class="notes-block">
					<div class="notes-head">Where it played</div>
					<div style="display:flex;flex-wrap:wrap;align-items:center;gap:8px;font-size:13px;">
						{#if serviceLabel}<span class="tag tag-outline">{serviceLabel}</span>{/if}
						{#if player}<span class="tag tag-outline">{player}</span>{/if}
						{#if service}
							<a class="tag tag-outline" style="text-decoration:none;" href={service.href}
								target="_blank" rel="noopener noreferrer">Open on {service.label} →</a>
						{/if}
					</div>
				</div>
			{/if}

			<div class="notes-block">
				<div class="notes-head" style="display:flex;align-items:center;justify-content:space-between;gap:10px;">
					<span>MusicBrainz ids</span>
					{#if !editing}
						<button class="btn btn-ghost notes-btn" onclick={startEdit}>Fix ids</button>
					{/if}
				</div>

				{#if editing}
					<div style="display:flex;flex-direction:column;gap:10px;">
						<div class="field">
							<label for="mbrec">Recording</label>
							<input id="mbrec" class="input" bind:value={editRec} spellcheck="false"
								placeholder="MBID or musicbrainz.org link">
							{#if rec.error}<div class="warn">{rec.error[0].toUpperCase() + rec.error.slice(1)}.</div>{/if}
						</div>
						<div class="field">
							<label for="mbrel">Release</label>
							<input id="mbrel" class="input" bind:value={editRel} spellcheck="false"
								placeholder="MBID or musicbrainz.org link">
							{#if rel.error}<div class="warn">{rel.error[0].toUpperCase() + rel.error.slice(1)}.</div>{/if}
						</div>
						<p style="margin:0;font-size:11.5px;color:var(--td-muted-3);">
							Changing the release clears this listen's cached cover so the right one is fetched.
							To fix a whole album at once, use Settings → Maintenance → Metadata Sanitiser.
						</p>
						{#if mismatch}
							<div class="mismatch" role="alert">
								<div>{mismatch.replace(/ Check the id, or send confirm_mismatch: true to keep it anyway\.$/, '')}</div>
								<div style="margin-top:4px;">Check the id, or keep it if you know this listen was that recording.</div>
							</div>
						{/if}
						<div style="display:flex;gap:8px;">
							<button class="btn btn-secondary notes-btn" onclick={() => (editing = false)}>Cancel</button>
							{#if mismatch}
								<button class="btn btn-danger notes-btn" onclick={() => saveMbids(true)} disabled={saving}>
									{saving ? 'Saving…' : 'Keep it anyway'}
								</button>
							{:else}
								<button class="btn btn-primary notes-btn" onclick={() => saveMbids()} disabled={saving || !recValid || !relValid}>
									{saving ? 'Saving…' : 'Save'}
								</button>
							{/if}
						</div>
					</div>
				{:else if links.length}
					<div style="display:flex;flex-wrap:wrap;gap:8px;">
						{#each links as [label, id, kind]}
							<a
								class="tag tag-outline"
								style="text-decoration:none;"
								href={`https://musicbrainz.org/${kind}/${id}`}
								target="_blank"
								rel="noopener"
							>{label} on MusicBrainz →</a>
						{/each}
					</div>
				{:else}
					<p style="margin:0;font-size:12.5px;color:var(--td-muted-2);">
						No ids on this listen. Pasting the right ones is what makes it show the right cover
						and count towards the right record.
					</p>
				{/if}
				{#if saveMsg}<p style="margin:10px 0 0;font-size:12.5px;color:var(--td-good-fg);">{saveMsg}</p>{/if}
			</div>

			<div class="view-switch" role="group" aria-label="How to show the listen">
				<button class="btn notes-btn" class:on={view === 'grouped'} aria-pressed={view === 'grouped'}
					onclick={() => (view = 'grouped')}>Grouped</button>
				<button class="btn notes-btn" class:on={view === 'stored'} aria-pressed={view === 'stored'}
					onclick={() => (view = 'stored')}>Stored row</button>
				<span class="view-hint">
					{view === 'grouped'
						? 'Laid out like ListenBrainz: empty fields left out.'
						: 'Every column exactly as stored, nulls included.'}
				</span>
			</div>
			<!-- highlightJson escapes the text before it adds a single tag. -->
			<pre class="inspect-json" data-view={view}>{@html highlighted}</pre>
		</div>
		<div class="dialog-actions">
			<button class="btn btn-secondary" onclick={copy}>{copied ? '✓ Copied' : 'Copy JSON'}</button>
			<button class="btn btn-primary" onclick={() => onclose?.()}>Close</button>
		</div>
	</div>
</div>

<style>
	/* Never taller than the window: the body scrolls and the actions stay in
	   view as a footer, so Close and Copy JSON are reachable on a short screen
	   (#108). The JSON block keeps its own scroll inside the body. */
	.inspect { max-height: 90vh; }
	.inspect .dialog-body { flex: 1 1 auto; min-height: 0; overflow: auto; }
	.inspect .dialog-actions { flex: none; margin-top: 0; }
	.notes-block {
		margin-bottom: 14px;
		padding: 12px 14px;
		border: 1px solid var(--td-border);
		border-radius: 16px;
		background: var(--td-surface2);
	}
	.notes-head {
		font-size: 10.5px;
		letter-spacing: .1em;
		text-transform: uppercase;
		color: var(--td-muted-3);
		margin-bottom: 8px;
	}
	.notes-rows { display: flex; flex-direction: column; gap: 6px; }
	.notes-row { display: flex; align-items: center; gap: 10px; }
	.notes-kind {
		width: 78px;
		flex: none;
		font-size: 11px;
		color: var(--td-muted-3);
		text-transform: uppercase;
		letter-spacing: .06em;
	}
	.notes-name {
		flex: 1;
		min-width: 0;
		font-size: 13px;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.notes-btn { font-size: 12.5px; padding: 5px 12px; }
	.warn { font-size: 11.5px; color: #b2622d; margin-top: 4px; }
	.mismatch {
		font-size: 12.5px;
		line-height: 1.45;
		padding: 10px 12px;
		border-radius: 12px;
		background: var(--td-bad-bg);
		color: var(--td-bad-fg);
	}

	.view-switch { display: flex; align-items: center; gap: 6px; margin-bottom: 8px; flex-wrap: wrap; }
	.view-switch .btn { border: 1px solid var(--td-border); background: transparent; color: var(--td-muted); }
	.view-switch .btn.on { background: var(--td-surface2); color: var(--td-text); border-color: var(--td-accent); }
	.view-hint { font-size: 11.5px; color: var(--td-muted-3); margin-left: 4px; }

	.inspect-json {
		margin: 0;
		max-height: 46vh;
		overflow: auto;
		padding: 14px 16px;
		border-radius: 14px;
		background: var(--td-panel2);
		color: #a9c48a;
		font-size: 12.5px;
		line-height: 1.55;
		white-space: pre;
		tab-size: 2;
	}
</style>
