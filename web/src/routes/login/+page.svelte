<script lang="ts">
	import { onMount } from 'svelte';
	import { api } from '#lib/api.js';
	import type { AuthProviders } from '#lib/api.js';
	import { ssoMessage } from '#lib/sso.js';
	import TapedeckLogo from '#lib/components/TapedeckLogo.svelte';

	let username = $state('');
	let password = $state('');
	let error = $state('');
	let loading = $state(false);
	let providers = $state<AuthProviders | null>(null);
	/** Members don't use passwords here; an admin asked for the form anyway. */
	let adminForm = $state(false);
	let form = $derived(!providers || providers.password || providers.ldap || adminForm);

	/// Where to land after signing in.
	///
	/// Only a same-site path is honoured — a `next` of `https://evil.example`
	/// would turn the login page into an open redirect, and one that arrives
	/// after a successful login is the most credible kind.
	function nextPath(): string {
		const next = new URLSearchParams(window.location.search).get('next');
		// `/\host` too: browsers read a backslash as a slash, so it is `//host`.
		if (next && next.startsWith('/') && !next.startsWith('//') && !next.startsWith('/\\')) return next;
		return '/';
	}

	function startOidc(id: string) {
		// A page of the server's, not one of ours: it redirects to the provider.
		window.location.href = `/api/auth/oidc/${encodeURIComponent(id)}/login?redirect_to=${encodeURIComponent(nextPath())}`;
	}

	onMount(async () => {
		const said = new URLSearchParams(window.location.search).get('sso');
		if (said) error = ssoMessage(said);
		// Without it the form is there, which is what there always was.
		api.authProviders().then((p) => (providers = p)).catch(() => {});
		try {
			const status = await api.authStatus();
			if (status.needs_setup) return (window.location.href = '/setup');
			if (status.authenticated) return (window.location.href = nextPath());
		} catch { /* proceed to login form */ }
	});

	async function handleLogin() {
		error = '';
		loading = true;
		try {
			await api.login(username, password);
			window.location.href = nextPath();
		} catch (e) {
			// The server's own words: a directory that is down isn't a wrong password.
			error = e instanceof Error && /^API \d+: /.test(e.message) ? e.message.replace(/^API \d+: /, '') : 'Connection error';
		}
		loading = false;
	}

	function onKeydown(e: KeyboardEvent) {
		if (e.key === 'Enter' && username && password) handleLogin();
	}
</script>

<svelte:head><title>Login — Tapedeck</title></svelte:head>

<div style="min-height:100vh;display:flex;align-items:center;justify-content:center;padding:32px;background:radial-gradient(120% 120% at 50% 0%, var(--td-surface) 0%, var(--td-bg) 100%);">
	<div style="width:100%;max-width:420px;">
		<div style="text-align:center;margin-bottom:26px;">
			<div style="display:flex;justify-content:center;color:var(--td-text);"><TapedeckLogo width={88} /></div>
			<h1 class="h-display" style="font-size:40px;margin:14px 0 2px;">Tapedeck</h1>
			<p style="margin:0;color:var(--td-muted);font-size:14.5px;">Sign in to your instance</p>
		</div>

		<div class="panel" style="border-radius:26px;box-shadow:0 12px 32px rgba(46,43,37,.12);padding:26px;">
			{#if error}
				<div style="background:var(--td-good-bg);filter:hue-rotate(300deg);border-radius:14px;padding:10px 14px;margin-bottom:14px;">
					<p style="margin:0;font-size:13px;color:#b2622d;">{error}</p>
				</div>
			{/if}
			<div style="display:flex;flex-direction:column;gap:14px;">
				{#each providers?.oidc ?? [] as p (p.id)}
					<button class="btn btn-block" class:btn-primary={!form} class:btn-secondary={form} onclick={() => startOidc(p.id)}>Sign in with {p.name}</button>
				{/each}
				{#if form && providers?.oidc.length}
					<p style="text-align:center;margin:0;font-size:12.5px;color:var(--td-muted-2);">or</p>
				{/if}
				{#if form}
				<div class="field"><label for="u">Username</label>
					<input id="u" class="input" bind:value={username} onkeydown={onKeydown} autocomplete="username" placeholder="admin"></div>
				<div class="field"><label for="p">Password</label>
					<input id="p" class="input" type="password" bind:value={password} onkeydown={onKeydown} autocomplete="current-password" placeholder="••••••••"></div>
				<button class="btn btn-primary btn-block" onclick={handleLogin} disabled={loading || !username || !password}>
					{loading ? 'Signing in…' : 'Sign in'}
				</button>
				{:else}
					<button class="btn btn-ghost btn-block" onclick={() => (adminForm = true)}>Administrator sign-in</button>
				{/if}
				<p style="text-align:center;margin:2px 0 0;font-size:13px;color:var(--td-muted);">First run? <a href="/setup">Set up your instance</a></p>
			</div>
		</div>
		<p style="text-align:center;margin:20px 0 0;font-size:12px;color:var(--td-muted-2);">A self-hosted listening journal</p>
	</div>
</div>
