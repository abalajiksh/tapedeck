<script lang="ts">
	/** A week: too short for genres or a clock, so its days, its best and its gear. */
	import type { ReportPeriod, StatItem, StatKind } from '#lib/api.js';
	import CoverArt from '#lib/components/CoverArt.svelte';
	import Columns from '#lib/components/statistics/Columns.svelte';
	import Name from '#lib/components/statistics/Name.svelte';
	import { addDays, weekday, weekStart } from '#lib/dates.js';
	import Heard from './Heard.svelte';
	import { hours } from './bits';

	let { p }: { p: ReportPeriod } = $props();
	const n = (x: number) => x.toLocaleString();
	const plays = (x: number) => `${n(x)} ${x === 1 ? 'play' : 'plays'}`;
	let monday = $derived(weekStart(p.key));
	let busiest = $derived(p.sub.indexOf(Math.max(...p.sub)));
	let best = $derived.by(() => {
		const out: { title: string; kind: StatKind; item: StatItem; said: string }[] = [];
		const [a, t] = [p.top_artists[0], p.top_tracks[0]];
		if (a) out.push({ title: 'Artist of the week', kind: 'artist', item: a, said: `${plays(a.plays)}${a.hours ? `, ${hours(a.hours).replace(' h', ' hours')}` : ''}` });
		if (t) out.push({ title: 'Track of the week', kind: 'track', item: { ...t, name: t.title }, said: `${t.artist}, ${plays(t.plays)}` });
		if (p.crush) out.push({ title: 'Find of the week', kind: 'artist', item: p.crush, said: `${plays(p.crush.plays)}, first heard this week` });
		return out;
	});
</script>

<section class="s-sec">
	<div class="s-head"><div><h2>Day by day</h2>{#if p.sub.filter(Boolean).length > 1}<p class="s-mu">{weekday(addDays(monday, busiest))} was the busiest day.</p>{/if}</div>
		{#if p.prev}<div class="s-key"><span><i style="background:var(--td-accent)"></i>This week</span><span><i style="background:var(--td-track)"></i>The week before</span></div>{/if}</div>
	<Columns label="Plays by day" columns={p.sub.map((value, i) => ({
		name: p.sub_labels[i], value, said: n(value), before: p.prev?.sub[i],
		title: `${weekday(addDays(monday, i))}: ${plays(value)}${p.prev ? `, ${n(p.prev.sub[i] ?? 0)} the week before` : ''}`
	}))} />
</section>

<div class="s-sec"><ul class="s-list s-g3">
	{#each best as b}
		<li><CoverArt url={b.item.image_url} seed={b.item.name} size={104} radius={b.kind === 'artist' ? 52 : 10} />
			<div class="s-grow"><span class="s-mu">{b.title}</span><div class="h-display name"><Name item={b.item} kind={b.kind} /></div><span>{b.said}</span></div></li>
	{/each}
</ul></div>

<div class="s-sec s-g2">
	<section><Heard {p} unit="week" part="through" /></section>
	<section><Heard {p} unit="week" part="company" /></section>
</div>

<style>
	li { display: flex; align-items: center; gap: 18px; min-width: 0; }
	.name { font-size: 20px; }
	.name :global(.s-name) { font: inherit; white-space: normal; overflow-wrap: anywhere; }
</style>
