<script lang="ts">
	/** A few named columns, each with its figure on top. */
	interface Props {
		label: string;
		columns: { name: string; value: number; said: string; title?: string }[];
	}
	let { label, columns }: Props = $props();
	let peak = $derived(Math.max(1e-9, ...columns.map((c) => c.value)));
</script>

<ul class="s-list columns" aria-label={label}>
	{#each columns as c}
		<li title={c.title}>
			<div class="box"><b class="s-num">{c.said}</b><i style="height:{(c.value / peak) * 150}px"></i></div>
			<span class="s-mu">{c.name}</span>
		</li>
	{/each}
</ul>

<style>
	.columns { display: flex; gap: 8px; }
	li { flex: 1; min-width: 0; display: flex; flex-direction: column; text-align: center; }
	.box { height: 178px; display: flex; flex-direction: column; justify-content: flex-end; }
	b { font-size: 13px; font-weight: 600; margin-bottom: 6px; }
	i { display: block; min-height: 2px; border-radius: 4px 4px 0 0; background: var(--td-accent); }
	li > span { font-size: 13px; margin-top: 8px; }
	@media (max-width: 800px) { .columns { gap: 4px; } b, li > span { font-size: 12px; } }
</style>
