<script lang="ts">
	// A line glyph per kind of gear, in currentColor — the rack's tiles and its
	// filter chips. Drawn here rather than borrowed from ChainIcon, whose set is
	// about where a chain plays from, not what a box is.
	import type { GearKind } from './GearRack.svelte';

	interface Props {
		kind: GearKind;
		size?: number;
	}

	let { kind, size = 14 }: Props = $props();
</script>

<svg viewBox="0 0 24 24" width={size} height={size} fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
	{#if kind === 'sources'}
		<rect x="3" y="6" width="18" height="12" rx="2.5" /><path d="M10 9.5v5l4-2.5z" />
	{:else if kind === 'vinyl'}
		<circle cx="10" cy="13" r="7" /><circle cx="10" cy="13" r="1.6" /><path d="M20 3l-3.5 7.5-2.5 1.5" />
	{:else if kind === 'dacs'}
		<rect x="3" y="5" width="18" height="14" rx="2.5" /><path d="M6.5 14h2.5v-4h3v4h3v-4h2.5" />
	{:else if kind === 'amps'}
		<rect x="3" y="6" width="18" height="12" rx="2.5" /><circle cx="15" cy="12" r="3" /><path d="M15 12l1.6-1.6M6.5 10h3M6.5 14h3" />
	{:else if kind === 'headphones'}
		<path d="M4 15v-3a8 8 0 0 1 16 0v3" /><rect x="3" y="14" width="4.5" height="6.5" rx="1.6" /><rect x="16.5" y="14" width="4.5" height="6.5" rx="1.6" />
	{:else if kind === 'iems'}
		<path d="M8.5 6.5a3.5 3.5 0 1 1 0 7c-1.2 0-1.8.8-1.8 2v1.5" /><circle cx="8.5" cy="10" r="1" /><path d="M15.5 6.5a3.5 3.5 0 1 0 0 7c1.2 0 1.8.8 1.8 2v1.5" />
	{:else if kind === 'speakers'}
		<rect x="6" y="3" width="12" height="18" rx="2.5" /><circle cx="12" cy="14.5" r="3" /><circle cx="12" cy="7.5" r="1.2" />
	{:else}
		<path d="M8 3v5M16 3v5" /><rect x="6" y="8" width="12" height="6" rx="2" /><path d="M12 14v7" />
	{/if}
</svg>
