<script lang="ts">
	// Custom scoring (#181): write a script, try it on the whole history, and
	// only then put it in use. Drawn in Settings → Statistics.
	import { onDestroy, onMount } from 'svelte';
	import { api, type ScoringScript, type ScriptPreview, type ScriptSample } from '#lib/api.js';

	interface Props {
		isAdmin?: boolean;
	}

	let { isAdmin = false }: Props = $props();

	const DOCS = 'https://docs.tapedeck.cc/guides/custom-scoring/';

	let scoring = $state<ScoringScript | null>(null);
	let failed = $state('');
	let open = $state(false);
	let source = $state('');
	let preview = $state<ScriptPreview | null>(null);
	/** What the preview ran: a changed script has to be tried again. */
	let tried = $state('');
	let busy = $state(false);
	let msg = $state('');
	let removing = $state(false);
	let editor = $state<HTMLTextAreaElement>();
	let gutter = $state<HTMLElement>();
	let timer: ReturnType<typeof setTimeout> | undefined;

	const why = (e: unknown) => String(e).replace(/^(Error: )?API \d+: /, '');

	async function load() {
		try {
			scoring = await api.getScoringScript();
			if (!source) source = scoring.script?.source ?? scoring.starter;
			clearTimeout(settle);
			// Until it has been over the whole history, look again now and then.
			if (scoring.script?.status === 'active' && !scoring.script.up_to_date) settle = setTimeout(load, 4000);
		} catch (e) {
			failed = why(e);
		}
	}
	let settle: ReturnType<typeof setTimeout> | undefined;
	onMount(load);
	onDestroy(() => {
		clearTimeout(timer);
		clearTimeout(settle);
	});

	let lines = $derived(source.split('\n').length);
	let running = $derived(preview?.state === 'queued' || preview?.state === 'running');
	let ready = $derived(preview?.state === 'ready' && tried === source);
	let script = $derived(scoring?.script ?? null);
	let changed = $derived(!script || script.source !== source);
	let r = $derived(preview?.result ?? null);
	let peak = $derived(r ? Math.max(1, ...r.standard, ...r.custom) : 1);
	const whole = (n: number | null) => (n === null ? 'unscored' : String(Math.round(n)));
	const many = (n: number, what: string) => (n ? `${n} ${what}${n === 1 ? '' : 's'}` : '');
	const day = (at: number) => new Date(at * 1000).toLocaleDateString('en-GB', { day: 'numeric', month: 'short', year: 'numeric' });

	async function tryIt() {
		msg = '';
		clearTimeout(timer);
		tried = source;
		try {
			preview = await api.previewScoringScript(source);
			timer = setTimeout(poll, 400);
		} catch (e) {
			preview = null;
			msg = 'Failed: ' + why(e);
		}
	}
	async function poll() {
		if (!preview) return;
		try {
			preview = await api.getScoringPreview(preview.id);
			if (preview.state === 'queued' || preview.state === 'running') timer = setTimeout(poll, 700);
		} catch (e) {
			preview = null;
			msg = 'Failed: ' + why(e);
		}
	}
	async function apply() {
		if (!preview) return;
		busy = true;
		try {
			scoring = await api.applyScoringScript(preview.id);
			preview = null;
			msg = 'In use. Your history is being scored in the background.';
			load();
		} catch (e) {
			msg = 'Failed: ' + why(e);
		}
		busy = false;
	}
	async function remove() {
		busy = true;
		try {
			await api.deleteScoringScript();
			removing = false;
			preview = null;
			msg = 'Removed. You are back on the standard score.';
			await load();
		} catch (e) {
			msg = 'Failed: ' + why(e);
		}
		busy = false;
	}
	async function bring(e: Event) {
		const input = e.currentTarget as HTMLInputElement;
		const f = input.files?.[0];
		input.value = '';
		if (!f) return;
		if (f.size > 256 * 1024) {
			msg = 'Failed: the file is larger than 256 KB, the longest script there is.';
			return;
		}
		source = await f.text();
		preview = null;
		msg = `${f.name} is in the editor. Preview it to see what it does.`;
	}
	/** Put the cursor on a line the script failed at. */
	function go(line: number) {
		const all = source.split('\n');
		const from = all.slice(0, line - 1).join('\n').length + (line > 1 ? 1 : 0);
		if (!editor) return;
		editor.focus();
		editor.setSelectionRange(from, from + (all[line - 1] ?? '').length);
		editor.scrollTop = Math.max(0, (line - 6) * 19);
	}
	const moved = (s: ScriptSample) => `${whole(s.standard)} → ${whole(s.score)}`;
</script>

<div class="panel box" id="custom-scoring">
	<h3 class="h-display" style="font-size:19px;margin-bottom:4px;">Custom scoring</h3>
	<p class="say">
		Score your own listening your own way, with a small <strong>Luau</strong> script. It can read
		everything of yours: plays, loves, notes, gear, the shelf. Its scores replace the standard one
		wherever you look. <a href={DOCS} target="_blank" rel="noopener">How to write one</a>
	</p>

	{#if failed}
		<p class="bad">{failed}</p>
	{:else if !scoring}
		<p class="say">Loading…</p>
	{:else}
		{#if !scoring.allowed}
			<p class="say">
				{#if isAdmin}
					Scripts are off for your account. Turn them on for yourself in <a href="/users">Users</a>,
					or for everyone under Settings → Operations.
				{:else}
					An admin of this Tapedeck has to turn scripts on for you first.
				{/if}
			</p>
		{/if}
		{#if script}
			<p class="say" data-testid="script-status">
				{#if !scoring.allowed}
					Your script is kept, and not in use.
				{:else if script.status === 'paused'}
					<strong class="bad">Paused.</strong> It failed 20 times in a row, so the standard score is
					back. Fix it, preview it and apply it again.
				{:else if script.up_to_date}
					<strong>In use</strong> since {day(script.updated_at)}.
				{:else}
					<strong>In use.</strong> Going over your history; what it has not reached keeps its score.
				{/if}
				{#if script.drifting && scoring.allowed && script.status === 'active'}
					It looks at your history as it is now, so everything is scored again each night.
				{/if}
			</p>
			{#if script.last_error}
				<p class="last"><span>Last failure</span> {script.last_error}</p>
			{/if}
		{/if}

		{#if scoring.allowed || script}
			<div class="acts">
				<button class="btn btn-secondary" aria-expanded={open} onclick={() => (open = !open)}>
					{open ? 'Close the editor' : script ? 'Edit the script' : 'Write a script'}
				</button>
				{#if script}
					<a class="btn btn-secondary" href="/api/v1/scoring/script/export" download="scoring.luau">Export</a>
					{#if removing}
						<span class="ask">Go back to the standard score?</span>
						<button class="btn btn-secondary bad" disabled={busy} onclick={remove}>Remove it</button>
						<button class="btn btn-secondary" onclick={() => (removing = false)}>Keep it</button>
					{:else}
						<button class="btn btn-secondary" onclick={() => (removing = true)}>Remove</button>
					{/if}
				{/if}
			</div>
		{/if}

		{#if open}
			<div class="editor">
				<pre class="gutter" aria-hidden="true" bind:this={gutter}>{Array.from({ length: lines }, (_, i) => i + 1).join('\n')}</pre>
				<textarea bind:this={editor} bind:value={source} onscroll={(e) => gutter && (gutter.scrollTop = e.currentTarget.scrollTop)}
					spellcheck="false" autocapitalize="off" autocomplete="off" wrap="off" aria-label="Scoring script"></textarea>
			</div>
			<div class="acts">
				<button class="btn btn-primary" onclick={tryIt} disabled={!scoring.allowed || running || !source.trim()}>
					{running ? 'Trying it…' : 'Preview'}
				</button>
				<button class="btn btn-secondary" onclick={apply} disabled={!ready || busy}>Apply</button>
				<label class="btn btn-secondary">Import<input type="file" accept=".luau,.lua,.txt" onchange={bring}></label>
				{#if source !== scoring.starter}
					<button class="btn btn-secondary" onclick={() => { source = scoring?.starter ?? ''; preview = null; }}>Start from the standard score</button>
				{/if}
			</div>
			{#if !ready && !running && changed}
				<p class="hint">Preview runs it over your whole history and changes nothing. Apply opens once a preview has gone through without a failure.</p>
			{/if}
		{/if}

		{#if preview && running}
			<div class="track" role="progressbar" aria-valuemin="0" aria-valuemax={preview.total || 1} aria-valuenow={preview.done}>
				<div style="width:{preview.total ? (preview.done / preview.total) * 100 : 3}%"></div>
			</div>
			<p class="hint">{preview.state === 'queued' ? 'Waiting for another script to finish.' : preview.total ? `${preview.done} of ${preview.total}` : 'Preparing'}</p>
		{:else if preview?.state === 'broken'}
			<p class="bad">The preview could not be run. Try it again; the server's log says why.</p>
		{:else if preview && r}
			<div class="result" data-testid="script-preview">
				{#if r.failed}
					<h4>It failed on {r.failed} {r.failed === 1 ? 'thing' : 'things'}, so it can't be used yet</h4>
					<ul class="fails">
						{#each r.failures as f}
							<li>
								{#if f.line}<button class="line" onclick={() => { open = true; go(f.line ?? 1); }}>Line {f.line}</button>{/if}
								<span>{f.error}</span>
								<small>{f.item}</small>
							</li>
						{/each}
					</ul>
				{:else}
					<h4>
						{[many(r.scores.includes('listen') ? r.listens : 0, 'listen'), many(r.sessions, 'sitting'), many(r.albums, 'album'), many(r.artists, 'artist')].filter(Boolean).join(', ') || 'Nothing'} scored
					</h4>
					<p class="hint">
						In {(r.took_ms / 1000).toFixed(1)} s, with {(r.memory / 1048576).toFixed(1)} MB held.
						{#if r.drifting}It reads <code>ctx.now</code>, so everything would be scored again each night.{/if}
						{#if tried !== source}<strong>You have changed the script since: preview it again to apply it.</strong>{/if}
					</p>
					{#if r.scores.includes('listen')}
						<div class="hist" role="img" aria-label="Listens by score, the standard one beside yours">
							{#each r.standard as n, i}
								<div class="bin" title={`${i * 10}–${i === 9 ? 100 : i * 10 + 9}: ${n} by the standard score, ${r.custom[i]} by yours`}>
									<div class="bars">
										<i class="std" style="height:{(n / peak) * 100}%"></i>
										<i class="own" style="height:{(r.custom[i] / peak) * 100}%"></i>
									</div>
									<small>{i * 10}</small>
								</div>
							{/each}
						</div>
						<p class="hint key">
							<i class="std"></i> Standard, {r.standard_unscored} unscored
							<i class="own"></i> Yours, {r.custom_unscored} unscored
						</p>
					{/if}
					{#each [{ h: 'Moved furthest', rows: r.movers }, { h: 'Latest with a badge or a reason', rows: r.sample }] as t}
						{#if t.rows.length}
							<h5>{t.h}</h5>
							<ul class="rows">
								{#each t.rows as s (s.listen_id)}
									<li>
										<span class="what"><b>{s.title}</b> {s.artist}</span>
										{#if s.badge}<span class="tag tag-outline">{s.badge}</span>{/if}
										<span class="num">{moved(s)}</span>
										{#if s.reason}<small>{s.reason}</small>{/if}
									</li>
								{/each}
							</ul>
						{/if}
					{/each}
				{/if}
			</div>
		{/if}
		{#if msg}<p class={msg.startsWith('Failed') ? 'bad' : 'good'} role="status">{msg}</p>{/if}
	{/if}
</div>

<style>
	.box { border-radius: 22px; padding: 24px; margin-bottom: 18px; }
	.say { font-size: 13px; color: var(--td-muted); margin: 0 0 12px; max-width: 66ch; }
	.hint { font-size: 12.5px; color: var(--td-muted-2); margin: 8px 0 0; max-width: 66ch; }
	.bad { color: var(--td-bad-fg); font-size: 13px; }
	.good { color: var(--td-good-fg); font-size: 13px; margin: 12px 0 0; }
	.last { font-size: 12.5px; margin: 0 0 12px; overflow-wrap: anywhere; }
	.last span { color: var(--td-muted-2); margin-right: 6px; }
	.acts { display: flex; gap: 8px; flex-wrap: wrap; align-items: center; }
	.ask { font-size: 13px; }
	label.btn { cursor: pointer; }
	label.btn input { position: absolute; width: 1px; height: 1px; opacity: 0; }
	label.btn:focus-within { outline: 2px solid var(--td-accent); outline-offset: 2px; }

	.editor {
		display: flex; margin: 14px 0 12px; height: 380px; border: 1px solid var(--td-border);
		border-radius: 14px; overflow: hidden;
	}
	.editor:focus-within { border-color: var(--td-accent); }
	.gutter, .editor textarea {
		font: 12.5px/19px ui-monospace, 'SF Mono', Menlo, Consolas, monospace;
		margin: 0; padding: 12px 0; tab-size: 4;
	}
	.gutter {
		flex: none; min-width: 44px; padding-right: 10px; text-align: right; overflow: hidden;
		color: var(--td-muted-3); user-select: none; border-right: 1px solid var(--td-border);
	}
	.editor textarea {
		flex: 1; min-width: 0; padding-left: 12px; border: none; outline: none; resize: none;
		background: transparent; color: inherit; white-space: pre; overflow: auto;
	}

	.track { height: 8px; border-radius: 999px; background: var(--td-track); overflow: hidden; margin-top: 14px; }
	.track div { height: 100%; background: var(--td-accent); transition: width .4s; }

	.result { margin-top: 18px; padding-top: 16px; border-top: 1px solid var(--td-border); }
	h4 { font-size: 15px; margin: 0; }
	h5 { font-size: 13px; margin: 18px 0 4px; }
	.hist { display: flex; gap: 6px; margin-top: 16px; max-width: 520px; }
	.bin { flex: 1; min-width: 0; text-align: center; }
	.bin small { font-size: 11px; color: var(--td-muted-2); }
	.bars { display: flex; align-items: flex-end; gap: 2px; height: 96px; border-bottom: 1px solid var(--td-border); }
	.bars i { flex: 1; border-radius: 3px 3px 0 0; }
	.std { background: var(--td-muted-3); }
	.own { background: var(--td-accent); }
	.key i { display: inline-block; width: 10px; height: 10px; border-radius: 3px; margin: 0 4px 0 0; }
	.key .own { margin-left: 14px; }

	.rows, .fails { list-style: none; margin: 0; padding: 0; }
	.rows li, .fails li {
		display: flex; gap: 4px 10px; align-items: baseline; flex-wrap: wrap;
		padding: 8px 0; border-bottom: 1px solid var(--td-border); font-size: 13.5px;
	}
	.what { flex: 1; min-width: 160px; color: var(--td-muted); }
	.what b { color: var(--td-text, inherit); margin-right: 4px; }
	.num { font-variant-numeric: tabular-nums; }
	.rows small { flex-basis: 100%; color: var(--td-muted-2); }
	.fails span { flex: 1; min-width: 160px; overflow-wrap: anywhere; }
	.fails small { color: var(--td-muted-2); }
	.line { border: none; background: none; padding: 0; color: var(--td-accent); font: inherit; cursor: pointer; text-decoration: underline; }

	@media (max-width: 640px) {
		.box { padding: 18px; }
		.editor { height: 320px; }
	}
</style>
