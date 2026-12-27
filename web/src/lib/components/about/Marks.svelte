<script lang="ts">
	/** Beside the name: the years it was in the top five, whether every year
	 *  has it, and its page on MusicBrainz (#229, #214). Plain glyphs, never a
	 *  service's logo. */
	import type { StatAbout, StatSubject } from '#lib/api.js';
	import { musicBrainz, placedSaid } from './words.js';

	let { a, kind }: { a: StatAbout; kind: StatSubject } = $props();
	const EVERY = 'Listened to every year';
</script>

{#if a.placed.length || a.every_year || a.mbid}
	<span class="marks">
		{#each a.placed as p (p.place)}
			<span class="mark" class:first={p.place === 1} role="img" aria-label={placedSaid(p)} title={placedSaid(p)}>
				<svg viewBox="0 0 24 24" width="26" aria-hidden="true">
					<path d="M8 14.5 6 22l6-3 6 3-2-7.5" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linejoin="round" />
					<circle cx="12" cy="9" r="7.6" fill="currentColor" />
				</svg>
				<b aria-hidden="true">{p.place}</b>
			</span>
		{/each}
		{#if a.every_year}
			<span class="mark" role="img" aria-label={EVERY} title={EVERY}>
				<svg viewBox="0 0 24 24" width="22" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
					<rect x="3.5" y="5" width="17" height="15.5" rx="3" /><path d="M3.5 10h17M8 2.8V6.500M16 2.8V6.500M8.500 15l2.500 2.400 4.500-4.700" />
				</svg>
			</span>
		{/if}
		{#if a.mbid}
			<a class="mark" href={musicBrainz(kind, a.mbid)} target="_blank" rel="noopener noreferrer" aria-label="Open on MusicBrainz" title="Open on MusicBrainz">
				<svg viewBox="0 0 24 24" width="22" fill="none" stroke="currentColor" stroke-width="2" stroke-linejoin="round" aria-hidden="true">
					<path d="M12 2.500 20.200 7.200v9.600L12 21.500l-8.200-4.700V7.200z" /><path d="M9 15.500v-5.800l5.500-1.400v5.800" stroke-linecap="round" /><circle cx="7.700" cy="15.500" r="1.300" fill="currentColor" /><circle cx="13.200" cy="14.100" r="1.300" fill="currentColor" />
				</svg>
			</a>
		{/if}
	</span>
{/if}

<style>
	.marks { display: inline-flex; gap: 8px; align-items: center; flex-wrap: wrap; vertical-align: middle; }
	.mark { position: relative; display: inline-flex; color: var(--td-muted); line-height: 1; }
	.first { color: var(--td-accent); }
	a.mark:hover { color: var(--td-link); }
	b { position: absolute; left: 0; right: 0; top: 4px; text-align: center; font: 700 11px/12px 'Figtree', system-ui, sans-serif; color: var(--td-bg); }
</style>
