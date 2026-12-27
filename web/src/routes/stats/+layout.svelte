<script lang="ts">
	import type { Snippet } from 'svelte';
	import { page } from '$app/state';
	import TapeBar from '#lib/components/statistics/TapeBar.svelte';
	import { scope } from '#lib/statistics.svelte.js';

	let { children }: { children: Snippet } = $props();

	const TABS = [
		{ href: '/stats', label: 'Overview' },
		{ href: '/stats/discovery', label: 'Discovery' },
		{ href: '/stats/returning', label: 'Returning' },
		{ href: '/stats/calendar', label: 'Calendar' },
		{ href: '/stats/eras', label: 'Eras' },
		{ href: '/stats/sound', label: 'Sound' }
	];
	let now = $derived(TABS.find((t) => t.href === page.url.pathname));

	// On a phone the strip scrolls: bring the tab you are on into it.
	let strip = $state<HTMLElement>();
	$effect(() => {
		void now;
		const on = strip?.querySelector<HTMLElement>('[aria-current]');
		if (strip && on) strip.scrollLeft = on.offsetLeft - strip.offsetLeft - 8;
	});
</script>

<svelte:head><title>{now && now.href !== '/stats' ? `${now.label} — ` : ''}Statistics — Tapedeck</title></svelte:head>

<div class="hd">
	<h1 class="h-display">Statistics</h1>
	<nav class="sub" aria-label="Statistics sections" bind:this={strip}>
		{#each TABS as t}
			<a href="{t.href}{scope.query}" aria-current={now === t ? 'page' : undefined}>{t.label}</a>
		{/each}
	</nav>
</div>
<TapeBar />
{@render children()}

<style>
	.hd { display: flex; align-items: flex-end; justify-content: space-between; gap: 14px 32px; flex-wrap: wrap; margin-bottom: 18px; }
	h1 { font-size: 38px; line-height: 1.12; }
	.sub { display: flex; gap: 24px; overflow-x: auto; scrollbar-width: none; max-width: 100%; }
	.sub::-webkit-scrollbar { display: none; }
	.sub a {
		flex: none; font-weight: 600; font-size: 15px; color: var(--td-muted); text-decoration: none;
		padding: 9px 0 7px; border-bottom: 3px solid transparent;
	}
	.sub a:hover { color: var(--td-link); }
	.sub a[aria-current] { color: var(--td-text); border-color: var(--td-accent); }
	@media (max-width: 800px) { h1 { font-size: 31px; } }
</style>
