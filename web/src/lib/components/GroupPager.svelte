<script lang="ts">
	// One Sanitiser group's place: "26–50 of 112", Previous / Next 25.
	interface Props {
		/** The group's `pages` entry; nothing renders without one. */
		page: { total: number; next?: string } | undefined;
		/** Where this page starts (0-based). */
		from?: number;
		/** Rows on this page. */
		shown?: number;
		canBack?: boolean;
		onnext?: (value: string) => void;
		onprev?: () => void;
	}

	let {
		page,
		from = 0,
		shown = 0,
		canBack = false,
		onnext,
		onprev
	}: Props = $props();

	const nf = (n: number) => n.toLocaleString();
</script>

{#if page && (page.next || canBack)}
	<div class="gp">
		<span>{nf(from + 1)}–{nf(from + shown)} of {nf(page.total)}</span>
		<span style="flex:1;"></span>
		<button class="btn btn-secondary" disabled={!canBack} onclick={() => onprev?.()}>‹ Previous 25</button>
		<button class="btn btn-secondary" disabled={!page.next} onclick={() => page?.next && onnext?.(page.next)}>Next 25 ›</button>
	</div>
{/if}

<style>
	.gp { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; margin: 8px 0 4px; font-size: 12.5px; color: var(--td-muted); }
</style>
