<script lang="ts">
	import type { StatSubject } from '#lib/api.js';
	import { lookUps } from './words.js';

	interface Props {
		kind: StatSubject;
		name: string;
		artist?: string;
		mbid?: string | null;
	}
	let { kind, name, artist, mbid }: Props = $props();
</script>

<section class="s-sec">
	<div class="s-head"><h2>Look up</h2></div>
	<div class="s-chips">
		{#each lookUps(kind, name, artist, mbid) as l}
			<a class="s-chip" href={l.href} target="_blank" rel="noopener noreferrer">{l.search ? `Search ${l.name}` : `Open on ${l.name}`}
				<svg viewBox="0 0 24 24" width="13" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M14 4h6v6" /><path d="M20 4l-9 9" /><path d="M18 14v5a1 1 0 0 1-1 1H5a1 1 0 0 1-1-1V7a1 1 0 0 1 1-1h5" /></svg></a>
		{/each}
	</div>
</section>
