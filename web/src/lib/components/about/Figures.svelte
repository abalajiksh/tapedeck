<script lang="ts">
	/** A page's figures in one ruled row. */
	let { figures }: { figures: { value: string; name: string }[] } = $props();
</script>

<dl class="figures">
	{#each figures as f}<div><dt class="s-mu s-sm">{f.name}</dt><dd>{f.value}</dd></div>{/each}
</dl>

<style>
	.figures { display: flex; flex-wrap: wrap; gap: 18px 50px; margin: 30px 0 0; padding: 22px 0 20px; border: solid var(--td-border); border-width: 1px 0; }
	.figures > div { display: flex; flex-direction: column-reverse; }
	dd { margin: 0; font: 400 26px/1.15 'Caprasimo', serif; letter-spacing: -.02em; }
	@media (max-width: 800px) { .figures { gap: 16px 28px; } dd { font-size: 21px; } }
</style>
