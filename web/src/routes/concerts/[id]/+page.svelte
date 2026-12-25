<script lang="ts">
	import { untrack } from 'svelte';
	// One night: who played, what they played, and the ticket (#178).
	import { goto } from '$app/navigation';
	import { page } from '#lib/page.js';
	import { api } from '#lib/api.js';
	import type { ConcertDetail } from '#lib/api.js';
	import { billing, clockAt, countdown, money, others, showDay, showDayLong } from '#lib/concerts.js';
	import { countryName } from '#lib/countries.js';
	import { openArtist } from '#lib/entities.js';
	import { errorText, showError } from '#lib/errors.js';
	import TicketStub from '#lib/components/TicketStub.svelte';

	let c = $state<ConcertDetail | null>(null);
	let error = $state('');
	let deleting = $state(false);
	let adding = $state(false);
	let forward = $state(false);
	let busy = $state(false);
	let said = $state('');
	let order = $state(false);
	let version = $state(0);

	async function load(want: number) {
		try {
			c = await api.concert(want);
			error = '';
			version++;
		} catch (e) {
			c = null;
			error = errorText(e);
		}
	}

	const n = (k: number, one: string) => `${k} ${one}${k === 1 ? '' : 's'}`;
	const weekName = (i: number, show: number) =>
		i === show ? 'the week of the show' : i < show ? `${n(show - i, 'week')} before` : `${n(i - show, 'week')} after`;

	async function addListens() {
		if (!c) return;
		busy = true;
		try {
			const r = await api.concertListens(c.id, forward);
			adding = false;
			said = `${n(r.added, 'song')} added to your history${r.forwarding ? `, ${r.forwarding} on the way to your services` : ''}.`;
			await load(c.id);
		} catch (e) {
			adding = false;
			showError(e);
		}
		busy = false;
	}
	async function remove(listens: 'keep' | 'delete') {
		if (!c) return;
		busy = true;
		try {
			await api.deleteConcert(c.id, listens);
			await goto('/concerts');
		} catch (e) {
			deleting = false;
			showError(e);
		}
		busy = false;
	}
	async function removeTicket() {
		if (!c || !confirm('Remove the ticket file? What you wrote about it stays.')) return;
		try {
			await api.deleteTicket(c.id);
			await load(c.id);
		} catch (e) {
			showError(e);
		}
	}
	function escape(e: KeyboardEvent) {
		if (e.key === 'Escape') deleting = adding = false;
	}
	let id = $derived(Number($page.params.id));
	$effect.pre(() => {
		void [id];
		untrack(() => void load(id));
	});
	let songs = $derived(c?.acts.flatMap((a) => a.songs) ?? []);
	let played = $derived(songs.filter((s) => !s.tape));
	let listens = $derived(played.filter((s) => s.listen_id !== null).length);
	let fresh = $derived(played.length - listens);
	let unknown = $derived(played.filter((s) => s.listen_id === null && !s.in_library).length);
	let where = $derived(c ? [c.venue, c.city, c.country && countryName(c.country)].filter(Boolean).join(', ') : '');
	let with_ = $derived(c ? others(c) : '');
	let line = $derived(c ? [with_, c.kind === 'festival' ? '' : c.title].filter(Boolean).join(' · ') : '');
	let t = $derived(c?.ticket);
	let paid = $derived(t && (t.price_cents != null || t.fees_cents != null) ? (t.price_cents ?? 0) + (t.fees_cents ?? 0) : null);
	/** The listens' own days, as History's filter takes them. */
	let days = $derived(songs.filter((s) => s.listen_id !== null).map((s) => new Date(s.at * 1000).toLocaleDateString('en-CA')).sort());
	let inHistory = $derived(`/history?${new URLSearchParams({ heard: 'live', from: days[0] ?? '', to: days[days.length - 1] ?? '' })}`);
	let most = $derived(Math.max(1, ...(c?.around.weeks ?? [])));
</script>

<svelte:window onkeydown={escape} />
<svelte:head><title>{c ? `${billing(c)}, ${showDay(c.date)}` : 'Concert'} · Tapedeck</title></svelte:head>

{#if error}
	<div class="panel" role="alert" style="padding:40px;text-align:center;"><p>{error}</p><a href="/concerts">Back to concerts</a></div>
{:else if !c}
	<div style="display:flex;justify-content:center;padding:70px;"><div class="spin"></div></div>
{:else}
	<p style="margin:0 0 18px;font-size:13px;"><a href="/concerts">Concerts</a></p>
	<div class="hero">
		<div class="info">
			<p class="when">{showDayLong(c.date)}{c.past ? '' : `, ${countdown(c.date, c.tz)}`}</p>
			<h1 class="h-display">
				{#if c.kind === 'festival' && c.title}{c.title}{:else}<button class="plain" onclick={() => c && openArtist(c.acts[0].name)}>{billing(c)}</button>{/if}
			</h1>
			{#if line}<p class="dim">{line}</p>{/if}
			{#if where}<p><b>{where}</b></p>{/if}
			<div class="tags">
				{#if c.plan === 'missed'}<span class="tag tag-neutral">Missed</span>{:else if c.plan === 'interested'}<span class="tag tag-neutral">Interested</span>{/if}
				{#if listens}<span class="tag tag-concert">{n(listens, 'listen')}</span>{/if}
			</div>
			<div class="tags">
				<a class="btn btn-primary" href={`/concerts/${c.id}/edit`}>Edit concert</a>
				{#if listens}<a class="btn btn-secondary" href={inHistory}>See {listens === 1 ? 'it' : 'them'} in History</a>{/if}
				<button class="btn btn-danger" onclick={() => (deleting = true)}>Delete…</button>
			</div>
		</div>
		<div class="ticket"><TicketStub concert={c} seat={t?.seat ?? null} admit={t?.admit ?? null} /></div>
	</div>

	{#if said}<p class="panel said" role="status">{said}</p>{/if}

	<div class="cols">
		<section class="main">
			<div class="sethead">
				<h2 class="h-display">Setlist</h2>
				{#if played.length}<span class="dim">{n(played.length, 'song')}</span>{/if}
				{#if c.setlistfm_url}<a class="dim" href={c.setlistfm_url} target="_blank" rel="noopener noreferrer">from setlist.fm</a>{/if}
				{#if fresh && c.past && c.plan === 'going'}
					<button class="btn btn-secondary add" onclick={() => { forward = false; adding = true; }}>Add {listens ? `the other ${fresh}` : n(fresh, 'song')} to my history</button>
				{/if}
			</div>
			{#if !songs.length}
				<div class="panel none">
					<p>{c.past ? 'No setlist yet.' : 'The setlist can come after the show.'}</p>
					{#if c.past}<a class="btn btn-secondary" href={`/concerts/${c.id}/edit#setlist`}>Add the setlist</a>{/if}
				</div>
			{/if}
			{#each c.acts as a}
				{#if a.songs.length}
					{#if c.acts.length > 1}<h3>{a.name}</h3>{/if}
					<ol class="panel">
						{#each a.songs as s, i (s.id)}
							{#if s.encore && !a.songs[i - 1]?.encore}<li class="enc">Encore</li>{/if}
							<li class:tape={s.tape}>
								<span class="no">{i + 1}</span>
								<span class="song"><b>{s.title}</b>
									<span>{[s.cover_of && `${s.cover_of} cover`, s.tape && 'from tape', s.album, !s.tape && !s.in_library && 'not in your library'].filter(Boolean).join(' · ')}</span></span>
								{#if s.listen_id !== null}<span class="tag tag-concert">Concert</span>{/if}
								{#if !s.tape}<span class="at" title={s.listen_id === null ? 'Worked out from when they went on and how long the songs are' : undefined}>{s.listen_id === null ? '~' : ''}{clockAt(s.at, c.tz)}</span>{/if}
							</li>
						{/each}
					</ol>
				{/if}
			{/each}
		</section>

		<aside>
			{#if t || c.ticket_type}
				<section class="panel side">
					<h2 class="h-display">Ticket</h2>
					{#if c.ticket_type?.startsWith('image/')}
						<a href={api.ticketUrl(c.id)} target="_blank" rel="noopener"><img src={`${api.ticketUrl(c.id)}?v=${version}`} alt="Your ticket" /></a>
					{:else if c.ticket_type}
						<a class="btn btn-secondary" href={api.ticketUrl(c.id)} target="_blank" rel="noopener">Open the PDF</a>
					{/if}
					<dl>
						{#if paid !== null}<div><dt>Paid</dt><dd>{money(paid, t?.currency)}{#if t?.fees_cents}<small> with {money(t.fees_cents, t.currency)} fees</small>{/if}</dd></div>{/if}
						{#if t?.vendor}<div><dt>From</dt><dd>{t.vendor}</dd></div>{/if}
						{#if t?.bought_on}<div><dt>Bought</dt><dd>{showDay(t.bought_on)}</dd></div>{/if}
						{#if t?.order_ref}<div><dt>Order</dt><dd>{order ? t.order_ref : `••••${t.order_ref.length > 6 ? t.order_ref.slice(-2) : ''}`} <button class="btn-ghost link" aria-pressed={order} onclick={() => (order = !order)}>{order ? 'Hide' : 'Show'}</button></dd></div>{/if}
					</dl>
					{#if c.ticket_type}<button class="btn btn-ghost" onclick={removeTicket}>Remove the file</button>{/if}
				</section>
			{/if}
			{#if c.notes}<section class="panel side"><h2 class="h-display">Notes</h2><p class="notes">{c.notes}</p></section>{/if}
			{#if c.around.weeks.some(Boolean)}
				<section class="panel side">
					<h2 class="h-display">Around the show</h2>
					<p class="dim">Your plays of {c.acts[0].name} each week, concerts left out.</p>
					<div class="bars" role="img" aria-label={`Plays a week: ${c.around.weeks.map((w, i) => `${w} ${weekName(i, c?.around.show ?? 0)}`).join(', ')}`}>
						{#each c.around.weeks as w, i}
							<span class:on={i === c.around.show} title={`${n(w, 'play')}, ${weekName(i, c.around.show)}`} style={`height:${w ? Math.max(6, (w / most) * 100) : 2}%`}></span>
						{/each}
					</div>
					<p class="dim axis"><span>6 weeks before</span><span>7 after</span></p>
				</section>
			{/if}
		</aside>
	</div>

	{#if adding}
		<div class="dialog-backdrop" role="presentation">
			<div class="dialog" role="dialog" aria-modal="true" aria-labelledby="add-t">
				<div class="dialog-title" id="add-t">Add {n(fresh, 'song')} to your history</div>
				<div class="dialog-body">They’re dated to the night, and carry no signal chain, quality or score.</div>
				<label class="fwd"><input type="checkbox" bind:checked={forward} />
					<span>Send them to my connected services too
						<small>Last.fm and the others keep a listen once it’s sent.{unknown ? ` The ${unknown === 1 ? 'one song' : `${unknown} songs`} you don’t have won’t be sent.` : ''} Last.fm refuses anything older than two weeks.</small></span></label>
				<div class="dialog-actions">
					<button class="btn btn-ghost" onclick={() => (adding = false)}>Cancel</button>
					<!-- svelte-ignore a11y_autofocus -->
					<button class="btn btn-primary" autofocus disabled={busy} onclick={addListens}>Add {n(fresh, 'song')}</button>
				</div>
			</div>
		</div>
	{/if}
	{#if deleting}
		<div class="dialog-backdrop" role="presentation">
			<div class="dialog" role="alertdialog" aria-modal="true" aria-labelledby="del-t">
				<div class="dialog-title" id="del-t">Delete this concert?</div>
				<div class="dialog-body">The setlist{c.ticket || c.ticket_type ? ', notes and ticket go' : ' and notes go'} for good.
					{#if listens}Its {n(listens, 'listen')} can stay in your history.{/if}</div>
				<div class="dialog-actions">
					<button class="btn btn-ghost" onclick={() => (deleting = false)}>Cancel</button>
					{#if listens}
						<button class="btn btn-danger" disabled={busy} onclick={() => remove('delete')}>Delete the listens too</button>
						<!-- svelte-ignore a11y_autofocus -->
						<button class="btn btn-primary" autofocus disabled={busy} onclick={() => remove('keep')}>Delete, keep the listens</button>
					{:else}
						<button class="btn btn-danger" disabled={busy} onclick={() => remove('keep')}>Delete</button>
					{/if}
				</div>
			</div>
		</div>
	{/if}
{/if}

<style>
	.hero { display: flex; flex-wrap: wrap; gap: 28px; align-items: center; margin-bottom: 28px; }
	.info { flex: 1 1 340px; min-width: 0; display: grid; gap: 10px; }
	.info p { margin: 0; }
	.when { font-weight: 600; font-size: 14px; }
	h1 { font-size: clamp(32px, 6vw, 50px); line-height: 1.04; overflow-wrap: anywhere; }
	.plain { all: unset; cursor: pointer; }
	.plain:hover { text-decoration: underline; }
	.plain:focus-visible { outline: 2px solid var(--td-accent); outline-offset: 2px; }
	.ticket { flex: 0 1 500px; min-width: min(300px, 100%); }
	.tags { display: flex; gap: 8px; flex-wrap: wrap; }
	.tags:empty { display: none; }
	.btn { text-decoration: none; }
	.dim { color: var(--td-muted); font-size: 14px; }
	.said { padding: 12px 18px; }
	.cols { display: flex; flex-wrap: wrap; gap: 20px; align-items: flex-start; }
	.main { flex: 999 1 460px; min-width: 0; }
	aside { flex: 1 1 270px; display: grid; gap: 16px; }
	.sethead { display: flex; align-items: baseline; gap: 12px; flex-wrap: wrap; margin-bottom: 12px; }
	.add { margin-left: auto; }
	h2 { font-size: 22px; margin: 0; }
	h3 { font-size: 15px; font-weight: 700; margin: 18px 0 8px; }
	.none { padding: 30px; text-align: center; color: var(--td-muted); }
	ol { list-style: none; margin: 0; padding: 0; overflow: hidden; }
	li { display: flex; align-items: center; gap: 14px; padding: 10px 18px; }
	li + li { border-top: 1px solid var(--td-border); }
	.enc { font-size: 13px; font-weight: 700; background: var(--td-surface2); padding-block: 7px; }
	.tape { color: var(--td-muted); }
	.no { width: 20px; font-size: 13px; color: var(--td-muted); font-variant-numeric: tabular-nums; }
	.song { flex: 1; min-width: 0; display: grid; }
	.song span { font-size: 12.5px; color: var(--td-muted); }
	.at { font-size: 13px; color: var(--td-muted); font-variant-numeric: tabular-nums; }
	.side { padding: 18px; display: grid; gap: 12px; justify-items: start; }
	.side p { margin: 0; }
	.side img { max-width: 100%; max-height: 320px; border-radius: 12px; display: block; }
	.side dl { margin: 0; width: 100%; display: grid; gap: 6px; font-size: 14px; }
	.side dl div { display: flex; justify-content: space-between; gap: 12px; }
	.side dl:empty { display: none; }
	dt { color: var(--td-muted); }
	dd { margin: 0; text-align: right; overflow-wrap: anywhere; min-width: 0; }
	small { color: var(--td-muted); }
	.link { border: 0; background: none; font: inherit; font-size: 13px; cursor: pointer; }
	.notes { white-space: pre-wrap; overflow-wrap: anywhere; font-size: 14.5px; }
	.bars { display: flex; align-items: flex-end; gap: 4px; height: 90px; width: 100%; }
	.bars span { flex: 1; background: color-mix(in srgb, var(--td-muted) 45%, transparent); border-radius: 3px 3px 0 0; }
	.bars .on { background: var(--td-accent); }
	.axis { display: flex; justify-content: space-between; width: 100%; font-size: 12px; }
	.fwd { display: flex; gap: 10px; font-size: 14px; cursor: pointer; }
	.fwd input { accent-color: var(--td-accent); width: 17px; height: 17px; flex: none; }
	.fwd small { display: block; }
	.dialog-actions { flex-wrap: wrap; }
</style>
