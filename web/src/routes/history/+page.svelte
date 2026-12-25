<script lang="ts">
	import { HEARD_ON, heardOn, heardParam } from '#lib/medium.js';
	import { goto } from '$app/navigation';
	import { onMount, onDestroy } from 'svelte';
	import { lifetime } from '#lib/lifetime.js';
	import { syncUrl } from '#lib/url.js';
	import { api, lyricKey } from '#lib/api.js';
	import { ApiError } from '#lib/errors.js';
	import type { HistoryFacets, HistoryFilter, Scrobble, SignalChain , ChainVariant } from '#lib/api.js';
	import ScrobbleRow from '#lib/components/ScrobbleRow.svelte';
	import { variantLabel } from '#lib/components/chains/format.js';
	import InspectListen from '#lib/components/InspectListen.svelte';
	import { loadLoves, lovedKeys, isLoved, toggleLove } from '#lib/loves.js';
	import SessionCard from '#lib/components/SessionCard.svelte';
	import ToTop from '#lib/components/ToTop.svelte';
	import Pager from '#lib/components/Pager.svelte';
	import type { Session } from '#lib/api.js';

	let scrobbles = $state<Scrobble[]>([]);
	let chains = $state<SignalChain[]>([]);
	/** Chain variants, so a sitting can name which setup it was. */
	let variants = $state<ChainVariant[]>([]);
	let filter = $state('');
	let loading = $state(true);
	// Numbered pages kept in the URL, so a reload or Back lands where you were.
	// shortcut: offset paging drifts by however many listens arrive while you
	// read page 2+; keyset on (timestamp, id) if that ever bites.
	let page = $state(1);
	let total = $state(0);
	// 25, 50 or 100 a page, kept in the URL as `per` (#155).
	const PER_PAGE = [25, 50, 100] as const;
	let PAGE = $state(50);
	// The source and date filters behind "More filters". Dates are the
	// date inputs' own YYYY-MM-DD, read in the browser's zone.
	let more = $state(false);
	let fromDate = $state('');
	let toDate = $state('');
	let fService = $state('');
	let fPlayer = $state('');
	let fHeard = $state('');
	let fClient = $state('');
	let facets = $state<HistoryFacets | null>(null);
	// "All N matching" instead of the ticked rows.
	let allMatching = $state(false);
	let bulkNotice = $state('');
	let jumpDate = $state('');

	// ── Sessions ──
	// A calendar day is an arbitrary boundary for listening; a session is the
	// thing you actually did. Grouping is *stored*, not recomputed here, because
	// merges and splits are decisions no heuristic can re-derive.
	let groupBy = $state<'day' | 'session'>('day');
	let sessions = $state<Session[]>([]);
	let sessionsLoading = $state(false);
	let sessPage = $state(1);
	let sessTotal = $state(0);
	const SESS_PAGE = 30;
	let mergeMode = $state(false);
	let mergePick = $state(new Set<number>());
	let merging = $state(false);

	// Sessions are grouped in the background (#102). While some hours of
	// history still wait, the list says so and looks again on its own — a few
	// seconds after a burst of listens, longer after a change of gap.
	let settling = $state(false);
	let waitingHours = $state(0);
	let settleTimer: ReturnType<typeof setTimeout> | undefined;
	let settleLooks = 0;
	let sessAsked = 0;
	async function loadSessions(again = false) {
		if (!again) settleLooks = 0;
		sessionsLoading = true;
		const mine = ++sessAsked;
		try {
			const res = await api.getSessions(SESS_PAGE, (sessPage - 1) * SESS_PAGE);
			if (mine !== sessAsked) return;
			sessions = res.sessions;
			sessTotal = res.total;
			settling = res.settling;
			waitingHours = res.waiting_hours;
		} catch (e) { console.warn('sessions', e); }
		if (mine !== sessAsked) return;
		sessionsLoading = false;
		clearTimeout(settleTimer);
		if (settling && groupBy === 'session' && settleLooks < 40) {
			settleLooks += 1;
			settleTimer = setTimeout(() => loadSessions(true), settleLooks < 5 ? 2000 : 6000);
		}
	}
	onDestroy(() => clearTimeout(settleTimer));

	function setGroupBy(g: 'day' | 'session') {
		groupBy = g;
		if (g === 'session' && !sessions.length) loadSessions();
		if (g === 'day') exitMerge();
		syncPlace();
	}

	/** Write the view, scope and page into the address bar. */
	function syncPlace() {
		const q = new URLSearchParams();
		if (scope.artist) q.set('artist', scope.artist);
		if (scope.album) q.set('album', scope.album);
		if (scope.track) q.set('track', scope.track);
		if (filter.trim()) q.set('q', filter.trim());
		if (fromDate) q.set('from', fromDate);
		if (toDate) q.set('to', toDate);
		if (fService) q.set('service', fService);
		if (fPlayer) q.set('player', fPlayer);
		if (fHeard) q.set('heard', fHeard);
		if (fClient) q.set('client', fClient);
		if (PAGE !== 50) q.set('per', String(PAGE));
		if (groupBy === 'session') {
			q.set('view', 'session');
			if (sessPage > 1) q.set('page', String(sessPage));
		} else if (page > 1) q.set('page', String(page));
		const qs = q.toString();
		syncUrl(`/history${qs ? '?' + qs : ''}`);
	}

	// Selections and merge picks are sets of ids, so they survive a page turn.
	function goPage(p: number) {
		page = p;
		syncPlace();
		void load();
		window.scrollTo({ top: 0 });
	}
	function goSessPage(p: number) {
		sessPage = p;
		syncPlace();
		void loadSessions();
		window.scrollTo({ top: 0 });
	}

	/** The page holding the last listen on or before that day: count what's
	 *  newer under the same filters, and that count *is* the offset. */
	async function jumpTo() {
		if (!jumpDate) return;
		const end = new Date(jumpDate + 'T00:00:00');
		end.setDate(end.getDate() + 1);
		try {
			const f = filters();
			const after = Math.max(Math.floor(end.getTime() / 1000), f.after ?? 0);
			const newer = (await api.getScrobbles({ ...f, limit: 1, after })).total;
			goPage(Math.floor(newer / PAGE) + 1);
		} catch (e) { console.warn('jump', e); }
	}

	function toggleMergePick(sess: Session) {
		if (mergePick.has(sess.id)) mergePick.delete(sess.id);
		else mergePick.add(sess.id);
		mergePick = new Set(mergePick);
	}
	function exitMerge() { mergeMode = false; mergePick = new Set(); }

	async function applyMerge() {
		if (mergePick.size < 2) return;
		// A session is contiguous, so anything between the picked ones folds
		// in too. Say so before it happens, naming what this page can see.
		const picked = sessions.filter((x) => mergePick.has(x.id));
		if (picked.length === mergePick.size) {
			const from = Math.min(...picked.map((x) => x.started_at));
			const to = Math.max(...picked.map((x) => x.started_at));
			const between = sessions.filter((x) => !mergePick.has(x.id) && x.started_at > from && x.started_at < to);
			if (between.length && !confirm(
				`${between.length} other session${between.length === 1 ? ' lies' : 's lie'} between the ones you picked. ` +
				'A session is one stretch of time, so ' + (between.length === 1 ? 'it' : 'they') + ' will be merged in too. Merge?'
			)) return;
		}
		merging = true;
		try {
			await api.mergeSessions([...mergePick]);
			exitMerge();
			await loadSessions();
		} catch (e) { alert('Merge failed: ' + String(e).replace(/^API \d+: /, '')); }
		merging = false;
	}

	// Search results link here with ?artist= / ?album= / ?track=, so a result
	// opens the actual listens rather than a dead end.
	let scope = $state<{ artist?: string; album?: string; track?: string }>({});

	function clearScope() {
		scope = {};
		load(true);
	}

	// row menu + dialogs
	let menuFor = $state<Scrobble | null>(null);
	// Anchored to the ⋯ button; opens upward in the lower half so it stays on screen.
	let menuPos = $state('');
	function openMenu(d: { scrobble: Scrobble; rect: DOMRect }) {
		const r = d.rect;
		const v = r.bottom > window.innerHeight / 2 ? `bottom:${window.innerHeight - r.top}px` : `top:${r.bottom}px`;
		menuPos = `${v};right:${window.innerWidth - r.right}px;`;
		menuFor = d.scrobble;
	}
	let inspecting = $state<Scrobble | null>(null);
	let editing = $state<Scrobble | null>(null);
	let edit = $state({ title: '', artist: '', album: '', mbid_recording: '', signal_chain_id: 0, chain_variant_id: 0, format_type: '' });
	let confirmDelete = $state<Scrobble | null>(null);
	let saving = $state(false);

	// bulk selection
	let selectMode = $state(false);
	let selected = $state(new Set<number>());
	let bulkChain = $state('');
	let bulkCompany = $state('');
	// null = everything. The third state is load-bearing: an unmarked listen is
	// unmarked, not proven solitary, so "everything" cannot be spelled as
	// "solo + social".
	let socialFilter = $state<boolean | null>(null);
	/** Which setup of that chain. A variant belongs to exactly one chain, so
	 *  this resets whenever the chain does. */
	let bulkVariant = $state('');

	function toggleSelect(s: Scrobble) {
		// Every matching listen is ticked while "all matching" stands; unticking
		// one goes back to ticked rows, this page's all ticked but that one (#173).
		if (allMatching) {
			allMatching = false;
			selected = new Set(scrobbles.map((r) => r.id));
		}
		if (selected.has(s.id)) selected.delete(s.id);
		else selected.add(s.id);
		selected = new Set(selected);
	}
	function exitSelect() {
		selectMode = false;
		selected = new Set();
		bulkChain = '';
		bulkVariant = '';
		bulkCompany = '';
		shiftAmount = '';
		shiftDir = -1;
		timeNotice = '';
	}

	/**
	 * Mark the selected listens as heard in company.
	 *
	 * Its own action rather than a field on the chain Apply, and that is not
	 * fussiness: the chain picker's empty option *means* "clear the chain", so
	 * one Apply covering both fields could not tell "leave the company alone"
	 * from "unmark it". That is the same absent-versus-null distinction the
	 * endpoint refuses to guess at, appearing in the UI.
	 */
	async function applyBulkCompany(clear = false) {
		if (!selected.size) return;
		const who = clear ? null : bulkCompany.trim();
		if (!clear && !who) return;
		saving = true;
		try {
			await api.bulkSetCompany([...selected], who);
			scrobbles = scrobbles.map((s) =>
				selected.has(s.id) ? { ...s, company: who } : s
			);
			exitSelect();
		} catch (e) {
			alert('Could not save that: ' + e);
		}
		saving = false;
	}

	// ── Moving listens in time ───────────────────────────────────────────
	//
	// **An offset over a selection, not an absolute time**, and that is the
	// shape of the actual failure rather than a limitation. A timestamp is
	// almost never wrong on its own: a clock was out by an hour, an evening was
	// reconstructed from times laid out by arithmetic, or a capture arrived
	// carrying somebody else's clock. Every one of those moves a *run* by a
	// *constant*, and a constant cannot scramble an ordering the way a set of
	// hand-typed times can.
	//
	// Where the play has not been accepted out of a sitting yet, the capture's
	// own re-time is the cheaper place to do it — nothing is in a history
	// there, so none of the consequences below apply.
	let shiftAmount = $state('');
	/** -1 earlier, +1 later. Two buttons rather than a minus sign somebody has
	 *  to remember to type, and a direction the control states out loud. */
	let shiftDir = $state<-1 | 1>(-1);
	let timeNotice = $state('');

	/** "1h30", "90m", "45", "2h" — minutes unless it says otherwise. */
	function parseShift(raw: string): number | null {
		const t = raw.trim().toLowerCase();
		if (!t) return null;
		const m = t.match(/^(?:(\d+)\s*h)?\s*(?:(\d+)\s*m?)?$/);
		if (!m || (!m[1] && !m[2])) return null;
		const secs = (Number(m[1] ?? 0) * 60 + Number(m[2] ?? 0)) * 60;
		return secs > 0 ? secs : null;
	}

	async function applyShift() {
		if (!selected.size || !shiftSecs) return;
		const offset = shiftSecs * shiftDir;
		saving = true;
		try {
			const r = await api.shiftListenTimes([...selected], offset);
			// Everything it could not reach is said out loud. A correction
			// somebody believes went further than it did is worse than one they
			// know the edges of.
			const bits = [`${r.moved} moved`];
			if (r.moved < selected.size)
				bits.push(
					`${selected.size - r.moved} left alone — moving them would have landed on another play of the same track`
				);
			if (r.already_forwarded)
				bits.push(
					`${r.already_forwarded} had already gone to Last.fm or ListenBrainz, and neither can be edited — their copy keeps the old time`
				);
			timeNotice = bits.join('. ') + '.';
			// A full reload rather than patching the rows in place: moving a
			// listen can reorder the list and change which day it falls under,
			// so the page's own grouping has to be rebuilt from the answer.
			selected = new Set();
			await load();
		} catch (e) {
			timeNotice = 'Could not move those: ' + e;
		}
		saving = false;
	}

	async function applyBulkChain() {
		if (!selected.size && !allMatching) return;
		const cid = bulkChain ? Number(bulkChain) : null;
		const vid = cid && bulkVariant ? Number(bulkVariant) : null;
		saving = true;
		try {
			if (allMatching) {
				const name = cid ? chainsById[cid]?.name ?? 'that chain' : 'no chain';
				if (!confirm(`File all ${total.toLocaleString()} matching listens under ${name}?`)) { saving = false; return; }
				const r = await api.bulkSetChainMatching(filters(), total, cid, vid);
				bulkNotice = `${r.updated.toLocaleString()} listens filed under ${name}.`;
				allMatching = false;
				exitSelect();
				await load();
				saving = false;
				return;
			}
			await api.bulkSetChain([...selected], cid, vid);
			const chain = cid; // scrobbles carry chain_id
			scrobbles = scrobbles.map((s) =>
				selected.has(s.id) ? { ...s, chain_id: chain, chain_variant_id: vid } : s
			);
			exitSelect();
		} catch (e) { alert('Bulk update failed: ' + e); }
		saving = false;
	}

	function dayLabel(ts: number): string {
		const d = new Date(ts * 1000);
		const today = new Date(); today.setHours(0, 0, 0, 0);
		const yst = new Date(today); yst.setDate(yst.getDate() - 1);
		const day = new Date(d); day.setHours(0, 0, 0, 0);
		if (day.getTime() === today.getTime()) return 'Today';
		if (day.getTime() === yst.getTime()) return 'Yesterday';
		return d.toLocaleDateString('en-GB', { weekday: 'short', day: 'numeric', month: 'short' });
	}

	function groupByDay(list: Scrobble[]): { label: string; items: Scrobble[] }[] {
		const out: { label: string; items: Scrobble[] }[] = [];
		for (const s of list) {
			const label = dayLabel(s.timestamp);
			const last = out[out.length - 1];
			if (last && last.label === label) last.items.push(s);
			else out.push({ label, items: [s] });
		}
		return out;
	}

	/** A date input's day, as Unix seconds at its start (or its end). */
	function daySecs(d: string, end = false): number | undefined {
		if (!d) return undefined;
		const t = new Date(d + 'T00:00:00');
		if (end) t.setDate(t.getDate() + 1);
		return Math.floor(t.getTime() / 1000) - (end ? 1 : 0);
	}

	function filters(): HistoryFilter {
		return {
			// The box searches titles, releases and everyone credited; a scope
			// from search narrows by artist, album or track exactly as before.
			q: filter.trim() || undefined,
			artist: scope.artist,
			album: scope.album,
			track: scope.track,
			social: socialFilter ?? undefined,
			after: daySecs(fromDate),
			before: daySecs(toDate, true),
			music_service: fService || undefined,
			media_player: fPlayer || undefined,
			...heardOn(fHeard),
			submission_client: fClient || undefined
		};
	}

	function clearMore() {
		fromDate = toDate = fService = fPlayer = fHeard = fClient = '';
		void load(true);
	}
	async function openMore() {
		more = !more;
		if (more && !facets) {
			try { facets = await api.historyFacets(); } catch { /* the selects stay empty */ }
		}
	}
	function setPer(n: number) {
		PAGE = n;
		void load(true);
	}

	/** `reset` is a filter change: back to page 1, since the old page number
	 *  means nothing under a different filter. */
	/** The newest request. An answer to an earlier one is dropped: the first page
	 *  arriving after the one jumped to would replace it. */
	let asked = 0;
	async function load(reset = false) {
		if (reset) { page = 1; syncPlace(); }
		loading = true;
		const mine = ++asked;
		try {
			const res = await api.getScrobbles({ ...filters(), limit: PAGE, offset: (page - 1) * PAGE });
			if (mine !== asked) return;
			scrobbles = res.scrobbles;
			total = res.total;
			// Past the end (a stale URL, or deletes): land on the last real page.
			if (!scrobbles.length && total && page > 1) {
				loading = false;
				return goPage(Math.ceil(total / PAGE));
			}
		} catch (e) { console.warn('history', e); }
		if (mine === asked) loading = false;
	}

	// Decks this person is patched with, so a sitting can be handed over. Loaded
	// once for the page rather than per card, and a failure simply hides the
	// button — being unable to reach the Patch endpoints is not a reason for the
	// History page to show an error.
	let peers = $state<{ username: string; display_name: string | null }[]>([]);
	async function loadPeers() {
		try {
			const d = await api.getPatchDecks();
			const out = new Map<string, { username: string; display_name: string | null }>();
			for (const p of [...d.following, ...d.followers]) {
				if (p.state === 'accepted')
					out.set(p.username, { username: p.username, display_name: p.display_name });
			}
			peers = [...out.values()].sort((a, b) =>
				(a.display_name || a.username).localeCompare(b.display_name || b.username)
			);
		} catch {
			/* no button, which is the right outcome when there is nobody */
		}
	}

	function setSocial(v: boolean | null) {
		socialFilter = v;
		void load(true);
	}

	let filterTimer: ReturnType<typeof setTimeout>;
	function onFilter() {
		clearTimeout(filterTimer);
		filterTimer = setTimeout(() => load(true), 300);
	}

	// ── Keeping up with what's playing ──
	// This page used to load once and never again, so leaving it open through an
	// album meant watching a list that had stopped being the history. Only page
	// 1 follows along: on an older page new listens would shuffle rows under
	// the reader, so it stays put and the total catches up on the next turn.
	const REFRESH_MS = 20_000;
	// Ends with the page, however long the loads before it take (#75).
	const life = lifetime();
	const onWake = () => { if (!document.hidden) refreshHead(); };

	async function refreshHead() {
		if (refreshPaused || loading || (typeof document !== 'undefined' && document.hidden)) return;
		if (groupBy === 'day' ? page !== 1 : sessPage !== 1) return;
		try {
			const res = await api.getScrobbles({ ...filters(), limit: PAGE, offset: 0 });
			const known = new Set(scrobbles.map((s) => s.id));
			if (!res.scrobbles.some((s) => !known.has(s.id))) return;
			// Replaced, not merged: page 1 is a fixed window, and the server's
			// order is the one groupByDay needs.
			scrobbles = res.scrobbles;
			total = res.total;
			if (groupBy === 'session') loadSessions();
		} catch {
			// Same call the deck poll makes: a failed refresh leaves what's on
			// screen alone rather than flickering it, and the next tick corrects.
		}
	}

	/** Open the lyric reader for a listen.
	 *
	 *  Offered on every listen rather than only where lyrics are held: knowing
	 *  which have them was, at first, a lookup per row — so the item was offered
	 *  on every listen and the reader's own empty state explained itself.
	 *
	 *  It is gated now, for **one** request per page: `/api/v1/lyrics/keys`
	 *  returns the whole set at once and a row's key is derived here, which is
	 *  exactly the shape `/loves/keys` and `loveKey` already have. The standing
	 *  trap comes with it — `lyricKey` must stay in step with the server's fold
	 *  or the item quietly stops appearing on rows that do have words, and
	 *  nothing errors.
	 *
	 *  A failed fetch leaves the set empty, and an empty set means *offer it
	 *  everywhere* rather than nowhere: the reader explains itself, and a menu
	 *  item missing because a request failed is the worse of the two. */
	let lyricKeys = new Set<string>();

	async function loadLyricKeys() {
		try {
			lyricKeys = new Set((await api.lyricKeys()).keys);
		} catch {
			lyricKeys = new Set();
		}
	}

	function hasWords(s: Scrobble): boolean {
		return lyricKeys.size === 0 || lyricKeys.has(lyricKey(s.artist, s.title));
	}

	function readWords(s: Scrobble) {
		menuFor = null;
		const q = new URLSearchParams({ artist: s.artist, title: s.title });
		if (s.album) q.set('album', s.album);
		goto(`/lyrics?${q}`);
	}

	/** The server's word that the recording MBID is another song (a 409). */
	let editMismatch = $state('');

	function openEdit(s: Scrobble) {
		menuFor = null;
		editMismatch = '';
		editing = s;
		edit = {
			title: s.title, artist: s.artist, album: s.album ?? '',
			mbid_recording: s.mbid_recording ?? '',
			signal_chain_id: s.chain_id ?? 0, chain_variant_id: s.chain_variant_id ?? 0,
			format_type: s.format_type ?? ''
		};
	}

	async function saveEdit(confirmMismatch = false) {
		if (!editing) return;
		saving = true;
		editMismatch = '';
		try {
			const changes: Record<string, unknown> = {
				title: edit.title, artist: edit.artist, album: edit.album,
				mbid_recording: edit.mbid_recording, format_type: edit.format_type
			};
			if (edit.signal_chain_id) {
				changes.signal_chain_id = edit.signal_chain_id;
				// Sent alongside, never on its own: the server rewrites the setup
				// whenever the chain is set, so leaving it out here is how you say
				// "no particular setup" rather than "leave it".
				if (edit.chain_variant_id) changes.chain_variant_id = edit.chain_variant_id;
			}
			if (confirmMismatch) changes.confirm_mismatch = true;
			const updated = await api.patchScrobble(editing.id, changes);
			scrobbles = scrobbles.map((x) => (x.id === updated.id ? updated : x));
			editing = null;
		} catch (e) {
			// The recording MBID is another song by MusicBrainz's account: say
			// which, and let the person keep it if they know better (#110).
			if (e instanceof ApiError && e.status === 409) editMismatch = e.reason;
			else alert('Failed to save: ' + e);
		}
		saving = false;
	}

	async function doDelete(s: Scrobble) {
		try {
			await api.deleteScrobble(s.id);
			scrobbles = scrobbles.filter((x) => x.id !== s.id);
			total -= 1;
		} catch (e) { alert('Failed to delete: ' + e); }
		confirmDelete = null;
		menuFor = null;
	}

	onMount(async () => {
		const q = new URLSearchParams(window.location.search);
		scope = {
			artist: q.get('artist') ?? undefined,
			album: q.get('album') ?? undefined,
			track: q.get('track') ?? undefined
		};
		filter = q.get('q') ?? '';
		fromDate = q.get('from') ?? '';
		toDate = q.get('to') ?? '';
		fService = q.get('service') ?? '';
		fPlayer = q.get('player') ?? '';
		fHeard = heardParam(q.get('heard'));
		fClient = q.get('client') ?? '';
		const per = Number(q.get('per'));
		if ((PER_PAGE as readonly number[]).includes(per)) PAGE = per;
		// Not `moreCount`: reactive statements have not run yet inside onMount.
		more = [fromDate, toDate, fService, fPlayer, fHeard, fClient].some(Boolean);
		if (more) api.historyFacets().then((f) => (facets = f)).catch(() => {});
		const p = Math.max(1, Number(q.get('page')) || 1);
		if (q.get('view') === 'session') {
			groupBy = 'session';
			sessPage = p;
			void loadSessions();
		} else page = p;
		loadLoves();
		// One request for the whole set, the way loves are loaded. Not awaited:
		// the menu item is offered everywhere until it arrives, which is the
		// safe direction — see `hasWords`.
		void loadLyricKeys();
		try { chains = (await api.getChains()).chains; } catch { /* optional */ }
		// Optional in the same way: an instance with no variants simply shows no
		// variant picker on a session card.
		try { variants = (await api.getVariants()).variants; } catch { /* optional */ }
		void loadPeers();
		await load();

		// Not a `return` out of this `onMount`: it is `async`, so Svelte gets a
		// Promise and no teardown. `life` ends these with the page, and starts
		// none if the page was already left while the loads above were out.
		life.every(refreshHead, REFRESH_MS);
		// Coming back to the tab is the moment the list is most obviously stale,
		// and the interval skipped its ticks while it was hidden anyway — a
		// backgrounded tab must not poll for an hour.
		life.on(document, 'visibilitychange', onWake);
		life.on(window, 'focus', onWake);
	});
	// Keyed by id for the row glyph — a listen carries a chain_id, not a chain.
	let chainsById = $derived(Object.fromEntries(chains.map((c) => [c.id, { name: c.name, icon: c.icon }])));
	let moreCount = $derived([fromDate, toDate, fService, fPlayer, fHeard, fClient].filter(Boolean).length);
	let mergeCount = $derived(mergePick.size);
	let scopeLabel = $derived(scope.track ?? scope.album ?? scope.artist ?? '');
	let selectedCount = $derived(selected.size);
	let shiftSecs = $derived(parseShift(shiftAmount));
	/** A variant belongs to exactly one chain, so each picker offers only that
	 *  chain's — and clears itself when the chain changes underneath it. */
	let bulkVariants = $derived(variants.filter((v) => v.chain_id === Number(bulkChain)));
	$effect.pre(() => {
		if (bulkChain !== undefined && !bulkVariants.some((v) => String(v.id) === bulkVariant))
			bulkVariant = '';
	});
	let editVariants = $derived(variants.filter((v) => v.chain_id === edit.signal_chain_id));
	$effect.pre(() => {
		if (!editVariants.some((v) => v.id === edit.chain_variant_id)) edit.chain_variant_id = 0;
	});
	let groups = $derived(groupByDay(scrobbles));
	/** Refreshing under an open dialog or a half-finished bulk edit moves the
	 *  thing being acted on. None of these last long, and the next tick catches
	 *  up the moment they're closed. */
	let refreshPaused =
		$derived(selectMode || mergeMode || !!editing || !!confirmDelete || !!inspecting || !!menuFor);
</script>

<svelte:head><title>History — Tapedeck</title></svelte:head>

<div style="display:flex;align-items:flex-end;justify-content:space-between;gap:16px;margin-bottom:24px;flex-wrap:wrap;">
	<div>
		<h1 class="h-display" style="font-size:38px;">History</h1>
		<p style="margin:6px 0 0;color:var(--td-muted);font-size:15px;">Every side you've ever pressed play on.</p>
	</div>
	<div style="display:flex;gap:10px;align-items:center;flex-wrap:wrap;">
		<div style="display:inline-flex;background:var(--td-sidebar);border-radius:999px;padding:3px;gap:2px;">
			<button class="seg-btn" class:on={groupBy === 'day'} onclick={() => setGroupBy('day')}>By day</button>
			<button class="seg-btn" class:on={groupBy === 'session'} onclick={() => setGroupBy('session')}>By session</button>
		</div>
		{#if groupBy === 'session'}
			{#if mergeMode}
				<button class="btn btn-secondary" onclick={exitMerge}>Done</button>
			{:else}
				<button class="btn btn-secondary" onclick={() => (mergeMode = true)}>Merge…</button>
				<a class="btn btn-ghost" href="/sessions" style="text-decoration:none;">Overview</a>
			{/if}
		{:else if selectMode}
			<button class="btn btn-secondary" onclick={exitSelect}>Done</button>
		{:else}
			<button class="btn btn-secondary" onclick={() => (selectMode = true)}>Select</button>
		{/if}
		{#if groupBy === 'day'}
			<!--
				Three states, not two. "Everything" is not "alone plus in
				company": a listen nobody marked is *unmarked*, and most of any
				history predates the marking existing — so collapsing this to a
				pair would quietly claim every old listen was solitary.
			-->
			<div style="display:inline-flex;background:var(--td-sidebar);border-radius:999px;padding:3px;gap:2px;">
				<button class="seg-btn" class:on={socialFilter === null} onclick={() => setSocial(null)}>All</button>
				<button class="seg-btn" class:on={socialFilter === true} onclick={() => setSocial(true)}>With others</button>
				<button class="seg-btn" class:on={socialFilter === false} onclick={() => setSocial(false)}>Unmarked</button>
			</div>
			<input class="input" style="width:220px;" type="search" bind:value={filter} oninput={onFilter} placeholder="Search titles, releases, artists…" aria-label="Search listens">
			<button class="btn btn-secondary" class:on={more} aria-expanded={more} onclick={openMore}>
				More filters{moreCount ? ` · ${moreCount}` : ''}
			</button>
			<input class="input" style="width:auto;" type="date" bind:value={jumpDate} onchange={jumpTo} aria-label="Jump to a date">
		{/if}
	</div>
</div>

{#if groupBy === 'day' && more}
	<div class="panel more-filters">
		<label>From <input class="input" type="date" bind:value={fromDate} onchange={() => load(true)} /></label>
		<label>To <input class="input" type="date" bind:value={toDate} onchange={() => load(true)} /></label>
		<label>Service
			<select class="input" bind:value={fService} onchange={() => load(true)}>
				<option value="">Any</option>
				{#each facets?.music_service ?? [] as f}<option value={f.value}>{f.value} ({f.listens.toLocaleString()})</option>{/each}
				{#if fService && !facets?.music_service.some((f) => f.value === fService)}<option value={fService}>{fService}</option>{/if}
			</select>
		</label>
		<label>Player
			<select class="input" bind:value={fPlayer} onchange={() => load(true)}>
				<option value="">Any</option>
				{#each facets?.media_player ?? [] as f}<option value={f.value}>{f.value} ({f.listens.toLocaleString()})</option>{/each}
				{#if fPlayer && !facets?.media_player.some((f) => f.value === fPlayer)}<option value={fPlayer}>{fPlayer}</option>{/if}
			</select>
		</label>
		<label>Heard on
			<select class="input" bind:value={fHeard} onchange={() => load(true)}>
				<option value="">Anything</option>
				{#each HEARD_ON as h}<option value={h.value}>{h.label}</option>{/each}
			</select>
		</label>
		<label>Sent by
			<select class="input" bind:value={fClient} onchange={() => load(true)}>
				<option value="">Any</option>
				{#each facets?.submission_client ?? [] as f}<option value={f.value}>{f.value} ({f.listens.toLocaleString()})</option>{/each}
				{#if fClient && !facets?.submission_client.some((f) => f.value === fClient)}<option value={fClient}>{fClient}</option>{/if}
			</select>
		</label>
		{#if moreCount}<button class="btn btn-ghost" style="font-size:12.5px;" onclick={clearMore}>Clear these</button>{/if}
		<span class="matched">{total.toLocaleString()} listen{total === 1 ? '' : 's'} match</span>
	</div>
{/if}

{#if scopeLabel}
	<div class="panel" style="border-radius:14px;padding:10px 16px;margin-bottom:16px;display:flex;align-items:center;gap:10px;flex-wrap:wrap;">
		<span style="font-size:13px;color:var(--td-muted);">
			Showing {scope.track ? 'listens of' : scope.album ? 'the album' : 'everything by'}
		</span>
		<span style="font-weight:600;font-size:14px;">{scopeLabel}</span>
		<span style="flex:1;"></span>
		<button class="btn btn-ghost" style="font-size:12.5px;" onclick={clearScope}>Clear</button>
	</div>
{/if}

{#if bulkNotice && !selectMode}
	<p role="status" style="margin:0 0 14px;font-size:13px;color:var(--td-good-fg);">✓ {bulkNotice}
		<button class="btn btn-ghost" style="font-size:12px;padding:2px 8px;" onclick={() => (bulkNotice = '')}>Dismiss</button></p>
{/if}

{#if selectMode}
	<div class="panel" style="position:sticky;top:0;z-index:30;border-radius:14px;padding:12px 16px;margin-bottom:16px;display:flex;align-items:center;gap:12px;flex-wrap:wrap;background:var(--td-surface2);">
		{#if allMatching}
			<span style="font-weight:600;font-size:14px;">All {total.toLocaleString()} matching</span>
			<button class="btn btn-ghost" style="font-size:12.5px;" onclick={() => (allMatching = false)}>Just the ticked ones</button>
		{:else}
			<span style="font-weight:600;font-size:14px;">{selectedCount} selected</span>
			{#if total > scrobbles.length}
				<button class="btn btn-ghost" style="font-size:12.5px;" onclick={() => (allMatching = true)}>
					Select all {total.toLocaleString()} matching
				</button>
			{/if}
		{/if}
		<span style="flex:1;"></span>
		<span style="font-size:13px;color:var(--td-muted);">Set chain{allMatching ? ' on all of them' : ''}:</span>
		<select class="input" style="width:auto;min-width:170px;" bind:value={bulkChain}>
			<option value="">— clear chain —</option>
			{#each chains as c}<option value={c.id}>{c.name}</option>{/each}
		</select>
		{#if bulkVariants.length}
			<select class="input" style="width:auto;min-width:150px;" bind:value={bulkVariant}
				aria-label="What was on at that chain's slots">
				<option value="">— as wired —</option>
				{#each bulkVariants as v}<option value={v.id}>{variantLabel(v, [])}</option>{/each}
			</select>
		{/if}
		<button class="btn btn-primary" onclick={applyBulkChain} disabled={(!selectedCount && !allMatching) || saving}>{saving ? 'Applying…' : 'Apply'}</button>
		{#if allMatching}
			<div style="flex-basis:100%;font-size:12.5px;color:var(--td-muted);">The chain applies to every listen these filters match, on every page. Marking who you heard them with and moving them in time stay with the ticked listens.</div>
		{/if}
		<div style="flex-basis:100%;height:0;"></div>
		<span style="font-size:13px;color:var(--td-muted);">Heard with:</span>
		<input
			class="input"
			style="width:auto;min-width:200px;flex:1;"
			bind:value={bulkCompany}
			maxlength="200"
			placeholder="Kim, and whoever else was there"
			onkeydown={(e) => e.key === 'Enter' && applyBulkCompany()}
		/>
		<button class="btn btn-primary" onclick={() => applyBulkCompany()} disabled={!selectedCount || allMatching || saving || !bulkCompany.trim()} title={allMatching ? 'Works on ticked listens: choose Just the ticked ones' : undefined}>
			Mark
		</button>
		<button class="btn btn-secondary" onclick={() => applyBulkCompany(true)} disabled={!selectedCount || allMatching || saving} title={allMatching ? 'Works on ticked listens: choose Just the ticked ones' : undefined}>
			Unmark
		</button>
		<div style="flex-basis:100%;height:0;"></div>
		<span style="font-size:13px;color:var(--td-muted);">Move in time:</span>
		<div style="display:flex;background:var(--td-sidebar);border-radius:999px;padding:4px;gap:2px;">
			<button class="seg-btn" class:on={shiftDir === -1} onclick={() => (shiftDir = -1)}>Earlier</button>
			<button class="seg-btn" class:on={shiftDir === 1} onclick={() => (shiftDir = 1)}>Later</button>
		</div>
		<input
			class="input"
			style="width:auto;min-width:110px;"
			bind:value={shiftAmount}
			placeholder="1h30"
			aria-label="How far to move them"
			onkeydown={(e) => e.key === 'Enter' && applyShift()}
		/>
		<button class="btn btn-primary" onclick={applyShift} disabled={!selectedCount || allMatching || saving || !shiftSecs} title={allMatching ? 'Works on ticked listens: choose Just the ticked ones' : undefined}>
			Move
		</button>
		{#if timeNotice}
			<div style="flex-basis:100%;font-size:12.5px;color:var(--td-muted);line-height:1.45;">{timeNotice}</div>
		{/if}
	</div>
{/if}

{#if groupBy === 'session'}
	{#if mergeMode}
		<div class="panel" style="position:sticky;top:0;z-index:30;border-radius:14px;padding:12px 16px;margin-bottom:16px;display:flex;align-items:center;gap:12px;flex-wrap:wrap;background:var(--td-surface2);">
			<span style="font-weight:600;font-size:14px;">{mergeCount} selected</span>
			<span style="font-size:12.5px;color:var(--td-muted-2);">
				They fold into the earliest one, keeping its identity — with any session in between.
			</span>
			<span style="flex:1;"></span>
			<button class="btn btn-primary" onclick={applyMerge} disabled={mergeCount < 2 || merging}>
				{merging ? 'Merging…' : 'Merge selected'}
			</button>
		</div>
	{/if}

	{#if settling}
		<p style="font-size:12.5px;color:var(--td-muted-2);margin:0 0 12px;">
			Regrouping your sessions in the background ({waitingHours.toLocaleString()} hour{waitingHours === 1 ? '' : 's'} of history to go) — this list catches up by itself.
		</p>
	{/if}
	{#if sessionsLoading && !sessions.length}
		<div style="display:flex;justify-content:center;padding:60px;"><div class="spin" style="width:22px;height:22px;border:2px solid var(--td-track);border-top-color:var(--td-accent);border-radius:50%;"></div></div>
	{:else if sessions.length}
		{#each sessions as sess (sess.id)}
			<SessionCard
				session={sess}
				{chains}
				{variants}
				{peers}
				selectable={mergeMode}
				selected={mergePick.has(sess.id)}
				ontoggle={(detail) => toggleMergePick(detail)}
				onchanged={() => loadSessions()}
			/>
		{/each}
		<Pager page={sessPage} size={SESS_PAGE} total={sessTotal} noun="sessions" busy={sessionsLoading} ongo={(detail) => goSessPage(detail)} />
	{:else}
		<div class="panel" style="border-radius:22px;padding:44px;text-align:center;color:var(--td-muted);">
			No sessions yet — they're grouped from your listens as they arrive.
		</div>
	{/if}
{:else if groups.length}
	{#each groups as g}
		<div style="display:flex;align-items:center;gap:12px;margin:22px 0 10px;">
			<span style="font-size:12px;letter-spacing:.12em;text-transform:uppercase;color:var(--td-muted-2);font-weight:600;">{g.label}</span>
			<span style="flex:1;height:1px;background:var(--td-border);"></span>
			<span style="font-size:12px;color:var(--td-muted-3);">{g.items.length} plays</span>
		</div>
		<div class="panel" style="border-radius:22px;overflow:hidden;">
			{#each g.items as s (s.id)}
				<ScrobbleRow scrobble={s} chains={chainsById} showMenu selectable={selectMode} selected={allMatching || selected.has(s.id)}
					onmenu={(detail) => openMenu(detail)} ontoggle={(detail) => toggleSelect(detail)} />
			{/each}
		</div>
	{/each}
	<Pager {page} size={PAGE} {total} sizes={PER_PAGE} busy={loading} ongo={(detail) => goPage(detail)} onsize={(detail) => setPer(detail)} />
{:else if loading}
	<div style="display:flex;justify-content:center;padding:60px;"><div class="spin" style="width:22px;height:22px;border:2px solid var(--td-track);border-top-color:var(--td-accent);border-radius:50%;"></div></div>
{:else if filter || moreCount}
	<div class="panel" style="border-radius:22px;padding:44px;text-align:center;color:var(--td-muted);">No listens match {filter ? `“${filter}”` : 'these filters'}.</div>
{:else}
	<div class="panel" style="border-radius:22px;padding:48px 44px;text-align:center;">
		<div class="h-display" style="font-size:20px;margin-bottom:6px;">The tape is blank</div>
		<div style="color:var(--td-muted);font-size:14px;max-width:340px;margin:0 auto 18px;">No listens recorded yet — import a backup or start scrobbling from your player.</div>
		<a class="btn btn-primary" href="/settings#data" style="text-decoration:none;">Import listens</a>
	</div>
{/if}

<!-- Row menu -->
<svelte:window onscroll={() => (menuFor = null)} onresize={() => (menuFor = null)} />
{#if menuFor}
	<div onclick={() => (menuFor = null)} onkeydown={() => {}} role="presentation" style="position:fixed;inset:0;z-index:65;"></div>
	<div style="position:fixed;z-index:66;{menuPos}background:var(--td-surface);border:1px solid var(--td-border);border-radius:14px;box-shadow:0 12px 32px rgba(46,43,37,.2);padding:6px;min-width:180px;display:flex;flex-direction:column;">
		<!-- The bare heart on the row means the track; album and artist are
		     explicit here, where there's room to say which. -->
		{#each [{ k: 'album', label: 'album' }, { k: 'artist', label: 'artist' }] as t}
			{@const isOn = !!menuFor && isLoved($lovedKeys, menuFor, t.k as 'album' | 'artist')}
			<!-- A listen with no album has no album to love. Previously implied by
			     `loveKey` returning null; said outright now. -->
			{#if t.k === 'artist' || menuFor?.album}
				<button class="menu-item" onclick={() => { if (menuFor) toggleLove(menuFor, t.k as 'album' | 'artist'); menuFor = null; }}>
					<svg viewBox="0 0 24 24" width="16" fill={isOn ? 'currentColor' : 'none'} stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><path d="M20.8 4.6a5.5 5.5 0 0 0-7.8 0L12 5.7l-1-1.1a5.5 5.5 0 0 0-7.8 7.8l1.1 1L12 21l7.7-7.6 1.1-1a5.5 5.5 0 0 0 0-7.8z"/></svg>
					{isOn ? `Un-love ${t.label}` : `Love ${t.label}`}
				</button>
			{/if}
		{/each}
		<!-- The reader was reachable from a resolved [[line:…]] chip and nowhere
		     else — and to write one you need a line number, which you get by
		     opening the reader. A closed loop, which is the shipped-switched-off
		     pattern with an extra step. This is the way in. -->
		{#if menuFor && hasWords(menuFor)}
			<button class="menu-item" onclick={() => menuFor && readWords(menuFor)}>
				<svg viewBox="0 0 24 24" width="16" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round"><path d="M4 6h10M4 12h16M4 18h7"/></svg>Read the words</button>
		{/if}
		<button class="menu-item" onclick={() => menuFor && openEdit(menuFor)}>
			<svg viewBox="0 0 24 24" width="16" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round"><path d="M12 20h9"/><path d="M16.5 3.5a2.1 2.1 0 0 1 3 3L7 19l-4 1 1-4z"/></svg>Edit details</button>
		<button class="menu-item" onclick={() => { inspecting = menuFor; menuFor = null; }}>
			<svg viewBox="0 0 24 24" width="16" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round"><path d="M9 8l-5 4 5 4"/><path d="M15 8l5 4-5 4"/></svg>Inspect listen</button>
		<button class="menu-item danger" onclick={() => { confirmDelete = menuFor; menuFor = null; }}>
			<svg viewBox="0 0 24 24" width="16" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round"><path d="M4 7h16"/><path d="M10 11v6M14 11v6"/><path d="M6 7l1 13h10l1-13"/><path d="M9 7V4h6v3"/></svg>Delete listen</button>
	</div>
{/if}

{#if inspecting}
	<InspectListen scrobble={inspecting} onclose={() => (inspecting = null)} />
{/if}

<ToTop />

<!-- Edit dialog -->
{#if editing}
	<div class="dialog-backdrop" onclick={() => (editing = null)} onkeydown={() => {}} role="presentation">
		<div class="dialog" style="width:min(540px,100%);" onclick={(e) => e.stopPropagation()} onkeydown={(e) => e.stopPropagation()} role="presentation">
			<div class="dialog-title">Edit listen</div>
			<div class="dialog-body">
				<div style="display:flex;flex-direction:column;gap:13px;">
					<div style="display:flex;gap:12px;flex-wrap:wrap;">
						<div class="field" style="flex:1;min-width:200px;"><label for="et">Title</label><input id="et" class="input" bind:value={edit.title}></div>
						<div class="field" style="flex:1;min-width:200px;"><label for="ea">Artist</label><input id="ea" class="input" bind:value={edit.artist}></div>
					</div>
					<div class="field"><label for="eal">Album</label><input id="eal" class="input" bind:value={edit.album}></div>
					<div class="field"><label for="em">Recording MBID</label><input id="em" class="input" bind:value={edit.mbid_recording} oninput={() => (editMismatch = '')} placeholder="e.g. b9ad642e-b012-…"></div>
					{#if editMismatch}
						<div class="mbid-mismatch" role="alert">
							<div>{editMismatch.replace(/ Check the id, or send confirm_mismatch: true to keep it anyway\.$/, '')}</div>
							<div style="margin-top:4px;">Check the id, or keep it if you know this listen was that recording.</div>
						</div>
					{/if}
					<div style="display:flex;gap:12px;flex-wrap:wrap;">
						<div class="field" style="flex:1;min-width:180px;"><label for="ec">Signal chain</label>
							<select id="ec" class="input" bind:value={edit.signal_chain_id}>
								<option value={0}>— unchanged —</option>
								{#each chains as c}<option value={c.id}>{c.name}</option>{/each}
							</select>
						</div>
						{#if editVariants.length}
							<!-- Only appears once the chosen chain has setups. Two
							     cartridges on one turntable are the same path with one
							     step swapped, and this is what makes the hours land on
							     the one that was actually fitted. -->
							<div class="field" style="flex:1;min-width:180px;"><label for="ev">What was on</label>
								<select id="ev" class="input" bind:value={edit.chain_variant_id}>
									<option value={0}>— as wired —</option>
									{#each editVariants as v}<option value={v.id}>{variantLabel(v, [])}</option>{/each}
								</select>
							</div>
						{/if}
						<div class="field" style="flex:1;min-width:180px;"><label for="ef">Format label</label><input id="ef" class="input" bind:value={edit.format_type} placeholder="e.g. flac, dsd, aac"></div>
					</div>
				</div>
			</div>
			<div class="dialog-actions" style="justify-content:space-between;">
				<button class="btn btn-ghost" style="color:#b2622d;" onclick={() => { confirmDelete = editing; editing = null; }}>Delete</button>
				<div style="display:flex;gap:8px;">
					<button class="btn btn-secondary" onclick={() => (editing = null)}>Cancel</button>
					{#if editMismatch}
						<button class="btn btn-danger" onclick={() => saveEdit(true)} disabled={saving}>{saving ? 'Saving…' : 'Keep it anyway'}</button>
					{:else}
						<button class="btn btn-primary" onclick={() => saveEdit()} disabled={saving}>{saving ? 'Saving…' : 'Save changes'}</button>
					{/if}
				</div>
			</div>
		</div>
	</div>
{/if}

<!-- Confirm delete -->
{#if confirmDelete}
	<div class="dialog-backdrop" onclick={() => (confirmDelete = null)} onkeydown={() => {}} role="presentation">
		<div class="dialog" onclick={(e) => e.stopPropagation()} onkeydown={(e) => e.stopPropagation()} role="presentation">
			<div class="dialog-title">Delete this listen?</div>
			<div class="dialog-body" style="color:var(--td-nav-fg);">“{confirmDelete.title}” by {confirmDelete.artist} will be permanently removed.</div>
			<div class="dialog-actions">
				<button class="btn btn-secondary" onclick={() => (confirmDelete = null)}>Cancel</button>
				<button class="btn btn-primary" style="background:#b2622d;" onclick={() => confirmDelete && doDelete(confirmDelete)}>Delete</button>
			</div>
		</div>
	</div>
{/if}

<style>
	.spin { animation: td-spin 0.7s linear infinite; }
	.menu-item {
		display: flex; align-items: center; gap: 10px; width: 100%;
		border: none; background: transparent; cursor: pointer; text-align: left;
		padding: 9px 12px; border-radius: 10px; font-size: 13.5px; color: var(--td-text);
	}
	.menu-item:hover { background: var(--td-nav-hover); }
	.menu-item.danger { color: #b2622d; }
	.seg-btn {
		border: none; background: transparent; cursor: pointer; color: var(--td-nav-fg);
		font-size: 12.5px; padding: 6px 14px; border-radius: 999px; font-family: inherit;
	}
	.seg-btn.on { background: var(--td-accent); color: #fbf5ea; }
	.mbid-mismatch {
		font-size: 12.5px;
		line-height: 1.45;
		padding: 10px 12px;
		border-radius: 12px;
		background: var(--td-bad-bg);
		color: var(--td-bad-fg);
	}
	.more-filters {
		border-radius: 14px; padding: 12px 16px; margin-bottom: 16px;
		display: flex; align-items: flex-end; gap: 12px; flex-wrap: wrap;
	}
	.more-filters label { display: flex; flex-direction: column; gap: 4px; font-size: 12px; color: var(--td-muted); }
	.more-filters .input { width: auto; min-width: 130px; }
	.more-filters .matched { margin-left: auto; font-size: 12.5px; color: var(--td-muted-2); align-self: center; }
</style>
