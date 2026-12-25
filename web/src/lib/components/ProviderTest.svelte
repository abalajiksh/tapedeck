<script lang="ts">
	// Settings → Operations → Configuration: does the sign-in provider or
	// directory answer, with the settings as saved (#96)?
	import { api } from '#lib/api.js';
	import type { ProviderTestResult } from '#lib/api.js';

	let { kind, unsaved }: { kind: 'oidc' | 'ldap'; unsaved: boolean } = $props();

	let username = $state('');
	let busy = $state(false);
	let result = $state<ProviderTestResult | null>(null);

	async function run() {
		busy = true;
		result = null;
		try {
			result = kind === 'oidc' ? await api.testOidc() : await api.testLdap(username.trim() || null);
		} catch (e) {
			const message = e instanceof Error ? e.message.replace(/^API \d+: /, '') : 'It could not be tested';
			result = { ok: false, message };
		}
		busy = false;
	}
</script>

<div class="test" data-testid={`test-${kind}`}>
	{#if kind === 'ldap'}
		<input class="input" aria-label="Somebody to look for" placeholder="Somebody to look for (optional)" bind:value={username} />
	{/if}
	<button class="btn btn-secondary" disabled={busy || unsaved} onclick={run}>
		{busy ? 'Asking…' : kind === 'oidc' ? 'Test the provider' : 'Test the directory'}
	</button>
	{#if unsaved}<span class="small">Save first: the test uses the saved settings.</span>{/if}
	{#if result}
		<p class={result.ok ? 'good' : 'bad'} role="status">{result.message}</p>
		{#if result.redirect_uri}<p class="small">Redirect address to register there: <code>{result.redirect_uri}</code></p>{/if}
	{/if}
</div>

<style>
	.test { display: flex; flex-wrap: wrap; gap: 10px; align-items: center; padding: 12px 0; }
	.test .input { flex: 0 1 260px; }
	p { flex: 1 1 100%; margin: 0; font-size: 13px; overflow-wrap: anywhere; }
	.small { font-size: 12.5px; color: var(--td-muted); }
	.good { color: var(--td-good-fg); }
	.bad { color: var(--td-bad-fg); }
</style>
