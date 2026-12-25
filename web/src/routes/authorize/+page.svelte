<script lang="ts">
	// The OAuth consent screen.
	//
	// `/oauth/authorize` validates the request and redirects here carrying the
	// parameters. This page is where a human decides, which is the one step of
	// the whole flow that cannot be automated — everything before it is a
	// request, and this is the consent.
	//
	// Listed as public in `+layout.svelte` so the root auth gate does not
	// hard-redirect and destroy the query string on the way. It gates itself
	// instead, sending an unauthenticated visitor to the login page with a
	// `next` that brings them back here with the parameters intact.
	import { onMount } from 'svelte';
	import { api } from '#lib/api.js';
	import type { AuthorizeInfo } from '#lib/api.js';
	import { safeRedirect } from '#lib/redirect.js';

	let info = $state<AuthorizeInfo | null>(null);
	let error = $state('');
	let working = $state(false);
	let params: URLSearchParams;

	// What the user has decided to grant. Seeded from what the client asked
	// for, but every grant is on offer — a client can only ever request the
	// minimal scope, so showing it its own request back made everything else
	// unreachable through OAuth. The client requests; the person whose
	// listening it is decides.
	let chosen = $state(new Set<string>());

	function toggle(scope: string) {
		if (chosen.has(scope)) chosen.delete(scope);
		else chosen.add(scope);
		chosen = new Set(chosen);
	}

	onMount(async () => {
		params = new URLSearchParams(window.location.search);

		try {
			const status = await api.authStatus();
			if (!status.authenticated) {
				const next = window.location.pathname + window.location.search;
				window.location.href = `/login?next=${encodeURIComponent(next)}`;
				return;
			}
		} catch {
			error = 'Could not reach Tapedeck.';
			return;
		}

		try {
			info = await api.getAuthorizeInfo(params);
			chosen = new Set(info.scopes.filter((s) => s.requested).map((s) => s.scope));
		} catch (e) {
			error = e instanceof Error ? e.message : 'That authorization request is not valid.';
		}
	});

	async function approve() {
		if (!info) return;
		working = true;
		try {
			const r = await api.approveAuthorization({
				client_id: params.get('client_id') ?? '',
				redirect_uri: params.get('redirect_uri') ?? '',
				code_challenge: params.get('code_challenge') ?? '',
				// The user's decision, not the client's request.
				scope: [...chosen].join(' '),
				state: params.get('state'),
				resource: params.get('resource')
			});
			const target = safeRedirect(r.redirect_to);
			if (!target) throw new Error('That application asked to be sent somewhere Tapedeck will not go.');
			window.location.href = target;
		} catch (e) {
			error = e instanceof Error ? e.message : 'Could not complete the authorization.';
			working = false;
		}
	}

	async function deny() {
		// Bounce back through the client's own redirect with an error, which is
		// what lets it tell the user the request was declined rather than
		// hanging forever waiting for a code. The server builds the address
		// from the client's registration; this page used to build it from its
		// own query string, so a crafted link could send "Deny" anywhere (#68).
		if (!info) return (window.location.href = '/');
		working = true;
		try {
			const r = await api.denyAuthorization({
				client_id: params.get('client_id') ?? '',
				redirect_uri: params.get('redirect_uri') ?? '',
				state: params.get('state')
			});
			const target = safeRedirect(r.redirect_to);
			if (!target) throw new Error('That application asked to be sent somewhere Tapedeck will not go.');
			window.location.href = target;
		} catch (e) {
			error = e instanceof Error ? e.message : 'Could not decline the authorization.';
			working = false;
		}
	}
</script>

<svelte:head><title>Authorize · Tapedeck</title></svelte:head>

<div class="wrap">
	<div class="card">
		{#if error}
			<h1 class="h-display">Something is wrong</h1>
			<p class="sub">{error}</p>
			<a class="btn btn-secondary" href="/">Back to Tapedeck</a>
		{:else if !info}
			<div class="spin"></div>
		{:else}
			<div class="eyebrow">Authorization request</div>
			<h1 class="h-display">{info.client_name}</h1>
			<p class="sub">wants to connect to your Tapedeck.</p>

			{#if !info.verified}
				<!-- An anonymously registered client picked its own name. Saying so
				     is the difference between informed consent and a rubber stamp. -->
				<p class="warn">
					This name was chosen by the application itself and has not been verified.
					Only continue if you started this from somewhere you trust.
				</p>
			{/if}

			<div class="grants">
				<div class="eyebrow">Choose what it can do</div>
				{#each info.scopes as s}
					<label class="grant">
						<input type="checkbox" checked={chosen.has(s.scope)} onchange={() => toggle(s.scope)}>
						<span>
							{s.description}
							{#if s.requested}<em>asked for</em>{/if}
						</span>
					</label>
				{/each}
			</div>
			<p class="note">
				{info.client_name} asked for the ticked items. You can give it more or less —
				it is told what it actually received.
			</p>

			<p class="note">
				You can revoke this at any time in Settings → AI Connections, where every call it
				makes is also recorded.
			</p>

			<div class="actions">
				<button class="btn btn-secondary" onclick={deny} disabled={working}>Deny</button>
				<button class="btn btn-primary" onclick={approve} disabled={working || !chosen.size}>
					{working ? 'Authorizing…' : 'Approve'}
				</button>
			</div>

			<div class="dest">Redirects to <code>{info.redirect_uri}</code></div>
		{/if}
	</div>
</div>

<style>
	.wrap {
		min-height: 100vh;
		display: flex;
		align-items: center;
		justify-content: center;
		padding: 24px;
		background: var(--td-bg);
	}
	.card {
		width: 100%;
		max-width: 460px;
		background: var(--td-surface);
		border: 1px solid var(--td-border);
		border-radius: 22px;
		padding: 32px;
	}
	.eyebrow {
		font-size: 10.5px;
		letter-spacing: 0.1em;
		text-transform: uppercase;
		color: var(--td-muted-3);
		margin-bottom: 8px;
	}
	h1 {
		font-size: 26px;
		margin: 0 0 4px;
	}
	.sub {
		font-size: 14px;
		color: var(--td-muted);
		margin: 0 0 20px;
	}
	.warn {
		font-size: 12.5px;
		color: #b2622d;
		background: color-mix(in srgb, #b2622d 10%, transparent);
		border-radius: 12px;
		padding: 10px 13px;
		margin: 0 0 18px;
	}
	.grants {
		background: var(--td-surface2);
		border: 1px solid var(--td-border);
		border-radius: 16px;
		padding: 16px;
		margin-bottom: 16px;
	}
	.grant {
		display: flex;
		align-items: flex-start;
		gap: 10px;
		font-size: 13.5px;
		color: var(--td-nav-fg);
		padding: 7px 0;
		cursor: pointer;
	}
	.grant input {
		width: 16px;
		height: 16px;
		margin-top: 1px;
		accent-color: var(--td-accent);
		cursor: pointer;
		flex: none;
	}
	.grant em {
		font-style: normal;
		font-size: 10px;
		letter-spacing: 0.07em;
		text-transform: uppercase;
		color: var(--td-muted-3);
		margin-left: 6px;
		white-space: nowrap;
	}
	.note {
		font-size: 12px;
		color: var(--td-muted-2);
		margin: 0 0 20px;
	}
	.actions {
		display: flex;
		gap: 10px;
	}
	.actions .btn {
		flex: 1;
	}
	.dest {
		font-size: 11px;
		color: var(--td-muted-3);
		margin-top: 16px;
		text-align: center;
		word-break: break-all;
	}
	.spin {
		width: 22px;
		height: 22px;
		border: 2px solid var(--td-track);
		border-top-color: var(--td-accent);
		border-radius: 50%;
		margin: 24px auto;
		animation: spin 0.8s linear infinite;
	}
	@keyframes spin {
		to {
			transform: rotate(360deg);
		}
	}
	@media (prefers-reduced-motion: reduce) {
		.spin {
			animation: none;
		}
	}
</style>
