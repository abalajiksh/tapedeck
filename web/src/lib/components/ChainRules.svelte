<script lang="ts">
	// Rules (#155): listens from a player, through a service, or both, given a
	// chain, a format to declare, or both. Under them, the listening profiles
	// and your own format presets, which only exist to feed the two.
	import { onMount } from 'svelte';
	import { api } from '#lib/api.js';
	import type { FormatPreset, HistoryFacets, ListeningProfile, ListenRule, SignalChain } from '#lib/api.js';
	import { ApiError } from '#lib/errors.js';

	interface Props {
		chains?: SignalChain[];
	}

	let { chains = [] }: Props = $props();

	let rules = $state<ListenRule[]>([]);
	let presets = $state<FormatPreset[]>([]);
	let profiles = $state<ListeningProfile[]>([]);
	let facets = $state<HistoryFacets | null>(null);
	let player = $state('');
	let service = $state('');
	let chainId = $state('');
	let preset = $state('');
	let busy = $state(false);
	let err = $state('');
	/** The rule whose format is about to be declared for past listens. */
	let ask = $state<{ id: number; listens: number } | null>(null);
	let said = $state<{ id: number; text: string } | null>(null);

	let profileName = $state('');
	let profilePreset = $state('');
	let codec = $state('');
	let bitrate = $state<number | null>(null);
	let depth = $state<number | null>(null);
	let khz = $state<number | null>(null);

	let builtin = $derived(presets.filter((p) => !p.own));
	let own = $derived(presets.filter((p) => p.own));
	const named = (id: string) => presets.find((p) => p.id === id)?.name ?? id;
	const listens = (n: number) => `${n.toLocaleString()} ${n === 1 ? 'listen' : 'listens'}`;

	async function load() {
		const [r, p, l] = await Promise.all([api.listenRules(), api.formatPresets(), api.listeningProfiles()]);
		rules = r.rules; presets = p.presets; profiles = l.profiles;
	}
	onMount(() => {
		load().catch(() => (err = 'Could not load your rules'));
		api.historyFacets().then((f) => (facets = f)).catch(() => {});
	});

	/** One change, then the lists as they are now. */
	async function act(what: () => Promise<unknown>, fallback: string): Promise<boolean> {
		busy = true; err = '';
		let ok = true;
		try { await what(); await load(); }
		catch (e) { ok = false; err = e instanceof ApiError && e.reason ? e.reason : fallback; }
		busy = false;
		return ok;
	}

	async function add() {
		const ok = await act(() => api.putListenRule({
			media_player: player.trim(),
			music_service: service.trim(),
			chain_id: chainId ? Number(chainId) : null,
			preset: preset || null
		}), 'Could not save the rule');
		if (ok) player = service = chainId = preset = '';
	}
	async function count(r: ListenRule) {
		said = null;
		await act(async () => { ask = { id: r.id, listens: (await api.ruleFormats(r.id, 'apply', true)).listens }; }, 'Could not count them');
	}
	async function format(r: ListenRule, action: 'apply' | 'clear') {
		await act(async () => {
			const n = (await api.ruleFormats(r.id, action)).listens;
			said = { id: r.id, text: action === 'apply' ? `Declared for ${listens(n)}` : `Taken back from ${listens(n)}` };
			ask = null;
		}, 'Could not change those listens');
	}
	async function addProfile() {
		if (await act(() => api.addListeningProfile(profileName.trim(), profilePreset), 'Could not save the profile')) {
			profileName = profilePreset = '';
		}
	}
	async function addPreset() {
		const ok = await act(() => api.addFormatPreset({
			codec: codec.trim(),
			...(bitrate ? { bitrate } : {}),
			...(depth ? { bit_depth: depth } : {}),
			...(khz ? { sample_rate: Math.round(khz * 1000) } : {})
		}), 'Could not save the format');
		if (ok) { codec = ''; bitrate = depth = khz = null; }
	}
</script>

<div class="sechead">
	<h2 class="h-display" style="font-size:20px;margin:0;">Rules · {rules.length}</h2>
</div>
<div class="panel rules">
	<p class="hint">
		For the apps that never say what they played through, or in what format. A rule for both a player and a
		service wins over one for the player, which wins over one for the service. An output you mapped wins
		over a rule's chain, and a rule wins over a token's. A format here is only used when the player sent
		none, shows as declared, and never counts in your lossless figures.
	</p>
	{#if rules.length}
		<ul aria-label="Rules">
			{#each rules as r (r.id)}
				<li>
					{#if r.media_player}<span class="f">Player</span> <strong>{r.media_player}</strong>{/if}
					{#if r.music_service}<span class="f">Service</span> <strong>{r.music_service}</strong>{/if}
					<span>→ {[r.chain_name, r.preset && named(r.preset)].filter(Boolean).join(' · ')}</span>
					<span class="acts">
						{#if r.preset}
							<button class="btn btn-ghost sm" disabled={busy} onclick={() => count(r)}>Use on past listens…</button>
							<button class="btn btn-ghost sm" disabled={busy} onclick={() => format(r, 'clear')}>Take back</button>
						{/if}
						<button class="btn btn-ghost sm" disabled={busy} onclick={() => act(() => api.deleteListenRule(r.id), 'Could not remove it')}>Remove</button>
					</span>
					{#if ask?.id === r.id}
						<p class="ask">
							{#if ask.listens}
								{listens(ask.listens)} with no format would be declared {named(r.preset ?? '')}.
								<button class="btn btn-primary sm" disabled={busy} onclick={() => format(r, 'apply')}>Declare them</button>
							{:else}
								Every listen this rule matches already has a format.
							{/if}
							<button class="btn btn-ghost sm" onclick={() => (ask = null)}>{ask.listens ? 'Cancel' : 'OK'}</button>
						</p>
					{:else if said?.id === r.id}
						<p class="ask" role="status">{said.text}</p>
					{/if}
				</li>
			{/each}
		</ul>
	{/if}
	<form class="add" aria-label="Add a rule" onsubmit={(e) => { e.preventDefault(); add(); }}>
		<input class="input" bind:value={player} list="rule-players" maxlength="200" placeholder="Any player" aria-label="Player" />
		<datalist id="rule-players">
			{#each facets?.media_player ?? [] as f}<option value={f.value}>{f.listens} listens</option>{/each}
		</datalist>
		<input class="input" bind:value={service} list="rule-services" maxlength="200" placeholder="Any service" aria-label="Service" />
		<datalist id="rule-services">
			{#each facets?.music_service ?? [] as f}<option value={f.value}>{f.listens} listens</option>{/each}
		</datalist>
		<select class="input" bind:value={chainId} aria-label="Chain">
			<option value="">No chain</option>
			{#each chains as c}<option value={String(c.id)}>{c.name}</option>{/each}
		</select>
		<select class="input" bind:value={preset} aria-label="Format">
			<option value="">No format</option>
			{#if own.length}<optgroup label="Yours">{#each own as p}<option value={p.id}>{p.name}</option>{/each}</optgroup>{/if}
			<optgroup label="Built in">{#each builtin as p}<option value={p.id}>{p.name}</option>{/each}</optgroup>
		</select>
		<button class="btn btn-primary" disabled={busy || !(player.trim() || service.trim()) || !(chainId || preset)}>Add rule</button>
	</form>

	<h3>Listening profiles</h3>
	<p class="hint">
		Switch one on from Now Playing, and what you play while it is on is declared in its format, unless your
		player says otherwise. A profile wins over a rule.
	</p>
	{#if profiles.length}
		<ul aria-label="Listening profiles">
			{#each profiles as p (p.id)}
				<li>
					<strong>{p.name}</strong> <span>→ {named(p.preset)}</span>
					{#if p.active_since !== null}<span class="tag tag-accent-2">On</span>{/if}
					<span class="acts">
						<button class="btn btn-ghost sm" disabled={busy}
							onclick={() => act(() => api.switchListeningProfile(p.active_since === null ? p.id : null), 'Could not switch it')}>
							{p.active_since === null ? 'Switch on' : 'Switch off'}
						</button>
						<button class="btn btn-ghost sm" disabled={busy} onclick={() => act(() => api.deleteListeningProfile(p.id), 'Could not remove it')}>Remove</button>
					</span>
				</li>
			{/each}
		</ul>
	{/if}
	<form class="add" aria-label="Add a listening profile" onsubmit={(e) => { e.preventDefault(); addProfile(); }}>
		<input class="input" bind:value={profileName} maxlength="100" placeholder="Tidal in the kitchen" aria-label="Profile name" />
		<select class="input" bind:value={profilePreset} aria-label="Profile format">
			<option value="">Format…</option>
			{#if own.length}<optgroup label="Yours">{#each own as p}<option value={p.id}>{p.name}</option>{/each}</optgroup>{/if}
			<optgroup label="Built in">{#each builtin as p}<option value={p.id}>{p.name}</option>{/each}</optgroup>
		</select>
		<button class="btn btn-secondary" disabled={busy || !profileName.trim() || !profilePreset}>Add profile</button>
	</form>

	<h3>Your formats</h3>
	{#if own.length}
		<ul aria-label="Your formats">
			{#each own as p (p.id)}
				<li>
					<strong>{p.name}</strong>
					<span class="acts"><button class="btn btn-ghost sm" disabled={busy} onclick={() => act(() => api.deleteFormatPreset(p.id), 'Could not remove it')}>Remove</button></span>
				</li>
			{/each}
		</ul>
	{/if}
	<form class="add" aria-label="Add a format" onsubmit={(e) => { e.preventDefault(); addPreset(); }}>
		<input class="input" bind:value={codec} maxlength="32" placeholder="Codec, such as opus" aria-label="Codec" />
		<input class="input num" type="number" min="8" max="50000" bind:value={bitrate} placeholder="kbps" aria-label="Bitrate in kbps" />
		<input class="input num" type="number" min="1" max="64" bind:value={depth} placeholder="bits" aria-label="Bit depth" />
		<input class="input num" type="number" min="8" max="50000" step="any" bind:value={khz} placeholder="kHz" aria-label="Sample rate in kHz" />
		<button class="btn btn-secondary" disabled={busy || !codec.trim()}>Add format</button>
	</form>
	{#if err}<p role="alert" class="err">{err}</p>{/if}
</div>

<style>
	.rules { border-radius: 18px; padding: 16px 18px; margin-bottom: 24px; }
	.hint { font-size: 13px; color: var(--td-muted); margin: 0 0 12px; max-width: 72ch; line-height: 1.45; }
	h3 { font-size: 14px; margin: 22px 0 8px; }
	ul { list-style: none; margin: 0 0 12px; padding: 0; }
	li { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; padding: 5px 0; font-size: 13.5px; border-bottom: 1px solid var(--td-border); }
	.acts { margin-left: auto; display: inline-flex; gap: 4px; flex-wrap: wrap; }
	.sm { font-size: 12px; padding: 2px 8px; }
	.ask { flex-basis: 100%; margin: 4px 0; font-size: 13px; color: var(--td-muted); }
	.f { font-size: 11px; letter-spacing: .08em; text-transform: uppercase; color: var(--td-muted-2); }
	.add { display: flex; gap: 8px; flex-wrap: wrap; }
	.add .input { width: auto; min-width: 140px; }
	.add .num { min-width: 0; width: 88px; }
	.err { margin: 8px 0 0; font-size: 13px; color: var(--td-bad-fg); }
</style>
