<script lang="ts">
	// What the listener's own scoring script made of something (#181): its
	// badge, or the number when it gave none, with the reason on hover.
	export let score: number | null | undefined = null;
	export let badge: string | null | undefined = null;
	export let reason: string | null | undefined = null;
	/** The script failed on it, and this is the standard score. */
	export let fallback = false;
	/** Say the number beside the badge, where there is room for both. */
	export let full = false;

	$: n = score === null || score === undefined ? '' : String(Math.round(score));
	$: text = badge ? (full && n ? `${badge} ${n}` : badge) : n;
	$: title = [
		fallback ? 'Your script failed on this one, so it has the standard score' : reason,
		n && `Your score: ${n}/100`
	].filter(Boolean).join('\n');
</script>

{#if text}<span class="tag tag-outline" data-testid="script-badge" {title}>{text}</span>{/if}
