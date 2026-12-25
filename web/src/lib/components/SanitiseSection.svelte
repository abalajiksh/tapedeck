<script lang="ts">
	// One sanitiser section's own controls (#199): tick, clear and apply this
	// section without touching what is ticked in the others.
	interface Props {
		/** What the section is, for a screen reader: "Several artists stored as one". */
		name: string;
		picked: number;
		busy?: boolean;
		onapply?: () => void;
		onall?: () => void;
		onnone?: () => void;
	}

	let { name, picked, busy = false, onapply, onall, onnone }: Props = $props();

</script>

<div class="bar" role="group" aria-label={name}>
	<button class="btn btn-ghost small" onclick={() => onall?.()}>Select all</button>
	<button class="btn btn-ghost small" disabled={!picked} onclick={() => onnone?.()}>None</button>
	<span class="gap"></span>
	<button class="btn btn-secondary small" disabled={busy || !picked} onclick={() => onapply?.()}>
		{busy ? 'Sanitising…' : picked ? `Apply these ${picked}` : 'Nothing selected'}
	</button>
</div>

<style>
	.bar { display: flex; flex-wrap: wrap; gap: 8px; align-items: center; margin: 8px 0 4px; }
	.gap { flex: 1; }
	.small { font-size: 12.5px; }
</style>
