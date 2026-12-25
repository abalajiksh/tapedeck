<!--
	Listen imports — pulled from ListenBrainz / Last.fm or uploaded as an export,
	plus adding a listen by hand. Lives in Settings → Data, beside every other
	way in and out of Tapedeck; this used to be its own /import page, which now
	redirects here.
-->
<script lang="ts">
	import { onMount } from 'svelte';
	import { lifetime } from '#lib/lifetime.js';
	import { api, type ExportGroup, type ExportPreview, type ImportJob, type ImportRecord } from '#lib/api.js';
	import { formatDate, formatDateTime } from '#lib/utils.js';
	import { trimExport } from '#lib/zip.js';
	import UnnamedSongs from './UnnamedSongs.svelte';

	type Src = 'listenbrainz' | 'lastfm' | 'file';
	let src = $state<Src>('listenbrainz');

	let lbUser = $state(''), lbToken = $state(''), fmUser = $state('');
	/** What will be uploaded: the chosen files, big archives cut down. */
	let files = $state<File[]>([]);
	let chosen = $state('');

	// An Apple or Takeout export is shown before it is imported: it holds more
	// than music, and some of what it holds is a guess.
	let preview = $state<ExportPreview | null>(null);
	let include = $state<Record<string, boolean>>({});
	let reading = $state(false);
	/** Which choice of files is being read, so a slower earlier one is dropped. */
	let round = 0;
	let unnamed = $state<UnnamedSongs>();

	// Rockbox writes `.scrobbler.log` with a `#TZ` header. When it says UNKNOWN
	// the timestamps came off a device clock with no idea what zone it was in, so
	// we have to ask — guessing shifts a whole player's history permanently.
	let logNeedsTz = $state(false);
	let deviceTz = $state(typeof Intl !== 'undefined'
		? Intl.DateTimeFormat().resolvedOptions().timeZone || 'UTC'
		: 'UTC');
	const zones: string[] = (() => {
		try { return (Intl as any).supportedValuesOf?.('timeZone') ?? []; }
		catch { return []; }
	})();

	// ── Adding a listen by hand ──
	//
	// Goes through /1/submit-listens, the same endpoint external clients use, so
	// a hand-entered listen gets the same validation, dedup and chain resolution
	// as a real one. Parsed and shown back before anything is sent — the whole
	// point of typing one out is that you meant something specific by it.
	let manualJson = $state('');
	let manualBusy = $state(false);
	let manualMsg = $state('');
	let manualErr = $state('');

	type ParsedListen = { title: string; artist: string; album?: string; at?: number };

	/** Accepts a bare listen, an array of them, or a full submit-listens body. */
	function extractListens(raw: string): unknown[] {
		const v = JSON.parse(raw);
		if (Array.isArray(v)) return v;
		if (v && typeof v === 'object') {
			const o = v as Record<string, unknown>;
			if (Array.isArray(o.payload)) return o.payload;
			if (Array.isArray(o.listens)) return o.listens;
			return [v];
		}
		throw new Error('Expected a JSON object or array');
	}

	function describe(l: unknown): ParsedListen {
		const o = (l ?? {}) as Record<string, unknown>;
		const tm = (o.track_metadata ?? o) as Record<string, unknown>;
		const str = (x: unknown) => (typeof x === 'string' && x.trim() ? x.trim() : undefined);
		const title = str(tm.track_name) ?? str(tm.title);
		const artist = str(tm.artist_name) ?? str(tm.artist);
		if (!title || !artist) throw new Error('Each listen needs a track name and an artist');
		const at = typeof o.listened_at === 'number' ? o.listened_at : undefined;
		return { title, artist, album: str(tm.release_name) ?? str(tm.album), at };
	}

	// Reactive so the preview tracks what is typed; an invalid draft is a normal
	// mid-typing state, not an error to shout about.
	let manualParsed = $derived.by(() => {
		if (!manualJson.trim()) return { ok: true as const, listens: [] as ParsedListen[] };
		try {
			return { ok: true as const, listens: extractListens(manualJson).map(describe) };
		} catch (e) {
			return { ok: false as const, error: (e as Error).message };
		}
	});

	async function submitManual() {
		if (!manualParsed.ok || !manualParsed.listens.length) return;
		manualBusy = true; manualMsg = ''; manualErr = '';
		try {
			const listens = extractListens(manualJson);
			// `single` is for something playing now and carries no timestamp
			// requirement; anything with a listened_at is a past listen, which
			// is what `import` means to ListenBrainz.
			const anyTimestamped = manualParsed.listens.some((l) => l.at);
			await api.submitListens(listens, anyTimestamped ? 'import' : 'single');
			manualMsg = `Added ${listens.length} listen${listens.length === 1 ? '' : 's'}.`;
			manualJson = '';
			await loadHistory();
		} catch (e) {
			manualErr = String(e).replace(/^API \d+: /, '');
		}
		manualBusy = false;
	}

	async function inspectFiles(picked: File[]) {
		const mine = ++round;
		files = []; preview = null; error = ''; logNeedsTz = false;
		chosen = picked.length > 1 ? `${picked.length} files` : (picked[0]?.name ?? '');
		if (!picked.length) return;
		reading = true;
		try {
			const small = await Promise.all(picked.map(trimExport));
			const needsTz = picked.length === 1 && (await isUnzonedLog(picked[0]));
			// A log is no service's export, and nothing else needs a look first.
			const found = needsTz ? null : await api.previewImport(small);
			if (mine !== round) return;
			files = small;
			logNeedsTz = needsTz;
			preview = found && found.format !== 'other' ? found : null;
			include = Object.fromEntries((preview?.groups ?? []).map((g) => [g.id, g.included]));
		} catch (e) {
			if (mine === round) error = e instanceof Error ? e.message.replace(/^API \d+: /, '') : String(e);
		} finally {
			if (mine === round) reading = false;
		}
	}
	async function isUnzonedLog(f: File): Promise<boolean> {
		// Only the header matters, so read the first slice rather than the file.
		// A zip starts with PK\x03\x04 and is never a Rockbox log, so skip the
		// sniffing entirely rather than reading binary as text.
		if (f.name.toLowerCase().endsWith('.zip')) return false;
		const head = await f.slice(0, 512).text();
		const isLog = head.split('\n').slice(0, 5).some((l) => l.trim().toUpperCase().startsWith('#AUDIOSCROBBLER'));
		if (!isLog) return false;
		const tzLine = head.split('\n').find((l) => l.trim().startsWith('#TZ/'));
		return !tzLine || !tzLine.trim().slice(4).trim().toUpperCase().startsWith('UTC');
	}
	let ticked = $derived((preview?.groups ?? []).filter((g) => include[g.id]));
	let tickedPlays = $derived(ticked.reduce((n, g) => n + g.plays, 0));
	const summary = (g: ExportGroup) => [
		many(g.plays, 'listen') + (g.skips ? `, ${many(g.skips, 'skip')}` : ''),
		g.first && g.last && `${formatDate(g.first)} to ${formatDate(g.last)}`,
		g.already_held && `${g.already_held.toLocaleString()} already here`
	].filter(Boolean).join(' · ');
	const many = (n: number, what: string) => `${n.toLocaleString()} ${what}${n === 1 ? '' : 's'}`;
	let job = $state<ImportJob | null>(null);
	let history = $state<ImportRecord[]>([]);
	let error = $state('');
	// A running import found after the panel was left must not start a poll
	// nobody stops (#74).
	const life = lifetime();
	let poll: ReturnType<typeof setInterval> | null = null;

	const tabs: { v: Src; title: string; sub: string }[] = [
		{ v: 'listenbrainz', title: 'ListenBrainz', sub: 'Pull via username + token' },
		{ v: 'lastfm', title: 'Last.fm', sub: 'Pull scrobbles by username' },
		{ v: 'file', title: 'Upload Export', sub: 'Spotify, Apple Music, YouTube, ListenBrainz, CSV' }
	];

	let running = $derived(job?.state === 'running');
	let done = $derived(job?.state === 'done');
	/** What the summary says past its first part, which the heading already is. */
	let more = $derived(done ? (job?.status ?? '').split(' · ').slice(1).join(' · ') : '');
	let pct = $derived(job && job.total ? Math.min(100, Math.round((job.fetched / job.total) * 100)) : null);

	function startPolling(jobId: string) {
		stopPolling();
		poll = life.every(async () => {
			try {
				job = await api.importJob(jobId);
				if (job.state !== 'running') { stopPolling(); loadHistory(); unnamed?.load(); }
			} catch { stopPolling(); }
		}, 1000);
	}
	function stopPolling() { poll = life.stop(poll); }

	async function start() {
		error = '';
		try {
			let res: { job_id: string };
			if (src === 'listenbrainz') {
				if (!lbUser) return (error = 'Enter a ListenBrainz username');
				res = await api.importListenBrainz(lbUser, lbToken || undefined);
			} else if (src === 'lastfm') {
				if (!fmUser) return (error = 'Enter a Last.fm username');
				res = await api.importLastfm(fmUser);
			} else {
				if (!files.length) return (error = 'Choose a file to upload');
				res = await api.importFile(
					files, logNeedsTz ? deviceTz : undefined, preview ? ticked.map((g) => g.id) : undefined
				);
				preview = null;
			}
			job = await api.importJob(res.job_id);
			startPolling(res.job_id);
		} catch (e) {
			error = e instanceof Error ? e.message.replace(/^API \d+: /, '') : String(e);
		}
	}

	function reset() { job = null; error = ''; }

	async function loadHistory() {
		try { history = (await api.importHistory()).imports; } catch { /* optional */ }
	}

	// An import keeps running server-side when you leave the page, so on arrival
	// ask whether one of ours is still going and re-attach to it. Without this
	// the progress bar simply vanished and looked like the import had died.
	async function resumeRunningJob() {
		try {
			const { jobs } = await api.activeImportJobs();
			if (jobs.length) {
				job = jobs[0];
				startPolling(jobs[0].job_id);
			}
		} catch { /* nothing running, or not reachable — no bar either way */ }
	}

	onMount(() => {
		loadHistory();
		resumeRunningJob();
	});
</script>

<div class="panel" style="border-radius:22px;padding:24px;margin-bottom:18px;">
	<h3 class="h-display" style="font-size:19px;margin-bottom:4px;">Import listens</h3>
	<p style="font-size:13px;color:var(--td-muted);margin:0 0 16px;">
		Bring your whole listening history home — pull from a service or upload an export.
		Large imports run as a job that keeps going if you leave this page.
	</p>
	<div style="display:flex;gap:12px;flex-wrap:wrap;margin-bottom:20px;">
		{#each tabs as tab}
			<button class="src-tab" class:on={src === tab.v} onclick={() => (src = tab.v)}>
				<div style="font-weight:700;font-size:15px;">{tab.title}</div>
				<div style="font-size:12.5px;opacity:.75;">{tab.sub}</div>
			</button>
		{/each}
	</div>

	<div>
		{#if src === 'listenbrainz'}
			<h4 style="font-size:15px;font-weight:700;margin:0 0 4px;">Pull from ListenBrainz</h4>
			<p style="font-size:13px;color:var(--td-muted);margin:0 0 18px;">We'll page through your listens via the ListenBrainz API. The token is only needed for private profiles.</p>
			<div style="display:flex;flex-direction:column;gap:14px;max-width:440px;">
				<div class="field"><label for="lu">ListenBrainz username</label><input id="lu" class="input" bind:value={lbUser} placeholder="your-lb-name"></div>
				<div class="field"><label for="lt">User token <span style="opacity:.6">(optional)</span></label><input id="lt" class="input" type="password" bind:value={lbToken} placeholder="listenbrainz.org → Settings"></div>
				<button class="btn btn-primary" style="align-self:flex-start;" onclick={start} disabled={running}>Start import</button>
			</div>
		{:else if src === 'lastfm'}
			<h4 style="font-size:15px;font-weight:700;margin:0 0 4px;">Pull from Last.fm</h4>
			<p style="font-size:13px;color:var(--td-muted);margin:0 0 18px;">Last.fm exposes public scrobbles by username — no token required. Private profiles must upload an export instead.</p>
			<div style="display:flex;flex-direction:column;gap:14px;max-width:440px;">
				<div class="field"><label for="fu">Last.fm username</label><input id="fu" class="input" bind:value={fmUser} placeholder="your-fm-name"></div>
				<button class="btn btn-primary" style="align-self:flex-start;" onclick={start} disabled={running}>Start import</button>
			</div>
		{:else}
			<h4 style="font-size:15px;font-weight:700;margin:0 0 4px;">Upload an export</h4>
			<p style="font-size:13px;color:var(--td-muted);margin:0 0 18px;">
				Drop the file in as the service sent it. Tapedeck works out which one it is.
			</p>
			<details class="how">
				<summary>Spotify</summary>
				<p>On spotify.com, Account → Privacy settings, ask for <strong>Extended streaming history</strong>.
				The zip arrives by email within a month; the smaller “Account data” download is a different file.
				Anything you barely played is filed as a skip, podcasts and audiobooks are left out, and artwork
				and MusicBrainz IDs fill in slowly afterwards.</p>
			</details>
			<details class="how">
				<summary>Apple Music</summary>
				<p>On <a href="https://privacy.apple.com" target="_blank" rel="noopener noreferrer">privacy.apple.com</a>,
				Request a copy of your data, and tick <strong>Apple Media Services information</strong> only. It takes
				up to a week. Newer copies don't say who made a song: Tapedeck asks MusicBrainz, and you name the rest.</p>
			</details>
			<details class="how">
				<summary>YouTube Music</summary>
				<p>On <a href="https://takeout.google.com" target="_blank" rel="noopener noreferrer">takeout.google.com</a>,
				deselect everything, tick <strong>YouTube and YouTube Music</strong>, and under its data options keep
				<strong>history</strong> and <strong>music library</strong>. If your account is in neither English nor
				German, set the history's format to JSON. A big archive is fine: your browser sends only the history.</p>
			</details>
			<details class="how">
				<summary>ListenBrainz, CSV and Rockbox</summary>
				<p>ListenBrainz's “Export your data” zip brings listens and loved tracks with their MusicBrainz IDs.
				A single <code class="chip">.json</code> or <code class="chip">.jsonl</code>, a <code class="chip">.csv</code>
				and a Rockbox <code class="chip">.scrobbler.log</code> work too.</p>
			</details>
			<label class="drop">
				<svg viewBox="0 0 24 24" width="30" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round" style="color:var(--td-accent);"><path d="M12 16V4"/><path d="M8 8l4-4 4 4"/><path d="M4 20h16"/></svg>
				<span style="font-size:14px;color:var(--td-nav-fg);font-weight:600;overflow-wrap:anywhere;text-align:center;">{chosen || 'Choose a file'}</span>
				<span style="font-size:12px;color:var(--td-muted-2);">.zip, .json, .jsonl, .csv, .html or .log</span>
				<input type="file" class="sr-only" aria-label="Files to import" multiple accept=".zip,.json,.jsonl,.csv,.html,.log,.txt"
					onchange={(e) => inspectFiles([...(e.currentTarget.files ?? [])])}>
			</label>
			{#if reading}<p class="note" role="status">Reading {chosen}…</p>{/if}

			{#if preview}
				<div class="found" role="group" aria-labelledby="found-h">
					<h5 id="found-h">{preview.format === 'apple_music' ? 'Apple Music export' : 'Google Takeout'}</h5>
					{#each preview.groups as g (g.id)}
						<label class="group">
							<input type="checkbox" bind:checked={include[g.id]}>
							<span>
								<strong>{g.label}</strong>
								<span class="note">
									{summary(g)}
								</span>
								{#if g.no_artist}
									<span class="note">{many(g.no_artist, 'play')} without an artist. MusicBrainz is asked first; the rest wait below for you.</span>
								{/if}
							</span>
						</label>
					{:else}
						<p class="note">There are no plays in it.</p>
					{/each}
					{#if preview.left_out.length}
						<p class="note">Left out: {preview.left_out.map((l) => `${l.count.toLocaleString()} ${l.why}`).join(', ')}.</p>
					{/if}
					{#each preview.notes as n}<p class="note">{n}</p>{/each}
				</div>
			{/if}

			{#if logNeedsTz}
				<div style="margin-top:16px;max-width:440px;">
					<div class="field">
						<label for="dev-tz">Player's timezone</label>
						<input id="dev-tz" class="input" list="tz-zones" bind:value={deviceTz} placeholder="Europe/Berlin">
						<datalist id="tz-zones">{#each zones as z}<option value={z}></option>{/each}</datalist>
					</div>
					<p style="font-size:12.5px;color:var(--td-muted-2);margin:8px 0 0;">
						This log says <code class="chip">#TZ/UNKNOWN</code> — its timestamps came from the
						player's own clock. Pick the zone the device was set to, or every listen lands at the
						wrong hour and the listening clock is skewed for good.
					</p>
				</div>
			{/if}
			<button class="btn btn-primary" style="margin-top:16px;" onclick={start}
				disabled={running || reading || (!!preview && !ticked.length)}>
				{preview ? `Import ${many(tickedPlays, 'listen')}` : files.length > 1 ? 'Import files' : 'Import file'}
			</button>
		{/if}

		{#if error}
			<div style="margin-top:16px;font-size:13px;color:#b2622d;">{error}</div>
		{/if}
	</div>

	{#if running}
		<div style="background:var(--td-panel);color:#f4e7cf;border-radius:18px;padding:22px;margin-top:20px;">
			<div style="display:flex;align-items:center;gap:10px;margin-bottom:14px;">
				<span style="width:8px;height:8px;border-radius:50%;background:#e07a55;animation:td-blink 1.4s ease-in-out infinite;"></span>
				<span style="font-size:11px;letter-spacing:.14em;text-transform:uppercase;color:#c9a678;">Importing from {job?.source}</span>
			</div>
			<div style="height:12px;border-radius:999px;background:var(--td-panel2);overflow:hidden;margin-bottom:10px;">
				<div style="width:{pct ?? 30}%;height:100%;background:linear-gradient(90deg,#c67139,#e07a55);border-radius:999px;transition:width .3s;{pct === null ? 'animation:td-blink 1.2s ease-in-out infinite;' : ''}"></div>
			</div>
			<div style="display:flex;justify-content:space-between;font-size:13px;color:#b3a487;font-variant-numeric:tabular-nums;">
				<span>{job?.fetched ?? 0}{job?.total ? ` / ${job.total}` : ''} listens</span><span>{pct !== null ? pct + '%' : 'working…'}</span>
			</div>
		</div>
	{:else if done}
		<div style="background:var(--td-good-bg);border:1px solid rgba(122,138,94,.3);border-radius:18px;padding:20px;margin-top:20px;display:flex;align-items:center;justify-content:space-between;gap:16px;flex-wrap:wrap;">
			<div style="display:flex;align-items:center;gap:12px;">
				<span style="display:inline-flex;align-items:center;justify-content:center;width:38px;height:38px;border-radius:50%;background:#7a8a5e;color:#fff;">
					<svg viewBox="0 0 24 24" width="20" fill="none" stroke="currentColor" stroke-width="3" stroke-linecap="round" stroke-linejoin="round"><path d="M5 13l4 4L19 7"/></svg></span>
				<div>
					<div style="font-weight:600;font-size:15px;color:var(--td-good-fg);">Imported {job?.imported} new listens from {job?.source}</div>
					<!-- A re-import of a history you already hold correctly inserts
					     nothing, and "0 new listens" alone read as though the whole
					     job had been pointless when it had in fact filled in a great
					     deal. Silent when there was nothing to fill. -->
					{#if job?.enriched}
						<div style="font-size:12.5px;color:var(--td-good-fg);margin-top:2px;">
							Filled in missing details on {job.enriched} listen{job.enriched === 1 ? '' : 's'} you
							already had — album, length, MusicBrainz ids, cover art. Nothing already there was changed.
						</div>
					{/if}
					{#if more}<div style="font-size:12.5px;color:var(--td-good-fg);margin-top:2px;">{more}</div>{/if}
					<div style="font-size:12.5px;color:var(--td-good-fg);margin-top:2px;">Deduplicated against your existing history ({job?.fetched} scanned).</div>
				</div>
			</div>
			<div style="display:flex;gap:8px;">
				<button class="btn btn-secondary" onclick={reset}>Import more</button>
				<a class="btn btn-primary" href="/history" style="text-decoration:none;">View history</a>
			</div>
		</div>
	{:else if job?.state === 'error'}
		<!-- A job that failed says why. It used to show nothing at all, so a
		     refused Last.fm read (#85: error 33, "Pro required") looked like an
		     import that had simply found no listens. -->
		<div role="alert" style="border:1px solid var(--td-border);border-radius:18px;padding:18px 20px;margin-top:20px;display:flex;align-items:flex-start;justify-content:space-between;gap:16px;flex-wrap:wrap;">
			<div style="font-size:13.5px;color:var(--td-accent-hi);max-width:64ch;">
				<div style="font-weight:600;margin-bottom:4px;">The import from {job.source} stopped</div>
				<div>{job.status}</div>
			</div>
			<button class="btn btn-secondary" onclick={reset}>Try again</button>
		</div>
	{/if}
</div>

<UnnamedSongs bind:this={unnamed} />

<div class="panel" style="border-radius:22px;padding:24px;margin-bottom:18px;">
	<h3 class="h-display" style="font-size:19px;margin-bottom:4px;">Add a listen by hand</h3>
	<p style="font-size:13px;color:var(--td-muted);margin:0 0 14px;">
		Paste one ListenBrainz-shaped listen — or an array of them, or a whole
		<code>submit-listens</code> body. It goes through the same endpoint your
		scrobble clients use, so it is deduplicated and gets a signal chain like
		any other listen. <code>listened_at</code> is unix seconds; leave it out
		and the listen is treated as playing now.
	</p>

	<textarea
		class="input"
		rows="8"
		spellcheck="false"
		bind:value={manualJson}
		placeholder={'{\n  "listened_at": 1785858587,\n  "track_metadata": {\n    "artist_name": "Chris Isaak",\n    "track_name": "Wicked Game",\n    "release_name": "Best of Chris Isaak"\n  }\n}'}
		style="font-family:ui-monospace,SFMono-Regular,Menlo,monospace;font-size:12.5px;line-height:1.55;resize:vertical;width:100%;"
	></textarea>

	{#if manualJson.trim()}
		<div style="margin-top:12px;">
			{#if !manualParsed.ok}
				<div style="font-size:13px;color:#b2622d;">✗ {manualParsed.error}</div>
			{:else}
				<div style="font-size:12px;letter-spacing:.12em;text-transform:uppercase;color:var(--td-muted-2);margin-bottom:8px;">
					{manualParsed.listens.length} listen{manualParsed.listens.length === 1 ? '' : 's'} ready
				</div>
				{#each manualParsed.listens.slice(0, 5) as l}
					<div style="display:flex;gap:10px;align-items:baseline;font-size:13.5px;padding:5px 0;border-top:1px solid var(--td-border);">
						<span style="font-weight:600;">{l.title}</span>
						<span style="color:var(--td-muted);flex:1;min-width:0;">
							{l.artist}{l.album ? ` — ${l.album}` : ''}
						</span>
						<span style="color:var(--td-muted-2);font-variant-numeric:tabular-nums;">
							{l.at ? formatDateTime(l.at) : 'now'}
						</span>
					</div>
				{/each}
				{#if manualParsed.listens.length > 5}
					<div style="font-size:12.5px;color:var(--td-muted-2);padding-top:6px;">
						…and {manualParsed.listens.length - 5} more.
					</div>
				{/if}
			{/if}
		</div>
	{/if}

	<div style="display:flex;align-items:center;gap:12px;margin-top:16px;flex-wrap:wrap;">
		<button
			class="btn btn-primary"
			onclick={submitManual}
			disabled={manualBusy || !manualParsed.ok || !manualParsed.listens?.length}
		>{manualBusy ? 'Adding…' : 'Add listen'}</button>
		{#if manualMsg}<span style="font-size:13px;color:var(--td-good-fg);">{manualMsg}</span>{/if}
		{#if manualErr}<span style="font-size:13px;color:#b2622d;">{manualErr}</span>{/if}
	</div>
</div>

<div class="panel" style="border-radius:22px;padding:24px 24px 14px;margin-bottom:18px;">
	<h3 class="h-display" style="font-size:19px;margin-bottom:4px;">Past imports</h3>
	{#if history.length}
		<table class="table">
			<thead><tr><th>Source</th><th>Date</th><th style="text-align:right;">Listens</th><th style="text-align:right;">Status</th></tr></thead>
			<tbody>
				{#each history as h}
					<tr>
						<td style="font-weight:600;text-transform:capitalize;">{h.source}</td>
						<td style="color:var(--td-muted);">{formatDateTime(h.date)}</td>
						<td style="text-align:right;color:var(--td-muted);font-variant-numeric:tabular-nums;">{h.count}</td>
						<td style="text-align:right;"><span class="tag {h.status === 'done' ? 'tag-accent-2' : h.status === 'error' ? 'tag-outline' : 'tag-neutral'}">{h.status}</span></td>
					</tr>
				{/each}
			</tbody>
		</table>
	{:else}
		<p style="color:var(--td-muted);font-size:14px;padding:16px 0;margin:0;">No imports yet.</p>
	{/if}
</div>

<style>
	.src-tab {
		flex: 1; min-width: 180px; text-align: left; cursor: pointer;
		background: var(--td-surface); border: 1px solid var(--td-border); border-radius: 18px;
		padding: 16px 18px; color: var(--td-text);
	}
	.src-tab.on { border-color: var(--td-accent); background: var(--td-surface2); box-shadow: 0 0 0 1px var(--td-accent) inset; }
	.how { max-width: 64ch; font-size: 13px; color: var(--td-muted); padding: 7px 0; border-top: 1px solid var(--td-border); }
	.how summary { cursor: pointer; font-weight: 600; color: var(--td-text); }
	.how p { margin: 6px 0 4px; }
	.drop {
		display: flex; flex-direction: column; align-items: center; justify-content: center; gap: 10px;
		border: 2px dashed var(--td-border); border-radius: 18px; padding: 34px; margin-top: 16px; position: relative;
		cursor: pointer; background: var(--td-surface2); max-width: 440px;
	}
	.drop:focus-within, .drop:hover { border-color: var(--td-accent); }
	.found { margin-top: 18px; max-width: 64ch; }
	.found h5 { font-size: 14px; font-weight: 700; margin: 0 0 6px; }
	.group { display: flex; gap: 10px; align-items: flex-start; padding: 8px 0; font-size: 14px; cursor: pointer; }
	.group input { margin-top: 3px; }
	.note { display: block; font-size: 12.5px; color: var(--td-muted); margin: 4px 0 0; }
	.chip { background: var(--td-sidebar); padding: 2px 6px; border-radius: 6px; font-size: 12px; }
</style>
