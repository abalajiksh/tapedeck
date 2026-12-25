<script lang="ts">
	// Log a concert, or change one (#178). A headliner and a date are all it
	// needs; nothing becomes a listen unless the box says so.
	import { goto } from '$app/navigation';
	import { tick, untrack } from 'svelte';
	import { api } from '#lib/api.js';
	import type { ConcertDetail } from '#lib/api.js';
	import { blank, filled, fromSaved, newAct, newSong, toSave, type ActLines } from '#lib/concertform.js';
	import { COUNTRIES } from '#lib/countries.js';
	import { errorText } from '#lib/errors.js';
	import ArtistInput from './ArtistInput.svelte';

	interface Props {
		concert?: ConcertDetail | null;
		/** Whether this instance can read setlist.fm. */
		setlistfm?: boolean;
		importOpen?: boolean;
	}

	let { concert = $bindable(null), setlistfm = false, importOpen = $bindable(false) }: Props = $props();

	const start = untrack(() => (concert ? fromSaved(concert) : blank()));
	let form = $state(start);
	let had = new Map(start.acts.flatMap((a) => a.songs.filter((s) => s.listen).map((s) => [s.id, s.title])));
	let file = $state<File | null>(null);
	let dropping = $state(false);
	let address = $state('');
	let found = $state('');
	let paste = $state<Record<number, string>>({});
	let addListens = $state(false);
	let forward = $state(false);
	let saving = $state(false);
	let error = $state('');
	let asking = $state<string[]>([]);
	const currencies = ['EUR', 'GBP', 'USD', 'CHF', 'INR', 'JPY', 'CAD', 'AUD', 'SEK', 'NOK', 'DKK', 'PLN', 'CZK'];
	let moneys = $derived(currencies.includes(form.currency) ? currencies : [form.currency, ...currencies]);
	const zones = Intl.supportedValuesOf('timeZone');
	let zoneList = $derived(zones.includes(form.tz) ? zones : [form.tz, ...zones]);

	let songs = $derived(form.acts.flatMap((a) => a.songs).filter((s) => s.title.trim() && !s.tape));
	let fresh = $derived(songs.filter((s) => !s.listen).length);
	/** Past by its day; the server has the last word on the hour. */
	let past = $derived(!!form.date && form.date <= new Date().toLocaleDateString('en-CA', { timeZone: form.tz }));
	let canListen = $derived(past && form.plan === 'going' && fresh > 0);

	async function readSetlist() {
		error = found = '';
		try {
			const s = await api.readSetlist(address);
			form = filled(form, s);
			const known = s.songs.filter((x) => x.in_library && !x.tape).length;
			const played = s.songs.filter((x) => !x.tape).length;
			found = played ? `${played} songs, ${known} of them in your library.` : 'That page has no songs yet.';
		} catch (e) {
			error = errorText(e);
		}
	}

	async function addSong(a: ActLines) {
		a.songs = [...a.songs, newSong()];
		await tick();
		document.querySelector<HTMLInputElement>(`[data-act="${a.key}"] li:last-of-type input`)?.focus();
	}
	/** One title a line; numbering from a copied list goes. */
	function addPasted(a: ActLines) {
		const lines = (paste[a.key] ?? '').split('\n').map((l) => l.replace(/^\s*\d{1,2}[.)]\s+/, '').trim()).filter(Boolean);
		a.songs = [...a.songs.filter((s) => s.title.trim()), ...lines.map((l) => newSong(l.slice(0, 300)))];
		paste[a.key] = '';
	}
	function move(a: ActLines, i: number, by: number) {
		const to = i + by;
		if (to < 0 || to >= a.songs.length) return;
		[a.songs[i], a.songs[to]] = [a.songs[to], a.songs[i]];
	}
	function drop(a: ActLines, i: number) {
		a.songs = a.songs.filter((_, n) => n !== i);
	}
	function dropAct(i: number) {
		form.acts = form.acts.filter((_, n) => n !== i);
	}

	function choose(f: File | null | undefined) {
		error = '';
		if (!f) return;
		if (f.size > 10 * 1024 * 1024) error = 'A ticket can be at most 10 MB.';
		else file = f;
	}

	/** Songs taken out may be listens already: only you can say what becomes of those. */
	function submit() {
		error = '';
		if (!form.acts[0]?.name.trim()) return void (error = 'Who played? Add the headliner.');
		if (!form.date) return void (error = 'Which day was it? Add the date.');
		const left = new Set(form.acts.flatMap((a) => a.songs.filter((s) => s.title.trim()).map((s) => s.id)));
		asking = [...had].filter(([id]) => !left.has(id)).map(([, t]) => t);
		if (!asking.length) void save('keep');
	}

	async function save(listens: 'keep' | 'delete') {
		asking = [];
		saving = true;
		let id = concert?.id ?? null;
		try {
			const saved = await api.saveConcert(id, toSave(form), listens);
			id = saved.id;
			// From here on it exists, so trying again changes it instead of
			// adding another.
			concert = saved;
			form = fromSaved(saved);
			had = new Map(form.acts.flatMap((a) => a.songs.filter((s) => s.listen).map((s) => [s.id, s.title])));
			if (file) {
				await api.uploadTicket(id, file);
				file = null;
			}
			if (addListens && canListen) await api.concertListens(id, forward);
			await goto(`/concerts/${id}`);
		} catch (e) {
			error = errorText(e);
		} finally {
			saving = false;
		}
	}
</script>

<form onsubmit={(e) => { e.preventDefault(); submit(); }}>
	{#if setlistfm}
		<details class="panel block" bind:open={importOpen}>
			<summary><h2 class="h-display">Import from setlist.fm</h2></summary>
			<p class="hint">Paste a setlist’s address. It fills in this form; nothing is saved until you say so.</p>
			<div class="line">
				<input class="input" type="url" bind:value={address} aria-label="setlist.fm address" placeholder="https://www.setlist.fm/setlist/…"
					onkeydown={(e) => { if (e.key === 'Enter') { e.preventDefault(); void readSetlist(); } }} />
				<button type="button" class="btn btn-secondary" disabled={!address.trim()} onclick={readSetlist}>Fill in</button>
			</div>
			{#if found}<p class="hint" role="status">{found}</p>{/if}
		</details>
	{/if}

	<section class="panel block">
		<h2 class="h-display">The show</h2>
		<div class="grid">
			<label class="fld">Kind
				<select class="input" bind:value={form.kind}><option value="show">Concert</option><option value="festival">Festival</option></select>
			</label>
			<label class="fld">Are you going?
				<select class="input" bind:value={form.plan}>
					<option value="going">{past ? 'I was there' : 'I’m going'}</option>
					<option value="interested">{past ? 'Not sure yet' : 'Interested'}</option>
					<option value="missed">{past ? 'I missed it' : 'I can’t go'}</option>
				</select>
			</label>
			<label class="fld wide">{form.kind === 'festival' ? 'Festival' : 'Tour'} <input class="input" bind:value={form.title} maxlength="300" /></label>
			<label class="fld">Date <input class="input" type="date" bind:value={form.date} required /></label>
			<label class="fld">Doors <input class="input" type="time" bind:value={form.doors} /></label>
			<label class="fld">Time zone
				<select class="input" bind:value={form.tz}>{#each zoneList as z}<option value={z}>{z.replaceAll('_', ' ')}</option>{/each}</select>
			</label>
			<label class="fld wide">Venue <input class="input" bind:value={form.venue} maxlength="300" /></label>
			<label class="fld">City <input class="input" bind:value={form.city} maxlength="200" /></label>
			<label class="fld">Country
				<select class="input" bind:value={form.country}><option value="">–</option>{#each COUNTRIES as c}<option value={c.code}>{c.name}</option>{/each}</select>
			</label>
		</div>
	</section>

	<section class="panel block" id="setlist">
		<h2 class="h-display">Who played, and what</h2>
		{#each form.acts as act, i (act.key)}
			<fieldset data-act={act.key}>
				<legend>{form.kind === 'festival' ? `Act ${i + 1}` : i === 0 ? 'Headliner' : 'Support'}</legend>
				<div class="line">
					<div style="flex:3 1 220px;"><ArtistInput bind:value={act.name} label={form.kind === 'festival' ? `Act ${i + 1}` : i === 0 ? 'Headliner' : `Support act ${i}`} placeholder="Artist" /></div>
					<label class="starts">On at <input class="input" type="time" bind:value={act.starts} /></label>
					{#if i > 0}<button type="button" class="btn btn-ghost" onclick={() => dropAct(i)} aria-label={`Remove ${act.name || 'this act'}`}>Remove</button>{/if}
				</div>
				{#if act.songs.length}
					<ol>
						{#each act.songs as s, n (s.key)}
							<li>
								<span class="no">{n + 1}</span>
								<input class="input title" bind:value={s.title} aria-label={`Song ${n + 1}`} maxlength="300"
									onkeydown={(e) => { if (e.key === 'Enter') { e.preventDefault(); void addSong(act); } }} />
								<input class="input cover" bind:value={s.cover_of} aria-label={`Song ${n + 1} is a cover of`} placeholder="Cover of…" maxlength="300" />
								<label class="tick"><input type="checkbox" bind:checked={s.encore} /> Encore</label>
								<label class="tick" title="Played from tape, such as an intro. It never becomes a listen."><input type="checkbox" bind:checked={s.tape} /> Tape</label>
								<span class="moves">
									<button type="button" class="mv" disabled={n === 0} onclick={() => move(act, n, -1)} aria-label={`Move song ${n + 1} up`}>↑</button>
									<button type="button" class="mv" disabled={n === act.songs.length - 1} onclick={() => move(act, n, 1)} aria-label={`Move song ${n + 1} down`}>↓</button>
									<button type="button" class="mv" onclick={() => drop(act, n)} aria-label={`Remove song ${n + 1}`}>×</button>
								</span>
							</li>
						{/each}
					</ol>
				{/if}
				<div class="line">
					<button type="button" class="btn btn-secondary" onclick={() => addSong(act)}>Add a song</button>
					<details class="paste">
						<summary>Paste a list</summary>
						<textarea class="input area" rows="5" bind:value={paste[act.key]} aria-label="Songs, one a line" placeholder="One song a line"></textarea>
						<button type="button" class="btn btn-secondary" disabled={!paste[act.key]?.trim()} onclick={() => addPasted(act)}>Add these</button>
					</details>
				</div>
			</fieldset>
		{/each}
		<div><button type="button" class="btn btn-ghost" onclick={() => (form.acts = [...form.acts, newAct()])}>{form.kind === 'festival' ? 'Add another act' : 'Add a support act'}</button></div>
	</section>

	<section class="panel block">
		<h2 class="h-display">Ticket</h2>
		<label class="dropzone" class:over={dropping}
			ondragover={(e) => { e.preventDefault(); dropping = true; }} ondragleave={() => (dropping = false)}
			ondrop={(e) => { e.preventDefault(); dropping = false; choose(e.dataTransfer?.files[0]); }}>
			<b>{file ? file.name : concert?.ticket_type ? 'Replace the saved ticket' : 'Drop a ticket scan or PDF, or choose one'}</b>
			<span>PNG, JPEG, WebP or PDF, up to 10 MB. It stays on this server and only you can open it. A photo’s location is removed.</span>
			<input type="file" accept="image/png,image/jpeg,image/webp,application/pdf" onchange={(e) => choose(e.currentTarget.files?.[0])} />
		</label>
		<div class="grid">
			<label class="fld">Price <input class="input" inputmode="decimal" bind:value={form.price} /></label>
			<label class="fld">Fees <input class="input" inputmode="decimal" bind:value={form.fees} /></label>
			<label class="fld">Currency <select class="input" bind:value={form.currency}>{#each moneys as c}<option>{c}</option>{/each}</select></label>
			<label class="fld">Bought from <input class="input" bind:value={form.vendor} maxlength="200" /></label>
			<label class="fld">Bought on <input class="input" type="date" bind:value={form.bought_on} /></label>
			<label class="fld">Order number <input class="input" bind:value={form.order_ref} maxlength="200" autocomplete="off" /></label>
			<label class="fld">Seat or area <input class="input" bind:value={form.seat} maxlength="200" /></label>
			<label class="fld">Admits <input class="input" type="number" min="1" max="99" value={form.admit} oninput={(e) => (form.admit = e.currentTarget.value)} /></label>
		</div>
	</section>

	<section class="panel block">
		<label class="fld"><h2 class="h-display">Notes</h2><textarea class="input area" rows="4" bind:value={form.notes} aria-label="Notes" maxlength="20000"></textarea></label>
	</section>

	{#if canListen}
		<section class="panel block">
			<label class="tick big"><input type="checkbox" bind:checked={addListens} />
				<span>Add {fresh} {fresh === 1 ? 'song' : 'songs'} to my history
					<small>As concert listens, without a signal chain, quality or score.</small></span></label>
			{#if addListens}
				<label class="tick big"><input type="checkbox" bind:checked={forward} />
					<span>Send them to my connected services too
						<small>Last.fm and the others keep a listen once it’s sent. Songs you don’t have are never sent, and Last.fm refuses anything older than two weeks.</small></span></label>
			{/if}
		</section>
	{/if}

	{#if error}<p class="bad" role="alert">{error}</p>{/if}
	<div class="line">
		<button class="btn btn-primary" disabled={saving}>{saving ? 'Saving…' : concert ? 'Save changes' : 'Save concert'}</button>
		<a class="btn btn-ghost" href={concert ? `/concerts/${concert.id}` : '/concerts'}>Cancel</a>
	</div>
</form>

{#if asking.length}
	<div class="dialog-backdrop" role="presentation">
		<div class="dialog" role="alertdialog" aria-modal="true" aria-labelledby="ask-t">
			<div class="dialog-title" id="ask-t">{asking.length === 1 ? 'One song you took out is a listen' : `${asking.length} songs you took out are listens`}</div>
			<div class="dialog-body">{asking.slice(0, 4).join(', ')}{asking.length > 4 ? ` and ${asking.length - 4} more` : ''}. Keep {asking.length === 1 ? 'it' : 'them'} in your history?</div>
			<div class="dialog-actions">
				<button class="btn btn-ghost" onclick={() => (asking = [])}>Cancel</button>
				<button class="btn btn-danger" onclick={() => save('delete')}>Delete {asking.length === 1 ? 'it' : 'them'}</button>
				<!-- svelte-ignore a11y_autofocus -->
				<button class="btn btn-primary" autofocus onclick={() => save('keep')}>Keep {asking.length === 1 ? 'it' : 'them'}</button>
			</div>
		</div>
	</div>
{/if}

<style>
	form { display: grid; gap: 16px; max-width: 900px; }
	.block { padding: 22px; display: grid; gap: 16px; }
	details.block { display: block; }
	details.block > :not(summary) { margin-top: 14px; }
	h2 { font-size: 22px; margin: 0; }
	summary { cursor: pointer; }
	summary h2 { display: inline; }
	.hint { margin: 0; font-size: 13px; color: var(--td-muted); }
	.grid { display: grid; grid-template-columns: repeat(auto-fill, minmax(170px, 1fr)); gap: 14px; }
	.fld { font-size: 12.5px; color: var(--td-muted); display: grid; gap: 5px; align-content: start; min-width: 0; }
	.fld h2 { color: var(--td-text); }
	.wide { grid-column: span 2; }
	.line { display: flex; gap: 12px; flex-wrap: wrap; align-items: center; }
	.line > .input { flex: 1 1 240px; width: auto; }
	.btn { text-decoration: none; }
	fieldset { border: 0; border-top: 1px solid var(--td-border); margin: 0; padding: 14px 0 0; display: grid; gap: 12px; min-width: 0; }
	legend { font-weight: 700; font-size: 14px; padding: 0 8px 0 0; }
	.starts { display: flex; align-items: center; gap: 8px; font-size: 13px; color: var(--td-muted); white-space: nowrap; }
	ol { list-style: none; margin: 0; padding: 0; display: grid; gap: 8px; }
	li { display: flex; align-items: center; gap: 10px; flex-wrap: wrap; }
	.no { width: 22px; text-align: right; font-size: 13px; color: var(--td-muted); font-variant-numeric: tabular-nums; }
	.title { flex: 3 1 180px; width: auto; }
	.cover { flex: 2 1 130px; width: auto; }
	.tick { display: inline-flex; align-items: center; gap: 6px; font-size: 13px; cursor: pointer; }
	.tick input { accent-color: var(--td-accent); width: 16px; height: 16px; flex: none; }
	.big { align-items: flex-start; gap: 10px; font-size: 15px; font-weight: 600; }
	.big small { display: block; font-weight: 400; font-size: 13px; color: var(--td-muted); max-width: 62ch; }
	.moves { display: inline-flex; }
	.mv { border: 0; background: transparent; color: var(--td-muted); font: inherit; min-width: 28px; min-height: 28px; cursor: pointer; border-radius: 8px; }
	.mv:hover:not(:disabled) { color: var(--td-text); background: var(--td-surface2); }
	.mv:disabled { opacity: .3; cursor: default; }
	.paste { font-size: 13px; flex: 1 1 200px; }
	.paste[open] { display: grid; gap: 8px; flex-basis: 100%; }
	.paste .btn { justify-self: start; margin-top: 8px; }
	.area { border-radius: 16px; padding: 10px 14px; resize: vertical; }
	.dropzone { position: relative; display: grid; gap: 4px; justify-items: center; text-align: center; padding: 26px 18px; cursor: pointer;
		border: 2px dashed color-mix(in srgb, var(--td-muted) 45%, transparent); border-radius: 18px; background: var(--td-surface2); }
	.dropzone span { font-size: 13px; color: var(--td-muted); max-width: 56ch; }
	.dropzone.over, .dropzone:focus-within { border-color: var(--td-accent); }
	.dropzone input { position: absolute; inset: 0; opacity: 0; cursor: pointer; }
	.bad { margin: 0; color: var(--td-bad-fg); font-weight: 600; }
	@media (max-width: 480px) { .wide { grid-column: auto; } .block { padding: 18px; } }
</style>
