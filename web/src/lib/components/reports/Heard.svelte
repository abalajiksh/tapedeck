<script lang="ts">
	/** What a period was heard through, on which gear, or in whose company. */
	import type { ReportPeriod } from '#lib/api.js';
	import ShareBars from '#lib/components/statistics/ShareBars.svelte';
	import { hours } from './bits';

	interface Props {
		p: ReportPeriod;
		unit: 'week' | 'month' | 'year';
		part: 'through' | 'gear' | 'company';
	}
	let { p, unit, part }: Props = $props();
	const n = (x: number) => x.toLocaleString();
	const bars = (rows: { name: string; hours: number; plays: number }[]) => rows.slice(0, 6).map((r) =>
		({ name: r.name, value: r.hours, said: hours(r.hours), title: `${r.name}: ${n(r.plays)} plays, ${hours(r.hours)}` }));
</script>

{#if part === 'through'}
	<div class="s-head"><h2>What you heard it through</h2></div>
	{#if p.gear.chains.length}
		<ShareBars rows={bars(p.gear.chains)} />
		<p class="s-note">
			{#if p.gear.unattributed}{n(p.gear.unattributed)} of {n(p.plays)} plays have no signal chain and are not counted here.{/if}
			{#if p.gear.no_duration}{n(p.gear.no_duration)} came without a length, so the hours are at least this.{/if}
		</p>
	{:else}<p class="s-mu none">None of these plays has a signal chain. <a class="s-link" href="/chains">Set one up</a> to see it here.</p>{/if}
{:else if part === 'gear'}
	<div class="s-head"><div><h2>Gear</h2><p class="s-mu">Hours on each piece.</p></div></div>
	{#if p.gear.items.length}<ShareBars rows={bars(p.gear.items)} />
	{:else}<p class="s-mu none">None of these plays went through a chain with gear in it.</p>{/if}
{:else}
	<div class="s-head"><h2>In company</h2></div>
	{#if p.company.marked_plays}
		<p class="said"><b class="h-display">{n(p.company.marked_plays)}</b> <span class="s-mu">of {n(p.company.of_plays)} plays marked as heard with somebody{p.company.marked_hours ? `, ${hours(p.company.marked_hours)}` : ''}</span></p>
		<ul class="s-list s-chips">{#each p.company.people as w}<li class="s-chip">{w.name} <b class="s-num">{n(w.plays)}</b></li>{/each}</ul>
		<p class="s-note">Only what you marked. The rest was not necessarily alone.</p>
	{:else}<p class="s-mu none">Nothing marked as heard with somebody this {unit}.</p>{/if}
{/if}

<style>
	.said { margin: 0 0 14px; }
	.said b { font-size: 28px; font-weight: 400; }
	.none { margin: 0; }
</style>
