<script lang="ts">
	// The rack: every artist in the history as a cassette on a wall of shelves
	// (temp/tapedeck-artists-concerts.zip, TapeRack). Only the shelves in view
	// are drawn, and the tapes come ten shelves at a time.
	import { onMount, tick, untrack } from 'svelte';
	import { api } from '#lib/api.js';
	import type { RackArtist, RackFamilyKey, RackPage, RackSort } from '#lib/api.js';
	import { page } from '#lib/page.js';
	import { syncUrl } from '#lib/url.js';
	import { openArtist } from '#lib/entities.js';
	import { formatDate } from '#lib/utils.js';
	import { FAMILIES, PAGE, PER_SHELF, SHELF_STEP, SORTS, figure, shelfTitle, thickness } from '#lib/rack.js';
	import ArtistInput from '#lib/components/ArtistInput.svelte';

	const FAMILY_KEYS = Object.keys(FAMILIES) as RackFamilyKey[];

	let sort = $state<RackSort>('plays');
	let family = $state<RackFamilyKey | ''>('');
	let head = $state<RackPage | null>(null);
	let tapes = $state<(RackArtist | undefined)[]>([]);
	let selected = $state<RackArtist | null>(null);
	let error = $state('');
	let find = $state('');
	let note = $state('');

	let wall = $state<HTMLDivElement>();
	let left = $state(0);
	let width = $state(1000);
	/** The one tape Tab lands on. */
	let focus = $state(0);
	/** Raised with every new order: an answer to an older one is dropped. */
	let order = 0;
	let asked = new Set<number>();

	const said = (e: unknown) => (e instanceof Error ? e.message.replace(/^API \d+: /, '') : 'Your artists could not be read');

	onMount(() => {
		const q = $page.url.searchParams;
		const s = q.get('sort');
		if (SORTS.some((o) => o.k === s)) sort = s as RackSort;
		const f = q.get('family');
		if (f && f in FAMILIES) family = f as RackFamilyKey;
		void load(q.get('artist') ?? '');
	});

	/** The wall from its start, or from the shelf `name` is on. */
	async function load(name = '') {
		const mine = ++order;
		error = '';
		try {
			const first = await api.getRack({ sort, family, limit: PAGE, find: name });
			if (mine !== order) return;
			asked = new Set([0]);
			tapes = first.items;
			head = first;
			left = 0;
			focus = 0;
			await tick();
			if (wall) wall.scrollLeft = 0;
			if (name) await show(first.found, name);
			else if (!selected) selected = first.items[0] ?? null;
		} catch (e) {
			if (mine === order) error = said(e);
		}
	}

	async function ask(p: number) {
		if (asked.has(p) || p < 0 || p * PAGE >= total) return;
		asked.add(p);
		const mine = order;
		try {
			const r = await api.getRack({ sort, family, offset: p * PAGE, limit: PAGE });
			if (mine !== order) return;
			r.items.forEach((t, i) => (tapes[p * PAGE + i] = t));
		} catch (e) {
			if (mine !== order) return;
			asked.delete(p);
			error = said(e);
		}
	}

	async function fill(from: number, to: number) {
		const last = Math.floor((to * PER_SHELF - 1) / PAGE);
		for (let p = Math.floor((from * PER_SHELF) / PAGE); p <= last; p++) void ask(p);
	}

	async function reveal(i: number) {
		if (!wall) return;
		const x = Math.floor(i / PER_SHELF) * SHELF_STEP;
		if (x < wall.scrollLeft || x + SHELF_STEP > wall.scrollLeft + wall.clientWidth)
			wall.scrollLeft = Math.max(0, x - (wall.clientWidth - SHELF_STEP) / 2);
		left = wall.scrollLeft;
		await tick();
	}

	async function show(at: number | null, name: string) {
		note = '';
		if (at === null || !head) {
			note = family ? `${name} isn’t in ${FAMILIES[family]}.` : `${name} isn’t on the rack.`;
			selected ??= tapes[0] ?? null;
			return;
		}
		await ask(Math.floor(at / PAGE));
		focus = at;
		await reveal(at);
		selected = tapes[at] ?? selected;
	}

	async function look(name: string) {
		const mine = order;
		try {
			let r = await api.getRack({ sort, family, limit: 1, find: name });
			if (mine !== order) return;
			if (r.found === null && family) {
				// They are on the rack, behind the filter.
				family = '';
				await load(name);
			} else await show(r.found, name);
			writeUrl();
		} catch (e) {
			error = said(e);
		}
	}

	function writeUrl() {
		const p = new URLSearchParams();
		if (sort !== 'plays') p.set('sort', sort);
		if (family) p.set('family', family);
		if (selected) p.set('artist', selected.name);
		const qs = p.toString();
		syncUrl(qs ? `/artists?${qs}` : '/artists');
	}

	function setSort(s: RackSort) {
		if (s === sort) return;
		sort = s;
		note = '';
		void load().then(writeUrl);
	}
	function setFamily(f: RackFamilyKey) {
		family = family === f ? '' : f;
		note = '';
		void load().then(writeUrl);
	}
	function pull(i: number) {
		const t = tapes[i];
		if (!t) return;
		focus = i;
		selected = t;
		note = '';
		writeUrl();
	}

	let frame = 0;
	function scrolled() {
		if (frame) return;
		frame = requestAnimationFrame(() => {
			frame = 0;
			if (wall) left = wall.scrollLeft;
		});
	}

	async function keyed(e: KeyboardEvent, i: number) {
		const step: Record<string, number> = {
			ArrowDown: i + 1, ArrowUp: i - 1,
			ArrowRight: i + PER_SHELF, ArrowLeft: i - PER_SHELF,
			Home: 0, End: total - 1
		};
		if (!(e.key in step)) return;
		e.preventDefault();
		let to = step[e.key];
		// Past the end of a short last shelf is its last tape.
		if (e.key === 'ArrowRight' && to >= total && Math.floor(i / PER_SHELF) < shelves - 1) to = total - 1;
		if (to < 0 || to >= total) return;
		await ask(Math.floor(to / PAGE));
		focus = to;
		await reveal(to);
		wall?.querySelector<HTMLElement>(`[data-i="${to}"]`)?.focus({ preventScroll: true });
	}

	let total = $derived(head?.total ?? 0);
	let shelves = $derived(Math.ceil(total / PER_SHELF));
	let firstShelf = $derived(Math.max(0, Math.floor(left / SHELF_STEP) - 3));
	let lastShelf = $derived(Math.min(shelves, Math.ceil((left + width) / SHELF_STEP) + 3));
	let drawn = $derived(Array.from({ length: Math.max(0, lastShelf - firstShelf) }, (_, i) => firstShelf + i));
	let progress = $derived(Math.min(1, Math.max(0, left / Math.max(1, shelves * SHELF_STEP - width))));
	let counter = $derived(String(total ? Math.round(progress * (total - 1)) + 1 : 0).padStart(4, '0'));
	/** Said aloud once a shelf, not at every pixel. */
	let heard = $derived(total ? `Shelf ${Math.min(shelves, Math.floor(left / SHELF_STEP) + 1)} of ${shelves}` : '');
	$effect.pre(() => {
		void [firstShelf, lastShelf];
		if (head) untrack(() => void fill(firstShelf, lastShelf));
	});
	let tabStop = $derived(Math.floor(focus / PER_SHELF) >= firstShelf && Math.floor(focus / PER_SHELF) < lastShelf
		? focus
		: Math.min(total - 1, Math.ceil(left / SHELF_STEP) * PER_SHELF));
	let context = $derived.by(() => {
		if (!selected) return '';
		const each = selected.seconds > 0 ? ` About ${(selected.seconds / selected.plays / 60).toFixed(1)} minutes a play.` : '';
		return `First heard ${formatDate(selected.first_heard)}.${each}`;
	});
</script>

<svelte:head><title>Artists · Tapedeck</title></svelte:head>

<div class="top">
	<div class="intro">
		<h1 class="h-display">The rack</h1>
		<p>Every artist you’ve played, one cassette each. Thicker tapes have more plays. Scroll along the wall and pull one out.</p>
	</div>
	<div class="find">
		<ArtistInput label="Find an artist" placeholder="Find an artist…" bind:value={find} onpick={(detail) => look(detail)} />
	</div>
</div>

{#if error}<p class="bad" role="alert">{error}</p>{/if}
{#if note}<p class="note" role="status">{note}</p>{/if}

{#if head && head.artists === 0}
	<div class="panel empty">
		<div class="h-display">The rack is empty</div>
		<p>An artist gets a cassette with their first listen. <a href="/import">Import a history</a> or <a href="/settings">connect a player</a>.</p>
	</div>
{:else if head}
	<div class="deck">
		<div class="count">
			<svg aria-hidden="true" viewBox="0 0 92 40" width="92" height="40">
				<circle class="pack" cx="20" cy="20" r={8 + 10 * (1 - progress)} />
				<circle class="pack" cx="72" cy="20" r={8 + 10 * progress} />
				<circle class="hub" cx="20" cy="20" r="6" /><circle class="hub" cx="72" cy="20" r="6" />
				<path class="ribbon" d="M20 38 L72 38" />
			</svg>
			<div>
				<div class="cap">Counter</div>
				<div class="digits" aria-hidden="true">{counter}</div>
				<span class="sr" aria-live="polite">{heard}</span>
			</div>
		</div>
		<div class="keys" role="group" aria-label="Shelve by">
			<span class="cap" aria-hidden="true">Shelve by</span>
			{#each SORTS as o}
				<button class="key" aria-pressed={sort === o.k} onclick={() => setSort(o.k)}>{o.label}</button>
			{/each}
		</div>
		<div class="keys fams" role="group" aria-label="Genre family">
			{#each head.families as f (f.family)}
				<button class="fam" aria-pressed={family === f.family} disabled={f.artists === 0}
					title={`${f.artists.toLocaleString()} ${f.artists === 1 ? 'artist' : 'artists'}`}
					onclick={() => setFamily(f.family)}>
					<i class="t-{f.family}"></i>{FAMILIES[f.family]}
				</button>
			{/each}
		</div>
	</div>

	<div class="cols">
		<div class="left">
			<div class="wall" bind:this={wall} bind:clientWidth={width} onscroll={scrolled} role="group" aria-label="Artists on the rack">
				<div class="run" style="width:{shelves * SHELF_STEP + 14}px">
					{#each drawn as s (s)}
						{@const first = s * PER_SHELF}
						{@const row = Array.from({ length: Math.min(PER_SHELF, total - first) }, (_, i) => tapes[first + i])}
						{@const h = shelfTitle(row.filter((t) => t !== undefined), sort, first, total)}
						<div class="shelf" style="left:{s * SHELF_STEP + 14}px">
							<div class="head"><span class="ti">{h.title}</span><span class="num">{h.sub}</span></div>
							{#each row as t, i}
								{#if t}
									<button class="tape t-{t.family}" class:out={selected?.name === t.name}
										data-i={first + i}
										style="height:{thickness(t.plays, head.min_plays, head.max_plays)}px"
										aria-pressed={selected?.name === t.name}
										aria-label={`${t.name}, ${t.plays.toLocaleString()} ${t.plays === 1 ? 'play' : 'plays'}`}
										tabindex={first + i === tabStop ? 0 : -1}
										onclick={() => pull(first + i)}
										onkeydown={(e) => keyed(e, first + i)}>
										<span class="dot"></span>
										<span class="label"><span class="n">{t.name}</span><span class="num">{figure(t, sort)}</span></span>
									</button>
								{:else}
									<div class="tape blank"></div>
								{/if}
							{/each}
						</div>
					{/each}
				</div>
			</div>
			<div class="foot">
				<span>
					{#if family}{total.toLocaleString()} of {head.artists.toLocaleString()} artists on the wall · {FAMILIES[family]}
					{:else}{total.toLocaleString()} {total === 1 ? 'artist' : 'artists'} on the wall{/if}
				</span>
				<span class="legend">Spine thickness = plays<i style="height:5px"></i><i style="height:9px"></i><i style="height:13px"></i></span>
			</div>
		</div>

		{#if selected}
			<aside class="card" aria-label={`J-card: ${selected.name}`}>
				<div class="spine t-{selected.family}">
					<span class="n">{selected.name}</span><span class="num">No. {String(selected.rank).padStart(2, '0')}</span>
				</div>
				<div class="body">
					<div class="kick">{FAMILIES[selected.family]} · J-card</div>
					<h2>{selected.name}</h2>
					<div class="mini" aria-hidden="true">
						<div class="strip"><i class="t-{selected.family}"></i><span class="n">{selected.name}</span><span class="num">SIDE A</span></div>
						<div class="reels">
							{#each [0, 1] as r (r)}
								<svg viewBox="0 0 60 60" width="52" height="52">
									<circle cx="30" cy="30" r="27" fill="none" stroke-width="3" /><circle class="mid" cx="30" cy="30" r="8" />
									<path d="M5 30h50M17.5 8.3l25 43.4M17.5 51.7l25-43.4" stroke-width="2.4" />
								</svg>
							{/each}
						</div>
					</div>
					<dl>
						<div><dt>Plays</dt><dd>{selected.plays.toLocaleString()}</dd></div>
						<div><dt>Hours</dt><dd>{!selected.seconds ? '—' : selected.seconds < 36000 ? (selected.seconds / 3600).toFixed(1) : Math.round(selected.seconds / 3600).toLocaleString()}</dd></div>
						<div><dt>Rank</dt><dd>#{selected.rank.toLocaleString()}</dd></div>
					</dl>
					<p>{context}</p>
					<div class="acts">
						<button class="btn btn-primary" onclick={() => selected && openArtist(selected.name)}>Open artist page</button>
						<a class="btn onmap" href={`/artist-map?center=${encodeURIComponent(selected.name)}`}>On the map</a>
					</div>
				</div>
			</aside>
		{/if}
	</div>
{:else if !error}
	<div style="display:flex;justify-content:center;padding:60px;"><div class="spin"></div></div>
{/if}

<style>
	.top { display: flex; align-items: flex-end; gap: 16px; flex-wrap: wrap; margin-bottom: 18px; }
	.intro { flex: 1 1 420px; }
	h1 { font-size: clamp(32px, 5vw, 46px); line-height: 1.1; margin: 0 0 6px; }
	.intro p { margin: 0; color: var(--td-muted); max-width: 640px; }
	.find { flex: 0 1 300px; display: flex; }
	.bad { color: var(--td-bad-fg); margin: 0 0 12px; font-size: 13.5px; }
	.note { color: var(--td-muted); margin: 0 0 12px; font-size: 13.5px; }
	.empty { border-radius: 22px; padding: 28px; }
	.empty .h-display { font-size: 19px; margin-bottom: 6px; }
	.empty p { margin: 0; color: var(--td-muted); }
	.sr { position: absolute; width: 1px; height: 1px; overflow: hidden; clip-path: inset(50%); }
	.num { font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-weight: 700; font-size: 10.5px; flex: none; }
	.n { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; flex: 1; min-width: 0; text-align: left; }

	.t-french { background: var(--td-tape-french); }
	.t-pop { background: var(--td-tape-pop); }
	.t-tamil { background: var(--td-tape-tamil); }
	.t-rock { background: var(--td-tape-rock); }
	.t-other { background: var(--td-tape-other); }

	.deck {
		background: var(--td-panel); color: var(--td-label); border-radius: 30px; padding: 16px 20px;
		display: flex; align-items: center; gap: 14px 18px; flex-wrap: wrap; margin-bottom: 16px;
		box-shadow: inset 0 -3px 0 rgb(0 0 0 / .35);
	}
	.count { display: flex; align-items: center; gap: 12px; }
	.pack { fill: var(--td-key); }
	.hub { fill: none; stroke: var(--td-label); stroke-width: 2.4; }
	.ribbon { stroke: var(--td-accent); stroke-width: 2; }
	.cap { font-size: 10.5px; letter-spacing: .16em; text-transform: uppercase; font-weight: 700; color: color-mix(in srgb, var(--td-label) 72%, transparent); }
	.digits {
		font: 700 26px/1 ui-monospace, SFMono-Regular, Menlo, monospace; letter-spacing: .12em;
		background: var(--td-panel2); color: var(--td-accent-hi); padding: 5px 10px; border-radius: 10px;
	}
	.keys { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; }
	.fams { margin-left: auto; }
	.key {
		border: none; cursor: pointer; font: inherit; font-weight: 600; font-size: 13px; padding: 8px 14px;
		border-radius: 12px; min-height: 38px; background: var(--td-key); color: var(--td-label);
		box-shadow: 0 3px 0 var(--td-panel2);
	}
	.key[aria-pressed='true'] { background: var(--td-label); color: var(--td-label-ink); box-shadow: inset 0 2px 0 rgb(0 0 0 / .25); }
	.fam {
		display: inline-flex; align-items: center; gap: 7px; cursor: pointer; font: inherit; font-weight: 600; font-size: 12.5px;
		padding: 7px 12px; border-radius: 999px; border: 1px solid color-mix(in srgb, var(--td-label) 20%, transparent);
		background: transparent; color: var(--td-label);
	}
	.fam[aria-pressed='true'] { border-color: var(--td-label); background: color-mix(in srgb, var(--td-label) 14%, transparent); }
	.fam:disabled { opacity: .4; cursor: default; }
	.fam i, .strip i { width: 10px; height: 10px; border-radius: 3px; flex: none; }
	.fam i { box-shadow: 0 0 0 1px color-mix(in srgb, var(--td-label) 35%, transparent); }

	.cols { display: flex; gap: 18px; flex-wrap: wrap; align-items: flex-start; }
	.left { flex: 999 1 480px; min-width: 0; }
	.wall {
		overflow-x: auto; overflow-y: hidden; border-radius: 30px; background: var(--td-wall);
		box-shadow: inset 0 2px 8px rgb(46 43 37 / .18);
	}
	.run { position: relative; height: 572px; }
	.shelf {
		position: absolute; top: 16px; bottom: 16px; width: 212px; box-sizing: border-box; display: flex; flex-direction: column;
		gap: 5px; background: var(--td-shelf); border-radius: 22px; padding: 12px 10px 14px;
	}
	.head { display: flex; align-items: center; justify-content: space-between; gap: 8px; padding: 0 6px 6px; color: var(--td-muted); }
	.ti { font-family: Caprasimo, serif; font-size: 15px; line-height: 1.3; color: var(--td-text); white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
	.tape {
		position: relative; display: flex; align-items: center; gap: 6px; width: 100%; box-sizing: border-box; flex: none;
		padding: 3px 6px 3px 4px; border: none; border-radius: 8px; cursor: pointer; box-shadow: 0 1px 0 rgb(0 0 0 / .25);
		transition: transform .18s ease, box-shadow .18s ease;
	}
	.tape.out { transform: translateX(16px); z-index: 1; box-shadow: 0 8px 16px rgb(46 43 37 / .35); outline: 2px solid var(--td-text); outline-offset: 2px; }
	.tape:focus-visible { outline: 3px solid var(--td-accent); outline-offset: 2px; }
	.blank { height: 26px; background: var(--td-track); opacity: .5; cursor: default; }
	.dot { width: 8px; height: 8px; flex: none; border-radius: 50%; background: color-mix(in srgb, var(--td-label) 60%, transparent); }
	.label {
		flex: 1; min-width: 0; height: 100%; display: flex; align-items: center; gap: 6px; border-radius: 5px; padding: 0 7px;
		background: var(--td-label); color: var(--td-label-ink); font-size: 12px; font-weight: 700; line-height: 1;
	}
	.label .n { line-height: 1.3; }
	.label .num { opacity: .72; }
	.foot { display: flex; align-items: center; gap: 6px 14px; flex-wrap: wrap; padding: 12px 8px 0; font-size: 12.5px; color: var(--td-muted); }
	.legend { display: inline-flex; align-items: center; gap: 4px; margin-left: auto; }
	.legend i { width: 22px; border-radius: 3px; background: var(--td-muted-2); }

	.card { flex: 1 1 300px; max-width: 400px; filter: drop-shadow(0 12px 22px rgb(46 43 37 / .18)); }
	.spine { display: flex; align-items: center; gap: 10px; padding: 12px 18px; border-radius: 28px 28px 0 0; color: var(--td-label); }
	.spine.t-pop, .spine.t-french, .spine.t-tamil { color: var(--td-label-ink); }
	.spine .n { font-family: Caprasimo, serif; }
	.spine .num { font-size: 11px; }
	.body { background: var(--td-surface); border-radius: 0 0 28px 28px; padding: 22px 22px 20px; display: flex; flex-direction: column; gap: 14px; }
	.kick { font-size: 10.5px; letter-spacing: .16em; text-transform: uppercase; font-weight: 700; color: color-mix(in srgb, var(--td-accent) 62%, var(--td-text)); }
	h2 { font-family: Caprasimo, serif; font-weight: 400; font-size: 34px; line-height: 1.08; margin: 0; overflow-wrap: anywhere; }
	.mini { border-radius: 20px; background: var(--td-panel); padding: 14px 16px; }
	.strip { background: var(--td-label); color: var(--td-label-ink); border-radius: 10px; padding: 6px 12px; display: flex; align-items: center; gap: 8px; }
	.strip .n { font-family: Caprasimo, serif; font-size: 14px; }
	.reels { display: flex; justify-content: center; gap: 56px; padding: 14px 0 4px; }
	.reels svg { animation: td-spin 6s linear infinite; }
	.reels circle, .reels path { stroke: var(--td-label); }
	.reels .mid { fill: var(--td-label); }
	dl { display: grid; grid-template-columns: repeat(3, minmax(0, 1fr)); gap: 8px; margin: 0; }
	dl div { background: var(--td-surface2); border-radius: 16px; padding: 10px 12px; }
	dt { font-size: 11px; color: var(--td-muted); }
	dd { margin: 0; font-family: Caprasimo, serif; font-size: 21px; line-height: 1.3; }
	.body p { margin: 0; font-size: 13px; color: var(--td-muted); }
	.acts { display: flex; gap: 8px; flex-wrap: wrap; }
	.onmap { background: var(--td-surface2); border-color: var(--td-border); color: var(--td-text); text-decoration: none; }

	@media (max-width: 700px) { .fams { margin-left: 0; } .card { max-width: none; } }
	@media (prefers-reduced-motion: reduce) {
		.reels svg { animation: none; }
		.tape { transition: none; }
	}
</style>
