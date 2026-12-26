<script lang="ts">
	import { onMount, tick, untrack } from 'svelte';
	import { syncUrl } from '#lib/url.js';
	import { slide } from 'svelte/transition';
	import { cubicOut } from 'svelte/easing';
	import {
		api,
		type PhysicalRelease, type PhysicalTrack, type ReleaseCandidate,
		type PhysicalImage, type SignalChain, type Equipment, type Spin, type SidePlays,
		type DurationPreview, type DurationProposal, type SpoolView
	} from '#lib/api.js';
	import { formatDuration, formatDateTime, timeAgo, toDateInput, fromDateInput, ownedFor, formatHours } from '#lib/utils.js';
	import { isGone } from '#lib/gear.js';
	import CoverArt from '#lib/components/CoverArt.svelte';
	import ChainIcon from '#lib/components/ChainIcon.svelte';

	// Records and tapes are one screen, not two: the workflow is identical and
	// most shelves hold both. The filter is a view, not a mode.
	type Filter = 'all' | 'vinyl' | 'cassette' | 'cd' | 'sacd';
	type Kind = 'vinyl' | 'cassette' | 'cd' | 'sacd';

	/** A disc has no side to flip — it plays start to finish. Everything that
	 *  says "Side A" or offers to remind you to turn it over is gated on this. */
	const isDisc = (k: string) => k === 'cd' || k === 'sacd';
	const KIND_LABEL: Record<string, string> = {
		vinyl: 'Vinyl', cassette: 'Cassette', cd: 'CD', sacd: 'SACD'
	};

	/** What one playable unit of this medium is called. A record and a tape have
	 *  sides you flip; a disc has none, so calling its tracklist "Side 1" would
	 *  be describing hardware it doesn't have. */
	const unit = (k: string) => (isDisc(k) ? 'Disc' : 'Side');
	/** What you hold, as opposed to what you play. A double LP is two *records*
	 *  of two sides each, so the grouping heading cannot reuse `unit` — that
	 *  would title a group of sides A and B "Side 1". */
	const carrier = (k: string) => (k === 'cassette' ? 'Tape' : 'Record');
	let filter = $state<Filter>('all');
	/** Free-text filter over the shelf. Client-side, like `/loved`: a shelf is
	 *  hundreds of rows at most and they are already in hand, so a query
	 *  parameter per keystroke would be a round trip to narrow a list the page
	 *  is holding. */
	let query = $state('');

	let shelf = $state<PhysicalRelease[]>([]);
	let loading = $state(true);
	let error = $state('');

	// ── Adding something ──
	let adding = $state(false);
	let lookupKind = $state<Kind>('vinyl');
	let barcode = $state(''), catno = $state(''), qArtist = $state(''), qRelease = $state('');
	let searching = $state(false);
	let candidates = $state<ReleaseCandidate[]>([]);
	let searchNotes = $state<string[]>([]);
	let discogsEnabled = $state(false);
	let searched = $state(false);
	/** When you bought it, filled in while adding — the one moment you reliably
	 *  know, since the alternative is remembering to come back and say. */
	let buyDate = $state('');
	let addedNote = $state('');

	// ── Playing a side ──
	//
	// Two ways in, because there are two moments you might reach for this. If
	// you press *start* when you drop the needle, the start time is observed and
	// every track lands where it actually played. If you only think of it once
	// the side has finished, "already played" works it backwards from the
	// running time — right ordering, right gaps, but a start time nobody saw.
	//
	// The spinning state lives on the **server**, not in this browser. It began
	// in localStorage on the reasoning that a side in progress is a fact about
	// the machine in front of the turntable — true of where the clock runs, and
	// false of everything else: the record is on the platter whichever device
	// you are holding, so a phone could not see it, a second tab disagreed with
	// the first, and a crash lost the side along with everything already played.
	let open = $state<PhysicalRelease | null>(null);
	let openTracks = $state<PhysicalTrack[]>([]);
	let playing = $state(false);
	/**
	 * The side to turn the record over to, and *which* record.
	 *
	 * A bare side letter was enough while this only ever rendered inside the
	 * open panel — and that was the bug: since v0.52.0 the deck is page-level,
	 * so recording a side with nothing expanded set a reminder nobody could see,
	 * and `openRelease` then cleared it on the way in. Carrying the release lets
	 * it render beside the deck, where the person actually is.
	 */
	let flip = $state<{ release: PhysicalRelease; side: string } | null>(null);
	let playMsg = $state('');

	// ── What it was played on ──
	//
	// `physical_plays` has carried `chain_id` and `equipment_id` since the shelf
	// was built and nothing ever sent them, so every side landed unattributed
	// and the gear it plainly ran through logged no hours. The picker is
	// pre-filled from the pressing's own default and the answer is written back,
	// because a record lives with one turntable — asking every time would be
	// asking the same question forever.
	let chains = $state<SignalChain[]>([]);
	let gear = $state<Equipment[]>([]);
	let playChain = $state<number | null>(null);
	let playGear = $state<number | null>(null);
	let purchased = $state('');
	/** How it came to be yours. Deliberately **not** condition grading (M/NM/VG+)
	 *  — that describes the object's wear rather than where it came from, and it
	 *  is the field people abandon filling in. Blank is a real state and the
	 *  default: nobody said. */
	const ACQUIRED_AS = [
		{ k: 'new', label: 'Bought new' },
		{ k: 'used', label: 'Bought used' },
		{ k: 'gift', label: 'A gift' },
		{ k: 'inherited', label: 'Inherited' }
	];
	let acquiredAs = $state('');
	let acquiredFrom = $state('');
	/** Where it lives, which edition, and on which label — free text, each
	 *  clearable. The first is what makes a big shelf findable: search reads it. */
	let livesIn = $state('');
	let edition = $state('');
	/** A cassette's C-number, and the ones people actually buy. A length off
	 *  this list (set through the API) is kept and offered too. */
	let tapeMinutes = $state<number | null>(null);
	const COMMON_TAPES = [46, 54, 60, 64, 74, 90, 100, 110, 120];
	let labelName = $state('');
	let country = $state('');
	let savingMeta = $state(false);

	// ── What each side has been through ──
	//
	// A record has a side you reach for and a side you rarely turn over, and
	// the release's own total cannot tell you which is which. Derived on the
	// server from the sides played, so it can never drift from them.
	let sideStats = $state<Record<string, SidePlays>>({});
	let sideStatsFor: number | null = null;

	// ── The rest of the sleeve ──
	let images = $state<PhysicalImage[]>([]);
	let imagesFor: number | null = null;
	let imagesBusy = $state(false);
	let imageNote = $state('');
	let uploadKind = $state('booklet');
	let lightbox = $state(-1);

	/** Kinds in the order you would meet them holding the object: the cover,
	 *  round the back, then what is inside. Anything the archive invents that
	 *  isn't here sorts last rather than being hidden. */
	const KIND_ORDER = [
		'front', 'back', 'spine', 'panel', 'obi', 'sticker',
		'booklet', 'liner', 'medium', 'tray', 'matrix', 'track', 'poster', 'other'
	];
	const IMAGE_KIND_LABEL: Record<string, string> = {
		front: 'Front', back: 'Back', spine: 'Spine', panel: 'Panels', obi: 'Obi strip',
		sticker: 'Sticker', booklet: 'Booklet', liner: 'Liner notes', medium: 'Label / disc',
		tray: 'Tray', matrix: 'Matrix & runout', track: 'Track listing', poster: 'Poster',
		other: 'Other'
	};
	const kindLabel = (k: string) =>
		IMAGE_KIND_LABEL[k] ?? k.charAt(0).toUpperCase() + k.slice(1);
	const kindRank = (k: string) => {
		const i = KIND_ORDER.indexOf(k);
		return i < 0 ? KIND_ORDER.length : i;
	};

	/**
	 * A side in progress.
	 *
	 * `outcomes` is the record of what actually happened — the browser is the
	 * only thing running the clock, so it is the only thing that sees a pause
	 * or a skip. It is sent with the play and the server takes it as
	 * authoritative, rather than laying tracks out from a start time, which can
	 * only ever describe an uninterrupted side.
	 *
	 * `pausedAt` is null while running. `pausedTotal` accumulates, so elapsed
	 * is wall clock minus time spent stopped — a paused record is not playing,
	 * and counting it would put every later track minutes late.
	 */
	type Outcome = { position: number; started_at: number; skipped: boolean };
	type Spinning = {
		releaseId: number;
		/** The medium, so the "… is on" banner can name the unit without having
		 *  the record loaded — you can be on another page when it shows. Absent
		 *  on a spin started before this field existed, hence the fallback. */
		kind?: string;
		side: string;
		startedAt: number;
		pausedAt: number | null;
		pausedTotal: number;
		/** How far into the side the needle went down. */
		startSecs?: number;
		outcomes: Outcome[];
	};
	let spinning = $state<Spinning | null>(null);
	let nowSec = $state(Math.floor(Date.now() / 1000));
	/** The record that's on, as the *server* describes it — so the deck can be
	 *  drawn before the shelf list has loaded, and on a device that has never
	 *  seen this record. */
	let spinMeta = $state<Spin | null>(null);

	/**
	 * Read the deck from the server.
	 *
	 * This used to be localStorage, on the reasoning that a side in progress is
	 * a fact about the browser sitting in front of the turntable. That holds for
	 * where the *clock* runs and for nothing else: the record is on the platter
	 * whichever device you happen to be holding, so your phone could not see it,
	 * a second tab disagreed with the first, and a crash lost the side outright
	 * along with everything that had already played.
	 */
	async function loadSpinning() {
		try {
			const { spin } = await api.getSpin();
			spinMeta = spin;
			spinning = spin
				? {
						releaseId: spin.release_id,
						kind: spin.kind,
						side: spin.side,
						startedAt: spin.started_at,
						pausedAt: spin.paused_at,
						pausedTotal: spin.paused_total,
						startSecs: spin.start_secs ?? 0,
						outcomes: spin.outcomes ?? []
					}
				: null;
		} catch {
			// Offline or signed out. The deck stays as it is rather than being
			// wiped by a failed read — losing a side in progress because the
			// network blinked is the failure this whole change is about.
		}
	}

	/**
	 * Put the deck's state on the server.
	 *
	 * Local state is set first so the UI never waits on a round trip, then the
	 * write is fired. Every event that changes the deck — start, pause, resume,
	 * skip, cancel, record — comes through here, so none of them can forget.
	 */
	function saveSpinning(v: Spinning | null) {
		spinning = v;
		if (!v) {
			toPosition = null;
			spinMeta = null;
			// Clears the stored spin *and* the now-playing entry, so the two
			// cannot disagree about what is on.
			void api.clearSpin().catch(() => {});
			return;
		}
		void api
			.putSpin({
				release_id: v.releaseId,
				side: v.side,
				started_at: v.startedAt,
				paused_at: v.pausedAt,
				paused_total: v.pausedTotal,
				outcomes: v.outcomes,
				chain_id: playChain,
				equipment_id: playGear,
				start_secs: v.startSecs ?? 0
			})
			.catch(() => {
				// The side keeps running locally. The next event rewrites the
				// whole state, so a dropped write costs nothing lasting.
			});
	}

	/**
	 * Tell the server what is on the deck.
	 *
	 * The shelf is the only source where the **browser** is the player: the
	 * clock runs in front of the turntable, in localStorage, and nothing
	 * server-side can derive a playhead from a stack of rows. So it pushes,
	 * where Plex and Jellyfin are polled.
	 *
	 * Called on every track change, on pause and resume, and on a heartbeat.
	 * The heartbeat is not decoration: the registry expires an entry by running
	 * past the end of the track it knows about, so a paused record would drop
	 * off the dashboard one track length after it was paused.
	 */
	async function pushDeck() {
		if (!spinning || !spinTrack) return;
		try {
			await api.shelfNowPlaying(spinning.releaseId, {
				side: spinning.side,
				position: spinTrack.position,
				elapsed: trackElapsed,
				paused
			});
		} catch {
			// A failed push leaves the deck showing the last thing it was told,
			// which the next heartbeat corrects. The side itself is unaffected —
			// the listens are written when it is recorded, not from this.
		}
	}

	// ── Where the tape is (#103) ──
	//
	// One strip of tape carries both sides of a cassette, so one position is
	// stored per tape and the other side reads it **mirrored**: stop side A at
	// 10:00 of a 30-minute side, flip, and side B is at 20:00. The length both
	// sides share is the C-number when the cassette has one, else the longer
	// side — the same rule as the server's `tape_side_secs`, which clamps it.

	/** Every track on a release, the open one's as edited. */
	function tracksOf(r: PhysicalRelease): PhysicalTrack[] {
		if (r.id === open?.id) return openTracks;
		try { return JSON.parse(r.tracks) as PhysicalTrack[]; } catch { return []; }
	}
	/** The side sharing this side's tape: A with B, C with D. Mirrors
	 *  `tape_partner` on the server. */
	function tapePartner(r: PhysicalRelease, side: string): string | null {
		const sides = [...new Set(tracksOf(r).map((t) => t.side.trim().toUpperCase()))].sort();
		const i = sides.indexOf(side.trim().toUpperCase());
		return i < 0 ? null : (sides[i ^ 1] ?? null);
	}
	/** How long the music on a side runs, three minutes standing in for an
	 *  unknown track. */
	function musicSecs(r: PhysicalRelease, side: string): number {
		return tracksOf(r)
			.filter((t) => t.side.trim().toUpperCase() === side.trim().toUpperCase())
			.reduce((n, t) => n + (t.duration_secs ?? 180), 0);
	}
	/** How long one side of the tape runs: the C-number, else the longer side. */
	function tapeLen(r: PhysicalRelease, side: string): number {
		if (r.tape_minutes && r.tape_minutes > 0) return r.tape_minutes * 30;
		const partner = tapePartner(r, side);
		return Math.max(musicSecs(r, side), partner ? musicSecs(r, partner) : 0);
	}
	/**
	 * Where the tape sits on this side, in seconds, or `null` when nothing is
	 * stored for this tape (a fresh cassette, or the other tape of a set).
	 *
	 * Cassettes only, and the server enforces that — a record has random access
	 * and no state to be in, so it never has a park point to report.
	 */
	function tapeAt(r: PhysicalRelease | null, side: string): number | null {
		if (!r || r.kind !== 'cassette' || r.parked_side == null || r.parked_secs == null) return null;
		const len = tapeLen(r, side);
		const up = side.trim().toUpperCase();
		const at = r.parked_side.trim().toUpperCase();
		if (at === up) return Math.min(len, Math.max(0, r.parked_secs));
		if (tapePartner(r, up) === at) return Math.min(len, Math.max(0, len - r.parked_secs));
		return null;
	}
	/** Where to carry on from: a position part-way through the music, with the
	 *  track it falls in. `null` at the very start, and past the last track. */
	function resumeOf(r: PhysicalRelease | null, side: string): { secs: number; position: number } | null {
		const secs = tapeAt(r, side);
		if (!r || secs == null || secs < 1) return null;
		let acc = 0;
		for (const t of sideTracks(side, r)) {
			acc += t.duration_secs ?? 180;
			if (secs < acc) return { secs, position: t.position };
		}
		return null;
	}
	/** Which track a parked tape is sitting at, if any. */
	function parkedAt(r: PhysicalRelease | null, side: string): number | null {
		return resumeOf(r, side)?.position ?? null;
	}
	/** The tape is past the last track of this side: the music is over and
	 *  it wants rewinding before the side can play. */
	function woundOut(r: PhysicalRelease | null, side: string): boolean {
		const secs = tapeAt(r, side);
		return !!r && secs != null && secs >= 1 && secs >= musicSecs(r, side) && musicSecs(r, side) > 0;
	}
	/** Keep the shelf's copy in step with a position just saved, so the side
	 *  rows read it before the next `load()`. */
	function noteParked(id: number, side: string, secs: number) {
		const apply = (r: PhysicalRelease) => ({ ...r, parked_side: side, parked_secs: Math.round(secs) });
		shelf = shelf.map((r) => (r.id === id ? apply(r) : r));
		if (open?.id === id) open = apply(open);
	}
	/** Save where the tape is, cassettes only. Fire and forget: a lost write
	 *  costs a position, and the next stop writes it again. */
	function parkHere(sp: Spinning, secs: number) {
		const r = shelf.find((x) => x.id === sp.releaseId);
		if ((r?.kind ?? sp.kind) !== 'cassette') return;
		noteParked(sp.releaseId, sp.side, secs);
		void api.parkTape(sp.releaseId, sp.side, secs).catch(() => {});
	}

	// ── Winding: fast-forward and rewind as quick sweeps ──
	// The counter runs through every second it passes, and the reels spin
	// fast (still with reduced motion, the counter moves; the reels do not).
	let wind = $state.raw<{ from: number; to: number; t0: number; dur: number } | null>(null);
	let windPos = $state(0);
	let windRaf = 0;
	function windTape(from: number, to: number) {
		if (typeof window === 'undefined' || Math.abs(to - from) < 2) return;
		const dist = Math.abs(to - from);
		wind = { from, to, t0: performance.now(), dur: Math.min(1600, 450 + (dist / 1800) * 1150) };
		windPos = from;
		cancelAnimationFrame(windRaf);
		const step = (now: number) => {
			if (!wind) return;
			const k = Math.min(1, (now - wind.t0) / wind.dur);
			// Eases out, the way a transport slows as it reaches the spot.
			windPos = wind.from + (wind.to - wind.from) * (1 - (1 - k) ** 3);
			if (k < 1) windRaf = requestAnimationFrame(step);
			else wind = null;
		};
		windRaf = requestAnimationFrame(step);
		// A hidden tab gets no animation frames, and a wind that never ends
		// would leave the reels blurring over a paused side.
		const mine = wind;
		setTimeout(() => { if (wind === mine) wind = null; }, wind.dur + 60);
	}

	/**
	 * Drop the needle.
	 *
	 * `from` is where on the side it goes down. You do not always start a side
	 * at its beginning — the needle goes where you put it, and a tape carries on
	 * from wherever it was stopped — so this is the ordinary case rather than an
	 * option. Everything before `from` is *not* played and is not recorded, and
	 * in particular is not recorded as skipped: a track you never reached is not
	 * a track you skipped, and `scrobbles.skipped` feeds skip-rate analytics.
	 */
	/**
	 * Drop the needle.
	 *
	 * Takes the release rather than reading `open`, which it used to begin with
	 * `if (!open) return;`. Since v0.52.0 the deck is a page-level band and
	 * recording a side with nothing expanded is the *common* path, so anything
	 * gated on a panel being open is unreachable exactly when it is most wanted
	 * — the shape that had already made the Record button (v0.70.5) and the
	 * Spool dialog (v0.82.0) dead code. Omitting it still means the open panel,
	 * so every existing caller is unchanged.
	 */
	function startSide(
		side: string,
		from?: number,
		only = false,
		release: PhysicalRelease | null = open,
		/** Exactly where on the side, for a tape carrying on mid-track. */
		atSecs?: number
	) {
		if (!release) return;
		playMsg = '';
		flip = null;
		toPosition = only ? (from ?? null) : null;
		const now = Math.floor(Date.now() / 1000);
		const list = sideTracks(side, release);
		const first = from ?? list[0]?.position ?? 1;
		// Where in the side the clock starts, so the countdown reads a position
		// within the side rather than from zero — the tracks before it exist and
		// take time, they just were not played this time.
		const startSecs =
			atSecs ??
			list.filter((t) => t.position < first).reduce((n, t) => n + (t.duration_secs ?? 180), 0);
		// A tape has to be wound to wherever this starts: from where it sits
		// (the start of the side when nothing is stored) to here.
		if (release.kind === 'cassette') windTape(tapeAt(release, side) ?? 0, startSecs);
		fromPosition = first;
		saveSpinning({
			releaseId: release.id, kind: release.kind, side, startedAt: now,
			pausedAt: null, pausedTotal: 0, startSecs,
			// The first track starts the moment the needle drops.
			outcomes: [{ position: first, started_at: now, skipped: false }]
		});
	}

	/** The track the current spin began at, so the play records only from there. */
	let fromPosition = 1;
	/** The track it ends at, when you dropped the needle on one song rather than
	 *  putting a side on. `null` means "to the end", which is the usual case. */
	let toPosition = $state<number | null>(null);

	/** Tracks on a side, in order. */
	/**
	 * The tracks on one side.
	 *
	 * Omitting `release` means the open panel. Passing one that could not be
	 * resolved — `null`, which is what the deck holds before the shelf list
	 * has arrived — returns **nothing** rather than falling back to
	 * `openTracks`. That fallback meant the deck could label its current
	 * track from whichever *other* record happened to be expanded below it,
	 * and the caller has no way to tell a real answer from a borrowed one.
	 * Empty lets the deck show the record's title instead, which is honest.
	 */
	function sideTracks(side: string, release?: PhysicalRelease | null): PhysicalTrack[] {
		let list: PhysicalTrack[];
		if (release === undefined || release?.id === open?.id) {
			list = openTracks;
		} else if (release === null) {
			list = [];
		} else {
			try { list = JSON.parse(release.tracks) as PhysicalTrack[]; } catch { list = []; }
		}
		return list.filter((t) => t.side === side).sort((a, b) => a.position - b.position);
	}

	function togglePause() {
		if (!spinning) return;
		const now = Math.floor(Date.now() / 1000);
		if (spinning.pausedAt === null) {
			saveSpinning({ ...spinning, pausedAt: now });
			// A paused tape is where it is if it comes out of the deck now.
			parkHere(spinning, spinElapsed);
		} else {
			// Resuming: everything after this shifts by however long it stood
			// still, which is what `pausedTotal` feeds into `spinElapsed`.
			saveSpinning({
				...spinning,
				pausedTotal: spinning.pausedTotal + (now - spinning.pausedAt),
				pausedAt: null
			});
		}
	}

	/** Which track the elapsed clock is currently inside. */
	function currentIndex(sp: Spinning): number {
		const list = sideTracks(sp.side, spinRelease);
		let acc = 0;
		for (let i = 0; i < list.length; i++) {
			acc += list[i].duration_secs ?? 180;
			if (spinElapsed < acc) return i;
		}
		return Math.max(0, list.length - 1);
	}

	/**
	 * Skip the track that's playing.
	 *
	 * It is still recorded — `scrobbles.skipped` exists precisely so skip-rate
	 * analytics has something to count — but marked, so it stays out of every
	 * total and is never forwarded. A skip on someone's Last.fm would be a
	 * wrong scrobble on a permanent record.
	 */
	function skipTrack() {
		if (!spinning) return;
		const list = sideTracks(spinning.side, spinRelease);
		const i = currentIndex(spinning);
		const cur = list[i];
		if (!cur) return;
		const now = Math.floor(Date.now() / 1000);

		const outcomes = spinning.outcomes.filter((o) => o.position !== cur.position);
		outcomes.push({
			position: cur.position,
			started_at: spinning.outcomes.find((o) => o.position === cur.position)?.started_at ?? now,
			skipped: true
		});
		const next = list[i + 1];
		if (next && !outcomes.some((o) => o.position === next.position)) {
			outcomes.push({ position: next.position, started_at: now, skipped: false });
		}

		// Jumping the clock forward past what's left of this track is what makes
		// the next one current — the skip cost you the remainder, not the whole.
		const played = list.slice(0, i + 1).reduce((n, t) => n + (t.duration_secs ?? 180), 0);
		const shift = Math.max(0, played - spinElapsed);
		// On a tape that is fast-forward, and it looks like it.
		if ((spinRelease?.kind ?? spinning.kind) === 'cassette') windTape(spinElapsed, played);
		saveSpinning({
			...spinning,
			outcomes,
			pausedTotal: spinning.pausedTotal - shift
		});
	}

	/**
	 * Stamp the moment each track actually started.
	 *
	 * `play_side` prefers a reported time over its own sequential layout, and
	 * says so — "it ran the clock, so it is the only thing that saw the pauses".
	 * The deck never told it. Outcomes were appended in exactly two places, on
	 * Start (track one) and on Skip, so an ordinary side reported one real time
	 * and the server laid the rest out end to end from it.
	 *
	 * That is what backfills a side across a gap: start side A, listen to two
	 * tracks, go out for three hours, come back and finish it, and every track
	 * after the first is recorded as though it played immediately after the one
	 * before — on top of whatever you listened to while you were out. Pausing
	 * did not help, because `pausedTotal` only ever moved the *display*.
	 *
	 * Stamped as each track becomes current, so a pause simply means the next
	 * stamp happens later. Idempotent by position, which is what stops the tick
	 * rewriting a track's start every second and what makes it safe when the
	 * skip path has already recorded one.
	 */
	function noteCurrentTrack() {
		if (!spinning || spinning.pausedAt) return;
		const list = sideTracks(spinning.side, spinRelease);
		const cur = list[currentIndex(spinning)];
		if (!cur) return;
		if (spinning.outcomes.some((o) => o.position === cur.position)) return;
		saveSpinning({
			...spinning,
			outcomes: [
				...spinning.outcomes,
				{ position: cur.position, started_at: nowSec, skipped: false }
			]
		});
	}

	// ── Running times a lookup never supplied ──
	//
	// Discogs frequently lists no durations, and the whole tracklist then comes
	// back with `duration_secs: null`. That used to be invisible: the deck
	// filled in three minutes a track and presented the sum as a length. It is
	// visible now, and fixable.
	/** Typed into the panel when no lookup can find the pressing. */
	let mbidDraft = $state('');
	let mbidBusy = $state(false);

	let durPreview = $state<DurationPreview | null>(null);
	let durBusy = $state(false);

	// ── Running times, typed in ──
	//
	// The remainder of v0.75.0's lookup: that covers everything MusicBrainz
	// knows, and a pressing it does not have had no way in at all — `PUT
	// /physical/:id/tracks` existed from the start and nothing called it. The
	// consequence is not cosmetic: the deck shows no length for the side, and
	// `scrobbles.duration` stays null so those listens add nothing to the chain
	// and gear hours the shelf exists to track.
	let editingTimes = $state(false);
	let timeEdits = $state<Record<string, string>>({});
	let timeBusy = $state(false);
	let timeErr = $state('');

	function startTimeEdit() {
		timeErr = '';
		timeEdits = Object.fromEntries(
			openTracks.map((t) => [
				`${t.side}|${t.position}`,
				t.duration_secs != null ? formatDuration(t.duration_secs) : ''
			])
		);
		editingTimes = true;
	}

	/**
	 * `4:38`, `4.38`, or a bare count of seconds.
	 *
	 * Returns `undefined` for blank — which means "still unknown" and is a real
	 * answer, not a zero. Anything else unparseable is `null`, so the caller can
	 * refuse it rather than silently storing a figure the person did not type:
	 * this number ends up on the listens and on the stylus meter.
	 */
	function parseTime(raw: string): number | undefined | null {
		const v = (raw ?? '').trim();
		if (!v) return undefined;
		const m = v.match(/^(\d+)\s*[:.]\s*(\d{1,2})$/);
		if (m) {
			const secs = Number(m[2]);
			if (secs > 59) return null;
			return Number(m[1]) * 60 + secs;
		}
		if (/^\d+$/.test(v)) {
			const n = Number(v);
			return n > 0 ? n : null;
		}
		return null;
	}

	async function saveTimeEdit() {
		if (!open) return;
		timeErr = '';
		const next: PhysicalTrack[] = [];
		for (const t of openTracks) {
			const parsed = parseTime(timeEdits[`${t.side}|${t.position}`] ?? '');
			if (parsed === null) {
				timeErr = `"${timeEdits[`${t.side}|${t.position}`]}" isn't a running time — try 4:38.`;
				return;
			}
			next.push({ ...t, duration_secs: parsed ?? null });
		}
		timeBusy = true;
		try {
			const r = await api.setPressingTracks(open.id, next);
			openTracks = next;
			editingTimes = false;
			// Says what it touched beyond the tracklist, because correcting
			// listens and recorded wear is the half that is invisible from here.
			durNote =
				`Saved. ${r.changed} running time${r.changed === 1 ? '' : 's'} changed` +
				(r.listens_updated ? `, ${r.listens_updated} listen${r.listens_updated === 1 ? '' : 's'} corrected` : '') +
				(r.plays_recomputed ? `, ${r.plays_recomputed} side play${r.plays_recomputed === 1 ? '' : 's'} re-measured` : '') +
				'.';
			// The shelf carries the tracklist, so it has to be re-read or the
			// deck and the side cards keep the old lengths.
			await load();
			const fresh = shelf.find((x) => x.id === open?.id);
			if (fresh) open = fresh;
		} catch (e) {
			timeErr = e instanceof Error ? e.message : String(e);
		} finally {
			timeBusy = false;
		}
	}
	let durNote = $state('');

	async function saveMbid() {
		if (!open) return;
		const v = mbidDraft.trim();
		mbidBusy = true;
		durNote = '';
		try {
			await api.updatePressing(open.id, { mbid_release: v || null });
			await load();
			const fresh = shelf.find((x) => x.id === open?.id);
			if (fresh) open = fresh;
			// With an id the lookup is one request against a known release
			// rather than a search, so it is worth going straight on.
			if (v) await fetchDurations();
			else durNote = 'Release ID cleared.';
		} catch (e) {
			durNote = e instanceof Error ? e.message : 'Could not save that';
		} finally {
			mbidBusy = false;
		}
	}

	async function fetchDurations() {
		if (!open) return;
		durBusy = true;
		durNote = '';
		durPreview = null;
		try {
			const p = await api.previewDurations(open.id);
			if (p.complete) {
				durNote = 'Every track already has a running time.';
			} else if (!p.source || !p.durations.some((d) => d.proposed != null)) {
				durNote = p.note ?? 'Nothing with running times was found for this record.';
			} else {
				durPreview = p;
			}
		} catch (e) {
			durNote = e instanceof Error ? e.message : 'Could not look that up';
		} finally {
			durBusy = false;
		}
	}

	async function applyDurations() {
		if (!open || !durPreview) return;
		durBusy = true;
		try {
			const r = await api.applyDurations(open.id, durPreview.durations);
			durPreview = null;
			durNote = `${r.filled} running time${r.filled === 1 ? '' : 's'} filled in` +
				(r.listens_updated ? `, ${r.listens_updated} listen${r.listens_updated === 1 ? '' : 's'} corrected.` : '.');
			// The tracklist and every derived total just changed, and both are
			// server-side — so they are re-read rather than patched here.
			await load();
			const fresh = shelf.find((x) => x.id === open?.id);
			if (fresh) {
				open = fresh;
				openTracks = JSON.parse(fresh.tracks);
			}
		} catch (e) {
			durNote = e instanceof Error ? e.message : 'Could not apply that';
		} finally {
			durBusy = false;
		}
	}

	/** Total of a side in a proposal, counting what it would become. */
	function proposedSideSecs(side: string): number {
		return (durPreview?.durations ?? [])
			.filter((d) => d.side === side)
			.reduce((n, d) => n + (d.proposed ?? d.current ?? 0), 0);
	}

	/** A pack's radius from how much tape it holds: area, not radius, is
	 *  proportional to length, so half the tape is not half the width. */
	const HUB = 10, FULL = 21;
	const pack = (f: number) => Math.sqrt(HUB * HUB + f * (FULL * FULL - HUB * HUB));
	/** Seconds a turn: 2.4 s at a middling pack while playing, a blur while
	 *  winding. Stepped, because every change restarts the CSS animation's
	 *  phase and a reel that hitches once a second reads as broken. */
	function reelSecs(r: number): number {
		const base = wind ? 0.28 : 2.4;
		return Math.round(((base * r) / 15.5) * 10) / 10 || 0.1;
	}

	// One push per *change*, plus the heartbeat below. Keyed on what the server
	// actually cares about, so a second of elapsed time does not become a
	// request — the registry extrapolates position between reports.
	let lastPush = $state('');

	/**
	 *  Which record a lettered side is on, when nobody recorded it.
	 *
	 *  A/B is record one, C/D record two, E/F record three — that is what a side
	 *  letter *means*, and it is the same fact as "which sleeve do I pick up".
	 *  Deriving it rather than depending on a provider having written it down is
	 *  what makes a Discogs-sourced set group: MusicBrainz names the medium each
	 *  track came off, Discogs' tracklist does not, so a double LP looked up by
	 *  barcode — which is the path Discogs wins — arrived with four correct side
	 *  letters and no idea they were two records.
	 *
	 *  Anything that is not a single letter returns null and simply does not
	 *  group: a re-filed record whose sides became `1`…`4` knows nothing about
	 *  discs, and saying so is better than guessing.
	 */
	function discFromSide(side: string): number | null {
		const s = side.trim().toUpperCase();
		if (!/^[A-Z]$/.test(s)) return null;
		return Math.floor((s.charCodeAt(0) - 65) / 2) + 1;
	}

	/** Matched over artist, title, catalogue number and barcode — the four
	 *  things you would have in your hand looking for a record. Accent-folded
	 *  so "Coeur" finds "Cœur", the same fold `normalise_artist` makes on the
	 *  server; without it the shelf disagrees with every other screen. */
	const fold = (v: string) =>
		v.normalize('NFKD').replace(/[\u0300-\u036f]/g, '')
			.replace(/œ/g, 'oe').replace(/æ/g, 'ae').replace(/ß/g, 'ss')
			.toLowerCase();

	async function load() {
		loading = true;
		try {
			shelf = (await api.listShelf()).releases;
			error = '';
		} catch (e) {
			error = String(e).replace(/^API \d+: /, '');
		}
		loading = false;
	}

	/** Open the record a printed label points at: `/shelf?record=<id>`.
	 *
	 *  Opened and nothing more — the side is started by a tap on the panel,
	 *  because a label can be scanned by accident and a listen is something the
	 *  user says happened. The parameter is dropped once read, so a reload or a
	 *  Back does not keep reopening it. */
	async function openFromLabel() {
		const id = Number(new URLSearchParams(location.search).get('record'));
		if (!Number.isInteger(id) || id <= 0) return;
		syncUrl('/shelf');
		const r = shelf.find((x) => x.id === id);
		if (r) await openRelease(r);
		else error = 'That label points at a record that is no longer on this shelf.';
	}

	// ── What the shelf is wearing out ──
	//
	// A stylus is a consumable: it has a life measured in hours and it is the
	// one part of a turntable you are expected to replace. Since v0.54.0 those
	// hours are derived per *component* — a chain variant moves them onto the
	// cartridge that was actually fitted — so the number is finally answerable,
	// and the design file has always had a bar for it.
	//
	// Only wear items appear. A DAC does not wear out, and a row of gear that
	// never needs replacing would bury the one thing that does.
	const WEAR_TYPES = ['cartridge', 'headshell', 'turntable', 'tape-deck', 'transport'];
	/** Rough service life in hours, for the ones with a published figure.
	 *  Conservative on purpose — a bar that says "replace me" early is a
	 *  nuisance, one that says it late has already damaged records. */
	const WEAR_LIFE: Record<string, number> = { cartridge: 1000, headshell: 1000 };
	/** What the thing is, under its own name. The card is headed by the name you
	 *  gave the gear — with two cartridges on one deck that is the only half
	 *  that tells them apart — so the category goes in the subtitle. */
	const WEAR_LABEL: Record<string, string> = {
		cartridge: 'Cartridge & stylus',
		headshell: 'Headshell',
		turntable: 'Turntable',
		'tape-deck': 'Tape deck',
		transport: 'Transport'
	};
	/** What the hours are hours *of*. Only a cartridge has a stylus; a deck or a
	 *  transport wears in its own way and calling its total "stylus hours" would
	 *  be describing a part it doesn't have. */
	const WEAR_METER: Record<string, string> = { cartridge: 'Stylus hours' };

	async function loadGear() {
		// Neither is fatal: a shelf with no chains configured still plays sides,
		// the picker just has nothing to offer.
		try { chains = (await api.getChains()).chains; } catch { chains = []; }
		try { gear = (await api.getEquipment()).equipment; } catch { gear = []; }
	}

	async function search() {
		searching = true;
		candidates = [];
		searchNotes = [];
		searched = false;
		try {
			const r = await api.lookupPressing({
				barcode, catalog_number: catno, artist: qArtist, release: qRelease, kind: lookupKind
			});
			candidates = r.candidates;
			searchNotes = r.notes;
			discogsEnabled = r.discogs_enabled;
			searched = true;
		} catch (e) {
			searchNotes = [String(e).replace(/^API \d+: /, '')];
			searched = true;
		}
		searching = false;
	}

	/** A Discogs search hit carries no tracklist — fetch it before shelving. */
	async function shelve(c: ReleaseCandidate) {
		let full = c;
		if (c.source === 'discogs' && !c.tracks.length && c.discogs_id) {
			try {
				full = (await api.discogsRelease(c.discogs_id)).candidate;
			} catch {
				// Shelve it anyway: a record with no tracklist is still a record
				// you own, and the sides can be typed in later.
			}
		}
		try {
			const r = await api.addPressing({
				...full, kind: lookupKind, tracks: full.tracks ?? [],
				purchased_at: fromDateInput(buyDate)
			});
			adding = false;
			candidates = [];
			barcode = catno = qArtist = qRelease = buyDate = '';
			await load();
			// Said rather than left to be noticed: pulling twenty-nine images is
			// most of why shelving from MusicBrainz beats typing it in, and it is
			// invisible until the record is opened.
			if (r.images) error = '';
			addedNote = r.images
				? `Added, with ${r.images} image${r.images === 1 ? '' : 's'} from the Cover Art Archive.`
				: 'Added.';
		} catch (e) {
			searchNotes = [String(e).replace(/^API \d+: /, '')];
		}
	}

	let panelEl = $state<HTMLElement | null>(null);

	// ── Where the detail slots in ──
	// The panel spans a whole grid row and is inserted after the last card of the
	// row the open one is in, so the cards above it never reflow and the ones
	// below simply move down. That needs the *actual* column count, which
	// `auto-fill` + `minmax(260px, 1fr)` settles at layout time — so it is read
	// off the computed grid rather than re-derived from the viewport width,
	// which would be a second copy of the same rule, free to disagree.
	/** Honoured for the slot's unroll the same way the deck's animations are —
	 *  a transition duration is the one thing a CSS media query cannot reach. */
	const reducedMotion =
		typeof window !== 'undefined' &&
		window.matchMedia?.('(prefers-reduced-motion: reduce)').matches;

	let gridEl = $state<HTMLElement | null>(null);
	let cols = $state(1);
	let gridObserver = $state<ResizeObserver | null>(null);

	function measureCols() {
		if (!gridEl) return;
		const template = getComputedStyle(gridEl).gridTemplateColumns;
		const n = template ? template.split(' ').filter(Boolean).length : 0;
		// `none` before first layout, and on a browser without a computed
		// template. One column is the safe reading: the panel lands directly
		// under the card, which is where it belongs in a single-column layout
		// and is merely early in any other.
		cols = Math.max(1, n);
	}

	async function openRelease(r: PhysicalRelease) {
		open = r;
		playMsg = '';
		imageNote = '';
		lightbox = -1;
		playChain = r.chain_id;
		playGear = r.equipment_id;
		purchased = toDateInput(r.purchased_at);
		acquiredAs = r.acquired_as ?? '';
		acquiredFrom = r.acquired_from ?? '';
		livesIn = r.location ?? '';
		edition = r.edition ?? '';
		labelName = r.label ?? '';
		country = r.country ?? '';
		tapeMinutes = r.tape_minutes ?? null;
		try {
			openTracks = JSON.parse(r.tracks) as PhysicalTrack[];
		} catch {
			openTracks = [];
		}
		void loadImages(r.id);
		void loadSides(r.id);
		// The panel opens right under its own row now, so this is only for the
		// case where the row itself is near the bottom of the viewport and the
		// detail would unroll off-screen. `nearest` is what keeps it from
		// yanking a card that is already comfortably in view.
		await tick();
		panelEl?.scrollIntoView({ behavior: 'smooth', block: 'nearest' });
	}

	// ── Scans ──

	/** How often each side of this pressing has been played.
	 *
	 *  Only the sides with plays come back — a side nobody has turned over is
	 *  absent rather than zeroed, because the tracklist is what knows a side
	 *  exists. Keyed for lookup, so the card can zero-fill it itself.
	 *
	 *  Guarded on the id for the same reason `loadImages` is: opening a second
	 *  record while the first is still in flight would otherwise paint the
	 *  first record's plays onto it. */
	async function loadSides(id: number) {
		sideStatsFor = id;
		sideStats = {};
		try {
			const r = await api.sidePlays(id);
			if (sideStatsFor !== id) return;
			sideStats = Object.fromEntries(r.sides.map((x) => [x.side.toUpperCase(), x]));
		} catch (e) {
			// Not worth a message of its own: the panel still plays sides, it
			// just cannot say how often they have been played.
			console.warn('side plays', e);
		}
	}

	async function loadImages(id: number) {
		// Guarded on the id rather than a boolean: opening a second record while
		// the first is still loading would otherwise paint its sleeve here.
		imagesFor = id;
		images = [];
		try {
			const r = await api.pressingImages(id);
			if (imagesFor === id) images = r.images;
		} catch (e) {
			if (imagesFor === id) imageNote = String(e).replace(/^API \d+: /, '');
		}
	}

	/** Ask the archive again. Idempotent on the provider's own image id, so this
	 *  picks up a booklet somebody uploaded since and leaves the rest alone. */
	async function fetchArt() {
		if (!open) return;
		imagesBusy = true;
		imageNote = '';
		try {
			const r = await api.fetchPressingImages(open.id);
			imageNote = r.notes.length
				? r.notes.join(' · ')
				: r.stored
					? `Found ${r.total} image${r.total === 1 ? '' : 's'}.`
					: 'Nothing new — you already have everything the archive holds.';
			await loadImages(open.id);
			await load();
		} catch (e) {
			imageNote = String(e).replace(/^API \d+: /, '');
		}
		imagesBusy = false;
	}

	async function uploadScans(e: Event) {
		const input = e.currentTarget as HTMLInputElement;
		const files = Array.from(input.files ?? []);
		if (!open || !files.length) return;
		imagesBusy = true;
		imageNote = '';
		try {
			// Sorted by name, because a booklet scanned page by page comes off a
			// scanner as `page-01.jpg`… and the file picker's own order is the
			// operating system's business, not page order.
			files.sort((a, b) => a.name.localeCompare(b.name, undefined, { numeric: true }));
			const r = await api.uploadPressingImages(open.id, files, uploadKind);
			imageNote = `Added ${r.ids.length} scan${r.ids.length === 1 ? '' : 's'}.`;
			await loadImages(open.id);
			await load();
		} catch (err) {
			imageNote = String(err).replace(/^API \d+: /, '');
		}
		imagesBusy = false;
		input.value = '';
	}

	async function removeImage(img: PhysicalImage) {
		if (!open) return;
		const own = img.provider === 'upload';
		if (!confirm(own
			? 'Delete this scan? The file is removed from the server and cannot be recovered.'
			: 'Remove this image from the shelf? It stays at the provider and can be fetched again.')) return;
		try {
			await api.deletePressingImage(img.id);
			lightbox = -1;
			await loadImages(open.id);
			await load();
		} catch (e) {
			imageNote = String(e).replace(/^API \d+: /, '');
		}
	}

	/** Re-file an image the provider guessed wrong about — Discogs says only
	 *  "primary" or "secondary", so everything but the cover lands in Other. */
	async function refile(img: PhysicalImage, kind: string) {
		if (!open || kind === img.kind) return;
		try {
			await api.updatePressingImage(img.id, { kind });
			await loadImages(open.id);
		} catch (e) {
			imageNote = String(e).replace(/^API \d+: /, '');
		}
	}

	function lightboxKeys(e: KeyboardEvent) {
		if (lightbox < 0) return;
		if (e.key === 'Escape') lightbox = -1;
		if (e.key === 'ArrowRight') lightbox = (lightbox + 1) % flat.length;
		if (e.key === 'ArrowLeft') lightbox = (lightbox - 1 + flat.length) % flat.length;
	}

	// ── Shelf keeping ──

	/** Save the fields that describe the object rather than the music: when you
	 *  bought it, and what it goes on. */
	async function saveMeta() {
		if (!open) return;
		savingMeta = true;
		try {
			await api.updatePressing(open.id, {
				purchased_at: fromDateInput(purchased),
				chain_id: playChain,
				equipment_id: playGear,
				// Empty is a real answer — "I don't actually remember" — so it
				// clears rather than being skipped. Both fields are nullable and
				// null means nobody said, never "new".
				acquired_as: acquiredAs || null,
				acquired_from: acquiredFrom.trim() || null,
				location: livesIn.trim() || null,
				edition: edition.trim() || null,
				label: labelName.trim() || null,
				country: country.trim() || null,
				// Cassettes only: the server refuses a length on anything else.
				...(open.kind === 'cassette' ? { tape_minutes: tapeMinutes } : {})
			});
			await load();
			const fresh = shelf.find((x) => x.id === open?.id);
			if (fresh) open = fresh;
		} catch (e) {
			error = String(e).replace(/^API \d+: /, '');
		}
		savingMeta = false;
	}

	/**
	 * Move a record to another shelf.
	 *
	 * The picker when you add something is what you *thought* you were adding;
	 * the release's own medium is what it is. A box set looked up by barcode
	 * could be filed as vinyl while MusicBrainz says all five media are CDs, and
	 * until now there was no way to move it — which is how a five-CD set ends up
	 * on the vinyl shelf with 76 tracks split into two sides.
	 *
	 * Changing this rewrites the sides, because what a side *is* depends on the
	 * medium. The tracklist is refetched rather than patched locally, since the
	 * server is the one that did the splitting.
	 */
	let changingKind = $state(false);
	async function changeKind(kind: Kind) {
		if (!open || open.kind === kind) return;
		changingKind = true;
		playMsg = '';
		try {
			const res = await api.updatePressing(open.id, { kind });
			await load();
			const fresh = shelf.find((x) => x.id === open?.id);
			if (fresh) {
				open = fresh;
				try { openTracks = JSON.parse(fresh.tracks) as PhysicalTrack[]; } catch { openTracks = []; }
			}
			playMsg = res.sides_rewritten
				? `Moved to ${KIND_LABEL[kind]} — the ${isDisc(kind) ? 'discs' : 'sides'} were worked out again.`
				: `Moved to ${KIND_LABEL[kind]}.`;
		} catch (e) {
			error = String(e).replace(/^API \d+: /, '');
		}
		changingKind = false;
	}

	/**
	 * Record a side.
	 *
	 * `releaseId` names the record being acted on. The deck is a band at the
	 * top of the page and is visible whichever panel is expanded below it — or
	 * none at all, which is every first paint after a reload. This used to read
	 * `open` regardless, which broke two ways and both silently:
	 *
	 * * **No panel open** — it returned at the first line, so pressing Record
	 *   when a side finished did nothing whatsoever. Reopening the record, or
	 *   reloading the page, made the same click work, which is what made it
	 *   look intermittent.
	 * * **A different record's panel open** — worse: it posted the side to
	 *   *that* record instead, writing the listens onto something that was
	 *   never played, and with none of the deck's observations attached.
	 */
	async function play(side: string, startedAt?: number, releaseId?: number) {
		const id = releaseId ?? open?.id;
		if (id == null) return;
		// The record itself, which may not be the open one — and may not be in the
		// shelf list yet on a first paint, hence the spin's own description.
		const rel = shelf.find((x) => x.id === id) ?? (open?.id === id ? open : null);
		const kind = rel?.kind ?? (spinning?.releaseId === id ? spinMeta?.kind : null) ?? 'vinyl';
		const isOpenOne = open?.id === id;
		playing = true;
		playMsg = '';
		// Did *this* deck run the side, or is this the "already played" path?
		// Everything the deck observed — outcomes, where it started, where the
		// tape ended up — is only meaningful in the first case.
		const ranHere = !!(spinning && spinning.releaseId === id);
		try {
			const r = await api.playSide(id, {
				side,
				started_at: startedAt,
				// What it ran through. Sent explicitly rather than left to the
				// stored default so that changing the picker for one side takes
				// effect on that side, and is remembered for the next.
				//
				// Only when the pickers belong to *this* record: they are loaded
				// when a panel opens, so sending them from the deck with another
				// record expanded would attribute the side to that one's chain.
				// Omitted, the server falls back to the pressing's own default,
				// which is the right answer anyway.
				chain_id: isOpenOne ? playChain : undefined,
				equipment_id: isOpenOne ? playGear : undefined,
				// Only when this deck ran the side; "already played" has none.
				tracks: ranHere ? spinning?.outcomes : undefined,
				// Where the needle went down. Without this every track before it
				// is recorded as having played.
				from_position: ranHere ? fromPosition : undefined,
				// Where the needle came up, when it was one song rather than a
				// side. Everything after it is left unwritten for the reason
				// everything before `from_position` is — a track nobody reached
				// is not a track they skipped.
				to_position: ranHere ? (toPosition ?? undefined) : undefined,
				// Where the tape ends up. Only when it came off part-way — a side
				// played to the end has wound through, and the server treats an
				// absent value as "wind it back". Cassettes only; the server
				// refuses it for anything else rather than trusting the caller.
				// `spinElapsed` is already a position *within the side* — it counts
				// from the start of the side, not from where the needle went
				// down — so adding `startSecs` again double-counts it and parks
				// the tape past its own end.
				//
				// Absent only when the whole side ran out, which winds the tape
				// to the end of the side (the start of the other). One song that
				// finished has *not* wound the tape on, so it says where it is.
				parked_secs:
					ranHere && kind === 'cassette' && !(toPosition == null && spinLeft === 0)
						? Math.min(spinElapsed, spinTotal)
						: undefined
			});
			const sk = r.skipped ?? 0;
			playMsg = r.listens_added || sk
				? `${unit(kind)} ${side} — ${r.listens_added} listen${r.listens_added === 1 ? '' : 's'} recorded` +
					(sk ? `, ${sk} skipped.` : '.')
				: `${unit(open?.kind ?? 'vinyl')} ${side} was already recorded at that time.`;
			// The flip reminder is the whole point of tracking sides: you are
			// away from the screen while it plays, and the next thing you do is
			// turn it over.
			// Carries the record, not just the letter — see `flip`. `load()` above
		// has just refreshed the shelf, so the row is there; falling back to the
		// open panel covers the first paint.
		const flipOn = shelf.find((x) => x.id === id) ?? (open?.id === id ? open : null);
		flip = r.next_side && flipOn ? { release: flipOn, side: r.next_side } : null;
			saveSpinning(null);
			await load();
			const fresh = shelf.find((x) => x.id === open?.id);
			if (fresh) open = fresh;
			// The side count is the thing that just changed, and it is derived
			// server-side — so it is re-read rather than incremented here, or the
			// panel and the database become two answers to one question. Keyed on
			// `id`, because the deck can record a side while a *different*
			// record's panel is the one expanded.
			if (sideStatsFor === id) await loadSides(id);
		} catch (e) {
			playMsg = String(e).replace(/^API \d+: /, '');
		}
		playing = false;
	}

	async function remove(r: PhysicalRelease) {
		if (!confirm(`Remove “${r.title}” from the shelf? Listens already recorded are kept.`)) return;
		try {
			await api.deletePressing(r.id);
			if (open?.id === r.id) open = null;
			await load();
		} catch (e) {
			error = String(e).replace(/^API \d+: /, '');
		}
	}

	function sideSecs(side: string, release?: PhysicalRelease | null): number {
		// Defaults to the open record's tracks, but takes any record — the
		// countdown has to keep running while you browse the rest of the shelf.
		let list = openTracks;
		if (release && release.id !== open?.id) {
			try {
				list = JSON.parse(release.tracks) as PhysicalTrack[];
			} catch {
				list = [];
			}
		}
		return list.filter((t) => t.side === side).reduce((n, t) => n + (t.duration_secs ?? 180), 0);
	}

	// Whether a Shared Spool is running, so the deck can say that the sides it
	// records are being offered to other people. Read once — a sitting starts
	// and ends on the Patch page, and polling for it from here would be a
	// request every few seconds to learn something that changes twice an
	// evening. Refreshed on focus with the rest of the deck state.
	let sitting = $state<SpoolView | null>(null);
	/** Whether starting one is even possible: with nobody patched there is
	 *  nobody a sitting could contain, and offering it would be offering a
	 *  dialog with an empty guest list. */
	let canSpool = $state(false);

	async function loadSitting() {
		try {
			const r = await api.getSpool();
			sitting = r.spool && !r.spool.ended_at && r.spool.my_state === 'joined' ? r.spool : null;
			if (!sitting && !canSpool) {
				const d = await api.getPatchDecks();
				canSpool = [...d.following, ...d.followers].some((p) => p.state === 'accepted');
			}
		} catch {
			/* the bar simply does not render */
		}
	}

	onMount(() => {
		void loadSpinning();
		void loadSitting();
		// Drives the countdown and the "side is over" prompt. One second is the
		// right resolution for a twenty-minute side and costs nothing.
		const tick = setInterval(() => (nowSec = Math.floor(Date.now() / 1000)), 1000);
		// The heartbeat. Ten seconds against the registry's own ten-second grace
		// on a finished track, so a paused record never falls off the dashboard
		// between reports.
		const beat = setInterval(() => { if (spinning) void pushDeck(); }, 10_000);
		// Now that the deck lives on the server, another device can change it.
		// Re-reading on focus is enough: nobody watches two screens at once, and
		// polling would fight with the local edits this tab is making.
		const refocus = () => {
			void loadSpinning();
			void loadSitting();
		};
		window.addEventListener('focus', refocus);
		void load().then(openFromLabel);
		loadGear();
		return () => {
			clearInterval(tick);
			clearInterval(beat);
			window.removeEventListener('focus', refocus);
			gridObserver?.disconnect();
		};
	});
	let TAPE_LENGTHS = $derived(tapeMinutes != null && !COMMON_TAPES.includes(tapeMinutes)
		? [...COMMON_TAPES, tapeMinutes].sort((a, b) => a - b)
		: COMMON_TAPES);
	/** The gallery, grouped and in shelf order. The archive's own ordering is
	 *  kept *within* a group — it puts a booklet in page order, and no rule
	 *  invented here beats an editor who had the thing in their hands. */
	let gallery = $derived([...new Set(images.map((i) => i.kind))]
		.sort((a, b) => kindRank(a) - kindRank(b) || a.localeCompare(b))
		.map((k) => ({ kind: k, items: images.filter((i) => i.kind === k) })));
	/** Flattened in the same order, so the lightbox's arrows walk the page the
	 *  way it reads rather than the order rows happen to come back in. */
	let flat = $derived(gallery.flatMap((g) => g.items));
	let paused = $derived(!!spinning?.pausedAt);
	// `nowSec` is named in the statement itself, not merely read inside the
	// function: a Svelte reactive block depends on what it *syntactically*
	// references, so tracking it through a call never happens. Written the
	// obvious way first, this fired once per side and stamped only track one —
	// which looks exactly like the bug it was meant to fix.
	$effect.pre(() => {
		if (nowSec && spinning && !paused) untrack(() => noteCurrentTrack());
	});
	/** Tracks on the open record with no running time. */
	let missingDurations = $derived(openTracks.filter((t) => t.duration_secs == null).length);
	$effect.pre(() => {
		mbidDraft = open?.mbid_release ?? '';
	});
	/**
	 *  Each side's running time, or `null` where the pressing does not know it.
	 *
	 *  Two bugs in one line, both of which `{formatDuration(sideSecs(side))}`
	 *  had. It was **stale**: a template expression re-runs when the variables
	 *  it *names* change, and `sideSecs` reads `openTracks` inside its own body,
	 *  so filling the running times in updated every track row and left the
	 *  heading reading the old total until a reload. The same trap that made
	 *  `noteCurrentTrack` fire once per side. And it was **untrue**: `sideSecs`
	 *  substitutes three minutes a track, so a side nobody has durations for
	 *  announced a length anyway — which is exactly what put `18:00` on the deck.
	 *
	 *  Naming `openTracks` here is what makes it reactive; returning `null`
	 *  rather than a sum is what stops it inventing one.
	 */
	let sideTotals = $derived(new Map<string, number | null>(
		[...new Set(openTracks.map((t) => t.side))].map((sd) => {
			const on = openTracks.filter((t) => t.side === sd);
			return [
				sd,
				on.every((t) => t.duration_secs != null)
					? on.reduce((n, t) => n + (t.duration_secs ?? 0), 0)
					: null
			];
		})
	));
	/** Elapsed and remaining for the side currently on. */
	// Wall clock minus time spent stopped. A paused record is not playing.
	let spinElapsed = $derived(spinning
		? Math.max(0, (spinning.pausedAt ?? nowSec) - spinning.startedAt - spinning.pausedTotal) +
			(spinning.startSecs ?? 0)
		: 0);
	/** Is the side that's on the one belonging to the record being shown? */
	let spinHere = $derived(!!(spinning && open && spinning.releaseId === open.id));
	let nowTrack = $derived(spinning && spinHere ? sideTracks(spinning.side)[currentIndex(spinning)] : null);
	let skippedSoFar = $derived(spinning?.outcomes.filter((o) => o.skipped).length ?? 0);
	/** The record that's on, whichever one it is. */
	let spinRelease = $derived(spinning ? shelf.find((r) => r.id === spinning?.releaseId) ?? null : null);
	/**
	 *  The tracks this play covers, as an *end mark within the side*.
	 *
	 *  `spinElapsed` counts from the start of the side rather than from the
	 *  needle drop — `startSecs` carries the tracks before it — so the deck's
	 *  total has to be measured the same way: everything up to and including
	 *  the last track that will be recorded. A one-song play therefore ends
	 *  where that song ends, not where the side does.
	 */
	let spinCovered = $derived(spinning
		? sideTracks(spinning.side, spinRelease).filter(
				(t) => toPosition == null || t.position <= toPosition
			)
		: []);
	let spinTotal = $derived(spinCovered.reduce((n, t) => n + (t.duration_secs ?? 180), 0));
	let spinLeft = $derived(Math.max(0, spinTotal - spinElapsed));
	let spinPct = $derived(spinTotal ? Math.min(100, (spinElapsed / spinTotal) * 100) : 0);
	/**
	 *  Whether the side's running time is a fact or a placeholder.
	 *
	 *  `sideSecs` falls back to three minutes a track, which is fine for
	 *  *spacing* timestamps and is not a length. Fallen came off Discogs with
	 *  `duration_secs: null` on every track, so its six-track side A totalled
	 *  6 × 180 = exactly 18:00 — and the deck then announced the side finished,
	 *  stopped the platter and lifted the arm while Tourniquet was still
	 *  playing. Four assertions, all resting on a number nobody measured.
	 *
	 *  One unknown track is enough to make the total unknown: the sum is only
	 *  as good as its worst term.
	 */
	let spinLengthKnown =
		$derived(spinCovered.length > 0 && spinCovered.every((t) => t.duration_secs != null));
	/** The side is over *and we can say so*. The deck never observes the end of
	 *  a record — only the person does, which is what Record it is for — so
	 *  without a real running time this stays false and nothing is claimed. */
	let spinOver = $derived(spinLengthKnown && spinLeft === 0);
	/** Where the tape is right now: the clock, or a wind in progress. */
	let tapePos = $derived(wind ? windPos : spinElapsed);
	/** One side of the tape on the deck, for the reels. */
	let deckTapeLen = $derived(spinning && spinRelease?.kind === 'cassette'
		? tapeLen(spinRelease, spinning.side)
		: spinTotal);
	let tapeFrac = $derived(deckTapeLen > 0 ? Math.min(1, Math.max(0, tapePos / deckTapeLen)) : 0);
	let packL = $derived(pack(1 - tapeFrac));
	let packR = $derived(pack(tapeFrac));
	/** What the hero deck draws. Falls back to the server's own description of
	 *  the spin, so the deck is right even before the shelf list has arrived —
	 *  which is the first paint after a reload, and every paint on a device that
	 *  has never opened this record. */
	let deckRelease = $derived(spinRelease ??
		(spinMeta
			? { kind: spinMeta.kind, title: spinMeta.title, artist: spinMeta.artist }
			: null));
	/** Something is on, but you're looking at a different record. The hero deck
	 *  at the top of the page covers the "where did it go" case now, so this is
	 *  only used to explain why *this* record's Start buttons are disabled. */
	let spinElsewhere = $derived(!!(spinning && !spinHere));
	/** The track the clock is inside, whichever record is on — unlike
	 *  `nowTrack`, which is scoped to the one being *looked at*. The deck has to
	 *  keep reporting while you browse the rest of the shelf, so the push reads
	 *  this one. */
	let spinTrack = $derived(spinning ? sideTracks(spinning.side, spinRelease)[currentIndex(spinning)] ?? null : null);
	/** The theatre, for whatever is on the platter.
	 *
	 *  **Live, so it names nothing.** It used to address the reader at the track
	 *  playing when the link was clicked, which meant the words stopped at the
	 *  end of that track while the side played on. A bare `/lyrics` follows the
	 *  deck instead — and the shelf pushes an exact playhead, so it follows the
	 *  side track by track without anything here having to say so.
	 *
	 *  Still gated on there being a track: the link is about something being on,
	 *  and offering it to an empty deck is offering an empty reader. */
	let spinLyricsHref = $derived(spinTrack && deckRelease ? '/lyrics' : null);
	/** Seconds into the current track, not into the side. */
	let trackElapsed = $derived.by(() => {
		if (!spinning || !spinTrack) return 0;
		const list = sideTracks(spinning.side, spinRelease);
		const before = list
			.slice(0, currentIndex(spinning))
			.reduce((n, t) => n + (t.duration_secs ?? 180), 0);
		return Math.max(0, spinElapsed - before);
	});
	$effect.pre(() => {
		const key = spinning && spinTrack
			? `${spinning.releaseId}|${spinning.side}|${spinTrack.position}|${paused}`
			: '';
		if (key !== lastPush) {
			lastPush = key;
			if (key) untrack(() => void pushDeck());
		}
	});
	let sides = $derived([...new Set(openTracks.map((t) => t.side))].sort());
	/** Which disc each side belongs to, where the pressing recorded it. */
	/**
	 *  "Yours for 3 days — bought 22 Aug 2026", built as one string.
	 *
	 *  Assembled here rather than out of `{#if}` fragments in the markup: Svelte
	 *  trims the whitespace at the end of a text node before a block closes, so
	 *  the version that read `… — {/if}bought` rendered "—bought". Cheap to miss
	 *  and only visible on the page.
	 *
	 *  The "yours for" half is dropped whole when there is no duration to state
	 *  — a purchase date in the future, which is a typo — rather than printing
	 *  the preposition with nothing after it. The date itself still shows, so
	 *  the mistake stays visible.
	 */
	let ownedLine = $derived.by(() => {
		if (!open) return '';
		// How it came to be yours reads as part of the sentence rather than as a
		// badge: "bought used from Oxfam, 22 Aug 2026" is the story, and a
		// coloured pill saying USED is not.
		const how = ACQUIRED_AS.find((a) => a.k === open?.acquired_as)?.label.toLowerCase();
		const where = open.acquired_from?.trim();
		if (!open.purchased_at) {
			// No date is not no story: a gift from someone is worth saying on its
			// own, and inventing a date to hang it on would be worse.
			if (!how && !where) return '';
			const opener = how ? how[0].toUpperCase() + how.slice(1) : 'Acquired';
			return [opener, where && `from ${where}`].filter(Boolean).join(' ');
		}
		const held = ownedFor(open.purchased_at);
		const when = formatDateTime(open.purchased_at).split(',')[0];
		const bought = [how ?? 'bought', where && `from ${where}`].filter(Boolean).join(' ');
		return held ? `Yours for ${held} — ${bought}, ${when}` : `${bought}, ${when}`;
	});
	/**
	 *  A recorded disc wins over the derived one. MusicBrainz knows the real
	 *  media structure, and a set whose sides do not run two-to-a-record — a
	 *  bonus 7", an etched side — is exactly the case the letter rule gets
	 *  wrong and the provider gets right.
	 */
	let discOfSide = $derived(new Map<string, number | null>(
		sides.map((sd) => [sd, openTracks.find((t) => t.side === sd)?.disc ?? discFromSide(sd)])
	));
	/**
	 *  Whether to head the sides with which record they are on.
	 *
	 *  Two refusals, and both are the honest answer rather than tidiness. A
	 *  partially-known set would have the heading assert something for some
	 *  sides and not others — so it groups only when *every* side knows, whether
	 *  that is because the provider said so or because the side is a letter. And
	 *  a single record needs no heading: "Record 1" over one LP is a label with
	 *  nothing to distinguish it from.
	 */
	let groupByDisc =
		$derived(!!open &&
		// A disc's "side" *is* its disc number, so a heading here would repeat
		// the card underneath it word for word.
		!isDisc(open.kind) &&
		sides.length > 0 &&
		sides.every((sd) => discOfSide.get(sd) != null) &&
		new Set(sides.map((sd) => discOfSide.get(sd))).size > 1);
	/** Sides that carry plays but are not on the tracklist any more.
	 *
	 *  Re-filing a release rewrites its sides — a vinyl's A/B becomes a CD's 1 —
	 *  while the plays keep the label they were recorded under. Hiding those
	 *  would leave the sides adding up to less than the record's own total with
	 *  nothing to say why, which is the paired-counts trap in a new place. */
	let strandedSides = $derived(Object.values(sideStats)
		.filter((x) => !sides.some((sd) => sd.toUpperCase() === x.side.toUpperCase()))
		.sort((a, b) => a.side.localeCompare(b.side)));
	let q = $derived(fold(query.trim()));
	let shown = $derived(shelf
		.filter((r) => filter === 'all' || r.kind === filter)
		.filter(
			(r) =>
				!q ||
				fold(
					`${r.artist} ${r.title} ${r.catalog_number ?? ''} ${r.barcode ?? ''} ` +
						`${r.label ?? ''} ${r.edition ?? ''} ${r.location ?? ''}`
				).includes(q)
		));
	let wearItems = $derived(gear
		// A sold cartridge's stylus is someone else's to watch (#165).
		.filter((g) => WEAR_TYPES.includes(g.equipment_type) && g.total_hours > 0 && !isGone(g))
		.sort((a, b) => b.total_hours - a.total_hours));
	// The grid element only exists once there is something to show, and a filter
	// that empties the shelf destroys it — so this re-attaches rather than
	// measuring once at mount.
	$effect.pre(() => {
		if (gridEl && !gridObserver && typeof ResizeObserver !== 'undefined') {
			gridObserver = new ResizeObserver(measureCols);
			gridObserver.observe(gridEl);
			untrack(() => measureCols());
		}
	});
	let openIndex = $derived(open ? shown.findIndex((r) => r.id === open?.id) : -1);
	/** Index of the card the panel follows — the end of the open card's row, or
	 *  the last card when that row is short. */
	let slotAfter =
		$derived(openIndex < 0 ? -1 : Math.min(shown.length - 1, (Math.floor(openIndex / cols) + 1) * cols - 1));
</script>

<svelte:head><title>The Shelf — Tapedeck</title></svelte:head>

<div style="display:flex;align-items:flex-end;justify-content:space-between;gap:16px;flex-wrap:wrap;margin-bottom:6px;">
	<div>
		<h1 class="h-display" style="font-size:34px;margin:0;">The Shelf</h1>
		<p style="margin:6px 0 0;color:var(--td-muted);font-size:15px;">
			Records, tapes and discs you own, and what you actually put on. Playing a
			side or a disc records every track on it.
		</p>
	</div>
	<div style="display:flex;gap:8px;flex-wrap:wrap;">
		<!-- Export and import both live in Settings → Data now. Having the way
		     *out* of the shelf on this page and the way *in* nowhere at all was
		     the inconsistency; a link keeps it discoverable from here without
		     being a second copy of the controls. -->
		<a class="btn btn-secondary" href="/settings#data"
			title="Export or import the shelf — pressings, sides played, gear, and your own scans">
			Export &amp; import
		</a>
		<a class="btn btn-secondary" href="/shelf/labels"
			title="Print QR labels that open a record here, ready to play">
			Labels
		</a>
		<button class="btn btn-primary" onclick={() => (adding = !adding)}>
			{adding ? 'Cancel' : 'Add to the shelf'}
		</button>
	</div>
</div>

{#if adding}
	<div class="panel" style="border-radius:22px;padding:24px;margin:18px 0;">
		<div style="display:flex;gap:8px;margin-bottom:16px;">
			{#each ['vinyl', 'cassette', 'cd', 'sacd'] as k}
				<button class="chip" class:on={lookupKind === k} onclick={() => (lookupKind = k as Kind)}>
					{KIND_LABEL[k]}
				</button>
			{/each}
		</div>

		<div style="display:grid;grid-template-columns:repeat(auto-fit,minmax(200px,1fr));gap:12px;">
			<div class="field">
				<label for="f-bar">Barcode</label>
				<input id="f-bar" class="input" bind:value={barcode} placeholder="724358213614"
					onkeydown={(e) => e.key === 'Enter' && search()}>
			</div>
			<div class="field">
				<label for="f-cat">Catalogue number</label>
				<input id="f-cat" class="input" bind:value={catno} placeholder="SHVL 804"
					onkeydown={(e) => e.key === 'Enter' && search()}>
			</div>
			<div class="field">
				<label for="f-art">Artist</label>
				<input id="f-art" class="input" bind:value={qArtist} placeholder="Pink Floyd"
					onkeydown={(e) => e.key === 'Enter' && search()}>
			</div>
			<div class="field">
				<label for="f-rel">Release</label>
				<input id="f-rel" class="input" bind:value={qRelease} placeholder="The Wall"
					onkeydown={(e) => e.key === 'Enter' && search()}>
			</div>
			<div class="field">
				<label for="f-buy">Bought on</label>
				<input id="f-buy" class="input" type="date" bind:value={buyDate}>
			</div>
		</div>

		<div style="display:flex;align-items:center;gap:12px;margin-top:14px;flex-wrap:wrap;">
			<button class="btn btn-primary" onclick={search} disabled={searching}>
				{searching ? 'Looking…' : 'Look it up'}
			</button>
			<span style="font-size:12.5px;color:var(--td-muted);">
				A barcode is the surest match. Older pressings often have only a
				catalogue number.
			</span>
		</div>

		{#if searched && discogsEnabled === false}
			<p style="font-size:12.5px;color:var(--td-muted-2);margin:12px 0 0;">
				Searching MusicBrainz only — Discogs isn't configured on this server, and
				it's usually better at identifying a specific pressing from a barcode.
				An admin can add a token in Settings.
			</p>
		{/if}

			{#each searchNotes as n}
				<p style="font-size:13px;color:#b2622d;margin:10px 0 0;">{n}</p>
			{/each}

			{#if addedNote}
				<p style="font-size:13px;color:var(--td-good-fg);margin:10px 0 0;">{addedNote}</p>
			{/if}

		{#if candidates.length}
			<div style="margin-top:18px;">
				{#each candidates as c}
					<div class="cand">
						<div style="flex:1;min-width:0;">
							<div style="font-weight:600;font-size:15px;">{c.artist} — {c.title}</div>
							<div style="font-size:12.5px;color:var(--td-muted);margin-top:3px;">
								{[c.year, c.country, c.format, c.catalog_number].filter(Boolean).join(' · ')}
								· {c.tracks.length ? `${c.tracks.length} tracks` : 'tracklist fetched on add'}
								· <span style="text-transform:capitalize;">{c.source}</span>
							</div>
						</div>
						<button class="btn btn-secondary" onclick={() => shelve(c)}>Add</button>
					</div>
				{/each}
			</div>
		{:else if searched && !searchNotes.length}
			<p style="font-size:13px;color:var(--td-muted);margin:14px 0 0;">
				Nothing found. Try the catalogue number from the spine, or just the artist
				and release.
			</p>
		{/if}
	</div>
{/if}

<!-- The "… is on" banner that used to sit here is gone: the hero deck below
     is now always at the top of this page and says the same thing with the
     record drawn, so the two were a duplicate stacked on each other. The
     banner still earns its place *elsewhere* in the app, where there is no
     deck — this page is the one screen that has one. -->

<!-- The decks are on the page whether or not anything is on them. An empty
     shelf otherwise opens on a wall of text, and this is a screen about
     objects — the platter sitting still is also the honest signal that
     nothing is playing, which is the rule the dashboard's reels follow. -->
{#if spinning && deckRelease}
	<div class="deck deck-hero" class:done={spinOver} class:paused>
		{#if deckRelease.kind === 'vinyl'}
			<!-- The deck, drawn as the design has it: a platter turning at
			     a real 33⅓ — one revolution every 1.8s — and a tonearm that
			     swings down onto the record when a side starts and lifts
			     when it stops. The arm is the detail that makes it read as
			     a turntable rather than a spinning circle. -->
			<svg viewBox="0 0 150 130" width="132" height="114" class="rig" aria-hidden="true">
				<g class="platter" style="transform-origin:60px 66px;">
					<circle cx="60" cy="66" r="54" fill="#16120d" />
					<circle cx="60" cy="66" r="52" fill="#0d0a07" />
					{#each [44, 37, 30, 23] as r}
						<circle cx="60" cy="66" r={r} fill="none" stroke="#241f18" stroke-width="1" />
					{/each}
					<circle cx="60" cy="66" r="19" fill="var(--td-accent)" />
					<circle cx="60" cy="66" r="15" fill="none" stroke="#f4e7cf" stroke-width="1" opacity=".55" />
					<line x1="60" y1="51" x2="60" y2="58" stroke="#f4e7cf" stroke-width="1.6" stroke-linecap="round" />
					<circle cx="60" cy="66" r="2.4" fill="#f4e7cf" />
				</g>
				<g class="arm" class:down={!paused && !spinOver}>
					<line x1="131" y1="30" x2="74" y2="48" stroke="#d9ccb0" stroke-width="3.4" stroke-linecap="round" />
					<line x1="80" y1="46" x2="69" y2="50" stroke="#e9dcc4" stroke-width="5.5" stroke-linecap="round" />
					<circle cx="68" cy="50.5" r="2.2" fill="var(--td-accent)" />
					<circle cx="132" cy="29" r="9" fill="#231e18" stroke="#4a4038" stroke-width="1.6" />
					<circle cx="139" cy="21" r="5" fill="#3a3128" />
				</g>
			</svg>
		{:else if isDisc(deckRelease.kind)}
			<!-- A disc, and it spins far faster than a record: CD transports
			     run 200–500 rpm, so a decorative 1.8s turn would read as a
			     slow-motion LP. The sheen is what says "not vinyl" at a
			     glance, since the silhouette is the same circle. -->
			<svg viewBox="0 0 120 120" width="104" height="104" aria-hidden="true">
				<defs>
					<linearGradient id="td-disc-sheen" x1="0" y1="0" x2="1" y2="1">
						<stop offset="0" stop-color="#7a8a5e" stop-opacity=".55" />
						<stop offset="0.45" stop-color="#c67139" stop-opacity=".2" />
						<stop offset="0.75" stop-color="#8ea3c0" stop-opacity=".45" />
						<stop offset="1" stop-color="#c67139" stop-opacity=".3" />
					</linearGradient>
				</defs>
				<g class="disc" style="transform-origin:60px 60px;">
					<circle cx="60" cy="60" r="56" fill="#1a1712" />
					<circle cx="60" cy="60" r="54" fill="url(#td-disc-sheen)" />
					<circle cx="60" cy="60" r="54" fill="none" stroke="#3a3128" stroke-width="1" />
					<circle cx="60" cy="60" r="20" fill="var(--td-surface)" opacity=".85" />
					<circle cx="60" cy="60" r="20" fill="none" stroke="#3a3128" stroke-width="1" />
					<circle cx="60" cy="60" r="8" fill="var(--td-panel)" />
					<!-- The mark that makes the rotation legible at all. -->
					<rect x="58.6" y="8" width="2.8" height="12" rx="1.4" fill="#f4e7cf" opacity=".7" />
				</g>
			</svg>
		{:else}
			<!-- Two reels behind the window, both turning — the take-up side
			     is what a tape actually shows you is happening. -->
			<svg viewBox="0 0 150 100" width="132" height="88" aria-hidden="true">
				<rect x="3" y="4" width="144" height="92" rx="13" fill="#1c1712"
					stroke="var(--td-accent)" stroke-width="1.2" opacity=".95" />
				<rect x="17" y="12" width="116" height="24" rx="5" fill="#f4e7cf" />
				<line x1="25" y1="20" x2="92" y2="20" stroke="var(--td-accent)" stroke-width="2.4" opacity=".5" />
				<line x1="25" y1="28" x2="80" y2="28" stroke="#7a8a5e" stroke-width="2.4" opacity=".45" />
				<!-- The tape counter: where on the side the tape is, moving with
				     it, and running through a wind at speed. -->
				<rect x="96" y="15" width="33" height="18" rx="3" fill="#14100b" />
				<text x="112.5" y="27.6" text-anchor="middle" class="counter">{formatDuration(Math.round(tapePos))}</text>
				<rect x="28" y="44" width="94" height="44" rx="7" fill="#14100b" />
				<!-- The packs of tape: the supply reel (left) holds what is still
				     to play, the take-up reel (right) what has played. Turned
				     over, the full take-up reel is the next side's supply. -->
				{#each [{ cx: 50, r: packL }, { cx: 100, r: packR }] as reel}
					<circle cx={reel.cx} cy="66" r={reel.r} fill="#3b2c1f" stroke="#4d3a28" stroke-width=".8" />
				{/each}
				<rect x="60" y="80" width="30" height="7" rx="1.5" fill="#332a20" />
				{#each [{ cx: 50, r: packL }, { cx: 100, r: packR }] as reel}
					<!-- A constant tape speed turns a small pack faster than a
					     full one, so each reel's speed follows its own size. -->
					<g class="reel" class:winding={!!wind}
						style="transform-origin:{reel.cx}px 66px;animation-duration:{reelSecs(reel.r)}s;animation-direction:{wind && wind.to < wind.from ? 'reverse' : 'normal'};">
						<circle cx={reel.cx} cy="66" r="9.5" fill="none" stroke="#e9dcc4" stroke-width="1.6" />
						<circle cx={reel.cx} cy="66" r="3.5" fill="#e9dcc4" />
						<line x1={reel.cx - 9.5} y1="66" x2={reel.cx + 9.5} y2="66" stroke="#e9dcc4" stroke-width="1.4" />
						<line x1={reel.cx - 4.75} y1="57.8" x2={reel.cx + 4.75} y2="74.2" stroke="#e9dcc4" stroke-width="1.4" />
						<line x1={reel.cx - 4.75} y1="74.2" x2={reel.cx + 4.75} y2="57.8" stroke="#e9dcc4" stroke-width="1.4" />
					</g>
				{/each}
			</svg>
		{/if}

		<div style="flex:1;min-width:0;">
			<div style="font-size:11px;letter-spacing:.16em;text-transform:uppercase;color:#c67139;font-weight:600;">
				{spinOver
					? `${unit(deckRelease.kind)} finished`
					: paused
						? `${unit(deckRelease.kind)} ${spinning.side} paused`
						: `${unit(deckRelease.kind)} ${spinning.side} playing`}
			</div>
			<div class="h-display" style="font-size:19px;margin-top:2px;">
				{spinTrack ? spinTrack.title : deckRelease.title}
			</div>
			{#if spinTrack}
				<div style="font-size:12.5px;color:var(--td-muted);">
					{deckRelease.title}{skippedSoFar ? ` · ${skippedSoFar} skipped` : ''}
				</div>
			{/if}
			<div style="font-variant-numeric:tabular-nums;font-size:13px;color:var(--td-muted);margin-top:4px;">
				<!-- A denominator we do not have is worse than none: it is what
				     made 18:00 look like this record's side A. -->
				{formatDuration(spinElapsed)}
				{#if spinLengthKnown}
					/ {formatDuration(spinTotal)}{#if spinLeft > 0} · {formatDuration(spinLeft)} left{/if}
				{:else}
					· length unknown
				{/if}
			</div>
			<!-- No bar without a real length — a progress bar is a claim about
			     how much is left, and there is nothing to be a fraction of. -->
			{#if spinLengthKnown}
				<div style="height:6px;border-radius:999px;background:var(--td-track);overflow:hidden;margin-top:8px;">
					<div style="height:100%;width:{spinPct}%;border-radius:999px;background:linear-gradient(90deg,var(--td-accent-2),var(--td-accent-hi));transition:width 1s linear;"></div>
				</div>
			{/if}
		</div>

		<div class="controls">
			<!-- Both decks get both controls. You can lift a needle and
			     you can fast-forward a tape; restricting either by
			     format would be arbitrary, and each has the same
			     consequence for what gets recorded. -->
			<button class="ctl" title={paused ? 'Resume' : 'Pause'}
				aria-label={paused ? 'Resume' : 'Pause'} onclick={togglePause}>
				{#if paused}
					<svg viewBox="0 0 24 24" width="18" fill="currentColor"><path d="M7 5l12 7-12 7z"/></svg>
				{:else}
					<svg viewBox="0 0 24 24" width="18" fill="currentColor"><rect x="6" y="5" width="4" height="14" rx="1"/><rect x="14" y="5" width="4" height="14" rx="1"/></svg>
				{/if}
			</button>
			<button class="ctl" title="Skip this track" aria-label="Skip this track"
				onclick={skipTrack} disabled={paused}>
				<svg viewBox="0 0 24 24" width="18" fill="currentColor"><path d="M5 5l10 7-10 7z"/><rect x="16" y="5" width="3" height="14" rx="1"/></svg>
			</button>
			<button class="btn btn-primary" disabled={playing}
				onclick={() => spinning && play(spinning.side, spinning.startedAt, spinning.releaseId)}>
				{playing ? '…' : spinOver ? 'Record it' : 'Stop & record'}
			</button>
			{#if spinLyricsHref}
				<a class="btn btn-secondary" href={spinLyricsHref} title="Open the lyric theatre for this track">
					Read the words
				</a>
			{/if}
			<!-- Nothing is recorded, but a tape stays where it was stopped. -->
			<button class="btn btn-secondary"
				onclick={() => { if (spinning) parkHere(spinning, spinElapsed); saveSpinning(null); }}>Cancel</button>
		</div>
	</div>
{/if}

{#if !spinning}
	<div class="idle">
		<svg viewBox="0 0 120 120" width="86" height="86" aria-hidden="true">
			<circle cx="60" cy="60" r="57" fill="var(--td-accent)" opacity=".10" />
			<circle cx="60" cy="60" r="50" fill="#0d0a07" />
			{#each [42, 34, 26] as r}
				<circle cx="60" cy="60" r={r} fill="none" stroke="#2a241d" stroke-width="1" />
			{/each}
			<circle cx="60" cy="60" r="18" fill="var(--td-accent)" opacity=".75" />
			<circle cx="60" cy="60" r="2.6" fill="#f4e7cf" />
		</svg>
		<svg viewBox="0 0 100 60" width="96" height="58" aria-hidden="true">
			<rect x="2" y="6" width="96" height="48" rx="7" fill="#0d0a07"
				stroke="var(--td-accent)" stroke-width="1.5" opacity=".55" />
			<rect x="18" y="18" width="64" height="24" rx="4" fill="#15130f" />
			{#each [32, 68] as cx}
				<circle cx={cx} cy="30" r="10" fill="none" stroke="#6a6259" stroke-width="2.5" />
				<circle cx={cx} cy="30" r="4.5" fill="var(--td-accent)" opacity=".75" />
			{/each}
		</svg>
		<div style="flex:1;min-width:200px;">
			<div style="font-size:11px;letter-spacing:.16em;text-transform:uppercase;color:var(--td-muted-2);font-weight:600;">
				Nothing on either deck
			</div>
			<p style="margin:6px 0 0;font-size:13.5px;color:var(--td-muted);max-width:46ch;">
				Open a record below and press <strong>Start</strong> when you drop the
				needle. The deck runs the clock, so pauses and skips are recorded as
				they happen.
			</p>
		</div>
	</div>
{/if}

<!-- Turn it over.
     
     Beside the deck rather than inside the open panel, which is where it used
     to live and why nobody ever saw it: since v0.52.0 the deck is a page-level
     band, so the common way to record a side is with nothing expanded — and
     `openRelease` then cleared the reminder on the way in, so even opening the
     record put it out of reach. Same family as the Record button (v0.70.5) and
     the Spool dialog (v0.82.0): working code with no way to it.

     It offers the same two things a side row does, in the same words. It used
     to carry one button reading "Play side B" wired to `play`, which *records*
     a side as already played — so turning the record over and pressing it
     banked the whole side without the deck ever starting. Two actions that
     differ this much cannot share a verb. -->
{#if flip && !spinning}
	{@const f = flip}
	<!-- A tape turned over is wherever the other side left it, mirrored. -->
	<!-- Read from the shelf as it is now: the reminder is set before the
	     reload that brings the position this very side just parked. -->
	{@const rf = resumeOf(shelf.find((x) => x.id === f.release.id) ?? f.release, f.side)}
	{@const nextTracks = sideTracks(f.side, f.release)}
	{@const nextSecs = nextTracks.length && nextTracks.every((t) => t.duration_secs != null)
		? nextTracks.reduce((n, t) => n + (t.duration_secs ?? 0), 0)
		: null}
	<div class="flip">
		<span style="font-size:20px;">{isDisc(f.release.kind) ? '→' : '↻'}</span>
		<div style="min-width:0;">
			<div style="font-weight:600;font-size:14.5px;">
				{isDisc(f.release.kind)
					? `Next up — ${unit(f.release.kind).toLowerCase()} ${f.side}`
					: `Flip it — side ${f.side} is next`}
			</div>
			<div style="font-size:12.5px;color:var(--td-muted);">
				<!-- Which record, because the deck is page-level and there may be
				     nothing else on screen saying so. -->
				{f.release.artist} — {f.release.title}
				{#if nextSecs != null}
					· {formatDuration(nextSecs)} on that {unit(f.release.kind).toLowerCase()}
				{/if}
			</div>
		</div>
		<div style="display:flex;gap:6px;margin-left:auto;flex-wrap:wrap;">
			<button class="btn btn-primary" disabled={playing || !!spinning}
				onclick={() => startSide(f.side, rf?.position, false, f.release, rf?.secs)}>
				{rf
					? `Carry on ${unit(f.release.kind).toLowerCase()} ${f.side} from ${formatDuration(rf.secs)}`
					: `Start ${unit(f.release.kind).toLowerCase()} ${f.side}`}
			</button>
			<button class="btn btn-secondary"
				title="Record it now, working the start time back from the running time"
				disabled={playing || !!spinning}
				onclick={() => play(f.side, undefined, f.release.id)}>
				Already played
			</button>
			<!-- Dismissing is the honest way for a reminder to end: you did not
			     turn it over, and it should not sit there implying you did. -->
			<button class="btn btn-secondary" onclick={() => (flip = null)}>Not now</button>
		</div>
	</div>
{/if}

<!--
	**The shelf is where the record player is**, and it is the one surface
	that knew nothing about Shared Spools — you could drop a needle in a
	room with three people and get no sign that a sitting was capturing, or
	that one could be.

	It reports rather than starting one. Opening a sitting needs a guest
	list, and a second copy of that dialog is a second place for the consent
	guard and the "from when" question to drift — so this says what is
	happening and points at the page that owns it.

	It sits *under* the deck rather than above it, because both halves are
	about what recording a side will do — and the two halves are not the same
	weight. A sitting that is running is live information about this deck and
	earns a bar; an offer to start one is a suggestion, and a full-width
	dashed banner in the slot a warning would occupy reads as an alert about
	nothing.
-->
{#if sitting}
	<a class="spoolbar" href="/patch">
		<span class="sp-dot"></span>
		<span
			>Capturing into <strong>{sitting.title || 'a Shared Spool'}</strong> — every side
			you record is offered to everyone in it.</span
		>
	</a>
{:else if canSpool}
	<p class="spoolhint">
		Listening with somebody? <a href="/patch">Start a Shared Spool →</a>
	</p>
{/if}

<!-- What the setup is wearing out. A stylus is a consumable with a life in
     hours and it is the one part of the setup you are expected to replace, so
     the shelf says how much is on it.

     A card each rather than the one-line strip this used to be: the strip put
     the number this page exists to surface in 13px beside a 54px bar, which is
     smaller than any of the records it sits above. Hidden entirely when there
     is nothing to wear out, rather than showing an empty card. -->
{#if wearItems.length}
	<div class="wearcards">
		{#each wearItems as g (g.id)}
			{@const life = WEAR_LIFE[g.equipment_type]}
			{@const pct = life ? Math.min(100, (g.total_hours / life) * 100) : 0}
			{@const due = pct >= 90}
			{@const left = life ? Math.max(0, Math.round(life - g.total_hours)) : 0}
			{@const made = [g.brand, g.model].filter(Boolean).join(' ')}
			<a class="wearcard" href="/chains?gear={g.id}"
				aria-label={life
					? `${g.name} — ${g.total_hours.toFixed(1)} of about ${life} hours`
					: `${g.name} — ${g.total_hours.toFixed(1)} hours`}
				title="What this has played, and everything it's in">
				<div class="wearhead">
					<div style="min-width:0;">
						<h3 class="h-display wearname">{g.name}</h3>
						<p class="wearsub">{WEAR_LABEL[g.equipment_type] ?? g.equipment_type}{made ? ` · ${made}` : ''}</p>
					</div>
					{#if life}
						<!-- Only where a service life is actually published — see the bar
						     below for why. -->
						<span class="tag {due ? 'tag-accent' : 'tag-accent-2'}">
							{due ? 'Due for replacement' : `~${left.toLocaleString()} hrs to replacement`}
						</span>
					{/if}
				</div>
				<div class="wearrow">
					<span>{WEAR_METER[g.equipment_type] ?? 'Hours played'}</span>
					<span class="wearcount">
						{#if life}
							{g.total_hours < 10
								? g.total_hours.toFixed(1)
								: Math.round(g.total_hours).toLocaleString()} / {life.toLocaleString()} hrs
						{:else}
							{formatHours(g.total_hours)}
						{/if}
					</span>
				</div>
				{#if life}
					<!-- Drawn only where a service life is actually published. A bar with
					     an invented denominator would be the grid-size mistake again:
					     confident-looking and meaning nothing. -->
					<span class="weartrack" aria-hidden="true">
						<span class="wearfill" class:due style="width:{pct}%"></span>
					</span>
				{/if}
			</a>
		{/each}
	</div>
{/if}

<div style="display:flex;gap:8px;margin:18px 0;flex-wrap:wrap;align-items:center;">
	{#each ['all', 'vinyl', 'cassette', 'cd', 'sacd'] as f}
		<button class="chip" class:on={filter === f} onclick={() => (filter = f as Filter)}>
			{f === 'all' ? 'Everything' : f === 'cassette' ? 'Cassettes' : KIND_LABEL[f]}
		</button>
	{/each}
	<span style="flex:1;"></span>
	<div style="position:relative;min-width:200px;">
		<input class="input" bind:value={query} placeholder="Find a record…"
			aria-label="Search the shelf" style="padding-right:30px;" />
		{#if query}
			<button class="clearq" onclick={() => (query = '')} aria-label="Clear search">×</button>
		{/if}
	</div>
</div>

{#if query && shown.length}
	<p style="font-size:12.5px;color:var(--td-muted-2);margin:-8px 0 12px;">
		{shown.length} of {shelf.length}
	</p>
{/if}

{#if error}
	<p style="color:#b2622d;font-size:14px;">{error}</p>
{/if}

<!-- The lightbox. A booklet is the one thing here worth looking at full size,
     and nineteen pages need arrows rather than nineteen round trips. -->
{#if lightbox >= 0 && flat[lightbox]}
	<div class="lb" role="presentation" onclick={() => (lightbox = -1)}>
		<img src={flat[lightbox].src} alt={flat[lightbox].caption ?? kindLabel(flat[lightbox].kind)}
			onclick={(e) => e.stopPropagation()} role="presentation">
		<div class="lb-bar" role="presentation" onclick={(e) => e.stopPropagation()}>
			<span style="flex:1;min-width:0;">
				<strong>{kindLabel(flat[lightbox].kind)}</strong>
				{#if flat[lightbox].caption}<span style="color:var(--td-muted);"> · {flat[lightbox].caption}</span>{/if}
				<span style="color:var(--td-muted-2);"> · {lightbox + 1} of {flat.length}</span>
				<span style="color:var(--td-muted-2);">
					· {flat[lightbox].provider === 'upload' ? 'your scan' : flat[lightbox].provider === 'caa' ? 'Cover Art Archive' : 'Discogs'}
				</span>
			</span>
			<select class="input" style="width:auto;padding:5px 8px;font-size:12.5px;"
				value={flat[lightbox].kind}
				onchange={(e) => refile(flat[lightbox], (e.currentTarget as HTMLSelectElement).value)}>
				{#each KIND_ORDER as k}<option value={k}>{kindLabel(k)}</option>{/each}
			</select>
			<button class="btn btn-secondary" onclick={() => (lightbox = (lightbox - 1 + flat.length) % flat.length)}>←</button>
			<button class="btn btn-secondary" onclick={() => (lightbox = (lightbox + 1) % flat.length)}>→</button>
			<button class="btn btn-danger" onclick={() => removeImage(flat[lightbox])}>Remove</button>
			<button class="btn btn-secondary" onclick={() => (lightbox = -1)}>Close</button>
		</div>
	</div>
{/if}

<svelte:window onkeydown={lightboxKeys} />
{#if loading}
	<p style="color:var(--td-muted);font-size:14px;">Reading the shelf…</p>
{:else if !shown.length}
	<div class="panel" style="border-radius:22px;padding:32px;text-align:center;">
		{#if query || filter !== 'all'}
			<p style="margin:0 0 6px;font-size:15px;">Nothing here matches.</p>
			<p style="margin:0;color:var(--td-muted);font-size:13.5px;">
				{shelf.length} on the shelf altogether.
				<button class="btn btn-ghost" style="font-size:13px;padding:2px 8px;"
					onclick={() => { query = ''; filter = 'all'; }}>Clear the filters</button>
			</p>
		{:else}
			<p style="margin:0 0 6px;font-size:15px;">Nothing on the shelf yet.</p>
			<p style="margin:0;color:var(--td-muted);font-size:13.5px;">
				Add a record or tape and Tapedeck will record each side you play.
			</p>
		{/if}
	</div>
{:else}
	<!-- The open record's detail slots into the grid **between the row it was
	     clicked in and the next one**, rather than opening somewhere else on the
	     page. A panel above the grid meant the eye had to leave the card to find
	     out what clicking it did; here the thing you clicked stays put, keeps its
	     ring, and the detail unrolls directly beneath it.
	
	     Which card ends that row depends on how many columns the grid actually
	     has, and `auto-fill` + `minmax` decides that at layout time — so it is
	     measured off the computed style rather than recalculated from the
	     breakpoint, which would be a second copy of the same rule free to
	     disagree with the first. -->
	<div class="shelf-grid" bind:this={gridEl}>
		{#each shown as r, i (r.id)}
			<button class="card" onclick={() => openRelease(r)} class:open={open?.id === r.id}>
				<!-- The pressing's own front scan first: `artwork_url` is only what
				     the barcode lookup returned, and it is empty for most of a
				     shelf, while the Cover Art Archive pull at add time has been
				     filling `physical_images` all along. -->
				<CoverArt url={r.cover_thumb ?? r.artwork_url} caaId={null} releaseMbid={r.mbid_release}
					seed={`${r.artist} ${r.title}`} size={54} radius={r.kind === 'vinyl' ? 999 : 8} />
				<div style="flex:1;min-width:0;text-align:left;">
					<div style="font-weight:600;font-size:14.5px;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;">{r.title}</div>
					<div style="font-size:12.5px;color:var(--td-muted);overflow:hidden;text-overflow:ellipsis;white-space:nowrap;">{r.artist}</div>
					<div style="font-size:11.5px;color:var(--td-muted-2);margin-top:5px;">
						{r.kind === 'vinyl' ? '33⅓' : r.kind === 'cassette' ? 'Tape' : KIND_LABEL[r.kind] ?? r.kind}
						<!-- `play_count` counts **side plays**, not the sides the object
						     has — it is `COUNT(*)` over `physical_plays`. Written as
						     "13 sides" it read as a fact about the record, which for a
						     2-LP set is exactly the number a reader would expect to see
						     and therefore believe: 4 sides looks like two discs. The past
						     participle is what makes it an event count. Kept per side
						     rather than collapsed to "played 13 times", because thirteen
						     sides is not thirteen playings of the record. -->
						{#if r.play_count}
							· {r.play_count} {unit(r.kind).toLowerCase()}{r.play_count === 1 ? '' : 's'} played
							· {formatDuration(r.played_secs)}
						{:else}
							· never played
						{/if}
						{#if r.image_count}· {r.image_count} scan{r.image_count === 1 ? '' : 's'}{/if}
					</div>
				</div>
			</button>
			{#if open && i === slotAfter}
				<div class="slot" transition:slide={{ duration: reducedMotion ? 0 : 260, easing: cubicOut }}>
			<div class="panel open-panel" bind:this={panelEl}
				style="border-radius:22px;padding:24px;margin:20px 0;">
				<div style="display:flex;justify-content:space-between;gap:16px;flex-wrap:wrap;align-items:flex-start;">
					<div>
						<h3 class="h-display" style="font-size:21px;margin:0;">{open.title}</h3>
						<p style="margin:4px 0 0;color:var(--td-muted);font-size:14px;">
							{open.artist}{open.year ? ` · ${open.year}` : ''}
							{open.label || open.catalog_number
								? ` · ${[open.label, open.catalog_number].filter(Boolean).join(' ')}`
								: ''}
							{open.country ? ` · ${open.country}` : ''}
							{open.edition ? ` · ${open.edition}` : ''}
							{open.barcode ? ` · ${open.barcode}` : ''}
						</p>
						{#if open.location}
							<p style="margin:4px 0 0;color:var(--td-muted-2);font-size:12.5px;">
								Lives in {open.location}
							</p>
						{/if}
						{#if open.last_played}
							<p style="margin:4px 0 0;color:var(--td-muted-2);font-size:12.5px;">
								Last played {formatDateTime(open.last_played)}
							</p>
						{/if}
						{#if ownedLine}
							<p style="margin:2px 0 0;color:var(--td-muted-2);font-size:12.5px;">
								{ownedLine}
							</p>
						{/if}
					</div>
					<div style="display:flex;gap:8px;">
						<!-- Two identical pills, one of which deletes the record, is a
						     coin toss the first time you meet it. `Remove` is destructive
						     and now looks it; `Close` stays neutral because it is the safe
						     one and should read as the default. -->
						<button class="btn btn-secondary" onclick={() => (open = null)}>Close</button>
						<a class="btn btn-secondary" href={`/shelf/labels?ids=${open.id}`}
							title="A QR label for the sleeve that opens this record here">Label</a>
						<button class="btn btn-danger" onclick={() => open && remove(open)}>Remove</button>
					</div>
				</div>

				<!-- Which shelf it is on. Filed by the picker when it was added, which is
				     a guess about the object made before anyone looked at it — so it has
				     to be changeable, and changing it re-splits the tracklist. -->
				<div class="kindrow">
					<span style="font-size:11px;letter-spacing:.14em;text-transform:uppercase;color:var(--td-muted-2);font-weight:600;">
						Filed as
					</span>
					{#each ['vinyl', 'cassette', 'cd', 'sacd'] as k}
						<button class="chip" class:on={open.kind === k} disabled={changingKind}
							onclick={() => changeKind(k as Kind)}>{KIND_LABEL[k]}</button>
					{/each}
					{#if changingKind}<span style="font-size:12.5px;color:var(--td-muted);">Moving…</span>{/if}
					<span style="flex:1;"></span>
					<span style="font-size:12px;color:var(--td-muted-2);">
						{isDisc(open.kind)
							? 'Plays straight through — no sides.'
							: 'Split into sides you flip.'}
					</span>
				</div>

				{#if !openTracks.length}
					<p style="font-size:13.5px;color:var(--td-muted);margin:16px 0 0;">
						No tracklist stored for this one, so there is nothing to record. Re-add it
						from a lookup that has one.
					</p>
				{:else}

					{#if playMsg}
						<p style="font-size:13px;color:var(--td-good-fg);margin:14px 0 0;">{playMsg}</p>
					{/if}

					<!-- What it goes on, and when it became yours. Both are facts about
					     the object rather than about the music, so they sit together and
					     above the sides — the picker decides how the next side is
					     attributed, which is no use discovered afterwards. -->
					<div class="keeping">
						<div class="field" style="flex:1;min-width:190px;">
							<label for="k-chain" style="display:flex;align-items:center;gap:6px;">
								<ChainIcon name={chains.find((c) => c.id === playChain)?.icon} size={14} />
								Played through
							</label>
							<select id="k-chain" class="input" bind:value={playChain} onchange={saveMeta}>
								<option value={null}>— no chain —</option>
								{#each chains as c}<option value={c.id}>{c.name}</option>{/each}
							</select>
						</div>
						<div class="field" style="flex:1;min-width:190px;">
							<label for="k-gear" title="Noted against the play and exported; hours come from the chain">On (noted only)</label>
							<select id="k-gear" class="input" bind:value={playGear} onchange={saveMeta}>
								<option value={null}>— no deck —</option>
								{#each gear.filter((g) => !isGone(g) || g.id === playGear) as g}<option value={g.id}>{g.name}{g.brand ? ` — ${g.brand}` : ''}</option>{/each}
							</select>
						</div>
						<div class="field" style="flex:0 0 160px;">
							<label for="k-buy">Bought on</label>
							<input id="k-buy" class="input" type="date" bind:value={purchased} onchange={saveMeta}>
						</div>
						<div class="field" style="flex:0 0 150px;">
							<label for="k-how">How you got it</label>
							<select id="k-how" class="input" bind:value={acquiredAs} onchange={saveMeta}>
								<!-- Blank is the default and stays the default: a shelf
								     catalogued before this existed must not be claimed as
								     bought new. -->
								<option value="">— not said —</option>
								{#each ACQUIRED_AS as a}<option value={a.k}>{a.label}</option>{/each}
							</select>
						</div>
						<div class="field" style="flex:1;min-width:180px;">
							<label for="k-where">Where from</label>
							<input
								id="k-where"
								class="input"
								placeholder="a shop, a fair, a person"
								bind:value={acquiredFrom}
								onchange={saveMeta}
							>
						</div>
						<div class="field" style="flex:1;min-width:180px;">
							<label for="k-loc">Where it lives</label>
							<input id="k-loc" class="input" placeholder="a room, a shelf, a box"
								bind:value={livesIn} onchange={saveMeta}>
						</div>
						<div class="field" style="flex:1;min-width:150px;">
							<label for="k-ed">Edition</label>
							<input id="k-ed" class="input" placeholder="colour, weight, reissue"
								bind:value={edition} onchange={saveMeta}>
						</div>
						<div class="field" style="flex:1;min-width:150px;">
							<label for="k-label">Label</label>
							<input id="k-label" class="input" bind:value={labelName} onchange={saveMeta}>
						</div>
						{#if open.kind === 'cassette'}
							<!-- One strip of tape carries both sides, so its length is
							     what mirrors a stopped position onto the other side. -->
							<div class="field" style="flex:0 0 130px;">
								<label for="k-tape">Tape length</label>
								<select id="k-tape" class="input" bind:value={tapeMinutes} onchange={saveMeta}>
									<option value={null}>Not known</option>
									{#each TAPE_LENGTHS as m}
										<option value={m}>C{m}</option>
									{/each}
								</select>
							</div>
						{/if}
						<div class="field" style="flex:0 0 130px;">
							<label for="k-country">Country</label>
							<input id="k-country" class="input" bind:value={country} onchange={saveMeta}>
						</div>
						<div style="font-size:12px;color:var(--td-muted-2);flex:1;min-width:180px;align-self:center;">
							{#if savingMeta}
								Saving…
							{:else if !chains.length}
								No signal chains yet — add one under Signal Chains and every side
								you play will be attributed to it.
							{:else}
								<!-- The old wording credited the deck picker with the stylus
								     hours, which it does not produce: gear hours are derived
								     from the *chain's components*, so the cartridge accrues
								     time because the chain names it. `physical_plays.equipment_id`
								     is read in exactly one place — the shelf export. Saying so
								     is better than implying a number comes from a field that
								     never touches it. -->
								Remembered for next time. <strong>Played through</strong> is what
								counts: every side is attributed to that chain, and each piece of
								gear in it — the cartridge included — takes its hours from there.
								<strong>On</strong> is noted against the play and appears in the
								shelf export; it does not add hours of its own.
							{/if}
						</div>
					</div>

					<!-- A record whose lookup returned no running times used to be
					     invisible: the deck filled in three minutes a track and showed
					     the sum as a length. It says so now, because the consequence is
					     not cosmetic — a side with no running time cannot show a length,
					     and its listens carry no duration, so it contributes nothing to
					     the stylus and chain hours below. -->
					{#if missingDurations > 0}
						<div class="durwarn">
							<div style="flex:1;min-width:0;">
								<div style="font-weight:600;font-size:13.5px;">
									No running times for {missingDurations} of {openTracks.length} tracks
								</div>
								<div style="font-size:12.5px;color:var(--td-muted);margin-top:2px;max-width:60ch;">
									Whoever catalogued this pressing listed none — Discogs often
									doesn't. Without them the deck can't show a side length, and
									these listens add nothing to the hours on your gear.
								</div>
							</div>
							<div style="display:flex;gap:8px;flex-wrap:wrap;">
								<button class="btn btn-secondary" onclick={fetchDurations} disabled={durBusy}>
									{durBusy ? 'Looking…' : 'Find running times'}
								</button>
								<!-- The remainder, and until now there was none: a pressing no
								     provider has stays unknown for ever, so the deck shows no
								     length and its listens never reach the hours on the gear.
								     `PUT /physical/:id/tracks` has existed since the shelf was
								     built and nothing called it. -->
								<button class="btn btn-secondary" onclick={startTimeEdit}>
									Type them in
								</button>
							</div>
						</div>
					{/if}
					{#if editingTimes}
						<div class="durprev">
							<div style="font-weight:600;font-size:13.5px;margin-bottom:2px;">
								Running times, off the sleeve
							</div>
							<p style="font-size:12.5px;color:var(--td-muted);margin:0 0 12px;max-width:64ch;">
								Minutes and seconds, as printed — <code>4:38</code>, or just the
								seconds. Leave one blank to say it is still unknown. Saving
								corrects the listens already recorded from these sides and the
								wear on whatever played them, so the three cannot disagree.
							</p>
							{#each [...new Set(openTracks.map((t) => t.side))] as sd}
								<div class="durgroup">
									<div class="durside">{unit(open.kind)} {sd}</div>
									{#each openTracks.filter((t) => t.side === sd) as t}
										<label class="durrow">
											<span class="durtitle">{t.position}. {t.title}</span>
											<input
												class="input timein"
												inputmode="numeric"
												placeholder="—"
												bind:value={timeEdits[`${t.side}|${t.position}`]}
											/>
										</label>
									{/each}
								</div>
							{/each}
							{#if timeErr}
								<p style="font-size:12.5px;color:var(--td-bad-fg);margin:10px 0 0;">{timeErr}</p>
							{/if}
							<div style="display:flex;gap:10px;margin-top:14px;flex-wrap:wrap;">
								<button class="btn btn-primary" onclick={saveTimeEdit} disabled={timeBusy}>
									{timeBusy ? 'Saving…' : 'Save running times'}
								</button>
								<button class="btn btn-secondary" onclick={() => (editingTimes = false)}>
									Cancel
								</button>
							</div>
						</div>
					{/if}
					{#if durNote}
						<p style="font-size:12.5px;color:var(--td-muted);margin:10px 0 0;">{durNote}</p>
					{/if}

					<!-- Shown whenever a running time is missing, because the usual
					     reason a search fails is that the barcode finds nothing and
					     the name finds somebody else's reissue. Pasting the release
					     id settles it — and makes the lookup one request rather than
					     a search, which is also what stops it being cut off. -->
					{#if missingDurations > 0}
						<div class="mbidrow">
							<label for="mbid-{open.id}">MusicBrainz release ID</label>
							<input id="mbid-{open.id}" class="input" bind:value={mbidDraft}
								placeholder="7cd9e846-1616-4585-a164-2e24afc368ae"
								disabled={mbidBusy} />
							<button class="btn btn-secondary" onclick={saveMbid}
								disabled={mbidBusy || mbidDraft.trim() === (open.mbid_release ?? '')}>
								{mbidBusy ? 'Saving…' : 'Save & look up'}
							</button>
						</div>
						<p style="font-size:12px;color:var(--td-muted-3);margin:6px 0 0;max-width:64ch;">
							Find the exact pressing on musicbrainz.org and paste the id from
							its address. Stored on the record, so every later lookup uses it.
						</p>
					{/if}

					{#if durPreview && durPreview.source}
						<!-- Shown before anything is written, and the apply sends these
						     rows straight back rather than searching again: a preview
						     that applies something else is worse than no preview. The
						     pressing is named because it is probably *not* the one on
						     the shelf — this is a search, and a wrong match is the thing
						     you are being asked to catch. -->
						<div class="durprev">
							<div style="font-size:12.5px;color:var(--td-muted);margin-bottom:10px;">
								From <strong>{durPreview.source.title}</strong> — {durPreview.source.artist}{durPreview.source.year ? ` · ${durPreview.source.year}` : ''}{durPreview.source.format ? ` · ${durPreview.source.format}` : ''}{durPreview.source.country ? ` · ${durPreview.source.country}` : ''}.
								Matched by title, so check it is the same record.
							</div>
							{#each sides as side}
								<div class="durside">
									<div class="durhead">
										<span>{unit(open.kind)} {side}</span>
										<span>{formatDuration(proposedSideSecs(side))}</span>
									</div>
									{#each durPreview.durations.filter((d) => d.side === side) as d}
										<div class="durrow">
											<span class="durtitle">{d.position}. {d.title}</span>
											<span class="durval" class:missed={d.proposed == null && d.current == null}>
												{#if d.current != null}
													{formatDuration(d.current)}
												{:else if d.proposed != null}
													→ {formatDuration(d.proposed)}
												{:else}
													no match
												{/if}
											</span>
										</div>
									{/each}
								</div>
							{/each}
							<div style="display:flex;gap:10px;margin-top:14px;flex-wrap:wrap;">
								<button class="btn btn-primary" onclick={applyDurations} disabled={durBusy}>
									{durBusy ? '…' : 'Apply'}
								</button>
								<button class="btn btn-secondary" onclick={() => (durPreview = null)}>
									Not this pressing
								</button>
							</div>
						</div>
					{/if}

					<!-- `align-items:start` so a side box is the height of its own side.
					     A grid row stretches by default, so side B of a record whose side A
					     runs one track longer was drawn to A's height with the gap left dead
					     under its buttons — and on a two-record set with a three-track side D
					     that gap was most of the card. -->
					<div class="sidegrid">
						{#each sides as side, i}
							<!-- A full-width heading rather than a second grid, so the side
							     cards keep one `auto-fit` track list and cannot end up sized
							     differently from each other per disc. -->
							{#if groupByDisc && (i === 0 || discOfSide.get(side) !== discOfSide.get(sides[i - 1]))}
								<div class="disc-head">{carrier(open.kind)} {discOfSide.get(side)}</div>
							{/if}
							<div class="side">
								<div style="display:flex;align-items:baseline;justify-content:space-between;gap:10px;">
									<span class="h-display" style="font-size:17px;">{unit(open.kind)} {side}</span>
									<span style="font-size:12px;color:var(--td-muted-2);">
										{sideTotals.get(side) != null
											? formatDuration(sideTotals.get(side) ?? 0)
											: '—'}
									</span>
								</div>
								<!-- What this side has been through, as opposed to how long it
								     runs. Two sides of one record are played wildly unevenly and
								     the record's own total cannot show that. Derived server-side
								     from the plays, so it cannot drift from them — and a side
								     nobody has turned over says so rather than showing zeros,
								     which is the fact worth seeing. -->
								{#if sideStats[side.toUpperCase()]}
									{@const st = sideStats[side.toUpperCase()]}
									<div class="sideplays">
										<strong>{st.plays}</strong> play{st.plays === 1 ? '' : 's'}
										· {formatDuration(st.secs)} played
										{#if st.last_played}· last {timeAgo(st.last_played)}{/if}
									</div>
								{:else}
									<div class="sideplays none">Never played</div>
								{/if}
								<!-- Every track is a start point. You do not always begin a
								     side at its beginning: the needle goes down where you
								     put it, and a tape carries on from wherever it was
								     stopped. Clicking one starts there — and nothing before
								     it is recorded, since a track you never reached is not
								     a track you skipped. -->
								<ol style="margin:10px 0 0;padding-left:18px;">
									{#each openTracks.filter((t) => t.side === side) as t}
										<li style="font-size:13px;padding:1px 0;">
											<span class="trkrow">
												<button class="trk" disabled={playing || !!spinning}
													title="Start {unit(open.kind).toLowerCase()} {side} from here and play on"
													onclick={() => startSide(side, t.position)}>
													<span>{t.title}</span>
													{#if t.duration_secs}
														<span style="color:var(--td-muted-2);">· {formatDuration(t.duration_secs)}</span>
													{/if}
													{#if parkedAt(open, side) === t.position}
														<span class="parkpip" title="The tape is sitting here, at {formatDuration(tapeAt(open, side) ?? 0)}">◂ here</span>
													{/if}
												</button>
												<!-- The other half of dropping a needle: sometimes you
												     put one song on and lift it again. Nothing after it
												     is written, so the side is charged for the one track
												     that played and `track_count` marks it partial. -->
												<button class="trkone" disabled={playing || !!spinning}
													title="Play only {t.title}"
													onclick={() => startSide(side, t.position, true)}>just this</button>
											</span>
										</li>
									{/each}
								</ol>
								<div style="display:flex;gap:6px;margin-top:12px;flex-wrap:wrap;">
									{#if resumeOf(open, side)}
										{@const rs = resumeOf(open, side)}
										<!-- A cassette is sequential: stop it halfway and eject,
										     and it is still parked there — and so is the other
										     side, mirrored, since it is the same strip of tape.
										     So the honest first offer is to carry on, to the
										     second, not to start again. -->
										<button class="btn btn-primary" style="flex:1;min-width:150px;"
											disabled={playing || !!spinning}
											onclick={() => rs && startSide(side, rs.position, false, open, rs.secs)}>
											Carry on from {formatDuration(rs?.secs ?? 0)} · track {rs?.position}
										</button>
										<button class="btn btn-secondary" disabled={playing || !!spinning}
											title="Rewind to the start of side {side}, which winds the other side to its end"
											onclick={() => startSide(side)}>
											Start over
										</button>
									{:else if woundOut(open, side)}
										<!-- Past the last track: side {side} played out, or the
										     other side was stopped near its start. -->
										<button class="btn btn-primary" style="flex:1;min-width:150px;"
											disabled={playing || !!spinning}
											title="The tape is at the end of side {side}"
											onclick={() => startSide(side)}>
											Rewind and start {unit(open.kind).toLowerCase()} {side}
										</button>
									{:else}
										<button class="btn btn-primary" style="flex:1;min-width:150px;"
											disabled={playing || !!spinning} onclick={() => startSide(side)}>
											Start {unit(open.kind).toLowerCase()} {side}
										</button>
									{/if}
									<button class="btn btn-secondary" title="Record it now, working the start time back from the running time"
										disabled={playing || !!spinning} onclick={() => play(side)}>
										Already played
									</button>
								</div>
							</div>
						{/each}
					</div>

					{#if strandedSides.length}
						<!-- Plays recorded under a side this pressing no longer has, which
						     is what re-filing it does. Shown rather than dropped, so the
						     sides still add up to the record's total. -->
						<p style="font-size:12px;color:var(--td-muted-2);margin:14px 0 0;">
							Also played as
							{#each strandedSides as x, i}{i ? ', ' : ''}<strong>{x.side}</strong>
								({x.plays} · {formatDuration(x.secs)}){/each}
							— recorded before this was filed as {KIND_LABEL[open.kind]}.
						</p>
					{/if}

					<p style="font-size:12px;color:var(--td-muted-2);margin:16px 0 0;">
						<strong>Start</strong> when you drop the needle and the start time is the
						real one. <strong>Already played</strong> works it backwards from the
						running time instead — the order and the gaps are right, but no one saw
						the clock.
					</p>
				{/if}

				<!-- Outside the tracklist branch on purpose: a pressing nobody has
				     entered a tracklist for still has a sleeve, and the scans are most of
				     what makes this feel like the shelf rather than a database of it. -->
				<div class="scans">
					<div style="display:flex;align-items:flex-end;justify-content:space-between;gap:12px;flex-wrap:wrap;">
						<div>
							<h4 class="h-display" style="font-size:17px;margin:0;">Sleeve &amp; scans</h4>
							<p style="margin:3px 0 0;color:var(--td-muted);font-size:12.5px;">
								{images.length
									? `${images.length} image${images.length === 1 ? '' : 's'} — the archive's, and your own.`
									: 'Nothing yet. Pull what the Cover Art Archive holds, or scan your own copy.'}
							</p>
						</div>
						<div style="display:flex;gap:8px;align-items:center;flex-wrap:wrap;">
							<select class="input" style="width:auto;padding:7px 10px;font-size:13px;" bind:value={uploadKind}
								title="What the scans you are about to upload are">
								{#each KIND_ORDER as k}<option value={k}>{kindLabel(k)}</option>{/each}
							</select>
							<label class="btn btn-secondary" style="cursor:pointer;margin:0;">
								{imagesBusy ? 'Working…' : 'Upload scans'}
								<input type="file" accept="image/*" multiple onchange={uploadScans}
									disabled={imagesBusy} style="display:none;">
							</label>
							<button class="btn btn-secondary" onclick={fetchArt} disabled={imagesBusy}>
								{imagesBusy ? '…' : 'Fetch from the archive'}
							</button>
						</div>
					</div>

					{#if imageNote}
						<p style="font-size:12.5px;color:var(--td-muted);margin:10px 0 0;">{imageNote}</p>
					{/if}

					{#each gallery as group}
						<div style="margin-top:16px;">
							<div style="font-size:11px;letter-spacing:.14em;text-transform:uppercase;color:var(--td-muted-2);font-weight:600;margin-bottom:8px;">
								{kindLabel(group.kind)}
								<span style="letter-spacing:0;text-transform:none;font-weight:400;">
									· {group.items.length}
								</span>
							</div>
							<div class="thumbs">
								{#each group.items as img}
									<button class="thumb" onclick={() => (lightbox = flat.indexOf(img))}
										title={img.caption ?? kindLabel(img.kind)}>
										<img src={img.thumb} alt={img.caption ?? kindLabel(img.kind)} loading="lazy" referrerpolicy="no-referrer">
										{#if img.provider === 'upload'}
											<!-- Whose scan this is, at a glance. Your own copy and a
											     stranger's upload of a different pressing are not the
											     same thing, and only one of them is in this room. -->
											<span class="mine" title="Your own scan">yours</span>
										{/if}
									</button>
								{/each}
							</div>
						</div>
					{/each}
				</div>
			</div>
				</div>
			{/if}
		{/each}
	</div>
{/if}

<style>
	.shelf-grid {
		display: grid;
		grid-template-columns: repeat(auto-fill, minmax(260px, 1fr));
		gap: 14px;
	}

	/* The detail takes the whole row it was slotted into, so the cards above it
	   keep their positions and only the ones below move down. `min-width: 0` is
	   load-bearing in a grid: without it a wide child (the scan strip, a long
	   tracklist) sets the column's minimum and stretches the whole shelf. */
	.slot { grid-column: 1 / -1; min-width: 0; }
	/* The panel carries its own `margin: 20px 0`; inside a gapped grid row that
	   would read as a gap and a half. */
	.slot > :global(.panel) { margin: 6px 0 !important; }

	.chip {
		border: 1px solid var(--td-border);
		background: transparent;
		color: var(--td-muted);
		border-radius: 999px;
		padding: 7px 16px;
		font-size: 13px;
		font-weight: 600;
		cursor: pointer;
	}
	.chip.on {
		background: var(--td-panel);
		border-color: transparent;
		color: var(--td-label);
	}
	/* `--td-surface`, never `--td-panel`.
	   `--td-panel` is the *dark* card and it is dark in **both** themes — it is
	   the tone the Rediscovery hero and the Statistics proportional card use,
	   and every one of those restates a light text colour to go with it
	   (`color:#f4e7cf`). Used here it went unnoticed in dark mode, where a card
	   darker than the page still reads as a card, and in light mode it painted
	   black cards on a cream page with `--td-text` — which is *also* dark —
	   printing the record's title in near-black on near-black. */
	.card {
		display: flex;
		gap: 12px;
		align-items: center;
		padding: 14px;
		border-radius: 16px;
		border: 1px solid var(--td-border);
		background: var(--td-surface);
		cursor: pointer;
		text-align: left;
		transition: border-color 0.15s, transform 0.15s;
	}
	.card:hover { transform: translateY(-1px); }
	/* The open card wears the ring its panel is wearing, so the two read as one
	   thing across the grid between them — the same treatment Rediscovery uses,
	   and the reason a click no longer looks like it did nothing. */
	.card.open {
		border-color: var(--td-accent);
		box-shadow: 0 0 0 2px color-mix(in srgb, var(--td-accent) 45%, transparent);
	}
	.open-panel {
		border: 1px solid var(--td-accent);
		box-shadow: 0 0 0 2px color-mix(in srgb, var(--td-accent) 22%, transparent);
	}

	/* The hero deck. The design draws this big — it is the one thing on the page
	   that is happening *now*, and at the old inline size it read as a row in a
	   list. Full width at the top, with the platter given room to be a platter. */
	/* The element is `class="deck deck-hero"` and `.deck` is declared *below*
	   this with the same specificity, so `.deck` wins every property the two
	   share; what survives from here is the `> svg` size and the mobile
	   stacking. The dark `--td-panel` gradient this block used to carry
	   therefore never painted at all. It is gone rather than left sitting here,
	   because it reads as live and the text over it is `--td-text` — anyone
	   "fixing" the order would ship exactly the dark-on-dark in light mode that
	   the rest of this pass removes. */
	.deck-hero {
		margin: 18px 0 4px;
		padding: 22px 24px;
		gap: 22px;
		border-radius: 22px;
	}
	/* 1.45x the inline size. Large enough that the tonearm swinging down and the
	   reels turning are legible from across a room, which is where you are when
	   a record is on. */
	.deck-hero > svg { flex: none; width: auto; height: 165px; }
	@media (max-width: 640px) {
		.deck-hero { flex-direction: column; align-items: flex-start; padding: 18px; }
		.deck-hero > svg { height: 130px; }
	}
	.kindrow {
		display: flex; align-items: center; gap: 8px; flex-wrap: wrap;
		margin: 14px 0 2px; padding: 12px 0;
		border-top: 1px solid var(--td-border); border-bottom: 1px solid var(--td-border);
	}
	/* A track is a start point, so it has to look like something you can press —
	   but a tracklist is a list first and a row of buttons second, so this is a
	   text button that only declares itself on hover. */
	.trk {
		display: inline-flex; align-items: baseline; gap: 5px; flex-wrap: wrap;
		background: none; border: 0; padding: 1px 4px; margin-left: -4px;
		border-radius: 6px; cursor: pointer; text-align: left;
		color: inherit; font: inherit; font-size: 13px;
	}
	.trk:hover:not(:disabled) {
		background: color-mix(in srgb, var(--td-accent) 14%, transparent);
	}
	.trk:disabled { cursor: default; }
	.parkpip {
		font-size: 11px; color: var(--td-accent);
		letter-spacing: .04em; white-space: nowrap;
	}
	/* One card per wearing part, laid out like every other card on this page —
	   `--td-surface`, never `--td-panel`, for the reason spelled out on `.card`.
	   `auto-fit` is right here and not on the shelf grid: there are one or two
	   of these, so a single card taking the full width is the design rather than
	   a row that fell short. */
	.wearcards {
		display: grid;
		grid-template-columns: repeat(auto-fit, minmax(300px, 1fr));
		gap: 14px;
		margin: 16px 0 0;
	}
	.wearcard {
		display: block;
		padding: 22px 24px;
		border: 1px solid var(--td-border);
		border-radius: 22px;
		background: var(--td-surface);
		color: inherit;
		text-decoration: none;
		transition: border-color 0.15s;
	}
	.wearcard:hover { border-color: var(--td-accent); }
	.wearhead {
		display: flex; align-items: flex-start; justify-content: space-between;
		gap: 14px; flex-wrap: wrap; margin-bottom: 16px;
	}
	.wearname { font-size: 19px; margin: 0 0 4px; }
	.wearcard:hover .wearname { color: var(--td-accent); }
	.wearsub { font-size: 13px; color: var(--td-muted); margin: 0; }
	.wearrow {
		display: flex; align-items: center; justify-content: space-between;
		gap: 12px; margin-bottom: 8px; font-size: 13px; color: var(--td-muted-2);
	}
	.wearcount { font-variant-numeric: tabular-nums; color: var(--td-text); }
	.weartrack {
		display: block; height: 10px; border-radius: 999px;
		background: var(--td-track); overflow: hidden;
	}
	.wearfill {
		display: block; height: 100%; border-radius: 999px;
		background: linear-gradient(90deg, var(--td-accent-2), var(--td-accent));
	}
	/* Past ninety per cent of a published life, the bar stops being decorative. */
	.wearfill.due { background: #b2622d; }
	.clearq {
		position: absolute; right: 8px; top: 50%; transform: translateY(-50%);
		background: none; border: 0; cursor: pointer; font-size: 17px; line-height: 1;
		color: var(--td-muted); padding: 0 2px;
	}
	.clearq:hover { color: var(--td-fg); }
	.cand {
		display: flex;
		gap: 12px;
		align-items: center;
		padding: 12px 0;
		border-top: 1px solid var(--td-border);
	}
	.side {
		border: 1px solid var(--td-border);
		border-radius: 14px;
		padding: 14px;
	}
	/* What the side has been through, directly under its name — the count is
	   the reason this line exists, so it carries the weight and the rest of it
	   stays quiet. */
	.sideplays {
		font-size: 12px;
		color: var(--td-muted-2);
		margin-top: 4px;
	}
	.sideplays strong {
		color: var(--td-text);
		font-variant-numeric: tabular-nums;
	}
	/* A side nobody has turned over. Said plainly rather than as "0 plays",
	   which reads as a measurement of something. */
	.sideplays.none {
		color: var(--td-muted-3);
		font-style: italic;
	}
	/* Facts about the object rather than about the music, so they read as a
	   strip of form rather than as another card. */
	.keeping {
		display: flex;
		gap: 12px;
		flex-wrap: wrap;
		align-items: flex-end;
		margin-top: 18px;
		padding: 14px;
		border: 1px solid var(--td-border);
		border-radius: 14px;
	}

	/* Spans the whole grid so the sides below it start a fresh row — which is
	   what makes it read as a heading over them rather than a card beside
	   them. */
	.trkrow { display: flex; align-items: baseline; gap: 8px; min-width: 0; }
	.trkrow .trk { min-width: 0; }
	/* Quiet until the row is under the pointer: every track carries one, and a
	   column of live-looking buttons would compete with the track names. */
	.trkone {
		flex: none; font: inherit; font-size: 11.5px; cursor: pointer;
		background: none; border: 1px solid var(--td-border); border-radius: 999px;
		padding: 1px 8px; color: var(--td-muted-3); opacity: 0; transition: opacity .12s;
	}
	.trkrow:hover .trkone, .trkone:focus-visible { opacity: 1; }
	.trkone:hover { color: var(--td-accent); border-color: var(--td-accent); }
	.trkone:disabled { cursor: not-allowed; }
	@media (hover: none) { .trkone { opacity: 1; } }

	.mbidrow {
		display: flex; align-items: center; gap: 10px; flex-wrap: wrap; margin-top: 12px;
	}
	.mbidrow label { font-size: 12.5px; color: var(--td-muted); flex: none; }
	.mbidrow .input { flex: 1 1 280px; min-width: 0; font-size: 12.5px; }

	.durwarn {
		display: flex; align-items: center; gap: 14px; flex-wrap: wrap;
		background: var(--td-surface2); border: 1px solid var(--td-border);
		border-radius: 14px; padding: 14px 16px; margin-top: 18px;
	}
	.durprev {
		background: var(--td-surface2); border: 1px solid var(--td-border);
		border-radius: 14px; padding: 14px 16px; margin-top: 12px;
	}
	.durside { margin-bottom: 12px; }
	.durhead {
		display: flex; justify-content: space-between; font-size: 12px;
		letter-spacing: .08em; text-transform: uppercase; color: var(--td-muted-2);
		padding-bottom: 5px; border-bottom: 1px solid var(--td-border);
	}
	.durrow {
		display: flex; justify-content: space-between; gap: 12px;
		font-size: 13px; padding: 4px 0;
	}
	.durtitle { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
	.durval { font-variant-numeric: tabular-nums; flex: none; color: var(--td-accent); }
	.durval.missed { color: var(--td-muted-3); font-style: italic; }

	/* The typed-in editor. `.durside` is the preview's side heading and carries
	   only a margin, so the label styling lives here rather than being borrowed
	   — the trap where a class is used in one place and defined in none.
	   `.durrow` is reused deliberately: the same rows, one with a value and one
	   with a field to put one in. */
	.durgroup + .durgroup { margin-top: 14px; }
	.durgroup .durside {
		font-size: 12px; letter-spacing: .08em; text-transform: uppercase;
		color: var(--td-muted-2); padding-bottom: 5px;
		border-bottom: 1px solid var(--td-border); margin-bottom: 6px;
	}
	.durgroup .durrow { align-items: center; cursor: text; }
	.timein {
		flex: none; width: 82px; text-align: right; font-size: 13px;
		padding: 4px 8px; font-variant-numeric: tabular-nums;
	}

	.sidegrid {
		display: grid;
		grid-template-columns: repeat(auto-fit, minmax(240px, 1fr));
		align-items: start;
		gap: 14px;
		margin-top: 18px;
	}
	.disc-head {
		grid-column: 1 / -1;
		font-size: 12px;
		letter-spacing: .09em;
		text-transform: uppercase;
		color: var(--td-muted-2);
		margin-top: 4px;
	}
	.disc-head:first-child { margin-top: 0; }

	.scans {
		margin-top: 22px;
		padding-top: 18px;
		border-top: 1px solid var(--td-border);
	}
	/* Fixed rows rather than `auto-fill` alone: a booklet is twenty pages of the
	   same shape, and letting them size themselves makes a wall of slightly
	   different rectangles. */
	.thumbs {
		display: grid;
		grid-template-columns: repeat(auto-fill, minmax(94px, 1fr));
		gap: 10px;
	}
	.thumb {
		position: relative;
		aspect-ratio: 1;
		padding: 0;
		border: 1px solid var(--td-border);
		border-radius: 10px;
		overflow: hidden;
		/* Only ever seen while the scan itself is loading, so it wants to read as
		   an empty tile rather than as a hole cut in the page. */
		background: var(--td-surface2);
		cursor: pointer;
		transition: border-color 0.15s, transform 0.15s;
	}
	.thumb:hover { border-color: var(--td-accent); transform: translateY(-1px); }
	.thumb img { width: 100%; height: 100%; object-fit: cover; display: block; }
	.mine {
		position: absolute;
		left: 5px;
		bottom: 5px;
		padding: 1px 6px;
		border-radius: 999px;
		font-size: 10px;
		font-weight: 600;
		letter-spacing: 0.04em;
		background: var(--td-accent);
		color: var(--td-on-accent);
	}

	.lb {
		position: fixed;
		inset: 0;
		z-index: 60;
		display: flex;
		flex-direction: column;
		align-items: center;
		justify-content: center;
		gap: 12px;
		padding: 24px;
		background: rgba(0, 0, 0, 0.82);
	}
	.lb img {
		max-width: 100%;
		/* Room for the bar underneath, or a tall booklet page pushes it off. */
		max-height: calc(100vh - 130px);
		object-fit: contain;
		border-radius: 8px;
	}
	.lb-bar {
		display: flex;
		gap: 8px;
		align-items: center;
		flex-wrap: wrap;
		max-width: 100%;
		padding: 10px 14px;
		border-radius: 14px;
		/* The scrim behind it is black in both themes, but this bar carries
		   `--td-text` and a row of `.btn-secondary`s — all of which follow the
		   *theme*, not the scrim. On the surface they are readable either way;
		   on `--td-panel` the whole toolbar went dark-on-dark in light mode. */
		background: var(--td-surface);
		border: 1px solid var(--td-border);
		font-size: 13px;
	}
	/* The deck only moves while a side is actually on — a still platter is the
	   honest signal that nothing is playing, the same rule the dashboard's reels
	   follow. */
	.deck {
		display: flex;
		gap: 16px;
		align-items: center;
		margin-top: 16px;
		padding: 14px 16px;
		border-radius: 16px;
		border: 1px solid var(--td-accent);
		background: color-mix(in srgb, var(--td-accent) 7%, transparent);
		flex-wrap: wrap;
	}
	.deck.done { border-style: dashed; }
	/* Shown in the hero deck's place when nothing is on. */
	.idle {
		display: flex; align-items: center; gap: 20px; flex-wrap: wrap;
		margin-top: 18px; padding: 18px 20px;
		border: 1px dashed var(--td-border); border-radius: 18px;
	}
	/* 33⅓ rpm is one turn per 1.8s. Using the real speed costs nothing and is
	   the sort of detail this app is for. */
	.platter { animation: td-spin 1.8s linear infinite; }
	.deck :global(.reel) { animation: td-spin 2.4s linear infinite; }
	/* A CD transport runs 200–500 rpm, an order of magnitude past a record.
	   Drawn at 0.5s a turn: still legible, and unmistakably not vinyl. */
	.disc { animation: td-spin 0.5s linear infinite; }
	.deck.done .platter,
	.deck.done :global(.reel),
	.deck.done .disc,
	.deck.paused .platter,
	.deck.paused :global(.reel),
	.deck.paused .disc { animation-play-state: paused; }
	/* A wind runs whether or not the side is paused: the transport moves. */
	.deck :global(.reel.winding) { animation-play-state: running; }
	.counter {
		font-size: 10px;
		font-variant-numeric: tabular-nums;
		fill: #f4e7cf;
		letter-spacing: .02em;
	}

	/* The tonearm is the whole reason this reads as a turntable. It rests off
	   the record and swings down onto it when a side starts — a transform, not
	   a second drawing, so the two states can't drift apart. */
	.arm {
		transform-box: view-box;
		transform-origin: 132px 29px;
		transform: rotate(-17deg);
		transition: transform 0.6s cubic-bezier(0.34, 1.3, 0.5, 1);
	}
	.arm.down { transform: rotate(0deg); }
	.rig { flex: none; }
	.controls { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; }
	/* Transport buttons read as a deck's, not as page actions. */
	.ctl {
		display: inline-flex; align-items: center; justify-content: center;
		width: 38px; height: 38px; flex: none;
		border-radius: 50%; cursor: pointer;
		border: 1px solid var(--td-accent);
		background: transparent; color: var(--td-accent);
		transition: background .15s, color .15s;
	}
	.ctl:hover:not(:disabled) { background: var(--td-accent); color: var(--td-on-accent); }
	.ctl:disabled { opacity: .4; cursor: default; }
	@media (prefers-reduced-motion: reduce) {
		.platter, .deck :global(.reel), .disc { animation: none; }
		.arm { transition: none; }
	}

	/* The flip reminder is the one thing you look for after walking back to the
	   deck, so it gets accent treatment rather than sitting in the list. */
	.flip {
		display: flex;
		gap: 12px;
		align-items: center;
		margin-top: 16px;
		padding: 12px 14px;
		border-radius: 14px;
		border: 1px solid var(--td-accent);
		background: color-mix(in srgb, var(--td-accent) 8%, transparent);
		flex-wrap: wrap;
	}

	/* Whether a Shared Spool is capturing what this deck plays. A running
	   sitting is live information about this deck, so it gets the bar; the
	   offer to start one is `.spoolhint` below and gets a line. */
	.spoolbar {
		display: flex;
		align-items: center;
		gap: 10px;
		margin: 16px 0 0;
		padding: 10px 14px;
		border: 1px solid var(--td-accent);
		border-radius: 12px;
		background: var(--td-surface);
		color: var(--td-text);
		font-size: 13px;
		text-decoration: none;
		line-height: 1.45;
	}
	.spoolhint {
		margin: 14px 0 0;
		color: var(--td-muted);
		font-size: 13px;
	}
	.spoolhint a {
		color: var(--td-accent);
		text-decoration: none;
	}
	.spoolhint a:hover { text-decoration: underline; }
	.spoolbar:hover { border-color: var(--td-accent); }
	.sp-dot {
		flex: none;
		width: 8px;
		height: 8px;
		border-radius: 50%;
		background: var(--td-accent);
	}

</style>
