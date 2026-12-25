<script lang="ts">
	// Settings → Operations → Configuration (#142): the instance's settings,
	// saved to tapedeck.kdl. `banner` shows only the notice about the
	// deprecated files, for the top of Settings; the full panel lives in
	// Operations.
	import { onMount } from 'svelte';
	import { api } from '#lib/api.js';
	import type { ConfigField, ConfigMigration, ConfigValue, InstanceConfigView } from '#lib/api.js';
	import ProviderTest from '#lib/components/ProviderTest.svelte';
	import { copyText } from '#lib/copy.js';

	interface Props {
		banner?: boolean;
		/** Scroll into view once loaded: arriving from the banner. */
		focus?: boolean;
		onreview?: () => void;
	}

	let { banner = false, focus = false, onreview }: Props = $props();


	let cfg = $state<InstanceConfigView | null>(null);
	let error = $state('');
	let saving = $state(false);
	let saveMsg = $state('');
	let saveErr = $state('');
	let converting = $state(false);
	let migration = $state<ConfigMigration | null>(null);
	let copyMsg = $state('');
	/** Edits not yet saved, by key; `null` clears. */
	let edits = $state<Record<string, ConfigValue | null>>({});

	let panel = $state<HTMLElement | undefined>();
	onMount(async () => {
		await load();
		if (focus && panel) {
			// After the panels above have had a moment to take their height.
			setTimeout(() => panel?.scrollIntoView({ behavior: 'smooth', block: 'start' }), 400);
		}
	});

	async function load() {
		try {
			cfg = await api.getInstanceConfig();
			error = '';
		} catch (e) {
			error = e instanceof Error ? e.message : 'Could not read the settings';
		}
	}

	let groups = $derived.by(() => {
		const out: { name: string; fields: ConfigField[] }[] = [];
		for (const f of cfg?.fields ?? []) {
			let g = out.find((x) => x.name === f.group);
			if (!g) out.push((g = { name: f.group, fields: [] }));
			g.fields.push(f);
		}
		return out;
	});
	let dirty = $derived(Object.keys(edits).length > 0);

	function originText(f: ConfigField): string {
		switch (f.origin) {
			case 'file': return 'tapedeck.kdl';
			case 'toml': return 'tapedeck.toml (deprecated)';
			case 'dotenv': return `.env: ${f.variable} (deprecated)`;
			case 'environment': return `environment: ${f.variable}`;
			case 'database': return 'database';
			default: return 'default';
		}
	}

	function current(f: ConfigField): ConfigValue | null | undefined {
		return f.key in edits ? edits[f.key] : f.value;
	}
	function edit(f: ConfigField, v: ConfigValue | null) {
		const same =
			v === f.value ||
			(Array.isArray(v) && Array.isArray(f.value) && v.join(',') === f.value.join(','));
		if (same && !f.kind.startsWith('secret')) {
			const { [f.key]: _, ...rest } = edits;
			edits = rest;
		} else {
			edits = { ...edits, [f.key]: v };
		}
		saveMsg = '';
	}
	function onText(f: ConfigField, e: Event) {
		const raw = (e.target as HTMLInputElement).value;
		if (f.kind === 'int') edit(f, raw.trim() === '' ? null : Number(raw));
		else if (f.kind === 'list') edit(f, raw.split(',').map((s) => s.trim()).filter(Boolean));
		else if (f.kind.startsWith('secret')) {
			if (raw === '') {
				const { [f.key]: _, ...rest } = edits;
				edits = rest;
			} else edits = { ...edits, [f.key]: raw };
		} else edit(f, raw);
	}

	async function save() {
		saving = true;
		saveErr = '';
		saveMsg = '';
		try {
			const before = cfg;
			cfg = await api.saveInstanceConfig(edits);
			const keys = Object.keys(edits);
			const now = keys.filter((k) => before?.fields.find((f) => f.key === k)?.applies === 'now');
			edits = {};
			saveMsg = now.length === keys.length ? 'Saved and in use.' : 'Saved. Some changes wait for a restart.';
		} catch (e) {
			saveErr = e instanceof Error ? e.message.replace(/^API \d+: /, '') : 'Not saved';
		}
		saving = false;
	}

	async function convert() {
		converting = true;
		saveErr = '';
		try {
			const r = await api.migrateConfig();
			migration = r.migration;
			cfg = r.config;
		} catch (e) {
			saveErr = e instanceof Error ? e.message.replace(/^API \d+: /, '') : 'Not converted';
		}
		converting = false;
	}

	async function copyRedacted() {
		try {
			const text = await api.getRedactedConfig();
			copyMsg = (await copyText(text)) ? 'Copied, secrets redacted' : 'Couldn’t reach the clipboard';
		} catch (e) {
			copyMsg = e instanceof Error ? e.message : 'Could not read it';
		}
		setTimeout(() => (copyMsg = ''), 2500);
	}
</script>

{#if cfg && cfg.deprecations.length && (banner || !migration)}
	<div class="panel dep" role="status">
		<div class="dep-text">
			<strong>Settings are still read from {cfg.deprecations.map((d) => d.kind === 'toml' ? 'tapedeck.toml' : '.env').join(' and ')}.</strong>
			{cfg.deprecations.length === 1 ? 'It’s' : 'They’re'} deprecated and stop being read in {cfg.deprecated_until}.
			{#each cfg.deprecations as d}
				<div class="dep-file"><code>{d.file}</code>{d.settings.length ? `: ${d.settings.join(', ')}` : ''}</div>
			{/each}
		</div>
		{#if banner}
			<button class="btn btn-secondary" onclick={() => onreview?.()}>Review and convert</button>
		{:else}
			<button class="btn btn-primary" onclick={convert} disabled={converting || !cfg.file.writable}>
				{converting ? 'Converting…' : 'Convert to tapedeck.kdl'}
			</button>
		{/if}
	</div>
{/if}

{#if !banner}
	<div class="panel" id="configuration" bind:this={panel} style="border-radius:22px;padding:24px;margin-bottom:18px;">
		<div class="head">
			<h3 class="h-display" style="font-size:19px;margin:0;">Configuration</h3>
			<div class="head-tools">
				{#if copyMsg}<span class="small good" role="status">{copyMsg}</span>{/if}
				<button class="btn btn-secondary small-btn" onclick={copyRedacted}>Copy redacted config</button>
			</div>
		</div>
		<p class="muted">
			This instance's settings, kept in <code>{cfg?.file.path ?? 'tapedeck.kdl'}</code>. A save keeps the file's
			comments. Each setting says where its value comes from; one set by an environment variable is
			changed where the service is started, because the variable wins.
		</p>

		{#if error}
			<p class="bad">{error}</p>
		{:else if !cfg}
			<p class="muted">Loading…</p>
		{:else}
			{#if migration}
				<div class="note">
					{#if migration.written.length}Wrote {migration.written.length} setting{migration.written.length === 1 ? '' : 's'} into tapedeck.kdl. {/if}
					{#if migration.renamed.length}Renamed {migration.renamed.join(' and ')} to <code>*.migrated</code>. {/if}
					{#each migration.kept as k}<div>Left <code>{k.what}</code> where it is: {k.why}</div>{/each}
					{#each migration.skipped as s}<div class="small">Not carried over, {s.what}: {s.why}</div>{/each}
					<div class="small">Restart to read everything from tapedeck.kdl.</div>
				</div>
			{/if}
			{#if cfg.file.parse_error}
				<p class="bad">tapedeck.kdl has been edited and doesn't parse: {cfg.file.parse_error}. Nothing can be saved until it's fixed.</p>
			{:else if !cfg.file.writable}
				<p class="warnline">{cfg.file.read_only_reason ?? 'tapedeck.kdl can’t be written.'} The values below are shown, not editable.</p>
			{/if}
			{#if cfg.restart_needed}
				<p class="warnline">Saved changes wait for a restart. Restart from the bottom of this page when it suits.</p>
			{/if}

			{#each groups as g (g.name)}
				<h4>{g.name}</h4>
				{#each g.fields as f (f.key)}
					{@const v = current(f)}
					<div class="row" class:locked={!f.editable}>
						<div class="meta">
							<label for={`cfg-${f.key}`} class="label">{f.label}</label>
							<div class="badges">
								<span class="pill" class:env={f.origin === 'environment'} class:old={f.origin === 'toml' || f.origin === 'dotenv'}>{originText(f)}</span>
								<span class="pill">{f.applies === 'now' ? 'applies now' : 'after a restart'}</span>
								{#if f.restart_pending}<span class="pill warn">waiting for a restart</span>{/if}
								<code class="key">{f.key}</code>
							</div>
							{#if f.help}<p class="help">{f.help}</p>{/if}
							{#if f.locked_reason}<p class="help lock">{f.locked_reason}</p>{/if}
						</div>
						<div class="ctl">
							{#if f.kind === 'bool'}
								<label class="switch">
									<input id={`cfg-${f.key}`} type="checkbox" checked={v === true} disabled={!f.editable}
										onchange={(e) => edit(f, e.currentTarget.checked)}>
									<span>{v === true ? 'On' : 'Off'}</span>
								</label>
							{:else if f.kind === 'secret' || f.kind === 'secret_url'}
								<div class="secret">
									<span class="pill" class:good={f.is_set && edits[f.key] !== null}>
										{edits[f.key] === null ? 'will be cleared' : f.is_set ? 'set' : 'not set'}
									</span>
									<input id={`cfg-${f.key}`} class="input" type="password" autocomplete="off"
										placeholder={f.is_set ? 'Replace…' : 'Set…'} disabled={!f.editable}
										value={typeof edits[f.key] === 'string' ? edits[f.key] : ''}
										oninput={(e) => onText(f, e)}>
									{#if f.is_set && f.editable}
										<button class="btn btn-ghost small-btn" onclick={() => (edits = { ...edits, [f.key]: null })}>Clear</button>
									{/if}
								</div>
							{:else}
								<input id={`cfg-${f.key}`} class="input" type={f.kind === 'int' ? 'number' : 'text'}
									disabled={!f.editable}
									value={Array.isArray(v) ? v.join(', ') : v ?? ''}
									placeholder={f.kind === 'list' ? 'comma-separated' : ''}
									onchange={(e) => onText(f, e)}>
							{/if}
						</div>
					</div>
				{/each}
				{#if g.name === 'OpenID Connect'}<ProviderTest kind="oidc" unsaved={dirty} />{/if}
				{#if g.name === 'LDAP'}<ProviderTest kind="ldap" unsaved={dirty} />{/if}
			{/each}

			<div class="savebar">
				<button class="btn btn-primary" onclick={save} disabled={!dirty || saving}>
					{saving ? 'Saving…' : 'Save to tapedeck.kdl'}
				</button>
				{#if dirty}<button class="btn btn-ghost" onclick={() => (edits = {})}>Discard</button>{/if}
				{#if saveMsg}<span class="small good" role="status">{saveMsg}</span>{/if}
				{#if saveErr}<span class="small bad" role="alert">{saveErr}</span>{/if}
			</div>
		{/if}
	</div>
{/if}

<style>
	.muted { font-size: 13px; color: var(--td-muted); margin: 6px 0 14px; }
	.small { font-size: 12.5px; }
	.good { color: var(--td-good-fg); }
	.bad { color: var(--td-bad-fg); font-size: 13px; }
	.warnline { font-size: 13px; color: var(--td-accent); margin: 0 0 12px; }
	.head { display: flex; justify-content: space-between; align-items: baseline; gap: 12px; flex-wrap: wrap; }
	.head-tools { display: flex; align-items: center; gap: 10px; }
	.small-btn { font-size: 12.5px; padding: 6px 12px; }
	h4 { font-size: 12px; letter-spacing: 0.06em; text-transform: uppercase; color: var(--td-muted-2); margin: 22px 0 4px; }
	.row { display: flex; gap: 18px; justify-content: space-between; align-items: flex-start; padding: 12px 0; border-bottom: 1px solid var(--td-border); flex-wrap: wrap; }
	.meta { flex: 1 1 320px; min-width: 0; }
	.label { font-weight: 600; font-size: 14px; }
	.badges { display: flex; flex-wrap: wrap; gap: 6px; align-items: center; margin-top: 4px; }
	.pill { font-size: 11px; font-weight: 600; border-radius: 999px; padding: 2px 8px; background: var(--td-surface2); color: var(--td-muted-2); white-space: nowrap; }
	.pill.env { background: color-mix(in srgb, var(--td-accent-2) 18%, transparent); color: var(--td-text); }
	.pill.old, .pill.warn { background: color-mix(in srgb, var(--td-accent) 16%, transparent); color: var(--td-accent); }
	.pill.good { background: var(--td-good-bg); color: var(--td-good-fg); }
	.key { font-size: 11px; color: var(--td-muted-3); }
	.help { font-size: 12.5px; color: var(--td-muted); margin: 6px 0 0; max-width: 62ch; }
	.help.lock { color: var(--td-muted-2); font-style: italic; }
	.ctl { flex: 0 1 320px; min-width: 220px; }
	.ctl .input { width: 100%; }
	.locked .ctl { opacity: 0.75; }
	.secret { display: flex; gap: 8px; align-items: center; }
	.secret .input { flex: 1; min-width: 0; }
	.switch { display: inline-flex; gap: 8px; align-items: center; font-size: 13px; }
	.savebar { display: flex; align-items: center; gap: 12px; margin-top: 18px; flex-wrap: wrap; position: sticky; bottom: 0; background: var(--td-surface); padding: 10px 0; }
	.note { font-size: 13px; background: var(--td-surface2); border-radius: 12px; padding: 12px 14px; margin-bottom: 14px; display: flex; flex-direction: column; gap: 4px; }
	.dep { display: flex; justify-content: space-between; align-items: center; gap: 14px; flex-wrap: wrap; border-radius: 18px; padding: 16px 20px; margin-bottom: 18px; border: 1px solid color-mix(in srgb, var(--td-accent) 45%, transparent); }
	.dep-text { font-size: 13px; color: var(--td-text); flex: 1 1 380px; }
	.dep-file { font-size: 12px; color: var(--td-muted); margin-top: 4px; }
</style>
