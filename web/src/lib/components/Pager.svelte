<script lang="ts">
	interface Props {
		/** 1-based. */
		page: number;
		size: number;
		total: number;
		/** What is being counted, for the range label: "listens", "sessions". */
		noun?: string;
		busy?: boolean;
		/** Page sizes to offer beside the page count; none, no choice (#173). */
		sizes?: readonly number[];
		/** What the pages run along. */
		words?: [string, string];
		ongo?: (value: number) => void;
		onsize?: (value: number) => void;
	}

	let {
		page,
		size,
		total,
		noun = 'listens',
		busy = false,
		sizes = [],
		words = ['Newer', 'Older'],
		ongo,
		onsize
	}: Props = $props();

	let pages = $derived(Math.max(1, Math.ceil(total / size)));
	let from = $derived(total ? (page - 1) * size + 1 : 0);
	let to = $derived(Math.min(page * size, total));
	const nf = (n: number) => n.toLocaleString();
	function go(p: number) {
		p = Math.min(Math.max(1, p), pages);
		if (p !== page) ongo?.(p);
	}
</script>

<nav class="pager" aria-label="Pages">
	<span class="range">{nf(from)}–{nf(to)} of {nf(total)} {noun}</span>
	<span style="flex:1;"></span>
	<button class="btn btn-secondary" onclick={() => go(1)} disabled={busy || page <= 1} aria-label="First page">«</button>
	<button class="btn btn-secondary" onclick={() => go(page - 1)} disabled={busy || page <= 1} aria-label="{words[0]} page">‹ {words[0]}</button>
	<span class="range">Page {nf(page)} of {nf(pages)}</span>
	{#if sizes.length}
		<label class="range per">Per page
			<select class="input" value={String(size)} onchange={(e) => onsize?.(Number(e.currentTarget.value))}>
				{#each sizes as n}<option value={String(n)}>{n}</option>{/each}
			</select>
		</label>
	{/if}
	<button class="btn btn-secondary" onclick={() => go(page + 1)} disabled={busy || page >= pages} aria-label="{words[1]} page">{words[1]} ›</button>
	<button class="btn btn-secondary" onclick={() => go(pages)} disabled={busy || page >= pages} aria-label="Last page">»</button>
</nav>

<style>
	.pager { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; margin: 22px 0 0; }
	.range { font-size: 13px; color: var(--td-muted); }
	.per { display: inline-flex; align-items: center; gap: 6px; }
	.per select { width: auto; padding: 4px 8px; }
</style>
