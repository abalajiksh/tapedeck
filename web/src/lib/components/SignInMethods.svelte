<script lang="ts">
	// Settings → Account → Ways to sign in (#96): the accounts at a provider or
	// directory that open this one, connecting another and letting one go.
	// Draws nothing where neither exists.
	import { onMount } from 'svelte';
	import { api } from '#lib/api.js';
	import type { AuthProviders, SignInIdentities, SignInIdentity } from '#lib/api.js';
	import { ssoMessage } from '#lib/sso.js';
	import { syncUrl } from '#lib/url.js';

	let {
		onloaded
	}: {
		/** What the account has, once known; the password panel goes by it. */
		onloaded?: (mine: SignInIdentities) => void;
	} = $props();

	let providers = $state<AuthProviders | null>(null);
	let mine = $state<SignInIdentities | null>(null);
	let message = $state('');
	let error = $state('');
	let busy = $state(false);
	let ldapOpen = $state(false);
	let username = $state('');
	let password = $state('');

	const connected = (kind: string, name: string) =>
		mine?.identities.some((i) => i.kind === kind && i.usable && (kind === 'ldap' || i.provider === name));
	const missing = $derived((providers?.oidc ?? []).filter((p) => !connected('oidc', p.name)));
	const ldapMissing = $derived(!!providers?.ldap && !connected('ldap', ''));
	const shown = $derived(
		!!mine && !!providers && (mine.identities.length > 0 || providers.oidc.length > 0 || providers.ldap)
	);

	const words = (e: unknown) =>
		e instanceof Error ? e.message.replace(/^API \d+: /, '') : 'Something went wrong';
	const day = (t: number) => new Date(t * 1000).toLocaleDateString();

	async function load() {
		try {
			[providers, mine] = await Promise.all([api.authProviders(), api.getIdentities()]);
			onloaded?.(mine);
		} catch (e) {
			error = words(e);
		}
	}

	onMount(() => {
		// Back from the provider.
		const said = new URLSearchParams(window.location.search).get('sso');
		if (said) {
			if (said === 'connected') message = 'Connected. You can sign in with it from now on.';
			else error = ssoMessage(said);
			syncUrl('/settings#account');
		}
		void load();
	});

	async function act(work: () => Promise<void>) {
		busy = true;
		error = '';
		message = '';
		try {
			await work();
		} catch (e) {
			error = words(e);
		}
		busy = false;
	}
	const connect = (id: string) =>
		act(async () => {
			window.location.href = (await api.linkOidc(id)).url;
		});
	const connectLdap = () =>
		act(async () => {
			await api.linkLdap(username, password);
			password = '';
			ldapOpen = false;
			await load();
			message = 'Connected. You can sign in with it from now on.';
		});
	const disconnect = (i: SignInIdentity) =>
		act(async () => {
			await api.unlinkIdentity(i.id);
			await load();
			message = `Disconnected from ${i.provider}.`;
		});
</script>

{#if shown && mine && providers}
	<div class="panel box" data-testid="sign-in-methods">
		<h3 class="h-display">Ways to sign in</h3>
		<p class="muted">Accounts elsewhere that open this one.</p>

		{#each mine.identities as i (i.id)}
			<div class="row">
				<div>
					<div class="name">{i.provider}</div>
					<div class="small">
						{[i.username, i.email].filter(Boolean).join(' · ') || 'No name given'} · connected {day(i.connected_at)}
					</div>
					{#if !i.usable}<div class="small">No longer set up here, so it can’t be signed in with.</div>{/if}
					{#if !i.can_disconnect}<div class="small">Your only way to sign in.</div>{/if}
				</div>
				<button
					class="btn btn-ghost"
					aria-label={`Disconnect ${i.provider}`}
					disabled={busy || !i.can_disconnect}
					onclick={() => disconnect(i)}>Disconnect</button>
			</div>
		{:else}
			<p class="small">None yet.</p>
		{/each}

		<div class="add">
			{#each missing as p (p.id)}
				<button class="btn btn-secondary" disabled={busy} onclick={() => connect(p.id)}>Connect {p.name}</button>
			{/each}
			{#if ldapMissing && !ldapOpen}
				<button class="btn btn-secondary" disabled={busy} onclick={() => (ldapOpen = true)}>Connect a directory account</button>
			{/if}
		</div>
		{#if ldapMissing && ldapOpen}
			<form
				class="ldap"
				onsubmit={(e) => {
					e.preventDefault();
					void connectLdap();
				}}>
				<label for="ldu">Directory username</label>
				<input id="ldu" class="input" autocomplete="off" bind:value={username} />
				<label for="ldp">Directory password</label>
				<input id="ldp" class="input" type="password" autocomplete="off" bind:value={password} />
				<div><button class="btn btn-primary" disabled={busy || !username || !password}>Connect</button></div>
			</form>
		{/if}
		{#if message}<p class="good" role="status">✓ {message}</p>{/if}
		{#if error}<p class="bad" role="alert">{error}</p>{/if}
	</div>
{/if}

<style>
	.box { border-radius: 22px; padding: 24px; margin-bottom: 18px; }
	h3 { font-size: 19px; margin-bottom: 4px; }
	.muted { font-size: 13px; color: var(--td-muted); margin: 0 0 12px; }
	.small { font-size: 12.5px; color: var(--td-muted-2); }
	.name { font-size: 14px; font-weight: 600; }
	.row { display: flex; justify-content: space-between; align-items: center; gap: 14px; padding: 10px 0; border-bottom: 1px solid var(--td-border); flex-wrap: wrap; }
	.add { display: flex; gap: 10px; flex-wrap: wrap; margin-top: 14px; }
	.ldap { display: flex; flex-direction: column; gap: 8px; max-width: 360px; margin-top: 14px; font-size: 13px; }
	.good { font-size: 13px; color: var(--td-good-fg); margin: 12px 0 0; }
	.bad { font-size: 13px; color: var(--td-bad-fg); margin: 12px 0 0; }
</style>
