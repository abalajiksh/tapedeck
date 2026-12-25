<script lang="ts">
	// The Sessions overview (item 22, sessions-page-spec.md): seven modules
	// from most general to most personal. Each takeaway sentence sits above
	// its chart (the sentence is the point, the chart the evidence), every
	// chart element opens the sittings behind it, and a module short of its
	// sample says so instead of drawing noise.
	import { onMount } from 'svelte';
	import { page } from '#lib/page.js';
	import { syncUrl } from '#lib/url.js';
	import { api, type SessionsOverview, type StatCard } from '#lib/api.js';
	import { errorText } from '#lib/errors.js';
	import StatStrip from '#lib/components/StatStrip.svelte';
	import HoursChart from '#lib/components/sessions/HoursChart.svelte';
	import RhythmGrid from '#lib/components/sessions/RhythmGrid.svelte';
	import ModesBar from '#lib/components/sessions/ModesBar.svelte';
	import ComfortScatter from '#lib/components/sessions/ComfortScatter.svelte';
	import { day, dur, pct } from '#lib/components/sessions/fmt.js';

	const RANGES = [{ v: '90d', label: '90 days' }, { v: '1y', label: 'Year' }, { v: 'all', label: 'All time' }];
	let range = $state('1y');
	let o = $state<SessionsOverview | null>(null);
	let loading = $state(true);
	let error = $state('');
	let picked = $state<{ title: string; ids: number[] } | null>(null);
	type Tab = keyof SessionsOverview['remember'];
	let tab = $state<Tab>('unusual');
	const TABS: { k: Tab; label: string }[] = [
		{ k: 'unusual', label: 'Most unusual' }, { k: 'longest', label: 'Longest' },
		{ k: 'discoveries', label: 'Discoveries' }, { k: 'on_repeat', label: 'On repeat' },
		{ k: 'on_this_day', label: 'On this day' }
	];

	onMount(() => {
		const r = $page.url.searchParams.get('range');
		if (r) range = r;
		load();
	});

	async function load() {
		loading = true;
		error = '';
		picked = null;
		try {
			o = await api.getSessionsOverview(range);
		} catch (e) {
			error = errorText(e);
		}
		loading = false;
	}
	function setRange(r: string) {
		range = r;
		syncUrl(`/sessions?range=${r}`);
		load();
	}
	function pick(detail: { title: string; ids: number[] }) {
		picked = detail;
		setTimeout(() => document.getElementById('picked')?.scrollIntoView({ behavior: 'smooth', block: 'nearest' }), 0);
	}
	let byId = $derived(new Map((o?.index ?? []).map((s) => [s.session_id, s])));
	const hour = (h: number | null) => (h == null ? '—' : `${String(Math.round(h) % 24).padStart(2, '0')}:00`);
	let tiles = $derived((o?.typical ? [
		{ k: 'Typical length', v: dur(o.typical.median_wall_s), sub: `middle half ${dur(o.typical.iqr_wall_s[0])} – ${dur(o.typical.iqr_wall_s[1])}`, tone: 'plain' },
		{ k: 'Typical size', v: `${Math.round(o.typical.median_n)} tracks`, sub: `middle half ${Math.round(o.typical.iqr_n[0])}–${Math.round(o.typical.iqr_n[1])}`, tone: 'plain' },
		{ k: 'Usual start', v: o.typical.start_hour_mean != null ? hour(o.typical.start_hour_mean) : 'Any time',
			sub: o.typical.usual_weekday ? `most often on ${o.typical.usual_weekday}` : '', tone: 'plain' },
		{ k: 'Sessions a week', v: o.typical.per_week.toFixed(1), sub: 'over the last 12 weeks', tone: 'dark' }
	] : []) as StatCard[]);
	let spark = $derived(o?.typical?.sparkline ?? []);
	let sparkMax = $derived(Math.max(1, ...spark));
	let hasRemember = $derived(o ? TABS.some((t) => o!.remember[t.k].length) : false);
	$effect.pre(() => {
		if (o && !o.remember[tab].length) tab = TABS.find((t) => o!.remember[t.k].length)?.k ?? 'unusual';
	});
</script>

<svelte:head><title>Sessions — Tapedeck</title></svelte:head>

<div class="head">
	<div>
		<a class="back" href="/history?view=session">← History</a>
		<h1 class="h-display" style="font-size:38px;margin:4px 0 4px;">Sessions</h1>
		<p class="lede">How your sittings go: their length, their hours, their habits.</p>
	</div>
	<div class="seg">
		{#each RANGES as r}<button class="seg-btn" class:on={range === r.v} onclick={() => setRange(r.v)}>{r.label}</button>{/each}
	</div>
</div>

{#if loading && !o}
	<div class="center"><div class="spin"></div></div>
{:else if error}
	<div class="panel empty">{error}</div>
{:else if o}
	<p class="count">
		{o.sessions.toLocaleString()} sittings{#if o.drop_ins}{' · '}{o.drop_ins.toLocaleString()} drop-ins of 1–2 plays, kept out of the charts{/if}{#if o.pending}{' · '}{o.pending} still being worked out{/if}.
		Not scoped by service or player.
	</p>

	<!-- A -->
	<section>
		<h2 class="h-display">Your typical session</h2>
		{#if o.typical}
			<p class="take">{o.takeaways.typical}</p>
			<StatStrip stats={tiles} />
			<div class="spark" title="Sittings of 3+ listens a week, the last 52 weeks">
				{#each spark as v}<i style="height:{4 + (v / sparkMax) * 36}px"></i>{/each}
			</div>
		{:else}<p class="gap">{o.empty.typical}</p>{/if}
	</section>

	<!-- B -->
	<section class="panel card">
		<h2 class="h-display">Where your hours go</h2>
		{#if o.hours}
			{#if o.takeaways.hours}<p class="take">{o.takeaways.hours}</p>{/if}
			<HoursChart hours={o.hours} onpick={pick} />
		{:else}<p class="gap">{o.empty.hours}</p>{/if}
	</section>

	<!-- C -->
	<section class="panel card">
		<h2 class="h-display">When sessions happen</h2>
		{#if o.rhythm}
			<p class="take">{o.takeaways.rhythm}</p>
			<RhythmGrid rhythm={o.rhythm} onpick={pick} />
		{:else}<p class="gap">{o.empty.rhythm}</p>{/if}
	</section>

	<div class="two">
		<!-- D -->
		<section class="panel card">
			<h2 class="h-display">How you listen</h2>
			{#if o.modes}
				<p class="take">{o.takeaways.modes}</p>
				<ModesBar modes={o.modes} onpick={pick} />
				<p class="foot">From the order tracks were played in, sittings of 5 or more: a soundtrack played in order is an album whoever is credited.</p>
			{:else}<p class="gap">{o.empty.modes}</p>{/if}
		</section>

		<!-- E -->
		<section class="panel card">
			<h2 class="h-display">Comfort or exploration</h2>
			{#if o.scatter}
				<p class="take">{o.takeaways.scatter}</p>
				<ComfortScatter scatter={o.scatter} />
			{:else}<p class="gap">{o.empty.scatter}</p>{/if}
		</section>
	</div>

	{#if picked}
		<section id="picked" class="panel card">
			<div class="pick-head">
				<h2 class="h-display">{picked.title}</h2>
				<button class="btn btn-ghost" onclick={() => (picked = null)}>Close</button>
			</div>
			<p class="foot" style="margin-bottom:8px;">{picked.ids.length} sitting{picked.ids.length === 1 ? '' : 's'}</p>
			<ul class="list">
				{#each picked.ids.slice(0, 60) as id}
					{@const s = byId.get(id)}
					<li><a href={`/session/${id}`}>{s ? day(s.started_at) : `Session ${id}`}</a>{#if s}<span>{dur(s.wall_s)} · {s.n} tracks</span>{/if}</li>
				{/each}
			</ul>
			{#if picked.ids.length > 60}<p class="foot">And {picked.ids.length - 60} more.</p>{/if}
		</section>
	{/if}

	<!-- F -->
	<section>
		<h2 class="h-display">Your kinds of sessions</h2>
		{#if o.kinds.length}
			{#if o.takeaways.kinds}<p class="take">{o.takeaways.kinds}</p>{/if}
			<div class="kinds">
				{#each o.kinds as k (k.cluster_id)}
					{@const ex = k.exemplar_session_id != null ? byId.get(k.exemplar_session_id) : undefined}
					{@const km = Math.max(1, ...k.sparkline)}
					<button class="kind panel" onclick={() => pick({ title: k.label, ids: k.session_ids })}>
						<div class="kl">{k.label}</div>
						<div class="km">{k.sessions} sittings · {k.hours.toFixed(0)} h · {pct(k.share)}</div>
						<div class="km">typical: {dur(k.typical_wall_s)}</div>
						<div class="ks" title="Sittings a month, the last 12 months">{#each k.sparkline as v}<i style="height:{2 + (v / km) * 18}px"></i>{/each}</div>
						{#if ex}<div class="km">e.g. {day(ex.started_at)} · {dur(ex.wall_s)}</div>{/if}
					</button>
				{/each}
			</div>
			<p class="foot">Grouped by artists, languages, genres, decades and start hour; named from what most of each group shares.</p>
		{:else}<p class="gap">{o.empty.kinds}</p>{/if}
	</section>

	<!-- G -->
	{#if hasRemember}
		<section class="panel card">
			<h2 class="h-display">Sessions worth remembering</h2>
			<div class="tabs">
				{#each TABS as t}
					{#if o.remember[t.k].length}<button class="seg-btn" class:on={tab === t.k} onclick={() => (tab = t.k)}>{t.label}</button>{/if}
				{/each}
			</div>
			<ul class="mem">
				{#each o.remember[tab] as r (r.session_id)}
					<li>
						<a href={`/session/${r.session_id}`}><strong>{day(r.started_at)}</strong> · {dur(r.wall_s)} · {r.n} tracks</a>
						{#each r.headlines as h}<div class="hl">{h}</div>{/each}
					</li>
				{/each}
			</ul>
		</section>
	{/if}
{/if}

<style>
	.head { display: flex; justify-content: space-between; align-items: flex-end; flex-wrap: wrap; gap: 12px; margin-bottom: 14px; }
	.back { font-size: 13px; color: var(--td-muted); text-decoration: none; }
	.back:hover { color: var(--td-accent); }
	.lede { color: var(--td-muted); margin: 0; }
	.seg { display: inline-flex; background: var(--td-sidebar); border-radius: 999px; padding: 4px; gap: 2px; }
	.seg-btn { border: none; background: transparent; cursor: pointer; color: var(--td-nav-fg); font-size: 12.5px; padding: 6px 14px; border-radius: 999px; font-family: inherit; }
	.seg-btn.on { background: var(--td-accent); color: var(--td-on-accent); }
	.tabs .seg-btn { color: var(--td-muted); }
	.tabs .seg-btn.on { color: var(--td-on-accent); }
	.count { font-size: 13px; color: var(--td-muted); margin: 0 0 22px; }
	section { margin-bottom: 22px; }
	h2 { font-size: 21px; margin: 0 0 8px; }
	.card { border-radius: 22px; padding: 20px 22px; }
	.take { font-size: 15px; margin: 0 0 14px; max-width: 70ch; }
	.gap { color: var(--td-muted); font-size: 14px; margin: 0; }
	.foot { font-size: 12px; color: var(--td-muted-2); margin: 10px 0 0; }
	.two { display: grid; grid-template-columns: repeat(auto-fit, minmax(360px, 1fr)); gap: 22px; }
	.two section { margin-bottom: 22px; }
	.spark { display: flex; align-items: flex-end; gap: 2px; height: 40px; margin-top: -14px; }
	.spark i { flex: 1; background: color-mix(in srgb, var(--td-accent) 55%, var(--td-surface)); border-radius: 2px 2px 0 0; }
	.kinds { display: flex; gap: 14px; overflow-x: auto; padding-bottom: 6px; }
	.kind { min-width: 220px; text-align: left; border-radius: 18px; padding: 14px 16px; border: 1px solid var(--td-border); cursor: pointer; color: inherit; font: inherit; }
	.kind:hover { border-color: var(--td-accent); }
	.kl { font-weight: 600; margin-bottom: 6px; }
	.km { font-size: 12.5px; color: var(--td-muted); margin-top: 2px; }
	.ks { display: flex; align-items: flex-end; gap: 2px; height: 20px; margin: 8px 0 4px; }
	.ks i { flex: 1; background: var(--td-accent); border-radius: 1px; opacity: 0.8; }
	.pick-head { display: flex; justify-content: space-between; align-items: center; }
	.list { list-style: none; padding: 0; margin: 0; display: grid; grid-template-columns: repeat(auto-fill, minmax(230px, 1fr)); gap: 6px 18px; }
	.list li { font-size: 13.5px; display: flex; justify-content: space-between; gap: 8px; border-bottom: 1px solid var(--td-border); padding: 4px 0; }
	.list span { color: var(--td-muted); font-size: 12.5px; }
	.list a, .mem a { color: var(--td-text); text-decoration: none; }
	.list a:hover, .mem a:hover { color: var(--td-accent); }
	.tabs { display: flex; flex-wrap: wrap; gap: 2px; margin: 4px 0 12px; }
	.mem { list-style: none; padding: 0; margin: 0; display: flex; flex-direction: column; gap: 10px; }
	.mem li { font-size: 14px; }
	.mem .hl { font-size: 13px; color: var(--td-muted); margin-top: 2px; }
	.center { display: flex; justify-content: center; padding: 60px; }
	.spin { width: 22px; height: 22px; border: 2px solid var(--td-track); border-top-color: var(--td-accent); border-radius: 50%; animation: spin 0.8s linear infinite; }
	@keyframes spin { to { transform: rotate(360deg); } }
	.empty { border-radius: 22px; padding: 28px; text-align: center; color: var(--td-muted); }
</style>
