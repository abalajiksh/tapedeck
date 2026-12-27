<script lang="ts">
	/** A record label: its most played covers, who is on it, and how much. */
	import type { StatLabel } from '#lib/api.js';
	import CoverArt from '#lib/components/CoverArt.svelte';
	import { daysAgo } from '#lib/dates.js';
	import { labelHref } from '#lib/entities.js';

	let { label }: { label: StatLabel } = $props();
	const n = (x: number) => x.toLocaleString();
</script>

<article class="label">
	<div class="covers">{#each label.top as a}<div><CoverArt url={a.image_url} seed={a.name} size={90} radius={0} /></div>{/each}</div>
	<div class="text">
		<h3 class="s-h3"><a class="s-name s-cut" href={labelHref(label.mbid)} title={label.name}>{label.name}</a></h3>
		<span class="s-cut s-mu s-sm">{label.artists.join(', ')}</span>
		<p class="s-sm"><b>{n(label.plays)} {label.plays === 1 ? 'play' : 'plays'}</b> on {n(label.albums)} {label.albums === 1 ? 'album' : 'albums'}<br /><span class="s-mu">Last played {daysAgo(label.last)}</span></p>
	</div>
</article>

<style>
	.label { background: var(--td-surface); border: 1px solid var(--td-border); border-radius: 14px; overflow: hidden; min-width: 0; }
	.covers { display: grid; grid-auto-flow: column; grid-auto-columns: minmax(0, 1fr); height: 92px; }
	.covers > div { overflow: hidden; min-width: 0; }
	.covers > div > :global(*) { width: 100% !important; height: 100% !important; object-fit: cover; }
	.text { padding: 14px 16px 16px; }
	.s-h3 { margin: 0; }
	p { margin: 9px 0 0; line-height: 1.5; }
</style>
