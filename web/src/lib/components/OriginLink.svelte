<script lang="ts">
	// The track on the service it was played through (#155), as a client
	// reported it. Only an http(s) link is offered; the icon is generic, never
	
	interface Props {
		// the service's logo.
		url: string | null | undefined;
	}

	let { url }: Props = $props();
	let safe = $derived.by(() => {
		try {
			const u = new URL(url ?? '');
			return u.protocol === 'https:' || u.protocol === 'http:' ? u : null;
		} catch { return null; }
	});
	let host = $derived(safe?.hostname.replace(/^(www|open|music)\./, '') ?? '');
</script>

{#if safe}
	<a class="origin" href={safe.href} target="_blank" rel="noopener noreferrer nofollow"
		title="Open on {host}" aria-label="Open on {host}">
		<svg viewBox="0 0 24 24" width="14" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><path d="M14 4h6v6"/><path d="M10 14 20 4"/><path d="M19 13v6a1 1 0 0 1-1 1H5a1 1 0 0 1-1-1V6a1 1 0 0 1 1-1h6"/></svg>
	</a>
{/if}

<style>
	.origin { flex: none; display: inline-flex; padding: 4px; border-radius: 6px; color: var(--td-muted-3); }
	.origin:hover { color: var(--td-accent); }
</style>
