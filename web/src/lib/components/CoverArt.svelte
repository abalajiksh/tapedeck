<script lang="ts">
	import { coverArtUrl, coverStyle } from '#lib/utils.js';
	import { showArtwork } from '#lib/prefs.js';

	interface Props {
		/** Already-resolved image URL from the metadata provider chain. */
		url?: string | null | undefined;
		caaId?: number | null | undefined;
		releaseMbid?: string | null | undefined;
		/** Drives both the fallback gradient and its initial. */
		seed?: string;
		size?: number;
		radius?: number;
	}

	let {
		url = null,
		caaId = null,
		releaseMbid = null,
		seed = '?',
		size = 40,
		radius = 9
	}: Props = $props();

	// Cover Art Archive can 404 even when we hold an id (release replaced,
	// artwork removed). Falling back on error means a broken image never shows.
	let failed = $state(false);
	// Prefer whatever the provider chain resolved; fall back to deriving a Cover
	// Art Archive link for rows that predate `artwork_url`.
	let src = $derived($showArtwork && !failed ? (url || coverArtUrl(caaId, releaseMbid, 250)) : null);
	let initial = $derived((seed || '?').charAt(0).toUpperCase());
	// Re-try when the row is recycled onto a different track.
	$effect.pre(() => {
		if (url || caaId || releaseMbid) failed = false;
	});
</script>

{#if src}
	<img
		src={src}
		alt=""
		loading="lazy"
		onerror={() => (failed = true)}
		referrerpolicy="no-referrer"
		style="width:{size}px;height:{size}px;flex:none;border-radius:{radius}px;object-fit:cover;background:var(--td-track);"
	/>
{:else}
	<div
		style="width:{size}px;height:{size}px;flex:none;border-radius:{radius}px;display:flex;align-items:center;justify-content:center;color:rgba(255,255,255,.92);font-family:'Caprasimo',serif;font-size:{Math.round(size * 0.42)}px;{coverStyle(seed)}"
	>{initial}</div>
{/if}
