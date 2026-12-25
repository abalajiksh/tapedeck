<script lang="ts">
	// What the listener's own scoring script made of something (#181): its

	interface Props {
		// badge, or the number when it gave none, with the reason on hover.
		score?: number | null | undefined;
		badge?: string | null | undefined;
		reason?: string | null | undefined;
		/** The script failed on it, and this is the standard score. */
		fallback?: boolean;
		/** Say the number beside the badge, where there is room for both. */
		full?: boolean;
	}

	let {
		score = null,
		badge = null,
		reason = null,
		fallback = false,
		full = false
	}: Props = $props();

	let n = $derived(score === null || score === undefined ? '' : String(Math.round(score)));
	let text = $derived(badge ? (full && n ? `${badge} ${n}` : badge) : n);
	let title = $derived([
		fallback ? 'Your script failed on this one, so it has the standard score' : reason,
		n && `Your score: ${n}/100`
	].filter(Boolean).join('\n'));
</script>

{#if text}<span class="tag tag-outline" data-testid="script-badge" {title}>{text}</span>{/if}
