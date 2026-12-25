<script lang="ts">
	// The feeds somebody publishes. The server put them in this page's head for
	// feed readers (`server::feeds::feeds_page`); a person reads the same list.
	import { onMount } from 'svelte';
	import { page } from '#lib/page.js';

	type Feed = { title: string; formats: { label: string; href: string }[] };
	const LABEL: Record<string, string> = {
		'application/atom+xml': 'Atom',
		'application/rss+xml': 'RSS',
		'application/feed+json': 'JSON'
	};
	let feeds = $state<Feed[] | null>(null);

	onMount(() => {
		const by = new Map<string, Feed>();
		for (const l of document.head.querySelectorAll<HTMLLinkElement>('link[data-stream]')) {
			const name = l.dataset.stream ?? '';
			const feed = by.get(name) ?? { title: l.title.replace(/ \([^)]*\)$/, ''), formats: [] };
			feed.formats.push({ label: LABEL[l.type] ?? l.type, href: l.getAttribute('href') ?? '' });
			by.set(name, feed);
		}
		feeds = [...by.values()];
	});
</script>

<svelte:head><title>Feeds — Tapedeck</title></svelte:head>

<main>
	<div class="panel card">
		{#if feeds?.length}
			<h1 class="h-display">{$page.params.username}</h1>
			<p>Follow along in a feed reader. Give it this page's address, or pick one:</p>
			<ul>
				{#each feeds as f}
					<li>
						<span>{f.title}</span>
						{#each f.formats as x}<a class="btn btn-secondary" href={x.href} data-sveltekit-reload>{x.label}</a>{/each}
					</li>
				{/each}
			</ul>
		{:else if feeds}
			<h1 class="h-display">Nothing here</h1>
			<p>No feeds are published at this address.</p>
		{/if}
	</div>
</main>

<style>
	main { min-height: 100vh; display: flex; align-items: center; justify-content: center; padding: 16px; }
	.card { width: 100%; max-width: 34rem; padding: 26px; border-radius: 22px; }
	h1 { font-size: 24px; margin: 0 0 6px; overflow-wrap: anywhere; }
	p { font-size: 14px; color: var(--td-muted); margin: 0; }
	ul { list-style: none; margin: 18px 0 0; padding: 0; }
	li { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; padding: 10px 0; border-top: 1px solid var(--td-border); }
	li span { flex: 1 1 140px; font-size: 14px; font-weight: 600; }
	li span::first-letter { text-transform: uppercase; }
	li .btn { font-size: 12.5px; }
</style>
