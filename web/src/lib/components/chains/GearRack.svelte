<script lang="ts" module>
	// What kind of box a gear type is, for the filter chips — coarser than the
	// type list (a DAP and a phone are both "where it plays from") and finer
	// than the graph's lanes (headphones and IEMs are different questions).
	export type GearKind = 'sources' | 'vinyl' | 'dacs' | 'amps' | 'headphones' | 'iems' | 'speakers' | 'other';

	const KIND_OF: Record<string, GearKind> = {
		source: 'sources', phone: 'sources', computer: 'sources', dap: 'sources', radio: 'sources', transport: 'sources',
		turntable: 'vinyl', cartridge: 'vinyl', headshell: 'vinyl',
		dac: 'dacs', 'dac-amp': 'dacs', interface: 'dacs', receiver: 'dacs',
		amp: 'amps', preamp: 'amps', phono: 'amps',
		headphones: 'headphones',
		iem: 'iems', earbuds: 'iems',
		speakers: 'speakers', subwoofer: 'speakers', 'builtin-speakers': 'speakers'
	};
	export const kindOf = (gearType: string): GearKind => KIND_OF[gearType] ?? 'other';

	export const KINDS: { k: GearKind; label: string }[] = [
		{ k: 'sources', label: 'Sources & streamers' },
		{ k: 'vinyl', label: 'Turntables & carts' },
		{ k: 'dacs', label: 'DACs' },
		{ k: 'amps', label: 'Amps & phono' },
		{ k: 'headphones', label: 'Headphones' },
		{ k: 'iems', label: 'IEMs & earbuds' },
		{ k: 'speakers', label: 'Speakers' },
		{ k: 'other', label: 'Odds & ends' }
	];

	/** The graph's own columns, so the rack reads in the order signal flows. */
	const LANES: { title: string; kinds: GearKind[] }[] = [
		{ title: 'Plays from', kinds: ['sources', 'vinyl'] },
		{ title: 'Converts', kinds: ['dacs'] },
		{ title: 'Amplifies', kinds: ['amps'] },
		{ title: 'Heard on', kinds: ['headphones', 'iems', 'speakers'] },
		{ title: 'Odds & ends', kinds: ['other'] }
	];
</script>

<script lang="ts">
	// The gear, as a rack rather than a table.
	//
	// It was two CRUD tables ("In your chains", "Not in a chain yet") with a
	// column per field, which answered "what rows exist" and nothing anyone
	// asks of their gear: what do I listen on most, which IEMs have I got, what
	// is sitting in a drawer. So: cards in the order the signal flows, filtered
	// by kind and by whether a chain uses them, each carrying its hours as a bar
	// against the most-used piece, the chains it is in, and — for gear on the
	// shelf — why. The kind and the shelf filter live in the URL (`syncUrl`),
	// so Back undoes a filter and a link can open on "my headphones".
	import { onMount, untrack } from 'svelte';
	import type { Equipment, SignalChain } from '#lib/api.js';
	import { formatHours, ownedFor, formatDateTime } from '#lib/utils.js';
	import { syncUrl } from '#lib/url.js';
	import GearGlyph from './GearGlyph.svelte';
	import { isGone, isBorrowed, goneLabel, loanLabel } from '#lib/gear.js';

	interface Props {
		equipment?: Equipment[];
		/** Chains that name this gear (a step, a slot option or a setup). */
		chainsUsing?: (e: Equipment) => SignalChain[];
		typeLabel?: (v: string) => string;
		statuses?: { v: string; label: string; colour: string }[];
		/** A `[[gear:…]]` link's target, ringed and scrolled to by the page. */
		highlight?: number | null;
		onedit?: (detail: Equipment) => void;
		ondelete?: (detail: Equipment) => void;
		onstatus?: (detail: { gear: Equipment; status: string }) => void;
		onchain?: (value: number) => void;
	}

	let {
		equipment = [],
		chainsUsing = () => [],
		typeLabel = (v) => v,
		statuses = [],
		highlight = null,
		onedit,
		ondelete,
		onstatus,
		onchain
	}: Props = $props();


	type Where = 'all' | 'chains' | 'shelf';
	// Current, borrowed or past gear (#165). Past gear is hidden by default:
	// it has left, and the rack is about what you listen on now. Its hours are
	// still in every total.
	type Life = 'current' | 'borrowed' | 'past';
	let life = $state<Life>('current');
	type Sort = 'hours' | 'name' | 'newest';
	let kind = $state<GearKind | 'all'>('all');
	let where = $state<Where>('all');
	let sort = $state<Sort>('hours');
	let query = $state('');
	let openHours = $state<number | null>(null);

	onMount(() => {
		const q = new URLSearchParams(window.location.search);
		const k = q.get('gearkind');
		if (k && KINDS.some((x) => x.k === k)) kind = k as GearKind;
		const w = q.get('gearwhere');
		if (w === 'chains' || w === 'shelf') where = w;
		const l = q.get('gearlife');
		if (l === 'borrowed' || l === 'past') life = l;
	});

	function setParam(name: string, value: string | null) {
		const url = new URL(window.location.href);
		if (value == null) url.searchParams.delete(name);
		else url.searchParams.set(name, value);
		syncUrl(url.pathname + url.search);
	}
	function pickKind(k: GearKind | 'all') {
		kind = kind === k ? 'all' : k;
		setParam('gearkind', kind === 'all' ? null : kind);
	}
	function pickLife(l: Life) {
		life = l;
		setParam('gearlife', l === 'current' ? null : l);
	}
	const inLife = (e: Equipment, l: Life) =>
		l === 'past' ? isGone(e) : l === 'borrowed' ? isBorrowed(e) : !isGone(e);
	function pickWhere(w: Where) {
		where = w;
		setParam('gearwhere', w === 'all' ? null : w);
	}

	let used = $derived(new Map(equipment.map((e) => [e.id, chainsUsing(e)])));
	let topHours = $derived(equipment.reduce((m, e) => Math.max(m, e.total_hours), 0));
	let lifeN = $derived({
		current: equipment.filter((e) => inLife(e, 'current')).length,
		borrowed: equipment.filter((e) => inLife(e, 'borrowed')).length,
		past: equipment.filter((e) => inLife(e, 'past')).length
	});
	// A filter whose button has gone (the last past piece brought back into
	// use) falls back to current gear rather than showing an empty rack.
	$effect.pre(() => {
		if ((life === 'past' && !lifeN.past) || (life === 'borrowed' && !lifeN.borrowed)) untrack(() => pickLife('current'));
	});
	let living = $derived(equipment.filter((e) => inLife(e, life)));
	let counts = $derived(living.reduce<Record<string, number>>((acc, e) => {
		const k = kindOf(e.equipment_type);
		acc[k] = (acc[k] ?? 0) + 1;
		return acc;
	}, {}));
	let onShelf = $derived(living.filter((e) => !(used.get(e.id)?.length)).length);

	function matches(e: Equipment, q: string): boolean {
		if (!q) return true;
		const hay = [e.name, e.brand, e.model, ...(e.aliases ?? [])].filter(Boolean).join(' ').toLowerCase();
		return q.toLowerCase().split(/\s+/).every((w) => hay.includes(w));
	}
	function sortKey(e: Equipment): number {
		return e.purchased_at ?? e.first_used ?? 0;
	}

	let shown = $derived(living
		.filter((e) => kind === 'all' || kindOf(e.equipment_type) === kind)
		.filter((e) => {
			const n = used.get(e.id)?.length ?? 0;
			return where === 'all' || (where === 'chains' ? n > 0 : n === 0);
		})
		.filter((e) => matches(e, query.trim()))
		.sort((a, b) =>
			sort === 'name'
				? a.name.localeCompare(b.name)
				: sort === 'newest'
					? sortKey(b) - sortKey(a) || a.name.localeCompare(b.name)
					: b.total_hours - a.total_hours || a.name.localeCompare(b.name)
		));

	// One lane per graph column when nothing narrows it to a kind; a filtered
	// view is one flat grid, since a single lane heading would only repeat the
	// chip that was just pressed.
	let lanes =
		$derived(kind === 'all'
			? LANES.map((l) => ({ title: l.title, items: shown.filter((e) => l.kinds.includes(kindOf(e.equipment_type))) })).filter(
					(l) => l.items.length
				)
			: [{ title: '', items: shown }]);

	const status = (v: string | null | undefined) => statuses.find((s) => s.v === v);
	function subline(e: Equipment): string {
		const make = [e.brand, e.model].filter(Boolean).join(' ');
		return [make, typeLabel(e.equipment_type)].filter(Boolean).join(' · ');
	}
</script>

<section class="rack" aria-label="Your gear">
	<div class="filters">
		<div class="chips" role="group" aria-label="Kind of gear">
			<button class="chip" class:on={kind === 'all'} aria-pressed={kind === 'all'} onclick={() => pickKind('all')}>
				All<span class="n">{living.length}</span>
			</button>
			{#each KINDS as k (k.k)}
				{#if counts[k.k]}
					<button class="chip" class:on={kind === k.k} aria-pressed={kind === k.k} onclick={() => pickKind(k.k)}>
						<span class="glyph" aria-hidden="true">
							<GearGlyph kind={k.k} />
						</span>
						{k.label}<span class="n">{counts[k.k]}</span>
					</button>
				{/if}
			{/each}
		</div>
		<div class="tools">
			{#if lifeN.borrowed || lifeN.past}
				<div class="seg" role="group" aria-label="Current, borrowed or past gear">
					<button class:on={life === 'current'} onclick={() => pickLife('current')}>Current<span class="n">{lifeN.current}</span></button>
					{#if lifeN.borrowed}<button class:on={life === 'borrowed'} onclick={() => pickLife('borrowed')}>Borrowed<span class="n">{lifeN.borrowed}</span></button>{/if}
					{#if lifeN.past}<button class:on={life === 'past'} onclick={() => pickLife('past')}>Past<span class="n">{lifeN.past}</span></button>{/if}
				</div>
			{/if}
			<div class="seg" role="group" aria-label="In a chain or not">
				<button class:on={where === 'all'} onclick={() => pickWhere('all')}>Everything</button>
				<button class:on={where === 'chains'} onclick={() => pickWhere('chains')}>In chains</button>
				<button class:on={where === 'shelf'} onclick={() => pickWhere('shelf')}>
					On the shelf{#if onShelf}<span class="n">{onShelf}</span>{/if}
				</button>
			</div>
			<label class="sortsel">
				<span>Sort</span>
				<select bind:value={sort} aria-label="Sort gear">
					<option value="hours">Most listened</option>
					<option value="name">Name</option>
					<option value="newest">Newest</option>
				</select>
			</label>
			<input class="find" type="search" placeholder="Find gear…" bind:value={query} aria-label="Find gear by name, brand or model" />
		</div>
	</div>

	{#if !shown.length}
		<p class="none">
			Nothing here{query ? ` matching “${query}”` : ''}.
			{#if kind !== 'all' || where !== 'all' || life !== 'current' || query}
				<button class="linkish" onclick={() => { query = ''; pickWhere('all'); pickLife('current'); if (kind !== 'all') pickKind(kind); }}>Show everything</button>
			{/if}
		</p>
	{/if}

	{#each lanes as lane (lane.title)}
		{#if lane.title}
			<div class="lane-head"><span>{lane.title}</span><span class="lane-n">{lane.items.length}</span></div>
		{/if}
		<div class="grid">
			{#each lane.items as e (e.id)}
				{@const chainsOf = used.get(e.id) ?? []}
				{@const st = status(e.status)}
				{@const k = kindOf(e.equipment_type)}
				{@const gone = isGone(e)}
				{@const loan = loanLabel(e)}
				<article class="card k-{k}" class:shelf={!chainsOf.length} class:gone class:highlight={highlight === e.id} id={`gear-${e.id}`}>
					<div class="top">
						<span class="tile" aria-hidden="true"><GearGlyph kind={k} size={20} /></span>
						<div class="who">
							<div class="name" title={e.name}>{e.name}</div>
							<div class="sub">{subline(e)}</div>
						</div>
						<div class="acts">
							<button class="icon-btn" title="Edit" onclick={() => onedit?.(e)} aria-label="Edit {e.name}">
								<svg viewBox="0 0 24 24" width="14" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round"><path d="M12 20h9"/><path d="M16.5 3.5a2.1 2.1 0 0 1 3 3L7 19l-4 1 1-4z"/></svg>
							</button>
							<button class="icon-btn danger" title="Delete" onclick={() => ondelete?.(e)} aria-label="Delete {e.name}">
								<svg viewBox="0 0 24 24" width="14" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round"><path d="M4 7h16"/><path d="M10 11v6M14 11v6"/><path d="M6 7l1 13h10l1-13"/><path d="M9 7V4h6v3"/></svg>
							</button>
						</div>
					</div>

					<div class="hours">
						{#if e.sources?.length}
							<button class="hrs" aria-expanded={openHours === e.id} onclick={() => (openHours = openHours === e.id ? null : e.id)}
								title="Where these hours came from">
								<span class="big">{formatHours(e.total_hours)}</span>
								<span class="caret" class:on={openHours === e.id}>▾</span>
							</button>
						{:else}
							<span class="big" class:zero={!e.total_hours}>{formatHours(e.total_hours)}</span>
						{/if}
						<div class="bar"><div class="fill" style="width:{topHours ? Math.max(2, (e.total_hours / topHours) * 100) : 0}%"></div></div>
					</div>

					{#if openHours === e.id && e.sources?.length}
						<div class="from">
							{#each e.sources as src}
								<div class="from-row"><span>{src.chain_name}{#if src.variant_name}<em> · {src.variant_name}</em>{/if}</span><span>{formatHours(src.hours)}</span></div>
							{/each}
						</div>
					{/if}

					{#if gone || loan}
						<div class="life">
							{#if gone}
								<span class="tag lifetag">{goneLabel(e)}</span>
								{#if chainsOf.length}<span class="lifenote">still named by {chainsOf.length === 1 ? 'a chain' : `${chainsOf.length} chains`}</span>{/if}
							{:else}
								<span class="tag lifetag" style="color:{st?.colour};border-color:{st?.colour};">{st?.label}</span>
								<span class="lifenote" class:late={loan?.includes('overdue')}>{loan}</span>
							{/if}
						</div>
					{/if}

					<div class="foot">
						{#if chainsOf.length}
							<div class="in">
								{#each chainsOf.slice(0, 3) as c (c.id)}
									<button class="cchip" onclick={() => onchain?.(c.id)} title="Light {c.name} on the graph">{c.name}</button>
								{/each}
								{#if chainsOf.length > 3}<span class="more">+{chainsOf.length - 3}</span>{/if}
							</div>
						{:else if gone}
							<button class="linkish" onclick={() => onedit?.(e)}>Edit where it stands</button>
						{:else}
							<!-- Why it is not in a chain: a select, reachable from a keyboard. -->
							<select class="tagsel" class:tagged={!!st}
								style={st ? `color:${st.colour};border-color:${st.colour};` : ''}
								value={e.status ?? ''} aria-label="Why {e.name} is on the shelf"
								onchange={(ev) => onstatus?.({ gear: e, status: ev.currentTarget.value })}>
								<option value="">On the shelf · tag why</option>
								{#each statuses as s}<option value={s.v}>{s.label}</option>{/each}
							</select>
						{/if}
						{#if e.purchased_at}
							<span class="owned" title={formatDateTime(e.purchased_at).split(',')[0]}>{ownedFor(e.purchased_at)}</span>
						{/if}
					</div>
				</article>
			{/each}
		</div>
	{/each}
</section>

<style>
	.rack { margin-bottom: 26px; }
	/* Gone gear (#165): quieter, never hidden from its own filter. */
	.card.gone { opacity: 0.72; }
	.card.gone:hover { opacity: 1; }
	.life { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; margin: 2px 0 8px; font-size: 12px; }
	.lifetag { border: 1px solid var(--td-border); color: var(--td-muted); background: transparent; }
	.lifenote { color: var(--td-muted); }
	.lifenote.late { color: var(--td-bad-fg); font-weight: 600; }
	.filters { display: flex; flex-direction: column; gap: 10px; margin-bottom: 16px; }
	.chips { display: flex; flex-wrap: wrap; gap: 6px; }
	.chip {
		display: inline-flex; align-items: center; gap: 7px;
		border: 1px solid var(--td-border); background: transparent; color: var(--td-nav-fg);
		font: inherit; font-size: 13px; font-weight: 600; padding: 6px 13px; border-radius: 999px; cursor: pointer;
	}
	.chip:hover { color: var(--td-text); border-color: var(--td-accent); }
	.chip.on { background: var(--td-accent); border-color: var(--td-accent); color: var(--td-on-accent); }
	.chip .glyph { display: inline-flex; opacity: 0.85; }
	.n { font-size: 11.5px; font-weight: 500; opacity: 0.7; margin-left: 2px; font-variant-numeric: tabular-nums; }
	.tools { display: flex; flex-wrap: wrap; gap: 10px; align-items: center; }
	.seg { display: inline-flex; background: var(--td-sidebar); border-radius: 999px; padding: 3px; gap: 2px; }
	.seg button {
		border: none; background: transparent; cursor: pointer; color: var(--td-nav-fg);
		font: inherit; font-size: 12.5px; padding: 6px 12px; border-radius: 999px;
		display: inline-flex; align-items: center; gap: 6px;
	}
	.seg button.on { background: var(--td-accent); color: var(--td-on-accent); }
	.sortsel { display: inline-flex; align-items: center; gap: 6px; font-size: 12.5px; color: var(--td-muted); }
	.sortsel select, .find {
		font: inherit; font-size: 12.5px; color: var(--td-text);
		background: var(--td-surface2); border: 1px solid var(--td-border); border-radius: 999px; padding: 6px 12px;
	}
	.find { flex: 1 1 180px; max-width: 260px; }
	.none { color: var(--td-muted); font-size: 13.5px; }
	.linkish { border: none; background: none; padding: 0; color: var(--td-accent); cursor: pointer; font: inherit; text-decoration: underline; text-underline-offset: 3px; }

	.lane-head {
		display: flex; align-items: baseline; gap: 8px; margin: 18px 0 10px;
		font-size: 11px; letter-spacing: .16em; text-transform: uppercase; font-weight: 600; color: var(--td-muted);
	}
	.lane-n { letter-spacing: 0; opacity: 0.7; }
	.grid { display: grid; grid-template-columns: repeat(auto-fill, minmax(240px, 1fr)); gap: 10px; }

	.card {
		--tint: var(--td-accent);
		position: relative; display: flex; flex-direction: column; gap: 10px;
		padding: 14px 14px 12px; border-radius: 18px;
		background: var(--td-surface2); border: 1px solid var(--td-border);
		transition: border-color .15s, transform .15s;
	}
	.card:hover { border-color: color-mix(in srgb, var(--tint) 55%, var(--td-border)); }
	.card.shelf { border-style: dashed; }
	.card.highlight { box-shadow: 0 0 0 2px var(--td-accent); }
	.k-sources, .k-vinyl { --tint: var(--td-series-1); }
	.k-dacs { --tint: var(--td-series-2); }
	.k-amps { --tint: var(--td-series-3); }
	.k-headphones, .k-iems, .k-speakers { --tint: var(--td-series-4); }
	.k-other { --tint: var(--td-muted); }
	.top { display: flex; align-items: flex-start; gap: 10px; }
	.tile {
		flex: none; width: 38px; height: 38px; border-radius: 12px;
		display: inline-flex; align-items: center; justify-content: center;
		background: color-mix(in srgb, var(--tint) 16%, transparent); color: var(--tint);
	}
	.who { flex: 1; min-width: 0; }
	.name { font-weight: 700; font-size: 14.5px; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
	.sub { font-size: 12px; color: var(--td-muted); margin-top: 1px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
	.acts { display: flex; gap: 2px; opacity: 0; transition: opacity .15s; }
	.card:hover .acts, .card:focus-within .acts { opacity: 1; }
	@media (hover: none) { .acts { opacity: 1; } }

	.hours { display: flex; flex-direction: column; gap: 6px; }
	.big { font-family: 'Caprasimo', serif; font-size: 20px; line-height: 1; color: var(--td-text); font-variant-numeric: tabular-nums; }
	.big.zero { color: var(--td-muted-3); }
	.hrs { display: inline-flex; align-items: baseline; gap: 6px; border: none; background: none; padding: 0; cursor: pointer; color: inherit; font: inherit; align-self: flex-start; }
	.caret { font-size: 11px; color: var(--td-muted); transition: transform .15s; }
	.caret.on { transform: rotate(180deg); }
	.bar { height: 4px; border-radius: 4px; background: var(--td-track); overflow: hidden; }
	.fill { height: 100%; border-radius: 4px; background: linear-gradient(90deg, color-mix(in srgb, var(--tint) 60%, transparent), var(--tint)); }
	.from { font-size: 12px; border-top: 1px solid var(--td-border); padding-top: 8px; display: flex; flex-direction: column; gap: 3px; }
	.from-row { display: flex; justify-content: space-between; gap: 10px; color: var(--td-muted); }
	.from-row em { font-style: normal; opacity: 0.75; }

	.foot { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; margin-top: auto; }
	.in { display: flex; flex-wrap: wrap; gap: 4px; flex: 1; min-width: 0; }
	.cchip {
		border: 1px solid var(--td-border); background: transparent; color: var(--td-nav-fg);
		font: inherit; font-size: 11.5px; padding: 2px 9px; border-radius: 999px; cursor: pointer;
		max-width: 100%; overflow: hidden; text-overflow: ellipsis; white-space: nowrap;
	}
	.cchip:hover { border-color: var(--tint); color: var(--td-text); }
	.more { font-size: 11.5px; color: var(--td-muted); align-self: center; }
	.owned { font-size: 11.5px; color: var(--td-muted-2); margin-left: auto; white-space: nowrap; }
	.tagsel {
		font: inherit; font-size: 11.5px; color: var(--td-muted); background: transparent;
		border: 1px dashed var(--td-border); border-radius: 999px; padding: 3px 8px; cursor: pointer;
	}
	.tagsel.tagged { border-style: solid; font-weight: 600; }
	/* The page's icon buttons, repeated: styles are scoped per component. */
	.icon-btn {
		border: none; background: transparent; cursor: pointer; color: var(--td-muted-2);
		width: 28px; height: 28px; border-radius: 8px; display: inline-flex; align-items: center; justify-content: center;
	}
	.icon-btn:hover { background: var(--td-nav-hover); color: var(--td-text); }
	.icon-btn.danger:hover { color: var(--td-bad-fg); }
</style>
