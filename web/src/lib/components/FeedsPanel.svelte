<script lang="ts">
	// Settings › Sharing: which feeds are published, and the private address.
	import { onMount } from 'svelte';
	import { api } from '#lib/api.js';
	import type { FeedSettings } from '#lib/api.js';

	const COPY: Record<string, { label: string; sub: string; one: string; many: string }> = {
		notes: {
			label: 'Liner notes',
			sub: 'Every note you marked Public. Private and patched-in notes are never in it.',
			one: 'public note',
			many: 'public notes'
		},
		reviews: {
			label: 'Reviews',
			sub: 'Only the public notes about an album or a track, with your rating if a library has one.',
			one: 'public review',
			many: 'public reviews'
		},
		shelf: {
			label: 'New on the shelf',
			sub: 'Records as you add them: title, artist, format, year and cover. Never what you paid, where it came from or your remarks.',
			one: 'record',
			many: 'records'
		},
		concerts: {
			label: 'Concerts',
			sub: 'Shows you’ve been to: who played, where, when and the setlist. Never your notes, your ticket or a show still to come.',
			one: 'concert',
			many: 'concerts'
		}
	};
	const FORMATS = [
		{ ext: 'atom', label: 'Atom' },
		{ ext: 'rss', label: 'RSS' },
		{ ext: 'json', label: 'JSON' }
	];

	let feeds = $state<FeedSettings | null>(null);
	let loading = $state(true);
	let saving = $state(false);
	let error = $state('');
	let format = $state('atom');
	let copied = $state('');
	/** The private address, shown until this page is left. */
	let secret = $state('');

	let on = $derived(feeds?.streams.filter((s) => s.published).map((s) => s.name) ?? []);
	let page = $derived(feeds?.public_url.replace(/\/feeds\/$/, '') ?? '');

	onMount(async () => {
		try {
			feeds = await api.getFeeds();
		} catch (e) {
			error = e instanceof Error ? e.message : 'Could not load this setting.';
		} finally {
			loading = false;
		}
	});

	async function act(work: () => Promise<void>) {
		saving = true;
		error = '';
		try {
			await work();
		} catch (e) {
			error = e instanceof Error ? e.message : 'That did not work.';
			// What is public must not be guessed at.
			feeds = await api.getFeeds().catch(() => null);
		} finally {
			saving = false;
		}
	}

	const save = (streams: string[], include_private: boolean) =>
		act(async () => {
			feeds = await api.setFeeds({ streams, include_private });
		});

	const toggle = (name: string, yes: boolean) =>
		save(yes ? [...on, name] : on.filter((s) => s !== name), feeds?.include_private ?? false);

	const make = () =>
		act(async () => {
			if (feeds?.private_since && !confirm('Make a new address? The old one stops working at once.')) return;
			secret = (await api.makePrivateFeed()).url;
			feeds = await api.getFeeds();
		});

	const remove = () =>
		act(async () => {
			if (!confirm('Remove your private address? Readers that use it stop getting anything.')) return;
			await api.removePrivateFeed();
			secret = '';
			feeds = await api.getFeeds();
		});

	async function copy(text: string) {
		try {
			await navigator.clipboard.writeText(text);
			copied = text;
			setTimeout(() => (copied = ''), 1600);
		} catch {
			/* refused: the address is on screen and selectable */
		}
	}
</script>

<div class="panel feeds" data-testid="feeds">
	<h3 class="h-display">Feeds</h3>
	<p class="lead">
		Your notes and records for a feed reader, or for your own website. Each feed is off until you
		turn it on, and anyone with the address can then read it.
	</p>

	{#if error}<p class="bad" role="alert">{error}</p>{/if}

	{#if loading}
		<p class="quiet">Loading…</p>
	{:else if feeds}
		{#each feeds.streams as s (s.name)}
			<label class="line">
				<span class="what">
					<span class="name">{COPY[s.name]?.label ?? s.name}</span>
					<span class="sub">{COPY[s.name]?.sub ?? ''}</span>
					<span class="sub">
						{s.entries === 1 ? `1 ${COPY[s.name]?.one}` : `${s.entries} ${COPY[s.name]?.many}`}
						{s.published ? 'published' : 'would be published'}
					</span>
				</span>
				<input type="checkbox" checked={s.published} disabled={saving}
					aria-label={`Publish ${COPY[s.name]?.label ?? s.name}`}
					onchange={(e) => toggle(s.name, e.currentTarget.checked)}>
			</label>
		{/each}

		{#if on.length}
			<div class="part">
				<div class="head">
					<span class="name">Addresses</span>
					<select class="input" bind:value={format} aria-label="Feed format">
						{#each FORMATS as f}<option value={f.ext}>{f.label}</option>{/each}
					</select>
				</div>
				{#each on.length > 1 ? ['journal', ...on] : on as name}
					{@const url = `${feeds.public_url}${name}.${format}`}
					<div class="address">
						<span class="sub">{name === 'journal' ? 'All of them' : COPY[name]?.label}</span>
						<code>{url}</code>
						<button class="btn btn-secondary" onclick={() => copy(url)}>{copied === url ? '✓ Copied' : 'Copy'}</button>
					</div>
				{/each}
				<p class="quiet">
					Most readers find these from <a href={page} target="_blank" rel="noopener">your page</a> alone.
				</p>
			</div>
		{/if}

		<div class="part">
			<span class="name">For your own reader</span>
			<p class="sub">
				A private address with everything above, published or not. Whoever has it can read it, so
				keep it like a password.
			</p>
			{#if secret}
				<div class="address">
					<code>{secret}journal.{format}</code>
					<button class="btn btn-secondary" onclick={() => copy(`${secret}journal.${format}`)}>
						{copied === `${secret}journal.${format}` ? '✓ Copied' : 'Copy'}
					</button>
				</div>
				<p class="quiet">Copy it now: it is not shown again. With radar in place of journal, it is what’s new on your <a href="/radar">radar</a>.</p>
			{/if}
			<label class="line">
				<span class="what">
					<span class="name">Include private notes</span>
					<span class="sub">Only in the private address. Off, it holds your public notes, the shelf and your concerts.</span>
				</span>
				<input type="checkbox" checked={feeds.include_private} disabled={saving}
					onchange={(e) => save(on, e.currentTarget.checked)}>
			</label>
			<div class="acts">
				<button class="btn btn-secondary" onclick={make} disabled={saving}>
					{feeds.private_since ? 'Make a new address' : 'Make a private address'}
				</button>
				{#if feeds.private_since}
					<button class="btn btn-ghost" onclick={remove} disabled={saving}>Remove it</button>
					<span class="quiet">Made {new Date(feeds.private_since * 1000).toLocaleDateString()}</span>
				{/if}
			</div>
		</div>
	{/if}
</div>

<style>
	.feeds { border-radius: 22px; padding: 24px; margin-bottom: 18px; }
	h3 { font-size: 19px; margin-bottom: 4px; }
	.lead { font-size: 13px; color: var(--td-muted); margin: 0 0 14px; max-width: 64ch; }
	.line { display: flex; align-items: center; gap: 16px; padding: 10px 0; cursor: pointer; }
	.what { flex: 1; min-width: 0; display: block; }
	.name { font-size: 14px; font-weight: 600; }
	.sub { display: block; font-size: 12.5px; color: var(--td-muted); max-width: 64ch; margin: 2px 0 0; }
	.quiet { font-size: 12px; color: var(--td-muted-3); margin: 8px 0 0; }
	.bad { font-size: 13px; color: var(--td-accent-hi); margin: 0 0 10px; }
	.part { margin-top: 14px; padding-top: 16px; border-top: 1px solid var(--td-border); }
	.head, .acts { display: flex; align-items: center; gap: 10px; flex-wrap: wrap; }
	.head .input { width: auto; padding: 6px 10px; font-size: 12.5px; }
	.acts .quiet { margin: 0; }
	.acts { margin-top: 8px; }
	.address { display: flex; align-items: center; gap: 10px; flex-wrap: wrap; margin-top: 10px; }
	.address .sub { flex: none; width: 110px; margin: 0; }
	.address code { flex: 1 1 260px; min-width: 0; overflow-wrap: anywhere; font-size: 12.5px; }
	.address .btn { font-size: 12.5px; }
	input[type='checkbox'] { width: 16px; height: 16px; accent-color: var(--td-accent); cursor: pointer; }
</style>
