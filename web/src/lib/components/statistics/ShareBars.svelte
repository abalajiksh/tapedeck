<script lang="ts">
	/** Names, each with a bar against the longest and its figure. */
	interface Props {
		rows: { name: string; value: number; said: string; href?: string; title?: string }[];
		/** The names' column. */
		wide?: number;
		strong?: boolean;
	}
	let { rows, wide = 150, strong = false }: Props = $props();
	let peak = $derived(Math.max(1e-9, ...rows.map((r) => r.value)));
</script>

<ul class="s-list bars" style="--name:{wide}px">
	{#each rows as r}
		<li title={r.title}>
			{#if r.href}<a class="s-cut" class:s-b={strong} href={r.href}>{r.name}</a>{:else}<span class="s-cut" class:s-b={strong}>{r.name}</span>{/if}
			<span class="lane"><i style="width:{(r.value / peak) * 100}%"></i></span>
			<span class="s-num fig">{r.said}</span>
		</li>
	{/each}
</ul>

<style>
	li { display: grid; grid-template-columns: var(--name) minmax(0, 1fr) auto; gap: 10px; align-items: center; min-height: 34px; }
	a { color: inherit; text-decoration: none; }
	a:hover { text-decoration: underline; }
	i { display: block; height: 16px; min-width: 2px; border-radius: 0 4px 4px 0; background: var(--td-accent); }
	.fig { min-width: 62px; text-align: right; }
	@media (max-width: 800px) { li { grid-template-columns: min(var(--name), 38vw) minmax(0, 1fr) auto; } .fig { min-width: 52px; } }
</style>
