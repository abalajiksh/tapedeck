<script lang="ts">
	import { onMount, onDestroy, untrack } from 'svelte';
	import SignInMethods from '#lib/components/SignInMethods.svelte';
	import InstanceConfig from '#lib/components/InstanceConfig.svelte';
	import CustomScoring from '#lib/components/CustomScoring.svelte';
	import { lifetime } from '#lib/lifetime.js';
	import { syncUrl } from '#lib/url.js';
	import type {
		McpConnection,
		McpAuditCall,
		OpsStatus,
		LogTail,
		SourceHealth
	} from '#lib/api.js';
	import { api, ApiError } from '#lib/api.js';
	import type { DvinylImported, GapPreview, TokenInfo } from '#lib/api.js';
	import { formatDateTime, formatDuration } from '#lib/utils.js';
	import { theme, setTheme, type ThemeMode } from '#lib/theme.js';
	import { showArtwork, setShowArtwork } from '#lib/prefs.js';
	import type {
		Connection,
		SignalChain,
		UserProfile,
		PublishSwitch,
		FederationSwitch,
		RatingsView,
		RatingSample,
		RatingApplyResult
	} from '#lib/api.js';
	import SourcesPanel from '#lib/components/SourcesPanel.svelte';
	import ImportPanel from '#lib/components/ImportPanel.svelte';
	import DeleteLast from '#lib/components/DeleteLast.svelte';
	import ListenPreprocessing from '#lib/components/ListenPreprocessing.svelte';
	import MatchFixes from '#lib/components/MatchFixes.svelte';
	import ArtistAliases from '#lib/components/ArtistAliases.svelte';
	import FixIds from '#lib/components/FixIds.svelte';
	import GroupPager from '#lib/components/GroupPager.svelte';
	import SanitiseSection from '#lib/components/SanitiseSection.svelte';
	import FeedsPanel from '#lib/components/FeedsPanel.svelte';

	const uiVersion = __UI_VERSION__;
	let backendVersion = $state('…');
	let origin = typeof window !== 'undefined' ? window.location.origin : 'http://your-server:8080';

	// ── Sub-sections ──
	// The page had grown to nine stacked panels; splitting it means the thing you
	// came for is one click away instead of a scroll hunt. The section lives in the
	// hash so a link like /settings#sources lands where it says it will.
	const SECTIONS = [
		{ id: 'account', label: 'Account', hint: 'Password, picture, bio' },
		{ id: 'sharing', label: 'Sharing', hint: 'Now-playing, and being findable' },
		{ id: 'appearance', label: 'Appearance', hint: 'Theme and artwork' },
		{ id: 'insights', label: 'Insights', hint: 'Classical, scores and Top Charts' },
		{ id: 'time', label: 'Time', hint: 'Timezone and week start' },
		{ id: 'scrobbling', label: 'Scrobbling', hint: 'When a listen counts' },
		{ id: 'sources', label: 'Sources', hint: 'Plex, Navidrome, Jellyfin' },
		{ id: 'ratings', label: 'Ratings', hint: 'Stars from your library, as loves' },
		{ id: 'connections', label: 'Connections', hint: 'Where listens are forwarded' },
		{ id: 'tokens', label: 'API Tokens', hint: 'Scrobble clients' },
		{ id: 'ai', label: 'AI Connections', hint: 'Chatbots that can read your listening' },
		{ id: 'data', label: 'Data', hint: 'Import, export, backup' },
		{ id: 'sanitiser', label: 'Sanitiser', hint: 'Rules for new listens, and fixes for old ones' },
		{ id: 'maintenance', label: 'Maintenance', hint: 'Enrichment and health' },
		{ id: 'genremap', label: 'Genre Map', hint: 'Every Noise at Once' },
		{ id: 'ops', label: 'Operations', hint: 'Engine, services, logs', admin: true },
		{ id: 'about', label: 'About', hint: 'Version, sign out' }
	];
	let section = $state('appearance');
	function go(id: string) {
		section = id;
		syncUrl(`#${id}`);
	}
	let focusConfig = $state(false);
	function reviewConfig() {
		focusConfig = true;
		go('ops');
	}

	// ── The shelf, in and out ──
	let shelfImporting = $state(false);
	let shelfMsg = $state('');
	let shelfErr = $state('');

	async function onShelfImport(ev: Event) {
		const input = ev.target as HTMLInputElement;
		const file = input.files?.[0];
		if (!file) return;
		shelfImporting = true;
		shelfMsg = '';
		shelfErr = '';
		try {
			const r = await api.importShelf(file);
			// Every count is reported, including the ones that are zero on a
			// second import — "nothing happened" is the answer that tells you it
			// matched rather than that it failed.
			const bits = [
				`${r.releases} added`,
				r.already_on_the_shelf ? `${r.already_on_the_shelf} already on the shelf` : '',
				r.plays ? `${r.plays} side${r.plays === 1 ? '' : 's'} played` : '',
				r.images ? `${r.images} scan${r.images === 1 ? '' : 's'}` : '',
				r.gear ? `${r.gear} piece${r.gear === 1 ? '' : 's'} of gear` : '',
				r.missing_scans ? `${r.missing_scans} scan${r.missing_scans === 1 ? '' : 's'} missing from the archive` : '',
				r.skipped ? `${r.skipped} entr${r.skipped === 1 ? 'y' : 'ies'} unreadable` : ''
			].filter(Boolean);
			shelfMsg = `${bits.join(' · ')}. ${r.note}`;
		} catch (e) {
			shelfErr = String(e).replace(/^API \d+: /, '');
		}
		shelfImporting = false;
		input.value = '';
	}

	// ── From DVinyl ──
	// Preview first, then import: a collection is hundreds of records landing
	// on a page you look at, so the counts are shown before anything is
	// written. The file is held between the two calls rather than chosen twice.
	let dvinylFile: File | null = null;
	let dvinylPreview = $state<DvinylImported | null>(null);
	let dvinylBusy = $state(false);
	let dvinylMsg = $state('');
	let dvinylErr = $state('');

	const plural = (n: number, one: string, many: string) => `${n} ${n === 1 ? one : many}`;

	function dvinylSummary(r: DvinylImported): string {
		const verb = r.dry_run ? 'would be added' : 'added';
		return [
			`${plural(r.releases, 'record', 'records')} ${verb}`,
			r.already_on_the_shelf ? `${r.already_on_the_shelf} already on the shelf` : '',
			r.wants ? `${plural(r.wants, 'wishlist entry', 'wishlist entries')} to the Crate` : '',
			r.wants_already_in_the_crate ? `${r.wants_already_in_the_crate} already in the Crate` : '',
			r.images ? plural(r.images, 'image', 'images') : '',
			r.missing_scans ? `${plural(r.missing_scans, 'uploaded image', 'uploaded images')} not in the file` : '',
			r.skipped_digital ? `${plural(r.skipped_digital, 'digital release', 'digital releases')} left out` : '',
			r.skipped_not_music ? `${plural(r.skipped_not_music, 'non-music item', 'non-music items')} left out` : '',
			r.skipped_unreadable ? `${r.skipped_unreadable} unreadable` : ''
		]
			.filter(Boolean)
			.join(' · ');
	}

	async function onDvinylChosen(ev: Event) {
		const input = ev.target as HTMLInputElement;
		const file = input.files?.[0];
		input.value = '';
		if (!file) return;
		dvinylFile = file;
		dvinylPreview = null;
		dvinylMsg = '';
		dvinylErr = '';
		dvinylBusy = true;
		try {
			dvinylPreview = await api.importDvinyl(file, true);
		} catch (e) {
			dvinylErr = e instanceof Error ? e.message : String(e);
			dvinylFile = null;
		}
		dvinylBusy = false;
	}

	async function runDvinylImport() {
		if (!dvinylFile) return;
		dvinylBusy = true;
		dvinylErr = '';
		try {
			const r = await api.importDvinyl(dvinylFile, false);
			dvinylMsg = `${dvinylSummary(r)}. ${r.note}`;
			dvinylPreview = null;
			dvinylFile = null;
		} catch (e) {
			dvinylErr = e instanceof Error ? e.message : String(e);
		}
		dvinylBusy = false;
	}

	function cancelDvinyl() {
		dvinylFile = null;
		dvinylPreview = null;
	}

	// ── Account ──
	let profile = $state<UserProfile | null>(null);
	let pDisplayName = $state('');
	let pBio = $state('');
	let profileMsg = $state('');
	let profileErr = $state('');
	let savingProfile = $state(false);
	// Bumped after an upload so the <img> re-requests. The endpoint is a fixed
	// URL cached `immutable`, so without this a new picture would not appear
	// until the tab was reloaded.
	let avatarBust = $state(0);
	let avatarBusy = $state(false);

	let curPw = $state('');
	/** False for an account that signs in only through a provider (#96). */
	let hasPassword = $state(true);
	let passwordUsable = $state(true);
	let newPw = $state('');
	let confirmPw = $state('');
	let pwMsg = $state('');
	let pwErr = $state('');
	let savingPw = $state(false);

	async function loadProfile() {
		try {
			profile = await api.getProfile();
			pDisplayName = profile.display_name ?? '';
			pBio = profile.bio ?? '';
		} catch { /* the section shows its own empty state */ }
	}

	async function saveProfile() {
		savingProfile = true;
		profileMsg = ''; profileErr = '';
		try {
			// Empty means "clear", which the server also treats as a clear rather
			// than storing a blank nobody can see to delete.
			await api.updateProfile({
				display_name: pDisplayName.trim() || null,
				bio: pBio.trim() || null
			});
			await loadProfile();
			profileMsg = 'Saved';
			setTimeout(() => (profileMsg = ''), 2500);
		} catch (e) {
			profileErr = e instanceof Error ? e.message : 'Could not save';
		}
		savingProfile = false;
	}

	async function onAvatarPicked(ev: Event) {
		const input = ev.target as HTMLInputElement;
		const file = input.files?.[0];
		if (!file) return;
		avatarBusy = true;
		profileErr = '';
		try {
			await api.uploadAvatar(file);
			await loadProfile();
			avatarBust = Date.now();
		} catch (e) {
			profileErr = e instanceof Error ? e.message : 'Could not upload that picture';
		}
		avatarBusy = false;
		input.value = '';
	}

	async function removeAvatar() {
		avatarBusy = true;
		try {
			await api.deleteAvatar();
			await loadProfile();
			avatarBust = Date.now();
		} catch (e) {
			profileErr = e instanceof Error ? e.message : 'Could not remove that picture';
		}
		avatarBusy = false;
	}

	async function savePassword() {
		pwMsg = ''; pwErr = '';
		if (newPw.length < 8) { pwErr = 'The new password must be at least 8 characters.'; return; }
		// Checked here as well as on the server, because the server only ever
		// sees one of the two and cannot catch a typo in the confirmation.
		if (newPw !== confirmPw) { pwErr = 'The two new passwords do not match.'; return; }
		savingPw = true;
		try {
			await api.changePassword(curPw, newPw);
			curPw = ''; newPw = ''; confirmPw = '';
			pwMsg = 'Password changed. Any other browser signed in as you has been signed out.';
		} catch (e) {
			const msg = e instanceof Error ? e.message : '';
			pwErr = msg.includes('403') ? 'That is not your current password.' : (msg || 'Could not change the password');
		}
		savingPw = false;
	}

	let tokens = $state<TokenInfo[]>([]);
	let chains = $state<SignalChain[]>([]);
	let loading = $state(true);
	let listenCount = $state(0);
	let noteCount = $state(0);

	let newTokenName = $state('');
	let newTokenChain = $state(''); // '' = no chain; otherwise the chain id as a string
	// Off by default, and deliberately: `read` is an explicit grant, never
	// implied by `submit`. A scrobble client that only posts listens has no
	// business enumerating your gear.
	let newTokenRead = $state(false);
	let newTokenWrite = $state(false);
	let newTokenLiveImports = $state(false);

	// ── Pairing a device ──
	// For clients with no browser: they show a code, you type it here.
	let pairCode = $state('');
	let pairInfo = $state<Awaited<ReturnType<typeof api.describePairing>> | null>(null);
	let pairChain = $state('');
	let pairMsg = $state('');
	let pairBusy = $state(false);

	async function lookupPairing() {
		pairInfo = null;
		pairMsg = '';
		const code = pairCode.trim().toUpperCase();
		if (!code) return;
		pairBusy = true;
		try {
			pairInfo = await api.describePairing(code);
			if (pairInfo.approved) pairMsg = 'That code has already been approved.';
		} catch (e) {
			pairMsg = String(e).replace(/^API \d+: /, '');
		}
		pairBusy = false;
	}

	async function approvePairing() {
		pairBusy = true;
		try {
			await api.approvePairing(pairCode.trim().toUpperCase(), pairChain ? Number(pairChain) : null);
			pairMsg = 'Approved — the device should pick up its token within a few seconds.';
			pairInfo = null;
			pairCode = '';
			pairChain = '';
			tokens = (await api.getTokens()).tokens;
		} catch (e) {
			pairMsg = String(e).replace(/^API \d+: /, '');
		}
		pairBusy = false;
	}
	let createdToken = $state('');
	let tokenCopied = $state(false);
	let creating = $state(false);

	let healthStatus = $state('');
	let checking = $state(false);

	// ── Spotify plays held twice ──
	// A history imported from the Spotify export and from a ListenBrainz archive
	// that had relayed that same export holds most of those plays twice. Shown
	// only when there are any; removing them is a count said back to the server,
	// so a history that changed since the preview refuses rather than removing
	// something nobody looked at.
	let spotifyDupes = $state<import('#lib/api.js').SpotifyDuplicates | null>(null);
	let removingDupes = $state(false);
	let dupesMsg = $state('');

	async function loadSpotifyDupes() {
		try { spotifyDupes = await api.spotifyDuplicates(); } catch { spotifyDupes = null; }
	}
	async function removeSpotifyDupes() {
		if (!spotifyDupes?.copies) return;
		const n = spotifyDupes.copies;
		if (!confirm(`Remove ${n} duplicate listen${n === 1 ? '' : 's'}?\n\nThe Spotify play each one duplicates stays. This can't be undone.`)) return;
		removingDupes = true;
		dupesMsg = '';
		try {
			const r = await api.removeSpotifyDuplicates(n);
			dupesMsg =
				`Removed ${r.removed} duplicate${r.removed === 1 ? '' : 's'}` +
				(r.notes_moved ? `, moved ${r.notes_moved} liner note${r.notes_moved === 1 ? '' : 's'} onto the play they were about` : '') +
				(r.kept_for_notes ? `; left ${r.kept_for_notes} where both copies have a note` : '') +
				'.';
		} catch (e) {
			dupesMsg = 'Failed: ' + String(e).replace(/^API \d+: /, '');
		}
		await loadSpotifyDupes();
		removingDupes = false;
	}

	// ── Metadata sanitiser ──
	// Preview first, always. Scrobble metadata that came from a real MusicBrainz
	// mapping is still data; rewriting it without showing what changes would be
	// a worse failure than the mismatch being fixed.
	let sanitize = $state<import('#lib/api.js').SanitizePreview | null>(null);
	let sanitizing = $state(false);
	let sanitizeMsg = $state('');
	// Per-edit review: every proposed change is its own row with its own
	// checkbox, because a majority vote of 4-of-29 is a guess and only the
	// person who did the listening can tell. Keyed by identity, not index, so a
	// refreshed preview doesn't silently re-point a tick at something else.
	let pickedAlbums = $state(new Set<string>());
	let pickedCredits = $state(new Set<string>());
	let pickedVariants = $state(new Set<string>());
	/** Which release each album should unify onto — defaults to the plurality. */
	let albumChoice = $state<Record<string, string>>({});
	const albumKey = (a: { artist: string; album: string }) => `${a.artist}\u0001${a.album}`;
	const variantKey = (from: string, to: string) => `${from}\u0001${to}`;
	let pickedSplits = $state(new Set<string>());
	const splitKey = (t: string, al: string, from: string) => `${t}\u0001${al}\u0001${from}`;
	let pickedJoined = $state(new Set<string>());
	const joinedKey = (j: { artist: string; credit: string | null }) => `${j.artist}\u0001${j.credit ?? ''}`;
	/** Hand splits, `;`-separated — the one character artist names don't use. */
	let handSplit = $state<Record<string, string>>({});
	const guessSplit = (artist: string) =>
		artist.split(/,\s+|\s+&\s+|\s+x\s+|\s+and\s+|\s+avec\s+|\s+\+\s+|\s+vs\.?\s+/i).join('; ');
	const parseSplit = (text: string) => text.split(';').map((n) => n.trim()).filter(Boolean);
	/** What a hand split must cover — `JoinedCredit::subject` on the server. */
	const handSubject = (j: { artist: string; credit: string | null }) => j.credit ?? j.artist;

	/** Tick or clear one section, on the page of it that is showing. */
	function selectGroup(g: Group, on: boolean) {
		if (!sanitize) return;
		if (g === 'mixed_albums')
			pickedAlbums = new Set(on ? sanitize.mixed_albums.map(albumKey) : []);
		if (g === 'featured_artists')
			pickedCredits = new Set(on ? sanitize.featured_artists.map((a) => a.artist) : []);
		if (g === 'artist_variants')
			pickedVariants = new Set(
				on
					? sanitize.artist_variants.flatMap((v) => v.variants.map((x) => variantKey(x[0], v.primary)))
					: []
			);
		if (g === 'split_attributions')
			pickedSplits = new Set(
				on
					? sanitize.split_attributions.flatMap((sp) =>
							sp.folding.map((f) => splitKey(sp.title, sp.album, f[0]))
						)
					: []
			);
		// Hand-split rows are never ticked for you: "Simon & Garfunkel" is one of them.
		if (g === 'joined_credits')
			pickedJoined = new Set(
				on ? sanitize.joined_credits.filter((j) => j.names.length).map(joinedKey) : []
			);
	}
	const SAN_GROUPS: Group[] = [
		'mixed_albums', 'featured_artists', 'artist_variants', 'split_attributions', 'joined_credits'
	];
	/** Everything ticked, which is genuinely the common case. */
	function selectAll(on: boolean) {
		for (const g of SAN_GROUPS) selectGroup(g, on);
	}

	// ── The session gap ──
	// Sessions are grouped in the background as listens arrive (#102); the gap
	// is the one thing the user decides. Saving it regroups the history in the
	// background and keeps merges, splits, names and notes. The preview reads
	// only, so it follows the input as it changes.
	let gapMinutes = $state(30);
	let savedGapMinutes = $state(30);
	let gapLoaded = $state(false);
	let gapPreview = $state<GapPreview | null>(null);
	let gapPreviewError = $state('');
	let gapPreviewing = $state(false);
	let savingGap = $state(false);
	let sessionMsg = $state('');
	let gapTimer: ReturnType<typeof setTimeout> | undefined;
	let gapAsked = 0;

	async function loadGap() {
		gapLoaded = true;
		try {
			const prefs = await api.getPreferences();
			if (typeof prefs.session_gap_secs === 'number' && prefs.session_gap_secs > 0)
				gapMinutes = savedGapMinutes = Math.round(prefs.session_gap_secs / 60);
		} catch { /* the default stands */ }
		await previewGap();
	}

	async function previewGap() {
		if (!gapValid) return;
		const asked = ++gapAsked;
		gapPreviewing = true;
		try {
			const p = await api.getGapPreview(gapMinutes * 60);
			// A slower answer for an older value never overwrites a newer one.
			if (asked === gapAsked) { gapPreview = p; gapPreviewError = ''; }
		} catch (e) {
			if (asked === gapAsked) gapPreviewError = String(e).replace(/^API \d+: /, '');
		} finally {
			if (asked === gapAsked) gapPreviewing = false;
		}
	}
	function gapChanged() {
		sessionMsg = '';
		clearTimeout(gapTimer);
		gapTimer = setTimeout(previewGap, 350);
	}
	function useSuggestion() {
		if (!gapPreview?.suggestion) return;
		gapMinutes = Math.round(gapPreview.suggestion.gap_seconds / 60);
		gapChanged();
	}
	async function saveGap() {
		if (!gapValid) return;
		savingGap = true;
		try {
			await api.putPreferences({ session_gap_secs: gapMinutes * 60 });
			savedGapMinutes = gapMinutes;
			sessionMsg = 'Saved. Your history is being regrouped in the background — the Sessions page catches up within a minute or two.';
			await previewGap();
		} catch (e) {
			sessionMsg = 'Failed: ' + String(e).replace(/^API \d+: /, '');
		} finally {
			savingGap = false;
		}
	}
	onDestroy(() => clearTimeout(gapTimer));

	// ── Session statistics: the baseline window and which headlines show ──
	// (item 25). Hidden templates never show; pinned ones come first, in the
	// order pinned; the rest keep the default order.
	const HEADLINES: { id: string; text: string }[] = [
		{ id: 'H1', text: 'More unusual than most of your sessions' },
		{ id: 'H14', text: 'A Shared Spool, with whom and how much of it' },
		{ id: 'H2', text: 'Much more of something than usual (a language, genre, decade or artist)' },
		{ id: 'H3', text: 'A stretch in another language or genre' },
		{ id: 'H4', text: 'A track played again and again' },
		{ id: 'H5', text: 'One of your top artists missing' },
		{ id: 'H11', text: 'Drifted from one sound to another' },
		{ id: 'H6', text: 'Played during your quietest hours' },
		{ id: 'H9', text: 'A track back after a long while' },
		{ id: 'H7', text: 'An album played front to back' },
		{ id: 'H8', text: 'Mostly first listens' },
		{ id: 'H10', text: 'Among your longest sessions of the year' },
		{ id: 'H13', text: 'Metadata issues to fix (the badge)' }
	];
	let statsLoaded = $state(false);
	let baselineDays = $state(30);
	let savedBaselineDays = $state(30);
	let keepJoint = $state(false);
	/** How analog listens are scored (#162). */
	let countAnalog = $state(false);
	let vinylW = $state(0.9);
	let cassetteW = $state(0.75);
	let scoringMsg = $state('');
	let pinned = $state<string[]>([]);
	let hidden = $state<string[]>([]);
	let statsMsg = $state('');
	async function loadStatsPrefs() {
		statsLoaded = true;
		try {
			const p = await api.getPreferences();
			if (typeof p.session_baseline_days === 'number') baselineDays = savedBaselineDays = p.session_baseline_days;
			keepJoint = p.session_baseline_joint === true;
			const sc = p.scoring as { count_analog?: boolean; vinyl?: number; cassette?: number } | undefined;
			countAnalog = sc?.count_analog === true;
			if (typeof sc?.vinyl === 'number') vinylW = sc.vinyl;
			if (typeof sc?.cassette === 'number') cassetteW = sc.cassette;
			const h = p.session_headlines as { pinned?: string[]; hidden?: string[] } | undefined;
			pinned = h?.pinned ?? [];
			hidden = h?.hidden ?? [];
		} catch { /* defaults stand */ }
	}
	async function saveHeadlines(nextPinned: string[], nextHidden: string[]) {
		statsMsg = '';
		try {
			await api.putPreferences({ session_headlines: { pinned: nextPinned, hidden: nextHidden } });
			pinned = nextPinned;
			hidden = nextHidden;
		} catch (e) {
			statsMsg = 'Failed: ' + String(e).replace(/^API \d+: /, '');
		}
	}
	const togglePin = (id: string) =>
		saveHeadlines(pinned.includes(id) ? pinned.filter((x) => x !== id) : [...pinned, id], hidden.filter((x) => x !== id));
	const toggleHide = (id: string) =>
		saveHeadlines(pinned.filter((x) => x !== id), hidden.includes(id) ? hidden.filter((x) => x !== id) : [...hidden, id]);
	async function saveBaseline() {
		if (!baselineValid) return;
		try {
			await api.putPreferences({ session_baseline_days: baselineDays });
			savedBaselineDays = baselineDays;
			statsMsg = 'Saved. Session statistics are recomputed in the background over the next few minutes.';
		} catch (e) {
			statsMsg = 'Failed: ' + String(e).replace(/^API \d+: /, '');
		}
	}

	async function saveScoring() {
		scoringMsg = '';
		try {
			await api.putPreferences({
				scoring: { count_analog: countAnalog, vinyl: vinylW, cassette: cassetteW }
			});
			scoringMsg = 'Saved. Your history is re-scored in the background within a minute.';
		} catch (e) {
			scoringMsg = 'Failed: ' + String(e).replace(/^API \d+: /, '');
		}
	}

	async function saveKeepJoint() {
		try {
			await api.putPreferences({ session_baseline_joint: keepJoint });
			statsMsg = 'Saved. Session statistics are recomputed in the background over the next few minutes.';
		} catch (e) {
			keepJoint = !keepJoint;
			statsMsg = 'Failed: ' + String(e).replace(/^API \d+: /, '');
		}
	}

	function pause(secs: number): string {
		if (secs >= 3600) {
			const h = Math.floor(secs / 3600), m = Math.round((secs % 3600) / 60);
			return m ? `${h} h ${m} min` : `${h} h`;
		}
		return `${Math.max(1, Math.round(secs / 60))} min`;
	}

	// ── Pulling loves from connected services ──
	let pullingLoves = $state(false);
	let lovesMsg = $state('');
	async function pullLoves() {
		pullingLoves = true;
		lovesMsg = '';
		try {
			const r = await api.pullLoves();
			const parts = r.services.map((s) =>
				s.error
					? `${s.service}: ${s.error}`
					: `${s.service}: ${s.loved} new${s.skipped ? `, ${s.skipped} not in your history` : ''}`
			);
			lovesMsg = parts.length ? parts.join(' · ') : 'No connected services to pull from.';
		} catch (e) {
			lovesMsg = 'Failed: ' + String(e).replace(/^API \d+: /, '');
		}
		pullingLoves = false;
	}

	// 25 per group, read from the server a page at a time (v0.139.0): a long
	// history's preview was hundreds of rows in one scroll. Each group keeps
	// the `after` its earlier pages were read with, so Previous goes back.
	const SAN_PAGE = 25;
	type Group = import('#lib/api.js').SanitiseGroup;
	let sanTrail = $state<Partial<Record<Group, (string | undefined)[]>>>({});
	let sanAt = $state<Partial<Record<Group, string | undefined>>>({});
	let sanFixing = $state<Record<string, boolean>>({});
	async function sanGo(g: Group, after: string | undefined, back = false) {
		if (!sanitize) return;
		try {
			const page = await api.sanitizePreview({ limit: SAN_PAGE, group: g, after });
			const trail = sanTrail[g] ?? [];
			sanTrail = { ...sanTrail, [g]: back ? trail.slice(0, -1) : [...trail, sanAt[g]] };
			sanAt = { ...sanAt, [g]: after };
			sanitize = {
				...sanitize,
				[g]: page[g],
				pages: {
					groups: (sanitize.pages?.groups ?? []).map((p) =>
						p.group === g ? (page.pages?.groups.find((x) => x.group === g) ?? p) : p
					)
				}
			};
			if (g === 'mixed_albums') for (const a of sanitize.mixed_albums) {
				if (a.winner && !albumChoice[albumKey(a)]) albumChoice[albumKey(a)] = a.winner;
			}
			if (g === 'joined_credits') for (const j of sanitize.joined_credits) {
				if (!j.names.length && !handSplit[joinedKey(j)]) handSplit[joinedKey(j)] = guessSplit(handSubject(j));
			}
			// This section only: ticks in the others are somebody's choices.
			selectGroup(g, true);
		} catch { /* the page stays as it was */ }
	}

	/** The first page of one section again, the others as they are. */
	async function refreshGroup(g: Group) {
		sanTrail = { ...sanTrail, [g]: [] };
		await sanGo(g, undefined, true);
	}

	async function loadSanitize() {
		try {
			sanitize = await api.sanitizePreview({ limit: SAN_PAGE });
			sanTrail = {};
			sanAt = {};
			// Default each album to the plurality; the operator overrules it per row.
			albumChoice = {};
			for (const a of sanitize.mixed_albums) {
				if (a.winner) albumChoice[albumKey(a)] = a.winner;
			}
			handSplit = {};
			for (const j of sanitize.joined_credits) {
				if (!j.names.length) handSplit[joinedKey(j)] = guessSplit(handSubject(j));
			}
			selectAll(true);
		} catch { sanitize = null; }
	}
	/** Apply what is ticked: one section, or every section on show. */
	async function runSanitize(only?: Group) {
		if (!sanitize || !pickedCount) return;
		const on = (g: Group) => !only || only === g;
		sanitizing = true;
		sanitizeMsg = '';
		try {
			const r = await api.sanitizeApply({
				album_edits: sanitize.mixed_albums
					.filter((a) => on('mixed_albums') && pickedAlbums.has(albumKey(a)) && albumChoice[albumKey(a)])
					.map((a) => ({
						artist: a.artist,
						album: a.album,
						mbid_release: albumChoice[albumKey(a)]
					})),
				credit_edits: sanitize.featured_artists
					.filter((a) => on('featured_artists') && pickedCredits.has(a.artist))
					.map((a) => ({ artist: a.artist })),
				variant_edits: sanitize.artist_variants.flatMap((v) =>
					v.variants
						.filter((x) => on('artist_variants') && pickedVariants.has(variantKey(x[0], v.primary)))
						.map((x) => ({ from: x[0], to: v.primary }))
				),
				split_edits: sanitize.split_attributions.flatMap((sp) =>
					sp.folding
						.filter((f) => on('split_attributions') && pickedSplits.has(splitKey(sp.title, sp.album, f[0])))
						.map((f) => ({ title: sp.title, album: sp.album, from: f[0], to: sp.primary }))
				),
				joined_edits: sanitize.joined_credits
					.filter((j) => on('joined_credits') && pickedJoined.has(joinedKey(j)))
					// A hand row emptied after ticking is no split at all; drop it rather than 400.
					.filter((j) => j.names.length || parseSplit(handSplit[joinedKey(j)] ?? '').length >= 2)
					.map((j) => ({
						artist: j.artist,
						credit: j.credit,
						...(j.names.length ? {} : { names: parseSplit(handSplit[joinedKey(j)] ?? '') })
					}))
			});
			const many = (n: number, one: string, more = `${one}s`) => `${n.toLocaleString()} ${n === 1 ? one : more}`;
			const did = (
				[
					[r.albums_fixed, `fixed ${many(r.albums_fixed, 'album')}`, r.album_listens_changed],
					[r.artists_folded, `folded ${many(r.artists_folded, 'featured credit')}`, r.artist_listens_changed],
					[r.variants_merged, `merged ${many(r.variants_merged, 'spelling')}`, r.variant_listens_changed],
					[r.splits_merged ?? 0, `put ${many(r.splits_merged ?? 0, 'track')} back on their record's artist`, r.split_listens_changed ?? 0],
					[r.joined_split ?? 0, `split ${many(r.joined_split ?? 0, 'joined credit')}`, r.joined_listens_changed ?? 0]
				] as [number, string, number][]
			)
				.filter(([n]) => n > 0)
				.map(([, text, listens]) => `${text} (${many(listens, 'listen')})`)
				.join(', ');
			sanitizeMsg = did
				? `Done: ${did}. Artwork is looked up again in the background.`
				: 'Nothing needed changing.';
			if (only) await refreshGroup(only);
			else await loadSanitize();
		} catch (e) {
			sanitizeMsg = 'Failed: ' + String(e).replace(/^API \d+: /, '');
		}
		sanitizing = false;
	}

	/** Set-in-a-let needs the reassignment to publish. */
	function toggle(set: Set<string>, key: string): Set<string> {
		const next = new Set(set);
		if (next.has(key)) next.delete(key);
		else next.add(key);
		return next;
	}

	let confirmClear = $state(false);
	let clearing = $state(false);
	let exportMsg = $state('');

	let timezone = $state('');
	let tzSaved = $state(false);
	// ── AudioMuse-AI, "amai" (admin, server-wide) ──
	//
	// The sonic sidecar. It analyses the audio of a media-server library and
	// holds a per-recording vector — the one thing this application cannot
	// derive from its own data, and what Playlist Lab's second space and the
	// manifold view are both blocked on.
	let amaiConfigured = $state(false);
	let amaiFromEnv = $state(false);
	let amaiUrlShown = $state<string | null>(null);
	let amaiHasToken = $state(false);
	let amaiServerShown = $state<string | null>(null);
	let amaiUrl = $state('');
	let amaiToken = $state('');
	let amaiServer = $state('');
	let amaiMsg = $state('');
	let amaiTestOk = $state<boolean | null>(null);
	let amaiTesting = $state(false);
	let amaiCoverage = $state<Awaited<ReturnType<typeof api.getAmaiCoverage>> | null>(null);
	let amaiMeasuring = $state(false);
	let amaiCoverageErr = $state('');

	async function loadAmai() {
		try {
			const a = await api.getAmaiSetting();
			amaiConfigured = a.configured;
			amaiFromEnv = a.from_env;
			amaiUrlShown = a.url;
			amaiHasToken = a.has_token;
			amaiServerShown = a.server;
		} catch { /* optional */ }
	}

	async function saveAmai() {
		amaiMsg = '';
		amaiTestOk = null;
		try {
			const patch: { url?: string; token?: string; server?: string } = {};
			// Only what was typed, so saving a server name can't wipe a working
			// token. An empty box is "leave it alone", and Clear is what removes.
			if (amaiUrl.trim()) patch.url = amaiUrl.trim();
			if (amaiToken.trim()) patch.token = amaiToken.trim();
			if (amaiServer.trim()) patch.server = amaiServer.trim();
			const r = await api.setAmaiSetting(patch);
			amaiToken = '';
			await loadAmai();
			amaiMsg = r.configured ? 'Saved. Test it to check it answers.' : 'Saved.';
		} catch (e) {
			amaiTestOk = false;
			amaiMsg = String(e).replace(/^API \d+: /, '');
		}
	}

	async function clearAmai() {
		amaiMsg = '';
		amaiTestOk = null;
		amaiCoverage = null;
		try {
			await api.setAmaiSetting({ url: '', token: '', server: '' });
			amaiUrl = amaiToken = amaiServer = '';
			await loadAmai();
			amaiMsg = 'Cleared.';
		} catch (e) {
			amaiTestOk = false;
			amaiMsg = String(e).replace(/^API \d+: /, '');
		}
	}

	async function testAmai() {
		amaiTesting = true;
		amaiTestOk = null;
		try {
			const r = await api.testAmai();
			amaiTestOk = r.ok;
			amaiMsg = r.message;
		} catch (e) {
			amaiTestOk = false;
			amaiMsg = String(e).replace(/^API \d+: /, '');
		}
		amaiTesting = false;
	}

	// ── Vafthrudnir (admin, server-wide) ──
	let vafConfigured = $state(false);
	let vafFromEnv = $state(false);
	let vafUrlShown = $state<string | null>(null);
	let vafHasToken = $state(false);
	let vafServerNames = $state<string[]>([]);
	let vafUrl = $state('');
	let vafToken = $state('');
	let vafMsg = $state('');
	let vafTestOk = $state<boolean | null>(null);
	let vafTesting = $state(false);
	let vafCoverage = $state<Awaited<ReturnType<typeof api.getVafthrudnirCoverage>> | null>(null);
	let vafMeasuring = $state(false);
	let vafCoverageErr = $state('');

	async function loadVafthrudnir() {
		try {
			const v = await api.getVafthrudnirSetting();
			vafConfigured = v.configured;
			vafFromEnv = v.from_env;
			vafUrlShown = v.url;
			vafHasToken = v.has_token;
			vafServerNames = v.server_names;
		} catch {}
	}

	async function saveVafthrudnir() {
		vafMsg = '';
		vafTestOk = null;
		try {
			const patch: { url?: string; token?: string } = {};
			if (vafUrl.trim()) patch.url = vafUrl.trim();
			if (vafToken.trim()) patch.token = vafToken.trim();
			const r = await api.setVafthrudnirSetting(patch);
			vafToken = '';
			await loadVafthrudnir();
			vafMsg = r.configured ? 'Saved. Test it to check it answers.' : 'Saved.';
		} catch (e) {
			vafTestOk = false;
			vafMsg = String(e).replace(/^API \d+: /, '');
		}
	}

	async function clearVafthrudnir() {
		vafMsg = '';
		vafTestOk = null;
		vafCoverage = null;
		try {
			await api.setVafthrudnirSetting({ url: '', token: '' });
			vafUrl = vafToken = '';
			await loadVafthrudnir();
			vafMsg = 'Cleared.';
		} catch (e) {
			vafTestOk = false;
			vafMsg = String(e).replace(/^API \d+: /, '');
		}
	}

	async function testVafthrudnir() {
		vafTesting = true;
		vafTestOk = null;
		try {
			const r = await api.testVafthrudnir();
			vafTestOk = r.ok;
			vafMsg = r.message;
		} catch (e) {
			vafTestOk = false;
			vafMsg = String(e).replace(/^API \d+: /, '');
		}
		vafTesting = false;
	}

	async function measureVafthrudnir() {
		vafMeasuring = true;
		vafCoverageErr = '';
		try {
			vafCoverage = await api.getVafthrudnirCoverage();
		} catch (e) {
			vafCoverage = null;
			vafCoverageErr = String(e).replace(/^API \d+: /, '');
		}
		vafMeasuring = false;
	}

	async function measureAmai() {
		amaiMeasuring = true;
		amaiCoverageErr = '';
		try {
			amaiCoverage = await api.getAmaiCoverage();
		} catch (e) {
			amaiCoverage = null;
			amaiCoverageErr = String(e).replace(/^API \d+: /, '');
		}
		amaiMeasuring = false;
	}

	// A share with no population behind it is the fidelity-card failure, so a
	// null reads as an em dash rather than as zero.
	function pct(v: number | null | undefined): string {
		return v == null ? '—' : `${v.toFixed(1)}%`;
	}

	// ── Discogs (admin, server-wide) ──
	// Server-wide rather than per-user because it is one API credential for the
	// instance, like the metrics token — not something each household member
	// would hold separately.
	let discogsConfigured = $state(false);
	let discogsFromEnv = $state(false);
	let discogsToken = $state('');
	let discogsKey = $state('');
	let discogsSecret = $state('');
	let discogsKind = $state('none');
	let discogsMsg = $state('');
	/** 0=Sun..6=Sat. Monday is ISO-8601 and the default; Last.fm's chart week
	 *  runs Friday to Friday, which is why this is settable at all. */
	let weekStart = $state(1);
	let weekSaved = $state(false);
	/** Who a classical listen is filed under when MusicBrainz names both. */
	let creditPrimary = $state<'performer' | 'composer'>('performer');
	/** #154: which name an artist known by several is shown under. */
	let artistNames = $state<'english' | 'original'>('english');
	let namesSaved = $state(false);
	/** Whether classical, and score & ambient, keep to their own tabs rather
	 *  than Top Charts. Both on unless switched off. */
	let splitClassical = $state(true);
	let splitScores = $state(true);
	let splitSaved = $state(false);
	let creditSaved = $state(false);

	// ── Scrobble threshold ──
	// The defaults every source used to hardcode. Held as the numbers the
	// sliders show; `null` would mean "not yet loaded" and the sliders have to
	// start somewhere, so the defaults double as the initial value and as what
	// Reset returns to.
	const THRESHOLD_DEFAULT_PERCENT = 50;
	const THRESHOLD_DEFAULT_SECS = 240;
	let thresholdPercent = $state(THRESHOLD_DEFAULT_PERCENT);
	let thresholdSecs = $state(THRESHOLD_DEFAULT_SECS);
	let thresholdSaved = $state(false);
	let thresholdSaving = $state(false);

	/** What the current pair means for one real track length, which is far
	 *  easier to judge than two abstract numbers. */
	function thresholdFor(trackSecs: number): number {
		return Math.min(Math.round(trackSecs * (thresholdPercent / 100)), thresholdSecs);
	}

	async function saveThreshold() {
		thresholdSaving = true;
		try {
			await api.putPreferences({
				scrobble_threshold_percent: thresholdPercent,
				scrobble_threshold_secs: thresholdSecs
			});
			thresholdSaved = true;
			setTimeout(() => (thresholdSaved = false), 2500);
		} catch { /* the sliders keep what was typed; nothing was lost */ }
		thresholdSaving = false;
	}

	// ── Short tracks (#135) ──
	// Counted here either way; this only decides whether they go out. Off by
	// default because Last.fm scrobbles a track only when it is longer than 30 s.
	let forwardShort = $state(false);
	let forwardShortSaved = $state(false);
	async function saveForwardShort() {
		try {
			await api.putPreferences({ forward_short_tracks: forwardShort });
			forwardShortSaved = true;
			setTimeout(() => (forwardShortSaved = false), 2500);
		} catch { forwardShort = !forwardShort; }
	}

	function resetThreshold() {
		thresholdPercent = THRESHOLD_DEFAULT_PERCENT;
		thresholdSecs = THRESHOLD_DEFAULT_SECS;
		saveThreshold();
	}

	// language enrichment
	let isAdmin = $state(false);

	// ── Operations ──
	//
	// Built after 2026-08-24, when one unreachable upstream stalled the engine
	// tick from five seconds to ninety minutes: Plex stopped being polled, the
	// deck went dark, and none of that was visible from inside the application.
	// The diagnosis needed SSH and 3 MB of log; the only tool to hand was a
	// force restart, three times.
	let ops = $state<OpsStatus | null>(null);
	let opsErr = $state('');
	let logTail = $state<LogTail | null>(null);
	let logLevel = $state('info');
	let logQuery = $state('');
	/** Read the filter as a regular expression. */
	let logRegex = $state(false);
	/** Targets chosen from the chips; none means every target. */
	let logTargets = $state<string[]>([]);
	let logFile = $state('');
	let logLines = 300;
	let logBusy = $state(false);
	let restarting = $state(false);
	// Every poll on this page ends with it, including one a backfill or a
	// load starts after the page was left (#74).
	const life = lifetime();
	let opsTimer = $state<ReturnType<typeof setInterval> | null>(null);

	// Artwork lookups (#106): the admin's switch on every request for a picture.
	let lookupsBusy = $state(false);
	async function toggleArtworkLookups() {
		if (!ops || lookupsBusy) return;
		lookupsBusy = true;
		try {
			ops = { ...ops, artwork_lookups: await api.setArtworkLookups(!ops.artwork_lookups.enabled) };
			opsErr = '';
		} catch (e) {
			opsErr = e instanceof Error ? e.message : String(e);
		} finally {
			lookupsBusy = false;
		}
	}

	async function loadOps() {
		try {
			ops = await api.getOps();
			opsErr = '';
		} catch (e) {
			opsErr = e instanceof Error ? e.message : String(e);
		}
	}

	async function loadLog() {
		if (!ops?.logs_enabled) return;
		logBusy = true;
		try {
			logTail = await api.getLogTail({
				lines: logLines,
				level: logLevel,
				q: logQuery || undefined,
				regex: logRegex,
				targets: logTargets,
				file: logFile || undefined
			});
			if (!logFile) logFile = logTail.file;
		} catch (e) {
			opsErr = e instanceof Error ? e.message : String(e);
		} finally {
			logBusy = false;
		}
	}

	// The lines on screen, ready to paste into an issue: the version and the
	// filter that found them first, so a reader knows what they are looking
	// at, then the lines in a fence. Only what the filter shows: narrowing it
	// is how a person picks what to share, and reads it before they do.
	let logCopied = $state(false);
	async function copyLogForIssue() {
		if (!logTail) return;
		const filter = [
			logLevel ? `level ${logLevel}` : 'every level',
			logQuery ? `${logRegex ? 'pattern' : 'filter'} "${logQuery}"` : '',
			logTargets.length ? `targets ${logTargets.join(', ')}` : '',
			logTail.file
		].filter(Boolean).join(' · ');
		const text = `Tapedeck ${__UI_VERSION__} · ${filter} · last ${logTail.shown} of ${logTail.matched} matching lines\n\n\`\`\`text\n${logTail.lines.join('\n')}\n\`\`\`\n`;
		try {
			await navigator.clipboard.writeText(text);
			logCopied = true;
			setTimeout(() => (logCopied = false), 2500);
		} catch (e) {
			opsErr = 'Could not copy: ' + (e instanceof Error ? e.message : String(e));
		}
	}

	function toggleTarget(t: string) {
		logTargets = logTargets.includes(t) ? logTargets.filter((x) => x !== t) : [...logTargets, t];
		loadLog();
	}
	/** `tapedeck::db::sessions` reads as `db::sessions`; other crates keep their name. */
	const shortTarget = (t: string) => t.replace(/^tapedeck::/, '');

	/** One word for a worker's state, and the pill colour that goes with it. */
	function beatState(h: import('#lib/api.js').Heartbeat, now: number): [string, '' | 'good' | 'warn' | 'bad'] {
		if (h.off) return ['Off', ''];
		// MusicBrainz says Retry-After: 1, so "still waiting" is a second
		// long; a 503 in the last two minutes is still worth the colour.
		if (h.rate_limited || (h.rate_limited_at && now - h.rate_limited_at < 120)) return ['Slowed down', 'warn'];
		if (h.last_error_at && now - h.last_error_at < 900 && h.hits_hour === 0) return ['Failing', 'bad'];
		if (h.last_tick == null) return ['Not run yet', ''];
		return ['Running', 'good'];
	}

	async function doRestart() {
		if (
			!confirm(
				'Restart Tapedeck?\n\nIn-flight requests finish and the engine completes its ' +
					'current tick first, so nothing is cut in half. It comes back only if something ' +
					'is supervising the process — under the supplied systemd unit it does.'
			)
		)
			return;
		restarting = true;
		try {
			await api.restartServer();
		} catch (e) {
			// A dropped connection here is the restart working, not failing.
			console.warn('restart', e);
		}
	}

	/** Seconds, as something readable. Ages here run from ms to hours. */
	function ago(ts: number | null | undefined, now: number): string {
		if (!ts) return 'never';
		const d = Math.max(0, now - ts);
		if (d < 60) return `${d}s ago`;
		if (d < 3600) return `${Math.round(d / 60)}m ago`;
		if (d < 86400) return `${Math.round(d / 3600)}h ago`;
		return `${Math.round(d / 86400)}d ago`;
	}

	function dur(ms: number): string {
		if (ms < 1000) return `${ms}ms`;
		if (ms < 60000) return `${(ms / 1000).toFixed(1)}s`;
		return `${Math.round(ms / 60000)}m`;
	}

	/**
	 * Is a source overdue relative to *its own* interval?
	 *
	 * The comparison that matters, and the one nobody could make on 2026-08-24:
	 * "last polled 78 minutes ago" is unremarkable for a 30-minute source and is
	 * the whole incident for a 5-second one. Three intervals of slack, so an
	 * ordinary jitter is not drawn as a fault.
	 */
	function sourceLate(src: SourceHealth, now: number): boolean {
		if (!src.enabled || src.plugin) return false;
		const iv = src.poll_interval_secs || 30;
		if (!src.last_polled_at) return true;
		return now - src.last_polled_at > Math.max(iv * 3, 60);
	}

	// Ticks so the ages above re-render. Named in the template that uses it,
	// because a reactive expression does not trace a variable through a call.
	let nowSec = $state(Math.floor(Date.now() / 1000));
	life.every(() => (nowSec = Math.floor(Date.now() / 1000)), 1000);

	let langStatus = $state<{ total: number; resolved: number; pending: number } | null>(null);
	let enriching = $state(false);
	let langPoll: ReturnType<typeof setInterval> | null = null;
	async function loadLangStatus() {
		try { langStatus = await api.getLanguageStatus(); } catch { /* optional */ }
	}
	async function runEnrichment() {
		enriching = true;
		try {
			await api.backfillLanguages();
			// poll progress until it stops moving
			langPoll = life.every(async () => {
				const prev = langStatus?.pending ?? -1;
				await loadLangStatus();
				if (langStatus && (langStatus.pending === 0 || langStatus.pending === prev)) {
					langPoll = life.stop(langPoll);
					enriching = false;
				}
			}, 2000);
		} catch (e) { enriching = false; alert(String(e).replace(/^API \d+: /, '')); }
	}
	// MusicBrainz recordings — the pass the others key off. An imported listen
	// never got a recording MBID, because only `flush_pending` ever wrote one.
	let mbidStatus = $state<{
		total: number; resolved: number; pending: number; unmatched_tracks: number;
	} | null>(null);
	let fetchingMbids = $state(false);
	let mbidPoll: ReturnType<typeof setInterval> | null = null;
	async function loadMbidStatus() {
		try { mbidStatus = await api.getMbidStatus(); } catch { /* optional */ }
	}
	async function runMbidBackfill() {
		fetchingMbids = true;
		try {
			await api.backfillMbids();
			mbidPoll = life.every(async () => {
				const prev = mbidStatus?.pending ?? -1;
				await loadMbidStatus();
				// Stops on a pass that resolved nothing, which on a history whose
				// remainder MusicBrainz genuinely does not have is the end rather
				// than a stall — `unmatched_tracks` is what says so on screen.
				if (mbidStatus && (mbidStatus.pending === 0 || mbidStatus.pending === prev)) {
					mbidPoll = life.stop(mbidPoll);
					fetchingMbids = false;
				}
			}, 2500);
		} catch (e) { fetchingMbids = false; alert(String(e).replace(/^API \d+: /, '')); }
	}

	// Lyrics — a readout, with no button beside it on purpose. The pass runs
	// only on the engine tick, at the pace LRCLIB asks for, so a "fetch now"
	// control here would let a page refresh drive an unbounded number of
	// requests at a free service. That pacing is the whole of our side of the
	// bargain with them.
	let lyricStatus = $state<{
		available: boolean; why?: string;
		asked?: number; with_lyrics?: number; instrumental?: number;
		unresolved: number;
	} | null>(null);
	async function loadLyricStatus() {
		try { lyricStatus = await api.getLyricsStatus(); } catch { /* optional */ }
	}

	// How Indian scripts are romanized in the reader: lyric-site spelling or
	// ISO 15919. A preference on the server, because the server makes the
	// romanization (and keeps one per style).
	let indicStyle = $state<'readable' | 'iso'>('readable');
	let indicSaved = $state(false);
	async function saveIndicStyle() {
		indicSaved = false;
		try {
			await api.putPreferences({ lyrics_indic_style: indicStyle });
			indicSaved = true;
		} catch (e) {
			alert(String(e).replace(/^API \d+: /, ''));
		}
	}

	// How Russian is romanized: Wikipedia's spelling or ISO 9.
	let cyrillicStyle = $state<'readable' | 'iso'>('readable');
	let cyrillicSaved = $state(false);
	async function saveCyrillicStyle() {
		cyrillicSaved = false;
		try {
			await api.putPreferences({ lyrics_cyrillic_style: cyrillicStyle });
			cyrillicSaved = true;
		} catch (e) {
			alert(String(e).replace(/^API \d+: /, ''));
		}
	}

	// artwork
	let artStatus = $state<{ total: number; resolved: number; none_found: number; pending: number } | null>(null);
	let fetchingArt = $state(false);
	let artPoll: ReturnType<typeof setInterval> | null = null;
	async function loadArtStatus() {
		try { artStatus = await api.getArtworkStatus(); } catch { /* optional */ }
	}
	async function runArtworkBackfill() {
		fetchingArt = true;
		try {
			await api.backfillArtwork();
			artPoll = life.every(async () => {
				const prev = artStatus?.pending ?? -1;
				await loadArtStatus();
				// Stop when it's done, or when a pass made no progress at all.
				if (artStatus && (artStatus.pending === 0 || artStatus.pending === prev)) {
					artPoll = life.stop(artPoll);
					fetchingArt = false;
				}
			}, 2500);
		} catch (e) { fetchingArt = false; alert(String(e).replace(/^API \d+: /, '')); }
	}

	// ── Every Noise genre map (admin) ──
	// The site has been frozen since December 2023, so this is a one-time
	// acquisition rather than anything that needs syncing.
	let enStatus = $state<import('#lib/api.js').EveryNoiseStatus | null>(null);
	let enContact = $state('');
	let enMsg = $state('');
	let enBusy = $state(false);
	let enPoll: ReturnType<typeof setInterval> | null = null;

	async function loadEveryNoise() {
		try {
			enStatus = await api.getEveryNoise();
			if (enStatus.contact && !enContact) enContact = enStatus.contact;
			// A walk started before this page was opened should still show a bar.
			if (enStatus.progress?.state === 'running' && !enPoll) startEnPoll();
		} catch { /* non-admins simply don't see it */ }
	}

	function startEnPoll() {
		if (enPoll) return;
		enPoll = life.every(async () => {
			await loadEveryNoise();
			if (enStatus?.progress?.state !== 'running') {
				enPoll = life.stop(enPoll);
				enBusy = false;
			}
		}, 2000);
	}

	async function saveEnContact() {
		try {
			await api.setEveryNoiseContact(enContact.trim());
			enMsg = enContact.trim() ? 'Saved.' : 'Cleared.';
			setTimeout(() => (enMsg = ''), 3000);
			await loadEveryNoise();
		} catch (e) { enMsg = String(e).replace(/^API \d+: /, ''); }
	}

	async function startEnScrape(tier: 'map' | 'pages') {
		// Two hours of requests at someone else's frozen site is worth one
		// deliberate confirmation.
		if (tier === 'pages' && !confirm(
			`This walks every genre page one request per second — about ${Math.ceil((enStatus?.summary.genres || 6300) / 3600)} hours for ${enStatus?.summary.genres || 6300} genres.\n\nIt resumes where it stops, so it's safe to interrupt. Start?`
		)) return;
		enBusy = true;
		enMsg = '';
		try {
			await api.startEveryNoiseScrape(tier);
			await loadEveryNoise();
			startEnPoll();
		} catch (e) {
			enBusy = false;
			enMsg = String(e).replace(/^API \d+: /, '');
		}
	}

	async function cancelEnScrape() {
		try { await api.cancelEveryNoiseScrape(); await loadEveryNoise(); }
		catch (e) { enMsg = String(e).replace(/^API \d+: /, ''); }
	}

	async function clearEveryNoise() {
		if (!confirm('Delete the local genre map? Re-fetching the map is one request; re-walking every genre page is a couple of hours.')) return;
		try { await api.clearEveryNoise(); enMsg = 'Cleared.'; await loadEveryNoise(); }
		catch (e) { enMsg = String(e).replace(/^API \d+: /, ''); }
	}

	// Discogs answers a bad credential with a normal 200, serving the request as
	// anonymous — so "saved" says nothing about whether it works. This asks.
	let discogsTesting = $state(false);
	let discogsTestOk = $state<boolean | null>(null);
	async function testDiscogs() {
		discogsTesting = true;
		discogsTestOk = null;
		try {
			const r = await api.testDiscogsSetting();
			discogsTestOk = r.ok;
			discogsMsg = r.message;
		} catch (e) {
			discogsTestOk = false;
			discogsMsg = String(e).replace(/^API \d+: /, '');
		}
		discogsTesting = false;
	}

	async function loadDiscogs() {
		try {
			const d = await api.getDiscogsSetting();
			discogsConfigured = d.configured;
			discogsFromEnv = d.from_env;
			discogsKind = d.kind;
		} catch { /* non-admins simply don't see it */ }
	}

	async function saveDiscogs() {
		try {
			// Only the fields actually filled in are sent, so saving a key/secret
			// pair doesn't wipe a token that was already working.
			const patch: { token?: string; key?: string; secret?: string } = {};
			if (discogsToken.trim()) patch.token = discogsToken.trim();
			if (discogsKey.trim() || discogsSecret.trim()) {
				patch.key = discogsKey.trim();
				patch.secret = discogsSecret.trim();
			}
			// Nothing typed at all means "clear everything".
			if (!Object.keys(patch).length) { patch.token = ''; patch.key = ''; patch.secret = ''; }
			const r = await api.setDiscogsSetting(patch);
			discogsConfigured = r.configured;
			discogsToken = discogsKey = discogsSecret = '';
			discogsMsg = r.configured ? 'Saved — barcode lookups will use Discogs.' : 'Cleared.';
			setTimeout(() => (discogsMsg = ''), 3000);
			await loadDiscogs();
		} catch (e) {
			discogsMsg = String(e).replace(/^API \d+: /, '');
		}
	}

	async function saveSplits() {
		try {
			await api.putPreferences({ split_classical: splitClassical, split_scores: splitScores });
			splitSaved = true;
			setTimeout(() => (splitSaved = false), 2000);
		} catch { /* ignore */ }
	}

	async function saveArtistNames() {
		try { await api.putPreferences({ artist_names: artistNames }); namesSaved = true; setTimeout(() => (namesSaved = false), 2000); }
		catch { /* ignore */ }
	}

	async function saveCreditPrimary() {
		try { await api.putPreferences({ credit_primary: creditPrimary }); creditSaved = true; setTimeout(() => (creditSaved = false), 2000); }
		catch { /* ignore */ }
	}

	async function saveWeekStart() {
		try { await api.putPreferences({ week_start: weekStart }); weekSaved = true; setTimeout(() => (weekSaved = false), 2000); }
		catch { /* ignore */ }
	}

	async function saveTimezone() {
		try { await api.putPreferences({ timezone: timezone.trim() }); tzSaved = true; setTimeout(() => (tzSaved = false), 2000); }
		catch { /* ignore */ }
	}

	// Typeahead over the browser's own IANA zone list — no bundled table to go
	// stale. Older engines lack supportedValuesOf; there the field stays free text.
	const allZones: string[] = (() => {
		try { return (Intl as any).supportedValuesOf?.('timeZone') ?? []; }
		catch { return []; }
	})();
	let tzFocused = $state(false);
	let tzIndex = $state(0);

	function matchZones(query: string, focused: boolean): string[] {
		if (!focused || !allZones.length) return [];
		const q = query.trim().toLowerCase().replace(/\s+/g, '_');
		const pool = q ? allZones.filter((z) => z.toLowerCase().includes(q)) : allZones;
		// An exact hit means they've already chosen — don't hover a list over it.
		if (pool.length === 1 && pool[0].toLowerCase() === q) return [];
		return pool.slice(0, 60);
	}

	/** What a zone actually does, read out of the browser's own tz database
	 *  rather than a table we would have to keep current.
	 *
	 *  Two things this gets right that the obvious version does not.
	 *
	 *  **No single locale names every zone.** `en-GB` gives CET/CEST for Berlin
	 *  but `GMT-5` for New York; `en-US` gives EST/EDT for New York but `GMT+1`
	 *  for Berlin. Those named forms are exactly what people go hunting for in
	 *  the picker, so both are asked and whichever returns a real name wins.
	 *
	 *  **Standard vs daylight is decided by the offset, not by the month.**
	 *  Probing January and July and calling them winter and summer is wrong for
	 *  the entire southern hemisphere — Sydney's January is its summer. The
	 *  larger UTC offset is the shifted one wherever the zone sits. */
	function zoneFacts(name: string) {
		const abbr = (d: Date) => {
			for (const loc of ['en-GB', 'en-US']) {
				const v = new Intl.DateTimeFormat(loc, { timeZone: name, timeZoneName: 'short' })
					.formatToParts(d)
					.find((p) => p.type === 'timeZoneName')?.value;
				// A bare `GMT+2` is a fallback, not a name — keep looking.
				if (v && !/^(GMT|UTC)[+-]/.test(v)) return v;
			}
			return new Intl.DateTimeFormat('en-GB', { timeZone: name, timeZoneName: 'short' })
				.formatToParts(d)
				.find((p) => p.type === 'timeZoneName')?.value ?? '';
		};
		/** Minutes east of UTC, from the offset the browser reports. */
		const offsetMins = (d: Date) => {
			const v = new Intl.DateTimeFormat('en-GB', { timeZone: name, timeZoneName: 'longOffset' })
				.formatToParts(d)
				.find((p) => p.type === 'timeZoneName')?.value ?? '';
			const m = /GMT([+-])(\d{2}):(\d{2})/.exec(v);
			return m ? (m[1] === '-' ? -1 : 1) * (+m[2] * 60 + +m[3]) : 0;
		};
		const offsetText = (d: Date) =>
			new Intl.DateTimeFormat('en-GB', { timeZone: name, timeZoneName: 'longOffset' })
				.formatToParts(d)
				.find((p) => p.type === 'timeZoneName')?.value ?? '';
		try {
			const now = new Date();
			const jan = new Date(Date.UTC(now.getUTCFullYear(), 0, 15));
			const jul = new Date(Date.UTC(now.getUTCFullYear(), 6, 15));
			const janAbbr = abbr(jan);
			if (!janAbbr) return null;
			const julAbbr = abbr(jul);
			// Whichever probe sits further east is the shifted one.
			const janIsDst = offsetMins(jan) > offsetMins(jul);
			return {
				now: abbr(now),
				offset: offsetText(now) || 'GMT+00:00',
				standard: janIsDst ? julAbbr : janAbbr,
				daylight: janIsDst ? janAbbr : julAbbr,
				observesDst: offsetMins(jan) !== offsetMins(jul)
			};
		} catch {
			// An unrecognised zone throws rather than returning anything — that
			// is the signal the field holds half-typed text, not a zone.
			return null;
		}
	}

	function pickZone(z: string) {
		timezone = z;
		tzFocused = false;
		saveTimezone();
	}

	function tzKeydown(e: KeyboardEvent) {
		if (!tzMatches.length) return;
		if (e.key === 'ArrowDown') { e.preventDefault(); tzIndex = (tzIndex + 1) % tzMatches.length; }
		else if (e.key === 'ArrowUp') { e.preventDefault(); tzIndex = (tzIndex - 1 + tzMatches.length) % tzMatches.length; }
		else if (e.key === 'Enter') { e.preventDefault(); pickZone(tzMatches[tzIndex]); }
		else if (e.key === 'Escape') { tzFocused = false; }
	}

	// connections
	let connections = $state<Connection[]>([]);
	// Whether a play accepted out of a Shared Spool reaches the services above.
	// A *state*, so it is drawn as a segmented pair rather than a checkbox — a
	// checkbox label has to say what ticking does, and "Forward spool listens"
	// beside a box that is already the answer is the ambiguity the
	// Private | Shared pair was built to remove.
	let spoolForward = $state(false);
	let spoolWindowDays = $state(14);
	let spoolForwardBusy = $state(false);
	let spoolForwardErr = $state('');
	let lbToken = $state('');
	let lbBusy = $state(false);
	// Last.fm and Libre.fm share the same approve-then-finish flow, so their
	// in-flight state is keyed by service rather than duplicated.
	type Scrobbler = 'lastfm' | 'librefm';
	let fmBusy = $state<Scrobbler | null>(null);
	let fmPendingToken = $state<Record<Scrobbler, string>>({ lastfm: '', librefm: '' });
	let connError = $state('');

	async function setSpoolForward(on: boolean) {
		// Clicking the lit segment is a no-op rather than a PUT setting the
		// state it is already in — the rule the Private | Shared pair follows.
		if (on === spoolForward || spoolForwardBusy) return;
		spoolForwardBusy = true;
		spoolForwardErr = '';
		try {
			const r = await api.setSpoolForwarding(on);
			spoolForward = r.enabled;
		} catch (e) {
			spoolForwardErr = e instanceof Error ? e.message : 'Could not save that';
		} finally {
			spoolForwardBusy = false;
		}
	}

	async function loadConnections() {
		try {
			const r = await api.getConnections();
			connections = r.connections;
		} catch { /* optional */ }
		try {
			const f = await api.getSpoolForwarding();
			spoolForward = f.enabled;
			spoolWindowDays = f.window_days;
		} catch { /* optional */ }
		try {
			const t = await api.tidalStatus();
			tidalConfigured = t.configured;
			tidalConnected = t.connected;
		} catch { /* optional */ }
		await loadTidalSettings();
	}

	// TIDAL. `configured` is the instance's app registration, `connected` this
	// user's account — an instance with no client id cannot offer the button at
	// all, which is a different thing from nobody having linked an account yet.
	let tidalConfigured = $state(false);
	let tidalConnected = $state(false);
	let tidalBusy = $state(false);
	let tidalError = $state('');
	// The server-wide registration (admin). The credential is never sent back,
	// so these start empty and a placeholder says whether one is stored.
	let tidalStored = $state(false);
	let tidalHasSecret = $state(false);
	let tidalFromEnv = $state(false);
	let tidalRedirect = $state('');
	let tidalClientId = $state('');
	let tidalClientSecret = $state('');
	let tidalSaving = $state(false);
	let tidalSaved = $state('');

	async function loadTidalSettings() {
		if (!isAdmin) return;
		try {
			const t = await api.tidalSettings();
			tidalStored = t.stored;
			tidalHasSecret = t.has_secret;
			tidalFromEnv = t.from_env;
			tidalRedirect = t.redirect_uri;
		} catch { /* optional */ }
	}

	async function saveTidalApp() {
		tidalError = '';
		tidalSaved = '';
		tidalSaving = true;
		try {
			// Only send what was typed: an untouched field must not clear the
			// stored value it is standing in for.
			const body: { client_id?: string; client_secret?: string } = {};
			if (tidalClientId.trim() || !tidalStored) body.client_id = tidalClientId.trim();
			if (tidalClientSecret.trim()) body.client_secret = tidalClientSecret.trim();
			const r = await api.setTidalSettings(body);
			tidalConfigured = r.configured;
			tidalClientId = '';
			tidalClientSecret = '';
			tidalSaved = 'Saved.';
			await loadTidalSettings();
			await loadConnections();
		} catch (e) {
			tidalError = e instanceof Error ? e.message : String(e);
		} finally {
			tidalSaving = false;
		}
	}

	async function clearTidalApp() {
		tidalError = '';
		tidalSaving = true;
		try {
			await api.setTidalSettings({ client_id: '', client_secret: '' });
			tidalClientId = '';
			tidalClientSecret = '';
			tidalSaved = 'Cleared.';
			await loadTidalSettings();
			await loadConnections();
		} catch (e) {
			tidalError = e instanceof Error ? e.message : String(e);
		} finally {
			tidalSaving = false;
		}
	}

	async function connectTidal() {
		tidalError = '';
		tidalBusy = true;
		try {
			const { authorize_url } = await api.tidalConnect();
			// A new tab rather than a redirect, so the settings page keeps its
			// state — the same shape the Last.fm connect flow uses.
			window.open(authorize_url, '_blank', 'noopener');
		} catch (e) {
			tidalError = e instanceof Error ? e.message : String(e);
		} finally {
			tidalBusy = false;
		}
	}

	async function disconnectTidal() {
		tidalError = '';
		tidalBusy = true;
		try {
			await api.tidalDisconnect();
			tidalConnected = false;
		} catch (e) {
			tidalError = e instanceof Error ? e.message : String(e);
		} finally {
			tidalBusy = false;
		}
	}
	async function connectLB() {
		connError = '';
		if (!lbToken.trim()) return;
		lbBusy = true;
		try {
			await api.connectListenBrainz(lbToken.trim());
			lbToken = '';
			await loadConnections();
		} catch (e) { connError = String(e).replace(/^API \d+: /, ''); }
		lbBusy = false;
	}
	async function scrobblerConnect(svc: Scrobbler) {
		connError = '';
		fmBusy = svc;
		try {
			if (!fmPendingToken[svc]) {
				const { token, auth_url } = await api.scrobblerStart(svc);
				fmPendingToken[svc] = token;
				window.open(auth_url, '_blank', 'noopener');
			} else {
				await api.scrobblerComplete(svc, fmPendingToken[svc]);
				fmPendingToken[svc] = '';
				await loadConnections();
			}
		} catch (e) { connError = String(e).replace(/^API \d+: /, ''); }
		fmBusy = null;
	}
	async function disconnectSvc(svc: string) {
		try { await api.disconnect(svc); await loadConnections(); } catch (e) { connError = String(e).replace(/^API \d+: /, ''); }
		if (svc === 'lastfm' || svc === 'librefm') fmPendingToken[svc as Scrobbler] = '';
	}

	const themes: { v: ThemeMode; label: string }[] = [
		{ v: 'light', label: 'Light' },
		{ v: 'dark', label: 'Dark' },
		{ v: 'system', label: 'System' }
	];

	function sectionFromHash() {
		const h = window.location.hash.slice(1);
		if (SECTIONS.some((s) => s.id === h)) section = h;
	}

	// ── Sharing: the one thing here that leaves the instance ──
	//
	// Every other read path in Tapedeck is self-only. This screen is where that
	// stops being true, so it is written to make the disclosure legible rather
	// than to make it convenient: the master switch and the four field toggles
	// are separate answers, and the page states in words what each one puts on
	// the internet.
	let publish = $state<PublishSwitch | null>(null);
	let publishLoading = $state(false);
	let publishSaving = $state(false);
	let publishSaved = $state(false);
	let publishCopied = $state('');

	// The vocabulary is the server's (`known_fields`); this is only the prose
	// for it. A field the server grows without a line here still renders — with
	// its bare name — rather than silently vanishing from the screen while being
	// published, which is the failure that would matter.
	const FIELD_COPY: Record<string, { label: string; sub: string }> = {
		artwork: {
			label: 'Cover art',
			sub: 'The sleeve of whatever is on, resolved from your own listens. Nothing is uploaded — it is a link to the same art the album page shows.'
		},
		position: {
			label: 'How far in',
			sub: 'Lets a widget draw a progress bar. It also shows the moment you pause, and how far into a track you are.'
		},
		fidelity: {
			label: 'Format',
			sub: 'Codec, bit depth, sample rate, lossless. Most listens carry none of this; the ones that do say something about your library.'
		},
		gear: {
			label: 'Signal chain',
			sub: 'What the listen ran through. Only ever set for a scrobble client or a side off the shelf — a polled listen omits it rather than naming a fallback.'
		}
	};

	// ── Patch: whether this deck can be found at all ──
	//
	// Deliberately a **second** switch on this page rather than a field of the
	// one above, because it answers a different question: that one decides
	// whether a stranger can read what is on the deck, this one decides whether
	// the person can be found and patched into. In this design following happens
	// *while* private — a private deck holds patches in the inbox for approval —
	// so somebody can be discoverable and unreadable at the same time, and
	// collapsing the two would make that state unreachable.
	let federation = $state<FederationSwitch | null>(null);
	let federationLoading = $state(false);
	let federationSaving = $state(false);
	let federationCopied = $state('');

	// ── What a patched deck sees ──
	//
	// The third sharing switch, and it answers a third question. The other two
	// are about strangers: whether the deck can be *read* without a password,
	// and whether the account can be *found*. This one is about somebody you
	// have already let in.
	let shareAll = $state<{ enabled: boolean } | null>(null);
	let shareAllLoading = $state(false);
	let shareAllSaving = $state(false);

	async function loadShareAll() {
		shareAllLoading = true;
		try {
			shareAll = await api.getShareAll();
		} catch {
			/* the section shows its own empty state */
		} finally {
			shareAllLoading = false;
		}
	}

	async function saveShareAll(enabled: boolean) {
		shareAllSaving = true;
		try {
			shareAll = await api.setShareAll(enabled);
		} catch (e) {
			alert(e instanceof Error ? e.message : 'Could not save that');
			await loadShareAll();
		} finally {
			shareAllSaving = false;
		}
	}

	async function loadFederation() {
		federationLoading = true;
		try {
			federation = await api.getFederation();
		} catch {
			/* the section shows its own empty state */
		} finally {
			federationLoading = false;
		}
	}

	async function saveFederation(enabled: boolean) {
		federationSaving = true;
		try {
			federation = await api.setFederation(enabled);
		} catch (e) {
			alert(e instanceof Error ? e.message : 'Could not save');
			// Re-read rather than keeping the optimistic value, for the same reason
			// the switch above does: what is published must not be guessed at.
			await loadFederation();
		} finally {
			federationSaving = false;
		}
	}

	async function copyPatch(text: string, which: string) {
		try {
			await navigator.clipboard.writeText(text);
			federationCopied = which;
			setTimeout(() => (federationCopied = ''), 1600);
		} catch {
			/* a browser that refuses the clipboard is not an error worth a dialog */
		}
	}

	async function loadPublish() {
		publishLoading = true;
		try {
			publish = await api.getPublicNowPlaying();
		} catch {
			/* the section shows its own empty state */
		} finally {
			publishLoading = false;
		}
	}

	async function savePublish(enabled: boolean, fields: string[]) {
		if (!publish) return;
		publishSaving = true;
		publishSaved = false;
		try {
			publish = await api.setPublicNowPlaying({ enabled, fields });
			publishSaved = true;
			setTimeout(() => (publishSaved = false), 2200);
		} catch (e) {
			alert(e instanceof Error ? e.message : 'Could not save');
			// Re-read rather than keeping the optimistic value: what is public
			// is the one setting on this page that must not be guessed at.
			await loadPublish();
		} finally {
			publishSaving = false;
		}
	}

	function toggleField(name: string, on: boolean) {
		if (!publish) return;
		const next = on
			? [...publish.fields, name]
			: publish.fields.filter((f) => f !== name);
		savePublish(publish.enabled, next);
	}

	async function copyPublish(what: string, text: string) {
		try {
			await navigator.clipboard.writeText(text);
			publishCopied = what;
			setTimeout(() => (publishCopied = ''), 1600);
		} catch {
			/* clipboard refused — the value is on screen and selectable */
		}
	}

	let mcpConnections = $state<McpConnection[]>([]);
	let mcpEndpoint = $state('');
	let mcpScopeCatalogue = $state<{ scope: string; description: string }[]>([]);
	let mcpAudit = $state<McpAuditCall[]>([]);
	let mcpAuditOpen = $state(false);
	let mcpLoading = $state(false);
	let newMcpName = $state('');
	// Off by default, every one of them. A grant has to be asked for — the same
	// discipline the token scopes follow.
	let newMcpScopes = $state(new Set<string>(['listening:read']));
	let createdMcpToken = $state('');
	let mcpCopied = $state(false);

	async function loadMcp() {
		mcpLoading = true;
		try {
			const r = await api.getMcpConnections();
			mcpConnections = r.connections;
			mcpEndpoint = r.endpoint;
			mcpScopeCatalogue = r.scopes;
		} catch (e) { console.error(e); }
		mcpLoading = false;
	}

	async function loadMcpAudit() {
		mcpAuditOpen = !mcpAuditOpen;
		if (!mcpAuditOpen) return;
		try { mcpAudit = (await api.getMcpAudit()).calls; } catch (e) { console.error(e); }
	}

	function toggleMcpScope(scope: string) {
		if (newMcpScopes.has(scope)) newMcpScopes.delete(scope);
		else newMcpScopes.add(scope);
		newMcpScopes = new Set(newMcpScopes);
	}

	async function createMcp() {
		if (!newMcpName.trim() || !newMcpScopes.size) return;
		try {
			const r = await api.createMcpConnection(newMcpName.trim(), [...newMcpScopes].join(' '));
			createdMcpToken = r.token;
			mcpCopied = false;
			newMcpName = '';
			await loadMcp();
		} catch (e) { alert(e instanceof Error ? e.message : 'Could not create the connection'); }
	}

	async function revokeMcp(c: McpConnection) {
		if (!confirm(`Revoke \u201c${c.name}\u201d? It stops working immediately.`)) return;
		try { await api.revokeMcpConnection(c.id); await loadMcp(); } catch (e) { console.error(e); }
	}

	function copyMcpToken() {
		navigator.clipboard.writeText(createdMcpToken);
		mcpCopied = true;
	}

	onMount(async () => {
		sectionFromHash();
		// A hash-only navigation (a link from elsewhere in the SPA, or Back after
		// clicking through sections) doesn't remount this page, so follow it.
		window.addEventListener('hashchange', sectionFromHash);

		try {
			const [health, tokensRes] = await Promise.all([api.health(), api.getTokens()]);
			backendVersion = health.version;
			tokens = tokensRes.tokens;
		} catch { /* fallback */ }
		// Chains drive the per-token dropdown; an instance with none simply
		// doesn't show it, so this failing is not worth surfacing.
		try { chains = (await api.getChains()).chains; } catch { /* optional */ }
		try { listenCount = (await api.getDashboardStats()).total; } catch { /* optional */ }
		try { noteCount = (await api.getNotes()).total; } catch { /* optional */ }
		try {
			const prefs = await api.getPreferences();
			timezone = (prefs.timezone as string) || Intl.DateTimeFormat().resolvedOptions().timeZone || 'UTC';
			if (typeof prefs.week_start === 'number') weekStart = ((prefs.week_start % 7) + 7) % 7;
			if (typeof prefs.scrobble_threshold_percent === 'number')
				thresholdPercent = Math.min(100, Math.max(5, Math.round(prefs.scrobble_threshold_percent)));
			if (typeof prefs.scrobble_threshold_secs === 'number')
				thresholdSecs = Math.min(3600, Math.max(10, Math.round(prefs.scrobble_threshold_secs)));
			if (prefs.lyrics_indic_style === 'iso') indicStyle = 'iso';
			if (prefs.credit_primary === 'composer') creditPrimary = 'composer';
			if (prefs.artist_names === 'original') artistNames = 'original';
			if (prefs.split_classical === false) splitClassical = false;
			forwardShort = prefs.forward_short_tracks === true;
			if (prefs.split_scores === false) splitScores = false;
			if (prefs.lyrics_cyrillic_style === 'iso') cyrillicStyle = 'iso';
		} catch { timezone = 'UTC'; }
		try { isAdmin = (await api.me()).is_admin; } catch { /* optional */ }
		loadProfile();
		loadMbidStatus();
		loadArtStatus();
		loadLyricStatus();
		loadSanitize();
		loadSpotifyDupes();
		loadDiscogs();
		loadAmai();
		loadVafthrudnir();
		loadEveryNoise();
		loadConnections();
		loadLangStatus();
		loading = false;
	});

	onDestroy(() => {
		if (typeof window !== 'undefined') window.removeEventListener('hashchange', sectionFromHash);
	});

	async function createToken() {
		if (!newTokenName.trim()) return;
		creating = true;
		createdToken = '';
		try {
			const result = await api.createToken(newTokenName.trim(), {
				scopes: ['submit', newTokenRead && 'read', newTokenWrite && 'write'].filter(Boolean).join(' '),
				default_chain_id: newTokenChain ? Number(newTokenChain) : null,
				imports_are_live: newTokenLiveImports
			});
			createdToken = result.token;
			newTokenName = '';
			newTokenChain = '';
			newTokenRead = false;
			newTokenWrite = false;
			newTokenLiveImports = false;
			tokens = (await api.getTokens()).tokens;
		} catch (e) { console.error('Create token failed:', e); }
		creating = false;
	}

	/** Repoint a token at a different chain. Optimistic — the row is the only
	 *  place this value is shown, so a failure just puts it back. */
	async function setTokenChain(t: TokenInfo, value: string) {
		const chain_id = value ? Number(value) : null;
		const before = t.default_chain_id;
		tokens = tokens.map((x) => (x.id === t.id ? { ...x, default_chain_id: chain_id } : x));
		try {
			await api.updateToken(t.id, { default_chain_id: chain_id });
		} catch (e) {
			tokens = tokens.map((x) => (x.id === t.id ? { ...x, default_chain_id: before } : x));
			alert('Failed to set chain: ' + e);
		}
	}

	/** Whether this client's `import` submissions are relayed onward. Optimistic
	 *  like the chain picker beside it — the row is the only place it is shown. */
	async function setTokenLiveImports(t: TokenInfo, value: boolean) {
		const before = t.imports_are_live;
		tokens = tokens.map((x) => (x.id === t.id ? { ...x, imports_are_live: value } : x));
		try {
			await api.updateToken(t.id, { imports_are_live: value });
		} catch (e) {
			tokens = tokens.map((x) => (x.id === t.id ? { ...x, imports_are_live: before } : x));
			alert('Failed to change forwarding: ' + e);
		}
	}

	/** Lost the token? Only its hash is stored, so there is nothing to show —
	 *  re-issuing in place is the recovery path. The row keeps its chain. */
	async function resetToken(t: TokenInfo) {
		if (!confirm(`Re-issue "${t.name}"? The old token stops working immediately and you'll need to paste the new one into that client.`)) return;
		try {
			createdToken = (await api.rotateToken(t.id)).token;
			tokens = (await api.getTokens()).tokens;
		} catch (e) { alert('Reset failed: ' + e); }
	}

	async function revokeToken(id: number) {
		if (!confirm('Revoke this token? Any clients using it will stop working.')) return;
		try {
			await api.revokeToken(id);
			tokens = tokens.filter((t) => t.id !== id);
		} catch (e) { console.error('Revoke failed:', e); }
	}

	function copyToken() {
		navigator.clipboard.writeText(createdToken);
		tokenCopied = true;
		setTimeout(() => (tokenCopied = false), 2000);
	}

	async function checkConnection() {
		checking = true;
		healthStatus = '';
		try {
			const h = await api.health();
			healthStatus = h.status === 'ok' ? '✓ Connected' : `⚠ Status: ${h.status}`;
		} catch (e) { healthStatus = `✗ ${e instanceof Error ? e.message : e}`; }
		checking = false;
	}

	async function doExport(format: 'json' | 'csv') {
		try {
			const blob = await api.exportBlob(format);
			const url = URL.createObjectURL(blob);
			const a = document.createElement('a');
			a.href = url;
			a.download = `tapedeck-export.${format}`;
			a.click();
			URL.revokeObjectURL(url);
			exportMsg = `Exported ${format.toUpperCase()}`;
			setTimeout(() => (exportMsg = ''), 3000);
		} catch (e) { exportMsg = 'Export failed'; }
	}

	/** Every liner note as Markdown.
	 *
	 *  Its own control rather than a third format on the listens export: those
	 *  two are the same rows in two shapes, and this is a different thing
	 *  entirely — the writing rather than the record of what played. */
	async function doNotesExport(format: 'zip' | 'md') {
		try {
			const blob = await api.notesExportBlob(format);
			const url = URL.createObjectURL(blob);
			const a = document.createElement('a');
			a.href = url;
			a.download = `tapedeck-liner-notes.${format}`;
			a.click();
			URL.revokeObjectURL(url);
			exportMsg = format === 'zip' ? 'Notes exported as a folder' : 'Notes exported as one file';
			setTimeout(() => (exportMsg = ''), 3000);
		} catch (e) { exportMsg = 'Notes export failed'; }
	}

	let backupErr = $state('');
	async function doBackup() {
		backupErr = '';
		try {
			const { blob, filename } = await api.backupBlob();
			const url = URL.createObjectURL(blob);
			const a = document.createElement('a');
			a.href = url;
			a.download = filename;
			a.click();
			URL.revokeObjectURL(url);
			exportMsg = 'Backup downloaded';
			setTimeout(() => (exportMsg = ''), 3000);
		} catch (e) {
			// The server's own words: a 501 says pg_dump is missing and points at the export.
			backupErr = e instanceof ApiError && e.reason ? e.reason : 'Backup failed (admin only)';
		}
	}

	async function doClear() {
		clearing = true;
		try {
			await api.clearScrobbles();
			listenCount = 0;
			confirmClear = false;
		} catch (e) { alert('Clear failed: ' + e); }
		clearing = false;
	}

	async function handleLogout() {
		const r = await api.logout();
		window.location.href = r.redirect ?? '/login';
	}

	// ── Library star ratings ──
	//
	// Two scales and they are not the same kind of thing. The *source's* scale
	// is a fact — Plex counts to ten, Subsonic to five — and is what the raw
	// number is out of. The *display* scale is this person's preference, and is
	// the units the threshold is typed in. The server does every comparison on
	// the fraction of the first, so a rating that reads as four stars on a
	// coarse display has not thereby cleared a four-star bar; `shown` is a lens.
	let ratings = $state<RatingsView | null>(null);
	let ratingsLoading = $state(false);
	let ratingsErr = $state('');
	let ratingScale = $state('5');
	let ratingThreshold = $state(4);
	let ratingStarred = $state(true);
	let ratingPulling = $state(false);
	let ratingPullMsg = $state('');
	let ratingPreview = $state<RatingApplyResult['report'] | null>(null);
	let ratingApplying = $state(false);
	let ratingApplied = $state<RatingApplyResult['report'] | null>(null);

	const RATING_SCALES = [
		{ id: '5', label: '5 stars' },
		{ id: '5h', label: '5 ½' },
		{ id: '10', label: '10 stars' },
		{ id: '10h', label: '10 ½' }
	];

	/** Keep the threshold expressible after a scale change, and keep it meaning
	 *  roughly the same thing — 4/5 becomes 8/10 rather than 4/10. */
	function pickRatingScale(id: string) {
		if (id === ratingScale) return;
		const oldMax = ratingScale.startsWith('10') ? 10 : 5;
		const newMax = id.startsWith('10') ? 10 : 5;
		const step = id.endsWith('h') ? 0.5 : 1;
		const fraction = ratingThreshold / oldMax;
		ratingScale = id;
		ratingThreshold = Math.min(newMax, Math.max(step, Math.round((fraction * newMax) / step) * step));
		ratingPreview = null;
		ratingApplied = null;
	}

	async function loadRatings() {
		if (ratingsLoading) return;
		ratingsLoading = true;
		ratingsErr = '';
		try {
			ratings = await api.getRatings();
			ratingScale = ratings.scale;
			ratingThreshold = ratings.threshold;
			ratingStarred = ratings.include_starred;
		} catch (e) {
			ratingsErr = e instanceof Error ? e.message : String(e);
		} finally {
			ratingsLoading = false;
		}
	}

	async function pullRatings() {
		ratingPulling = true;
		ratingPullMsg = '';
		ratingPreview = null;
		try {
			const res = await api.pullRatings();
			// An error and a count of zero are different answers, so both are
			// shown: a server that could not be reached is not a library with
			// no ratings in it.
			const failed = res.sources.filter((s) => s.error);
			ratingPullMsg =
				`Read ${res.found} rating${res.found === 1 ? '' : 's'}.` +
				(failed.length ? ` ${failed.map((f) => `${f.label}: ${f.error}`).join(' · ')}` : '');
			await loadRatings();
		} catch (e) {
			ratingPullMsg = e instanceof Error ? e.message : String(e);
		} finally {
			ratingPulling = false;
		}
	}

	async function previewRatings() {
		ratingApplying = true;
		ratingApplied = null;
		try {
			const res = await api.applyRatings({
				dry_run: true,
				threshold: ratingThreshold,
				scale: ratingScale,
				include_starred: ratingStarred
			});
			ratingPreview = res.report;
		} catch (e) {
			ratingsErr = e instanceof Error ? e.message : String(e);
		} finally {
			ratingApplying = false;
		}
	}

	async function applyRatings() {
		ratingApplying = true;
		try {
			const res = await api.applyRatings({
				dry_run: false,
				threshold: ratingThreshold,
				scale: ratingScale,
				include_starred: ratingStarred,
				save: true
			});
			ratingApplied = res.report;
			ratingPreview = null;
			await loadRatings();
		} catch (e) {
			ratingsErr = e instanceof Error ? e.message : String(e);
		} finally {
			ratingApplying = false;
		}
	}

	async function forgetRatings() {
		if (!confirm('Forget the ratings read from your servers? Loves already made are left alone.'))
			return;
		try {
			await api.clearRatings();
			ratingPreview = null;
			ratingApplied = null;
			await loadRatings();
		} catch (e) {
			ratingsErr = e instanceof Error ? e.message : String(e);
		}
	}

	/** Where a rating sits on its own scale, 0..=1. The one comparable number,
	 *  and the only thing a threshold is ever applied to. */
	function ratingFraction(r: RatingSample): number {
		if (r.rating === null || r.rating <= 0 || r.scale_max <= 0) return 0;
		return Math.min(1, r.rating / r.scale_max);
	}

	/** The same rating on whichever scale is selected right now.
	 *
	 *  Derived here rather than taken from the payload's `shown`, because the
	 *  controls above are a *proposal* and the payload describes the rule as
	 *  **saved** — so after switching to a ten-star display the server's number
	 *  would still be out of five, and the list would disagree with the heading
	 *  over it. The server keeps sending both for a client that does not want to
	 *  implement the conversion; this screen does.
	 *
	 *  Presentation only. A coarse scale cannot express every rating it is asked
	 *  to show — a Plex 7/10 rounds to 4 stars — so `ratingClears` below compares
	 *  the fraction and never this. */
	function ratingShownOn(r: RatingSample, scale: string): number {
		const max = scale.startsWith('10') ? 10 : 5;
		const step = scale.endsWith('h') ? 0.5 : 1;
		return Math.round((ratingFraction(r) * max) / step) * step;
	}

	/** Does this clear the threshold as currently set? Compared on the
	 *  fraction, exactly as the server does — a rating that *reads* as four
	 *  stars on a coarse display has not thereby earned a four-star bar. */
	function ratingClears(r: RatingSample, threshold: number, scale: string, starred: boolean): boolean {
		if (r.starred && starred) return true;
		if (r.rating === null || r.rating <= 0) return false;
		const max = scale.startsWith('10') ? 10 : 5;
		return ratingFraction(r) + 1e-6 >= threshold / max;
	}

	/** How a rating reads, keeping the original visible beside it. The raw
	 *  number is the thing the server actually said, and dropping it would make
	 *  a disagreement impossible to diagnose. */
	function ratingLabel(r: RatingSample, shown: number): string {
		if (r.rating === null) return r.starred ? 'favourite' : '—';
		return `${shown} — ${r.rating}/${r.scale_max} from ${r.source_kind}`;
	}

	/** The lettered tile, same fallback the rest of the app uses for missing art. */
	let avatarLetter = $derived((profile?.display_name || profile?.username || '?').trim().charAt(0).toUpperCase());
	let pickedCount =
		$derived(pickedAlbums.size + pickedCredits.size + pickedVariants.size + pickedSplits.size +
		pickedJoined.size);
	$effect.pre(() => {
		if (section === 'maintenance' && !gapLoaded) untrack(() => loadGap());
	});
	let gapValid = $derived(Number.isInteger(gapMinutes) && gapMinutes >= 5 && gapMinutes <= 240);
	$effect.pre(() => {
		if (section === 'maintenance' && !statsLoaded) untrack(() => loadStatsPrefs());
	});
	let baselineValid = $derived(Number.isInteger(baselineDays) && baselineDays >= 7 && baselineDays <= 365);
	const sanPage = (g: Group) => sanitize?.pages?.groups.find((p) => p.group === g);
	const sanFrom = (g: Group) => (sanAt[g] ? Number(sanAt[g]) : 0);
	/** True while the sliders sit exactly on what every source did before this
	 *  setting existed — which is worth saying, so nobody has to remember it. */
	let thresholdIsDefault =
		$derived(thresholdPercent === THRESHOLD_DEFAULT_PERCENT && thresholdSecs === THRESHOLD_DEFAULT_SECS);
	// Polled only while the section is open, and stopped when it is not: this
	// page is the one an admin opens *because* the instance is struggling, so it
	// must not be another thing asking it for work every few seconds.
	$effect.pre(() => {
		if (section === 'ops' && isAdmin) {
			if (!opsTimer) {
				untrack(() => loadOps().then(loadLog));
				opsTimer = life.every(loadOps, 5000);
			}
		} else if (opsTimer) {
			opsTimer = life.stop(opsTimer);
		}
	});
	let tzFacts = $derived(timezone.trim() ? zoneFacts(timezone.trim()) : null);
	let tzMatches = $derived(matchZones(timezone, tzFocused));
	$effect.pre(() => {
		if (tzIndex >= tzMatches.length) tzIndex = 0;
	});
	const conn = (svc: string) => connections.find((c) => c.service === svc) ?? null;
	let publicUrl = $derived(publish ? origin + publish.path : '');
	// The Hugo half. Handed over as text rather than described, because the one
	// thing a shortcode has to get exactly right is the URL, and retyping it is
	// where that goes wrong.
	let hugoShortcode = $derived(`{{< tapedeck-now-playing src="${publicUrl}" >}}`);
	// ── AI connections (MCP) ──
	//
	// Loaded when the section is first opened rather than on mount: this is one
	// of a dozen sections and most visits never come here.
	$effect.pre(() => {
		if (section === 'ai' && !mcpEndpoint && !mcpLoading) untrack(() => loadMcp());
	});
	$effect.pre(() => {
		if (section === 'sharing' && !publish && !publishLoading) untrack(() => loadPublish());
	});
	$effect.pre(() => {
		if (section === 'sharing' && !federation && !federationLoading) untrack(() => loadFederation());
	});
	$effect.pre(() => {
		if (section === 'sharing' && !shareAll && !shareAllLoading) untrack(() => loadShareAll());
	});
	/** Every value the chosen scale can express. Derived here rather than taken
	 *  from the payload, so the control still works before the first load. */
	let ratingChoices = $derived.by(() => {
		const max = ratingScale.startsWith('10') ? 10 : 5;
		const step = ratingScale.endsWith('h') ? 0.5 : 1;
		const out: number[] = [];
		for (let v = step; v <= max + 0.001; v += step) out.push(Math.round(v * 10) / 10);
		return out;
	});
	// Rows as the controls currently describe them.
	//
	// A reactive statement rather than calling the helpers from the template:
	// a template expression re-runs when the variables it *names* change and
	// does not trace them through a function call, so `{ratingLabel(r)}` would
	// never notice the scale moving. Naming all three here is what makes the
	// list follow the controls — the same fix `pickedBySitting` uses on the
	// Patch inbox, and the fifth time this trap has been met.
	//
	// Until a control is touched the **server's** answer is used, not the
	// derived one. That is deliberate: the two implementations of the same rule
	// must agree, and using the server's wherever it applies makes a
	// disagreement show up on the first paint rather than hiding behind a
	// browser that quietly computes something else. The derived value is for
	// the *proposal* only — a rule the server has not been asked about yet.
	let ratingRuleDirty =
		$derived(!ratings ||
		ratingScale !== ratings.scale ||
		ratingThreshold !== ratings.threshold ||
		ratingStarred !== ratings.include_starred);
	let ratingRows = $derived((ratings?.sample ?? []).map((r) => ({
		r,
		label: ratingLabel(r, ratingRuleDirty ? ratingShownOn(r, ratingScale) : r.shown),
		clears: ratingRuleDirty
			? ratingClears(r, ratingThreshold, ratingScale, ratingStarred)
			: r.loved
	})));
	// Every control that changes the rule clears the preview where it changes
	// it, rather than through a reactive statement — a preview left on screen
	// describing the *previous* threshold is the kind of wrong that looks right.
	$effect.pre(() => {
		if (section === 'ratings' && !ratings && !ratingsLoading) untrack(() => loadRatings());
	});
</script>

<svelte:head><title>Settings — Tapedeck</title></svelte:head>

<h1 class="h-display" style="font-size:38px;margin-bottom:6px;">Settings</h1>
<p style="margin:0 0 24px;color:var(--td-muted);font-size:15px;">Tokens, connections, and the machinery behind the deck.</p>

<div class="settings-layout">
	<nav class="settings-nav" aria-label="Settings sections">
		{#each SECTIONS.filter((s) => !s.admin || isAdmin) as s}
			<button class="nav-item" class:on={section === s.id} onclick={() => go(s.id)}>
				<span class="nav-label">{s.label}</span>
				<span class="nav-hint">{s.hint}</span>
			</button>
		{/each}
	</nav>

	<div class="settings-body">
		{#if isAdmin && section !== 'ops'}
			<!-- Admins only, and only while tapedeck.toml or .env still supply
			     settings (#142): the component draws nothing otherwise. -->
			<InstanceConfig banner onreview={reviewConfig} />
		{/if}
		{#if section === 'account'}
			<div class="panel" style="border-radius:22px;padding:24px;margin-bottom:18px;">
				<h3 class="h-display" style="font-size:19px;margin-bottom:4px;">Your account</h3>
				<p style="font-size:13px;color:var(--td-muted);margin:0 0 18px;">
					{#if profile}
						Signed in as <strong>{profile.username}</strong>{profile.role === 'admin' ? ' · admin' : ''}.
					{:else}
						Your username, picture and password.
					{/if}
				</p>

				<div style="display:flex;gap:20px;align-items:flex-start;flex-wrap:wrap;">
					<div style="display:flex;flex-direction:column;align-items:center;gap:10px;">
						{#if profile?.avatar}
							<img
								src={profile.avatar.startsWith('http') ? profile.avatar : `${profile.avatar}?v=${avatarBust}`}
								alt="You"
								style="width:92px;height:92px;border-radius:50%;object-fit:cover;border:1px solid var(--td-border);"
							/>
						{:else}
							<div
								style="width:92px;height:92px;border-radius:50%;display:flex;align-items:center;justify-content:center;
								       background:var(--td-sidebar);border:1px solid var(--td-border);font-size:34px;"
								class="h-display"
								aria-hidden="true"
							>{avatarLetter}</div>
						{/if}
						<div style="display:flex;gap:8px;">
							<label class="btn btn-secondary" style="cursor:pointer;font-size:12px;padding:5px 12px;">
								{avatarBusy ? '…' : 'Change'}
								<input type="file" accept="image/*" onchange={onAvatarPicked} style="display:none;" disabled={avatarBusy} />
							</label>
							{#if profile?.avatar}
								<button class="btn btn-ghost" style="font-size:12px;padding:5px 12px;" onclick={removeAvatar} disabled={avatarBusy}>Remove</button>
							{/if}
						</div>
					</div>

					<div style="flex:1;min-width:260px;display:flex;flex-direction:column;gap:14px;">
						<div>
							<label for="pdn" style="display:block;font-size:13px;margin-bottom:5px;">Display name</label>
							<input id="pdn" class="input" bind:value={pDisplayName} maxlength="80" placeholder={profile?.username ?? ''} />
							<p style="font-size:12px;color:var(--td-muted-2);margin:5px 0 0;">Shown instead of your username. Your username itself can only be changed by an admin.</p>
						</div>
						<div>
							<label for="pbio" style="display:block;font-size:13px;margin-bottom:5px;">Bio</label>
							<textarea id="pbio" class="input" bind:value={pBio} maxlength="500" rows="3"
								placeholder="What you listen to, what you listen on."
								style="resize:vertical;font-family:inherit;"></textarea>
							<p style="font-size:12px;color:var(--td-muted-2);margin:5px 0 0;">{pBio.length}/500</p>
						</div>
						<div style="display:flex;gap:10px;align-items:center;">
							<button class="btn btn-primary" onclick={saveProfile} disabled={savingProfile}>
								{savingProfile ? 'Saving…' : 'Save'}
							</button>
							{#if profileMsg}
								<span style="font-size:13px;color:var(--td-good-fg);background:var(--td-good-bg);padding:6px 13px;border-radius:999px;">✓ {profileMsg}</span>
							{/if}
						</div>
						{#if profileErr}
							<p style="font-size:13px;color:#b2622d;margin:0;">{profileErr}</p>
						{/if}
					</div>
				</div>
			</div>

			<SignInMethods onloaded={(m) => { hasPassword = m.has_password; passwordUsable = m.password_usable; }} />

			{#if hasPassword}
			<div class="panel" style="border-radius:22px;padding:24px;margin-bottom:18px;">
				<h3 class="h-display" style="font-size:19px;margin-bottom:4px;">Password</h3>
				{#if !passwordUsable}
					<p style="font-size:13px;color:var(--td-accent);margin:0 0 8px;">Members don’t sign in with a password here. Yours is kept in case that changes.</p>
				{/if}
				<p style="font-size:13px;color:var(--td-muted);margin:0 0 16px;">
					Changing this signs out every other browser you are signed in on — but not this one.
				</p>
				<div style="display:flex;flex-direction:column;gap:12px;max-width:360px;">
					<div>
						<label for="cpw" style="display:block;font-size:13px;margin-bottom:5px;">Current password</label>
						<input id="cpw" class="input" type="password" autocomplete="current-password" bind:value={curPw} />
					</div>
					<div>
						<label for="npw" style="display:block;font-size:13px;margin-bottom:5px;">New password</label>
						<input id="npw" class="input" type="password" autocomplete="new-password" bind:value={newPw} />
					</div>
					<div>
						<label for="npw2" style="display:block;font-size:13px;margin-bottom:5px;">Confirm new password</label>
						<input id="npw2" class="input" type="password" autocomplete="new-password" bind:value={confirmPw} />
					</div>
					<div style="display:flex;gap:10px;align-items:center;">
						<button class="btn btn-primary" onclick={savePassword} disabled={savingPw || !curPw || !newPw}>
							{savingPw ? 'Changing…' : 'Change password'}
						</button>
					</div>
					{#if pwMsg}
						<p style="font-size:13px;color:var(--td-good-fg);background:var(--td-good-bg);padding:8px 13px;border-radius:12px;margin:0;">✓ {pwMsg}</p>
					{/if}
					{#if pwErr}
						<p style="font-size:13px;color:#b2622d;margin:0;">{pwErr}</p>
					{/if}
				</div>
			</div>
			{/if}
		{/if}

		{#if section === 'sharing'}
			<!-- Three switches, three different questions, and the copy has to
			     carry the difference or they read as one feature built thrice.
			     This one first, because it is the one about people you know. -->
			<div class="panel" style="border-radius:22px;padding:24px;margin-bottom:18px;">
				<h3 class="h-display" style="font-size:19px;margin-bottom:4px;">What patched decks see</h3>
				<p style="font-size:13px;color:var(--td-muted);margin:0 0 6px;max-width:64ch;">
					Somebody you have patched with has already been let in — you approved them. This
					decides how much of your listening they see once they are.
				</p>
				<p style="font-size:12.5px;color:var(--td-muted-3);margin:0 0 18px;max-width:64ch;">
					It changes nothing for anyone else. The instance-wide figures still count only
					listens through chains you share, and a Shared Spool still captures only those —
					a capture lands in somebody's history, which is a good deal more than being seen.
				</p>

				{#if shareAllLoading && !shareAll}
					<p style="font-size:13px;color:var(--td-muted-3);">Loading…</p>
				{:else if !shareAll}
					<p style="font-size:13px;color:var(--td-muted-3);">Couldn't load this setting.</p>
				{:else}
					<div class="row">
						<div class="row-main">
							<div class="row-title">Show them everything I play</div>
							<div class="row-sub">
								Off, they see only what runs through chains you have shared — which
								leaves out anything played on gear you keep private, and everything
								with no chain recorded at all. On, they see every listen. Either way no
								chain is ever named to them: a shared chain adds the format each listen
								arrived in, never the gear.
							</div>
						</div>
						<label style="display:flex;align-items:center;gap:8px;cursor:pointer;font-size:14px;white-space:nowrap;">
							<input type="checkbox" checked={shareAll.enabled} disabled={shareAllSaving}
								onchange={(e) => saveShareAll(e.currentTarget.checked)}
								style="width:16px;height:16px;accent-color:var(--td-accent);cursor:pointer;">
							{shareAllSaving ? 'Saving…' : shareAll.enabled ? 'On' : 'Off'}
						</label>
					</div>
					<p style="font-size:12px;color:var(--td-muted-3);margin:12px 0 0;max-width:64ch;">
						Nothing is copied anywhere, so turning this off takes it all back — unlike a
						spool capture, which somebody has already accepted into their own history.
					</p>
				{/if}
			</div>

			<div class="panel" style="border-radius:22px;padding:24px;margin-bottom:18px;">
				<h3 class="h-display" style="font-size:19px;margin-bottom:4px;">Public now-playing</h3>
				<p style="font-size:13px;color:var(--td-muted);margin:0 0 6px;max-width:64ch;">
					Apart from what you turn on in this section, everything in Tapedeck is yours alone:
					every page, every API route, every number. This address answers without a password, so
					that a widget on your own website can show what is on the deck right now.
				</p>
				<p style="font-size:12.5px;color:var(--td-muted-3);margin:0 0 18px;max-width:64ch;">
					It publishes <strong>one track</strong> and never your history. There is no route
					from here to a listen, a count, a note or a love.
				</p>

				{#if publishLoading && !publish}
					<p style="font-size:13px;color:var(--td-muted-3);">Loading…</p>
				{:else if !publish}
					<p style="font-size:13px;color:var(--td-muted-3);">Couldn't load this setting.</p>
				{:else}
					<div class="row">
						<div class="row-main">
							<div class="row-title">Publish my now-playing</div>
							<div class="row-sub">
								Anyone who knows your username can read it. The address is
								<code>/public/np/{publish.path.split('/').pop()}</code>, so treat it as
								genuinely public rather than merely unlisted.
							</div>
						</div>
						<label style="display:flex;align-items:center;gap:8px;cursor:pointer;font-size:14px;white-space:nowrap;">
							<input type="checkbox" checked={publish.enabled} disabled={publishSaving}
								onchange={(e) => savePublish(e.currentTarget.checked, publish?.fields ?? [])}
								style="width:16px;height:16px;accent-color:var(--td-accent);cursor:pointer;">
							{publish.enabled ? 'On' : 'Off'}
						</label>
					</div>

					{#if publish.enabled}
						<div style="margin-top:18px;padding-top:18px;border-top:1px solid var(--td-border);">
							<div style="font-size:14px;font-weight:600;margin-bottom:2px;">What it carries</div>
							<p style="font-size:12.5px;color:var(--td-muted);margin:0 0 12px;max-width:64ch;">
								The track, the artist and the record are always included — that is what
								publishing means. Everything below is a separate answer, and each one is
								off until you say otherwise.
							</p>

							{#each publish.known_fields as f}
								<div class="row">
									<div class="row-main">
										<div class="row-title">{FIELD_COPY[f]?.label ?? f}</div>
										<div class="row-sub">{FIELD_COPY[f]?.sub ?? ''}</div>
									</div>
									<label style="display:flex;align-items:center;gap:8px;cursor:pointer;font-size:13px;white-space:nowrap;">
										<input type="checkbox" checked={publish.fields.includes(f)}
											disabled={publishSaving}
											onchange={(e) => toggleField(f, e.currentTarget.checked)}
											style="width:16px;height:16px;accent-color:var(--td-accent);cursor:pointer;">
										{publish.fields.includes(f) ? 'Public' : 'Private'}
									</label>
								</div>
							{/each}
						</div>

						<div style="margin-top:18px;padding-top:18px;border-top:1px solid var(--td-border);">
							<div style="font-size:14px;font-weight:600;margin-bottom:8px;">Your address</div>
							<div class="copyrow">
								<code>{publicUrl}</code>
								<button class="btn btn-secondary" style="font-size:12.5px;"
									onclick={() => copyPublish('url', publicUrl)}>
									{publishCopied === 'url' ? '✓ Copied' : 'Copy'}
								</button>
							</div>
							<p style="font-size:12px;color:var(--td-muted-3);margin:8px 0 0;max-width:64ch;">
								Sends <code>Access-Control-Allow-Origin: *</code>, so a page on any domain
								can read it. A username that doesn't exist and one that doesn't publish
								both answer 404 — nobody can use this to find out who has an account here.
							</p>

							<div style="font-size:14px;font-weight:600;margin:18px 0 8px;">On a Hugo site</div>
							<div class="copyrow">
								<code>{hugoShortcode}</code>
								<button class="btn btn-secondary" style="font-size:12.5px;"
									onclick={() => copyPublish('hugo', hugoShortcode)}>
									{publishCopied === 'hugo' ? '✓ Copied' : 'Copy'}
								</button>
							</div>
							<p style="font-size:12px;color:var(--td-muted-3);margin:8px 0 0;max-width:64ch;">
								Needs <code>layouts/shortcodes/tapedeck-now-playing.html</code> in your
								site — it ships with Tapedeck under <code>integrations/hugo/</code>.
							</p>
						</div>
					{/if}

					<div style="display:flex;gap:10px;align-items:center;margin-top:16px;">
						{#if publishSaved}<span style="color:var(--td-good-fg);font-size:13px;">✓ Saved</span>
						{:else if !publish.enabled}<span style="color:var(--td-muted-3);font-size:13px;">Nothing is public.</span>{/if}
					</div>
				{/if}
			</div>

			<FeedsPanel />

			<!--
				A second panel, not a field of the one above. The two answer
				different questions and the copy has to carry that, or this page
				reads as one feature built twice: the switch above decides
				whether a stranger can *read* the deck, this one decides whether
				the person can be *found*. Following happens while private here,
				so being discoverable and being readable are genuinely separate
				states and folding them would make one of them unreachable.
			-->
			<div class="panel" style="border-radius:22px;padding:24px;margin-bottom:18px;">
				<h3 class="h-display" style="font-size:19px;margin-bottom:4px;">Patch — being findable</h3>
				<p style="font-size:13px;color:var(--td-muted);margin:0 0 6px;max-width:64ch;">
					A different question from the switch above. That one decides whether anyone can
					<em>read</em> what is on your deck. This one decides whether you can be
					<em>found</em> — whether someone on Mastodon or another Tapedeck can look up your
					handle and ask to patch into your deck.
				</p>
				<p style="font-size:12.5px;color:var(--td-muted-3);margin:0 0 18px;max-width:64ch;">
					Being findable does not publish your listening. A patch is a
					<strong>request</strong> that waits for you to say yes, so your deck stays private
					whether or not anyone is following it. Nothing is sent out to other servers yet —
					this is the half that answers when they ask.
				</p>

				{#if federationLoading && !federation}
					<p style="font-size:13px;color:var(--td-muted-3);">Loading…</p>
				{:else if !federation}
					<p style="font-size:13px;color:var(--td-muted-3);">Couldn't load this setting.</p>
				{:else}
					<div class="row">
						<div class="row-main">
							<div class="row-title">Let other servers find me</div>
							<div class="row-sub">
								Publishes your handle, display name, bio and profile picture to anyone who
								asks for them, and gives this account a signing key. Off until you say
								otherwise — a username that hasn't switched this on answers exactly like
								one that doesn't exist.
							</div>
						</div>
						<label style="display:flex;align-items:center;gap:8px;cursor:pointer;font-size:14px;white-space:nowrap;">
							<input type="checkbox" checked={federation.enabled} disabled={federationSaving}
								onchange={(e) => saveFederation(e.currentTarget.checked)}
								style="width:16px;height:16px;accent-color:var(--td-accent);cursor:pointer;">
							{federationSaving ? 'Saving…' : federation.enabled ? 'On' : 'Off'}
						</label>
					</div>

					{#if federation.enabled}
						<div style="margin-top:18px;padding-top:18px;border-top:1px solid var(--td-border);">
							<div style="font-size:14px;font-weight:600;margin-bottom:8px;">Your handle</div>
							<div class="copyrow">
								<code>{federation.handle}</code>
								<button class="btn btn-secondary" style="font-size:12.5px;"
									onclick={() => copyPatch(federation?.handle ?? '', 'handle')}>
									{federationCopied === 'handle' ? '✓ Copied' : 'Copy'}
								</button>
							</div>
							<p style="font-size:12px;color:var(--td-muted-3);margin:8px 0 0;max-width:64ch;">
								This is what someone types into another server's search box.
							</p>

							{#if federation.actor}
								<div style="font-size:14px;font-weight:600;margin:18px 0 8px;">Your actor</div>
								<div class="copyrow">
									<code>{federation.actor}</code>
									<button class="btn btn-secondary" style="font-size:12.5px;"
										onclick={() => copyPatch(federation?.actor ?? '', 'actor')}>
										{federationCopied === 'actor' ? '✓ Copied' : 'Copy'}
									</button>
								</div>
								<p style="font-size:12px;color:var(--td-muted-3);margin:8px 0 0;max-width:64ch;">
									The address other servers store for you. It is fixed at this value now,
									even if the instance's public URL changes later — to anyone holding it,
									a change wouldn't be a rename, it would be you disappearing and a
									stranger arriving.
								</p>
							{/if}

							{#if federation.frozen_at}
								<p style="font-size:12px;color:var(--td-muted-3);margin:14px 0 0;max-width:64ch;">
									Your username is now fixed: another server is holding this identity, so
									renaming would break it for them.
								</p>
							{/if}
						</div>
					{:else}
						<p style="font-size:12.5px;color:var(--td-muted-3);margin-top:14px;max-width:64ch;">
							Nobody can find you. Turning this on creates a signing key for this account —
							switching it off later stops answering but keeps the key, so anyone who
							already patched in still recognises you if you come back.
						</p>
					{/if}
				{/if}
			</div>
		{/if}

		{#if section === 'appearance'}
			<div class="panel" style="border-radius:22px;padding:24px;margin-bottom:18px;">
				<h3 class="h-display" style="font-size:19px;margin-bottom:4px;">Appearance</h3>
				<p style="font-size:13px;color:var(--td-muted);margin:0 0 16px;">Choose a theme, or follow your system. Saved to your profile so every device matches.</p>
				<div style="display:flex;background:var(--td-sidebar);border-radius:999px;padding:4px;gap:2px;max-width:360px;">
					{#each themes as o}
						<button class="seg-btn" class:on={$theme === o.v} onclick={() => setTheme(o.v)} style="flex:1;">{o.label}</button>
					{/each}
				</div>

				<div style="margin-top:18px;padding-top:18px;border-top:1px solid var(--td-border);">
					<label style="display:flex;align-items:center;gap:10px;cursor:pointer;font-size:14px;">
						<input type="checkbox" checked={$showArtwork} onchange={(e) => setShowArtwork(e.currentTarget.checked)}
							style="width:16px;height:16px;accent-color:var(--td-accent);cursor:pointer;">
						Show album art
					</label>
					<p style="font-size:12.5px;color:var(--td-muted);margin:6px 0 0;">
						Covers come from your own library where the listen came from one, then Deezer, then the
						Cover Art Archive. Listens with no match anywhere keep the lettered tile.
						{#if artStatus}
							<a href="#maintenance" onclick={(e) => { e.preventDefault(); go('maintenance'); }}>Fetch missing art →</a>
						{/if}
					</p>
				</div>

			</div>
		{/if}

		{#if section === 'insights'}
			<div class="panel" style="border-radius:22px;padding:24px;margin-bottom:18px;">
				<h3 class="h-display" style="font-size:19px;margin-bottom:4px;">Their own tabs {#if splitSaved}<span style="color:var(--td-good-fg);font-size:14px;">✓</span>{/if}</h3>
				<p style="font-size:13px;color:var(--td-muted);margin:0 0 16px;max-width:64ch;">
					Classical and score are ranked in tabs of their own, where a symphony's four movements
					count as one piece. Statistics, the Dashboard and Reports always count everything.
					Only your own Top Charts change.
				</p>
				<label style="display:flex;align-items:center;gap:10px;cursor:pointer;font-size:14px;">
					<input type="checkbox" bind:checked={splitClassical} onchange={saveSplits}
						style="width:16px;height:16px;accent-color:var(--td-accent);cursor:pointer;">
					Keep classical out of Top Charts
				</label>
				<label style="display:flex;align-items:center;gap:10px;cursor:pointer;font-size:14px;margin-top:10px;">
					<input type="checkbox" bind:checked={splitScores} onchange={saveSplits}
						style="width:16px;height:16px;accent-color:var(--td-accent);cursor:pointer;">
					Keep film, game and TV score, and ambient, out of Top Charts
				</label>
				<p style="font-size:12.5px;color:var(--td-muted);margin:12px 0 0;max-width:64ch;">
					Songs from soundtracks always stay in Top Charts. Christmas, Halloween and Easter never
					leave them: they get a tab of their own while they're in season, and live in
					<a href="/b-sides">B-Sides</a> the rest of the year.
				</p>
			</div>
		{/if}

		{#if section === 'time'}
			<div class="panel" style="border-radius:22px;padding:24px;margin-bottom:18px;">
				<h3 class="h-display" style="font-size:19px;margin-bottom:4px;">Time</h3>
				<p style="font-size:13px;color:var(--td-muted);margin:0 0 16px;max-width:62ch;">
					Every date in Tapedeck is stored in UTC and displayed in your zone — which is what
					makes “today”, the listening clock and the yearly trajectory line up with the day
					you actually had.
				</p>
				<div>
					<div class="field" style="max-width:360px;"><label for="tz">Timezone <span style="opacity:.6">(for local-time analytics)</span></label>
						<div style="display:flex;gap:8px;position:relative;">
							<div style="flex:1;position:relative;">
								<input
									id="tz" class="input" bind:value={timezone} placeholder="Type to search — e.g. Berlin"
									autocomplete="off" role="combobox" aria-expanded={tzMatches.length > 0} aria-controls="tz-list"
									onfocus={() => (tzFocused = true)}
									onblur={() => setTimeout(() => (tzFocused = false), 120)}
									onkeydown={tzKeydown}
								>
								{#if tzMatches.length}
									<ul id="tz-list" class="tz-list">
										{#each tzMatches as z, i}
											<li>
												<button
													type="button"
													class="tz-option"
													class:active={i === tzIndex}
													onmouseenter={() => (tzIndex = i)}
													onclick={() => pickZone(z)}
												>{z.replace(/_/g, ' ')}</button>
											</li>
										{/each}
									</ul>
								{/if}
							</div>
							<button class="btn btn-secondary" onclick={saveTimezone}>{tzSaved ? '✓' : 'Save'}</button>
						</div>
					</div>

					{#if tzFacts}
						<!-- The question this answers is "why can't I pick CET or CEST?".
						     Because those are the two halves of one zone, and picking
						     either would freeze the offset and shift half the year's
						     listening. Naming the region and showing it switching is a
						     shorter answer than a paragraph about it. -->
						<p class="tz-note">
							Currently <strong>{tzFacts.now}</strong> ({tzFacts.offset}).
							{#if tzFacts.observesDst}
								This region switches between {tzFacts.standard} and {tzFacts.daylight}, and
								Tapedeck follows that on the right dates by itself. It is why the list holds
								regions like <code>Europe/Berlin</code> rather than CET and CEST — those are
								the two halves of one zone, and pinning either would put half your year an
								hour out.
							{:else}
								This region does not observe daylight saving, so the offset never moves.
							{/if}
						</p>
					{:else if timezone}
						<p class="tz-note" style="color:var(--td-muted-3);">
							Not a zone this browser recognises — pick one from the list.
						</p>
					{/if}

					<div class="row">
						<div class="row-main">
							<div class="row-title">Week starts on</div>
							<div class="row-sub">
								Sets the “this week” counter on the dashboard and the row order of the
								listening heatmap.
							</div>
						</div>
						<div style="display:flex;gap:8px;align-items:center;">
							<select class="input" style="width:auto;" bind:value={weekStart} onchange={saveWeekStart}>
								<option value={1}>Monday</option>
								<option value={0}>Sunday</option>
								<option value={5}>Friday</option>
								<option value={6}>Saturday</option>
							</select>
							{#if weekSaved}<span style="color:var(--td-good-fg);">✓</span>{/if}
						</div>
					</div>
				</div>
			</div>
		{/if}

		{#if section === 'scrobbling'}
			<div class="panel" style="border-radius:22px;padding:24px;margin-bottom:18px;">
				<h3 class="h-display" style="font-size:19px;margin-bottom:4px;">When a listen counts</h3>
				<p style="font-size:13px;color:var(--td-muted);margin:0 0 6px;max-width:64ch;">
					A track is banked once <strong>either</strong> of these is reached — whichever comes
					first. The defaults are Last.fm's convention, which suits a three-minute song and
					suits a forty-minute raga rather less.
				</p>
				<p style="font-size:12.5px;color:var(--td-muted-3);margin:0 0 18px;max-width:64ch;">
					Applies to sources that watch playback as it happens — Plex, Jellyfin, Emby and
					Roon. A scrobble client decides for itself and tells Tapedeck the answer, and an
					import is reading listens somebody else already counted.
				</p>

				<div class="row">
					<div class="row-main">
						<div class="row-title">Share of the track — {thresholdPercent}%</div>
						<div class="row-sub">
							What makes a short track count at all. At 100% only a track played to the end
							is banked.
						</div>
					</div>
					<input type="range" class="slider" min="5" max="100" step="5"
						bind:value={thresholdPercent} onchange={saveThreshold}
						aria-label="Share of the track that must play">
				</div>

				<div class="row">
					<div class="row-main">
						<div class="row-title">Or after — {formatDuration(thresholdSecs)}</div>
						<div class="row-sub">
							What stops a long piece needing half of itself first. Also the only rule
							available when a source reports no track length at all.
						</div>
					</div>
					<input type="range" class="slider" min="30" max="1200" step="30"
						bind:value={thresholdSecs} onchange={saveThreshold}
						aria-label="Seconds after which a track counts regardless">
				</div>

				<!-- Two abstract numbers are hard to judge; three real records are not. -->
				<div class="examples">
					<div class="ex"><span>A 3:00 song</span><strong>{formatDuration(thresholdFor(180))}</strong></div>
					<div class="ex"><span>A 9:04 track</span><strong>{formatDuration(thresholdFor(544))}</strong></div>
					<div class="ex"><span>A 40:00 raga</span><strong>{formatDuration(thresholdFor(2400))}</strong></div>
				</div>

				<div style="display:flex;gap:10px;align-items:center;margin-top:16px;flex-wrap:wrap;">
					<button class="btn btn-secondary" onclick={resetThreshold} disabled={thresholdIsDefault || thresholdSaving}>
						Back to the defaults
					</button>
					{#if thresholdSaved}<span style="color:var(--td-good-fg);font-size:13px;">✓ Saved</span>
					{:else if thresholdIsDefault}<span style="color:var(--td-muted-3);font-size:13px;">Currently the standard 50% or 4:00.</span>{/if}
				</div>

				<p style="font-size:12px;color:var(--td-muted-3);margin:14px 0 0;max-width:64ch;">
					A change reaches the running sources within a minute. Anything already past the
					old threshold has been banked and stays banked.
				</p>
			</div>

			<div class="panel" style="border-radius:22px;padding:24px;margin-bottom:18px;">
				<h3 class="h-display" style="font-size:19px;margin-bottom:4px;">Short tracks {#if forwardShortSaved}<span style="color:var(--td-good-fg);font-size:14px;">✓</span>{/if}</h3>
				<p style="font-size:13px;color:var(--td-muted);margin:0 0 16px;max-width:64ch;">
					A track of 30 seconds or less — an intro, an interlude, a skit — is a listen here like
					any other, from every source. Last.fm scrobbles a track only when it is longer than
					30 seconds, and ListenBrainz clients follow the same rule, so by default these are
					kept here and not forwarded.
				</p>
				<label style="display:flex;align-items:center;gap:10px;cursor:pointer;font-size:14px;">
					<input type="checkbox" bind:checked={forwardShort} onchange={saveForwardShort}
						style="width:16px;height:16px;accent-color:var(--td-accent);cursor:pointer;">
					Forward tracks of 30 seconds or less too
				</label>
				<p style="font-size:12px;color:var(--td-muted-3);margin:10px 0 0;max-width:64ch;">
					Applies to listens from now on. Last.fm may still refuse them at its end.
				</p>
			</div>
		{/if}

		{#if section === 'sources'}
			<SourcesPanel />
		{/if}

		{#if section === 'ratings'}
			<div class="panel" style="border-radius:22px;padding:24px;margin-bottom:18px;">
				<h3 class="h-display" style="font-size:19px;margin-bottom:4px;">Stars from your library</h3>
				<p style="font-size:13px;color:var(--td-muted);margin:0 0 6px;max-width:64ch;">
					Plex, Navidrome, Jellyfin and Emby all let you rate a track, and years of
					deliberate marks are worth more than a play count. Tapedeck reads them, keeps
					them exactly as the server gave them, and turns the ones you choose into loves.
				</p>
				<p style="font-size:12.5px;color:var(--td-muted-3);margin:0 0 18px;max-width:64ch;">
					The servers count differently — Plex out of ten with half stars, Navidrome out of
					five — so a threshold here means <em>four out of five</em> rather than the number
					four, and reads the same on all of them. <strong>Roon publishes no ratings at
					all</strong>; its API has no rating, favourite or thumb field.
				</p>

				{#if ratingsErr}
					<div style="font-size:12.5px;color:#b2622d;margin-bottom:12px;">{ratingsErr}</div>
				{/if}

				<div class="row">
					<div class="row-main">
						<div class="row-title">Read your servers</div>
						<div class="row-sub">
							Walks every library source you have set up. Nothing is loved by this —
							it only reads what is there.
						</div>
					</div>
					<button class="btn btn-secondary" onclick={pullRatings} disabled={ratingPulling}>
						{ratingPulling ? 'Reading…' : 'Read ratings'}
					</button>
				</div>
				{#if ratingPullMsg}
					<p style="font-size:12.5px;color:var(--td-muted);margin:0 0 14px;">{ratingPullMsg}</p>
				{/if}

				{#if ratings && ratings.sources.length}
					<div style="display:flex;flex-wrap:wrap;gap:8px;margin:4px 0 18px;">
						{#each ratings.sources as src}
							<span class="chip">
								{src.label || src.source_kind} — {src.rated} rated{#if src.starred}, {src.starred} starred{/if}
								<span style="color:var(--td-muted-3);"> · out of {src.scale_max}</span>
							</span>
						{/each}
					</div>
				{/if}

				<div class="row">
					<div class="row-main">
						<div class="row-title">How you count stars</div>
						<div class="row-sub">
							How ratings are shown here, and the units the threshold below is in. It
							does not change what any server stores.
						</div>
					</div>
					<div style="display:flex;background:var(--td-sidebar);border-radius:999px;padding:4px;gap:2px;">
						{#each RATING_SCALES as sc}
							<button class="seg-btn" class:on={ratingScale === sc.id}
								onclick={() => pickRatingScale(sc.id)}>{sc.label}</button>
						{/each}
					</div>
				</div>

				<div class="row">
					<div class="row-main">
						<div class="row-title">
							Loved from {ratingThreshold} of {ratingScale.startsWith('10') ? 10 : 5} up
						</div>
						<div class="row-sub">
							Anything you rated this highly on any server becomes a love. Move it and
							apply again as often as you like — a love this made can be taken back.
						</div>
					</div>
					<select class="input" style="width:auto;" bind:value={ratingThreshold}
						onchange={() => (ratingPreview = null)}
						aria-label="Lowest rating that counts as a love">
						{#each ratingChoices as v}
							<option value={v}>{v}</option>
						{/each}
					</select>
				</div>

				<div class="row">
					<div class="row-main">
						<div class="row-title">Favourites and stars</div>
						<div class="row-sub">
							A heart in Jellyfin or a star in Navidrome is already the thing a love
							is, so no threshold applies to it. On Jellyfin this is usually the only
							signal there is.
						</div>
					</div>
					<div style="display:flex;background:var(--td-sidebar);border-radius:999px;padding:4px;gap:2px;">
						<button class="seg-btn" class:on={!ratingStarred}
							onclick={() => { ratingStarred = false; ratingPreview = null; }}>Ratings only</button>
						<button class="seg-btn" class:on={ratingStarred}
							onclick={() => { ratingStarred = true; ratingPreview = null; }}>Count them too</button>
					</div>
				</div>

				<div style="display:flex;gap:10px;align-items:center;margin-top:16px;flex-wrap:wrap;">
					<button class="btn btn-secondary" onclick={previewRatings} disabled={ratingApplying}>
						{ratingApplying ? 'Working…' : 'What would this do?'}
					</button>
					<button class="btn" onclick={applyRatings} disabled={ratingApplying}>
						Apply
					</button>
					{#if ratings && ratings.sources.length}
						<button class="btn btn-danger" onclick={forgetRatings}>Forget the ratings</button>
					{/if}
				</div>

				{#if ratingPreview}
					<div style="margin-top:14px;padding:12px 14px;background:var(--td-surface2);border:1px solid var(--td-border);border-radius:14px;font-size:13px;line-height:1.6;">
						<strong>{ratingPreview.loved}</strong> would be loved,
						<strong>{ratingPreview.withdrawn}</strong> taken back,
						{ratingPreview.already} already loved.
						{#if ratingPreview.unmatched}
							<div style="color:var(--td-muted);margin-top:4px;">
								{ratingPreview.unmatched} rated {ratingPreview.unmatched === 1 ? 'thing is' : 'things are'}
								not in your listening history, so {ratingPreview.unmatched === 1 ? 'it stays' : 'they stay'}
								a rating and {ratingPreview.unmatched === 1 ? 'does' : 'do'} not become a love. Loves point at
								records you have actually played.
							</div>
						{/if}
					</div>
				{/if}

				{#if ratingApplied}
					<div style="margin-top:14px;padding:12px 14px;background:var(--td-surface2);border:1px solid var(--td-border);border-radius:14px;font-size:13px;line-height:1.6;">
						✓ <strong>{ratingApplied.loved}</strong> loved,
						<strong>{ratingApplied.withdrawn}</strong> taken back.
						{#if ratingApplied.unmatched}
							{ratingApplied.unmatched} not in your history and left as ratings.
						{/if}
					</div>
				{/if}

				<p style="font-size:12px;color:var(--td-muted-3);margin:14px 0 0;max-width:64ch;">
					A love made here is kept on this instance and is <strong>not</strong> sent to
					Last.fm or ListenBrainz — this is a threshold you are meant to try at several
					settings, and every setting would otherwise be a broadcast. Loves you pressed
					yourself are never touched by any of this.
				</p>

				{#if ratings && ratings.sample.length}
					<h4 style="font-size:14px;margin:22px 0 8px;">What you have rated</h4>
					<div style="display:flex;flex-direction:column;gap:2px;max-height:420px;overflow-y:auto;">
						{#each ratingRows as row}
							<div style="display:flex;align-items:baseline;gap:10px;padding:5px 0;border-bottom:1px solid var(--td-border);font-size:13px;">
								<span style="flex:1;min-width:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;">
									{row.r.artist ? `${row.r.artist} — ` : ''}{row.r.name}{#if row.r.kind !== 'recording'}<span
											style="color:var(--td-muted-3);"
										>{` · ${row.r.kind === 'release' ? 'album' : 'artist'}`}</span>{:else if row.r.album}<span
											style="color:var(--td-muted-3);">{` · ${row.r.album}`}</span>{/if}
								</span>
								<span style="color:var(--td-muted-3);font-size:12px;white-space:nowrap;">
									{row.label}
								</span>
								<span style="width:1.2em;text-align:center;"
									title={row.clears ? 'Clears the threshold' : 'Below the threshold'}>
									{row.clears ? '♥' : ''}
								</span>
							</div>
						{/each}
					</div>
				{/if}
			</div>
		{/if}

		{#if section === 'connections'}
			<div class="panel" style="border-radius:22px;padding:24px;margin-bottom:18px;">
				<h3 class="h-display" style="font-size:19px;margin-bottom:4px;">TIDAL</h3>
				<p style="font-size:13px;color:var(--td-muted);margin:0 0 14px;">
					Somewhere to send a playlist. Tapedeck matches each track against
					TIDAL's catalogue and creates the playlist on your account —
					<strong>unlisted</strong>, never public. It does not read your TIDAL
					listening, and nothing is forwarded here.
				</p>
				{#if isAdmin}
					<!-- The registration is the server's, not this user's: everyone on
					     the instance connects their own account through the one app. -->
					<div style="border:1px solid var(--td-border);border-radius:14px;padding:14px;margin-bottom:14px;">
						<p style="font-size:12.5px;color:var(--td-muted);margin:0 0 10px;">
							<strong>Server setup.</strong> Register an app at
							<code>developer.tidal.com</code> and add this exact redirect URI:
						</p>
						<p style="font-size:12px;margin:0 0 12px;">
							<code>{tidalRedirect || origin + '/api/v1/tidal/callback'}</code>
						</p>
						<div style="display:flex;gap:10px;align-items:center;flex-wrap:wrap;">
							<input class="input" type="text" bind:value={tidalClientId} style="max-width:220px;"
								placeholder={tidalStored ? '••••••  (client id stored)' : 'Client ID'}>
							<input class="input" type="password" bind:value={tidalClientSecret} style="max-width:220px;"
								placeholder={tidalHasSecret ? '••••••  (secret stored)' : 'Client secret'}>
							<button class="btn btn-secondary" onclick={saveTidalApp} disabled={tidalSaving}>
								{tidalSaving ? 'Saving…' : 'Save'}
							</button>
							{#if tidalStored}
								<button class="btn btn-secondary" onclick={clearTidalApp} disabled={tidalSaving}>
									Clear
								</button>
							{/if}
						</div>
						{#if tidalSaved}
							<p style="font-size:12.5px;color:var(--td-accent);margin:10px 0 0;">{tidalSaved}</p>
						{/if}
						{#if tidalFromEnv}
							<p style="font-size:12.5px;color:var(--td-muted-2);margin:10px 0 0;">
								The client id comes from the environment, which wins. Change it where the
								service is started.
							</p>
						{/if}
						{#if tidalStored}
							<p style="font-size:12.5px;color:var(--td-muted-2);margin:10px 0 0;">
								Changing the client id disconnects every account on this instance —
								tokens issued by the old app do not work with a new one.
							</p>
						{/if}
					</div>
				{/if}

				{#if !tidalConfigured}
					<p style="font-size:12.5px;color:var(--td-muted-2);margin:0;">
						{isAdmin
							? 'Add a client ID above to switch this on.'
							: 'Not configured on this server yet — an admin needs to register an app first.'}
					</p>
				{:else}
					<div style="display:flex;gap:10px;align-items:center;flex-wrap:wrap;">
						{#if tidalConnected}
							<span style="font-size:13px;color:var(--td-accent);">Connected</span>
							<button class="btn btn-secondary" onclick={disconnectTidal} disabled={tidalBusy}>
								Disconnect
							</button>
						{:else}
							<button class="btn btn-secondary" onclick={connectTidal} disabled={tidalBusy}>
								{tidalBusy ? 'Opening…' : 'Connect TIDAL'}
							</button>
							<span style="font-size:12.5px;color:var(--td-muted-2);">
								Opens TIDAL in a new tab. Come back here when it sends you back.
							</span>
						{/if}
					</div>
					{#if tidalError}
						<p style="font-size:12.5px;color:var(--td-love);margin:10px 0 0;">{tidalError}</p>
					{/if}
				{/if}
			</div>

			{#if isAdmin}
				<div class="panel" style="border-radius:22px;padding:24px;margin-bottom:18px;">
					<h3 class="h-display" style="font-size:19px;margin-bottom:4px;">Discogs</h3>
					<p style="font-size:13px;color:var(--td-muted);margin:0 0 14px;">
						Used to identify a pressing from its barcode on the Vinyl &amp; Tape
						screen. Optional — MusicBrainz works without it, but Discogs is a
						collector's database and usually lands on the exact edition in your
						hands. One credential for the whole server.
					</p>
					<p style="font-size:12.5px;color:var(--td-muted-2);margin:0 0 14px;">
						Discogs issues two kinds and <strong>either works</strong>. A personal access
						token is one string; registering an application gives a consumer key and
						secret. Fill in whichever you have — the OAuth flow isn't needed, since
						Tapedeck only reads the public database.
					</p>

					<div style="display:flex;gap:10px;align-items:center;flex-wrap:wrap;margin-bottom:10px;">
						<input class="input" type="password" bind:value={discogsToken} style="max-width:320px;"
							placeholder={discogsKind === 'token' ? '••••••••  (token stored)' : 'Personal access token'}>
					</div>
					<div style="display:flex;gap:10px;align-items:center;flex-wrap:wrap;">
						<input class="input" type="password" bind:value={discogsKey} style="max-width:190px;"
							placeholder={discogsKind === 'key_secret' ? '••••••  (key stored)' : 'Consumer key'}>
						<input class="input" type="password" bind:value={discogsSecret} style="max-width:190px;"
							placeholder={discogsKind === 'key_secret' ? '••••••  (secret stored)' : 'Consumer secret'}>
						<button class="btn btn-secondary" onclick={saveDiscogs}>
							{discogsToken.trim() || discogsKey.trim() || discogsSecret.trim() ? 'Save' : 'Clear'}
						</button>
						{#if discogsConfigured}
							<button class="btn btn-secondary" onclick={testDiscogs} disabled={discogsTesting}>
								{discogsTesting ? 'Testing…' : 'Test'}
							</button>
						{/if}
					</div>
					{#if discogsMsg}
						<p style="font-size:13px;margin:10px 0 0;color:{discogsTestOk === false ? 'var(--td-bad-fg)' : 'var(--td-good-fg)'};">
							{discogsMsg}
						</p>
					{/if}
					<p style="font-size:12.5px;color:var(--td-muted-2);margin:10px 0 0;">
						{#if discogsFromEnv && discogsKind === 'key_secret'}
							A consumer key and secret come from the environment, which wins. Change them
							where the service is started.
						{:else if discogsFromEnv}
							The token comes from TAPEDECK_DISCOGS_TOKEN, which wins. Change it where the
							service is started.
						{:else if discogsConfigured}
							Configured ({discogsKind === 'key_secret' ? 'consumer key and secret' : 'personal access token'}).
							Barcode lookups ask Discogs first, at 60 requests a minute.
						{:else}
							Not configured — lookups use MusicBrainz only, which has no barcode
							coverage for many pressings.
						{/if}
					</p>
				</div>
			{/if}

			{#if isAdmin}
				<div class="panel" style="border-radius:22px;padding:24px;margin-bottom:18px;">
					<h3 class="h-display" style="font-size:19px;margin-bottom:4px;">AudioMuse-AI</h3>
					<p style="font-size:13px;color:var(--td-muted);margin:0 0 14px;">
						An optional sidecar that listens to the actual audio files in your
						media server and works out how each <em>recording</em> sounds. Tapedeck
						can't derive that from listens — genres attach to artists, so every
						track by one artist sits at the same point on the genre map. One
						address for the whole server.
					</p>
					<p style="font-size:12.5px;color:var(--td-muted-2);margin:0 0 14px;">
						It wants 4 cores and 8&nbsp;GB of RAM, so it belongs on a desktop or a
						NUC rather than on a Pi. Nothing here starts an analysis — run that
						from AudioMuse-AI's own screen; this only reads what it has already
						worked out. The token is its <code>API_TOKEN</code>.
					</p>

					<div style="display:flex;gap:10px;align-items:center;flex-wrap:wrap;margin-bottom:10px;">
						<input class="input" type="text" bind:value={amaiUrl} style="max-width:320px;"
							placeholder={amaiUrlShown ?? 'http://192.168.1.10:8000'}>
						<input class="input" type="password" bind:value={amaiToken} style="max-width:220px;"
							placeholder={amaiHasToken ? '••••••••  (token stored)' : 'API token'}>
					</div>
					<div style="display:flex;gap:10px;align-items:center;flex-wrap:wrap;">
						<input class="input" type="text" bind:value={amaiServer} style="max-width:220px;"
							placeholder={amaiServerShown ?? 'Media server name (optional)'}>
						<button class="btn btn-secondary" onclick={saveAmai}>Save</button>
						{#if amaiConfigured}
							<button class="btn btn-secondary" onclick={testAmai} disabled={amaiTesting}>
								{amaiTesting ? 'Testing…' : 'Test'}
							</button>
							<button class="btn btn-danger" onclick={clearAmai}>Clear</button>
						{/if}
					</div>
					{#if amaiMsg}
						<p style="font-size:13px;margin:10px 0 0;color:{amaiTestOk === false ? 'var(--td-bad-fg)' : 'var(--td-good-fg)'};">
							{amaiMsg}
						</p>
					{/if}
					<p style="font-size:12.5px;color:var(--td-muted-2);margin:10px 0 0;">
						{#if amaiFromEnv && !amaiConfigured}
							Supplied by TAPEDECK_AMAI_URL but unusable — the address needs an
							http:// or https:// scheme.
						{:else if amaiConfigured}
							Pointing at {amaiUrlShown}{amaiServerShown ? `, reading its "${amaiServerShown}" library` : ''}{amaiHasToken ? '' : ' — no token set, which only works if AudioMuse-AI has auth switched off'}.
							{#if amaiFromEnv}The address comes from TAPEDECK_AMAI_URL, which wins. Change it where the service is started.{/if}
						{:else}
							Not configured. Everything works without it; nothing reads its
							vectors yet either — this is the connection, not a feature.
						{/if}
					</p>

					{#if amaiConfigured}
						<!--
							The measurement that decides whether anything is worth building on
							this. A listen joins to AudioMuse-AI on a media-server track id, so
							one that came from an import can't join at all however much has
							been analysed — and that ceiling is a fact about the history rather
							than about the sidecar.
						-->
						<div style="border-top:1px solid var(--td-border);margin-top:18px;padding-top:16px;">
							<div style="display:flex;gap:10px;align-items:center;flex-wrap:wrap;">
								<button class="btn btn-secondary" onclick={measureAmai} disabled={amaiMeasuring}>
									{amaiMeasuring ? 'Measuring…' : 'Measure coverage'}
								</button>
								<span style="font-size:12.5px;color:var(--td-muted-2);">
									Asks about your 100 most-played tracks. Takes a few seconds.
								</span>
							</div>
							{#if amaiCoverageErr}
								<p style="font-size:13px;margin:10px 0 0;color:var(--td-bad-fg);">{amaiCoverageErr}</p>
							{/if}
							{#if amaiCoverage}
								<p style="font-size:13px;color:var(--td-muted);margin:14px 0 6px;">
									<strong>{pct(amaiCoverage.joinable_share_of_listening)}</strong> of your
									listening can be matched at all — {amaiCoverage.joinable_tracks.toLocaleString()}
									of {amaiCoverage.distinct_tracks.toLocaleString()} tracks came off a media
									server and carry an id to join on. The rest were imported and have none,
									whatever AudioMuse-AI analyses.
								</p>
								<p style="font-size:13px;color:var(--td-muted);margin:0 0 6px;">
									Of the {amaiCoverage.asked} most-played it was asked about,
									<strong>{amaiCoverage.analysed}</strong> are analysed
									({pct(amaiCoverage.analysed_share_of_asked)}) —
									{pct(amaiCoverage.analysed_share_of_sampled_listening)} weighted by plays.
								</p>
								<p style="font-size:12.5px;color:var(--td-muted-2);margin:0;">
									That sample is {pct(amaiCoverage.sample_share_of_listening)} of your
									listening, so it says nothing certain about the tail.
									{#if amaiCoverage.deadline_hit}It stopped early at the time limit.{/if}
									{#if amaiCoverage.error}Some lookups failed: {amaiCoverage.error}{/if}
								</p>
								{#if amaiCoverage.examples_not_analysed.length}
									<p style="font-size:12.5px;color:var(--td-muted-2);margin:8px 0 0;">
										Not analysed yet, most played first:
										{amaiCoverage.examples_not_analysed.slice(0, 5).map((t) => `${t.artist} — ${t.title}`).join(' · ')}
									</p>
								{/if}
							{/if}
						</div>
					{/if}
				</div>
			{/if}

			{#if isAdmin}
				<div class="panel" style="border-radius:22px;padding:24px;margin-bottom:18px;">
					<h3 class="h-display" style="font-size:19px;margin-bottom:4px;">Vafthrudnir</h3>
					<p style="font-size:13px;color:var(--td-muted);margin:0 0 14px;">
						An optional companion that decodes the files in your library and measures
						them: loudness and dynamic range, tempo, key, timbre, and a fingerprint —
						no machine learning. It also finds damaged files and duplicates. One
						address for the whole server.
					</p>
					<p style="font-size:12.5px;color:var(--td-muted-2);margin:0 0 14px;">
						Tapedeck asks your media server where a track's file is and asks
						Vafthrudnir about that file. Make the token in Vafthrudnir's
						Settings → Tapedeck. If Vafthrudnir sees the music under another path,
						add path maps there, one per media server{#if vafServerNames.length}, named
						{vafServerNames.map((n) => `"${n}"`).join(', ')}{/if}.
					</p>

					<div style="display:flex;gap:10px;align-items:center;flex-wrap:wrap;">
						<input class="input" type="text" bind:value={vafUrl} style="max-width:320px;"
							placeholder={vafUrlShown ?? 'http://192.168.1.10:8780'}>
						<input class="input" type="password" bind:value={vafToken} style="max-width:220px;"
							placeholder={vafHasToken ? '••••••••  (token stored)' : 'Token'}>
						<button class="btn btn-secondary" onclick={saveVafthrudnir}>Save</button>
						{#if vafConfigured}
							<button class="btn btn-secondary" onclick={testVafthrudnir} disabled={vafTesting}>
								{vafTesting ? 'Testing…' : 'Test'}
							</button>
							<button class="btn btn-danger" onclick={clearVafthrudnir}>Clear</button>
						{/if}
					</div>
					{#if vafMsg}
						<p style="font-size:13px;margin:10px 0 0;color:{vafTestOk === false ? 'var(--td-bad-fg)' : 'var(--td-good-fg)'};">
							{vafMsg}
						</p>
					{/if}
					<p style="font-size:12.5px;color:var(--td-muted-2);margin:10px 0 0;">
						{#if vafFromEnv && !vafConfigured}
							Supplied by TAPEDECK_VAFTHRUDNIR_URL but unusable — the address needs an
							http:// or https:// scheme.
						{:else if vafConfigured}
							Pointing at {vafUrlShown}{vafHasToken ? '' : ' — no token set, so every question will be refused'}.
							{#if vafFromEnv}The address comes from TAPEDECK_VAFTHRUDNIR_URL, which wins. Change it where the service is started.{/if}
						{:else}
							Not configured. Everything works without it; nothing reads its
							analysis yet either — this is the connection, not a feature.
						{/if}
					</p>

					{#if vafConfigured}
						<div style="border-top:1px solid var(--td-border);margin-top:18px;padding-top:16px;">
							<div style="display:flex;gap:10px;align-items:center;flex-wrap:wrap;">
								<button class="btn btn-secondary" onclick={measureVafthrudnir} disabled={vafMeasuring}>
									{vafMeasuring ? 'Measuring…' : 'Measure coverage'}
								</button>
								<span style="font-size:12.5px;color:var(--td-muted-2);">
									Asks about your 100 most-played tracks: the media server for each
									file, then Vafthrudnir. Takes up to 20 seconds.
								</span>
							</div>
							{#if vafCoverageErr}
								<p style="font-size:13px;margin:10px 0 0;color:var(--td-bad-fg);">{vafCoverageErr}</p>
							{/if}
							{#if vafCoverage}
								<p style="font-size:13px;color:var(--td-muted);margin:14px 0 6px;">
									<strong>{pct(vafCoverage.joinable_share_of_listening)}</strong> of your
									listening came off a media server, so has a file to ask about —
									{vafCoverage.joinable_tracks.toLocaleString()} of
									{vafCoverage.distinct_tracks.toLocaleString()} tracks.
								</p>
								<p style="font-size:13px;color:var(--td-muted);margin:0 0 6px;">
									Of the {vafCoverage.asked} most-played it was asked about,
									<strong>{vafCoverage.analysed}</strong> are analysed
									({pct(vafCoverage.analysed_share_of_asked)}) —
									{pct(vafCoverage.analysed_share_of_sampled_listening)} weighted by plays.
								</p>
								{#if Object.keys(vafCoverage.not_analysed_by_reason).length}
									<p style="font-size:12.5px;color:var(--td-muted-2);margin:0 0 6px;">
										Not analysed, by reason:
										{Object.entries(vafCoverage.not_analysed_by_reason).map(([r, n]) => `${r.replaceAll('_', ' ')} ${n}`).join(' · ')}
										{#if vafCoverage.not_analysed_by_reason.no_such_file}— "no such file" usually means a path map is missing in Vafthrudnir.{/if}
									</p>
								{/if}
								<p style="font-size:12.5px;color:var(--td-muted-2);margin:0;">
									That sample is {pct(vafCoverage.sample_share_of_listening)} of your
									listening, so it says nothing certain about the tail.
									{#if vafCoverage.deadline_hit}It stopped early at the time limit.{/if}
									{#if vafCoverage.error}Some lookups failed: {vafCoverage.error}{/if}
								</p>
							{/if}
						</div>
					{/if}
				</div>
			{/if}

			<div class="panel" style="border-radius:22px;padding:24px;margin-bottom:18px;">
				<h3 class="h-display" style="font-size:19px;margin-bottom:4px;">Scrobble Connections</h3>
				<p style="font-size:13px;color:var(--td-muted);margin:0 0 16px;">Forward <em>your</em> listens to your own accounts. Nothing is shared across users, and a service you don't connect simply isn't forwarded to — listens are always kept locally either way.</p>

				{#if connError}<div style="font-size:13px;color:#b2622d;margin-bottom:12px;">{connError}</div>{/if}

				{#if connections.length}
					<!--
						Shown only when there is somewhere to forward *to*. With no
						connections it is a control with no effect, which reads as a
						setting that does not work — the same call the Pull loves row
						below already makes.
					-->
					<div style="display:flex;align-items:center;gap:12px;flex-wrap:wrap;padding:12px 14px;margin-bottom:14px;background:var(--td-surface2);border:1px solid var(--td-border);border-radius:14px;">
						<div style="flex:1;min-width:220px;">
							<div style="font-weight:600;font-size:14px;">Plays from a Shared Spool</div>
							<div style="font-size:12.5px;color:var(--td-muted-2);margin-top:2px;">
								When you accept a play someone else's deck captured for you, this
								decides whether it reaches the services above. You were in the room
								and you accepted it one play at a time — but it is still someone
								else's turntable writing to your public record, so it is off until
								you say otherwise. Anything older than {spoolWindowDays} days is kept
								here whatever this says, so handing over an old evening can't rewrite
								your history.
							</div>
							{#if spoolForwardErr}
								<div style="font-size:12.5px;color:#b2622d;margin-top:6px;">{spoolForwardErr}</div>
							{/if}
						</div>
						<div style="display:flex;background:var(--td-sidebar);border-radius:999px;padding:4px;gap:2px;">
							<button class="seg-btn" class:on={!spoolForward} disabled={spoolForwardBusy}
								onclick={() => setSpoolForward(false)}>Kept here</button>
							<button class="seg-btn" class:on={spoolForward} disabled={spoolForwardBusy}
								onclick={() => setSpoolForward(true)}>Forwarded on</button>
						</div>
					</div>

					<div style="display:flex;align-items:center;gap:12px;flex-wrap:wrap;padding:12px 14px;margin-bottom:14px;background:var(--td-surface2);border:1px solid var(--td-border);border-radius:14px;">
						<div style="flex:1;min-width:180px;">
							<div style="font-weight:600;font-size:14px;">Pull loved tracks</div>
							<div style="font-size:12.5px;color:var(--td-muted-2);margin-top:2px;">
								Brings your existing loves across from the services above. A track you've never
								played here is skipped rather than invented.
							</div>
						</div>
						<button class="btn btn-secondary" onclick={pullLoves} disabled={pullingLoves}>
							{pullingLoves ? 'Pulling…' : 'Pull loves'}
						</button>
					</div>
					{#if lovesMsg}
						<p style="font-size:12.5px;color:var(--td-good-fg);margin:-6px 0 14px;">{lovesMsg}</p>
					{/if}
				{/if}

				<!-- ListenBrainz -->
				<div style="display:flex;align-items:center;gap:12px;flex-wrap:wrap;padding:12px 0;border-bottom:1px solid var(--td-border);">
					<div style="flex:1;min-width:160px;">
						<div style="font-weight:600;font-size:14px;">ListenBrainz</div>
						{#if conn('listenbrainz')}
							<div style="font-size:12.5px;color:var(--td-good-fg);">Connected{conn('listenbrainz')?.username ? ` as ${conn('listenbrainz')?.username}` : ''}</div>
						{:else}
							<div style="font-size:12.5px;color:var(--td-muted-2);">Paste your user token from listenbrainz.org → Settings.</div>
						{/if}
					</div>
					{#if conn('listenbrainz')}
						<button class="btn btn-secondary" style="color:#b2622d;" onclick={() => disconnectSvc('listenbrainz')}>Disconnect</button>
					{:else}
						<input class="input" style="width:220px;" type="password" bind:value={lbToken} placeholder="ListenBrainz token">
						<button class="btn btn-primary" onclick={connectLB} disabled={lbBusy || !lbToken.trim()}>{lbBusy ? '…' : 'Connect'}</button>
					{/if}
				</div>

				<!-- Last.fm and Libre.fm: same approve-then-finish flow -->
				{#each [{ id: 'lastfm', label: 'Last.fm' }, { id: 'librefm', label: 'Libre.fm' }] as svc, i}
					{@const key = svc.id as 'lastfm' | 'librefm'}
					<div style="display:flex;align-items:center;gap:12px;flex-wrap:wrap;padding:12px 0;{i === 0 ? 'border-bottom:1px solid var(--td-border);' : ''}">
						<div style="flex:1;min-width:160px;">
							<div style="font-weight:600;font-size:14px;">{svc.label}</div>
							{#if conn(key)}
								<div style="font-size:12.5px;color:var(--td-good-fg);">Connected{conn(key)?.username ? ` as ${conn(key)?.username}` : ''}</div>
							{:else if fmPendingToken[key]}
								<div style="font-size:12.5px;color:var(--td-accent);">Approve Tapedeck in the {svc.label} tab, then click “Finish”.</div>
							{:else}
								<div style="font-size:12.5px;color:var(--td-muted-2);">Click Connect, approve on {svc.label}, then finish.</div>
							{/if}
						</div>
						{#if conn(key)}
							<button class="btn btn-secondary" style="color:#b2622d;" onclick={() => disconnectSvc(key)}>Disconnect</button>
						{:else}
							<button class="btn btn-primary" onclick={() => scrobblerConnect(key)} disabled={fmBusy !== null}>
								{fmBusy === key ? '…' : fmPendingToken[key] ? 'Finish connecting' : `Connect ${svc.label}`}
							</button>
							{#if fmPendingToken[key]}<button class="btn btn-secondary" onclick={() => (fmPendingToken[key] = '')}>Cancel</button>{/if}
						{/if}
					</div>
				{/each}
			</div>
		{/if}

		{#if section === 'tokens'}
			<div class="panel" style="border-radius:22px;padding:24px;margin-bottom:18px;">
				<h3 class="h-display" style="font-size:19px;margin-bottom:4px;">API Tokens</h3>
				<p style="font-size:13px;color:var(--td-muted);margin:0 0 16px;">Tokens let Pano Scrobbler and other clients submit listens via <code class="chip">Authorization: Token td_…</code></p>

				{#if loading}
					<div style="display:flex;justify-content:center;padding:16px;"><div class="spin" style="width:18px;height:18px;border:2px solid var(--td-track);border-top-color:var(--td-accent);border-radius:50%;"></div></div>
				{:else}
					{#if tokens.length}
						<div style="display:flex;flex-direction:column;gap:8px;margin-bottom:16px;">
							{#each tokens as t (t.id)}
								<div style="display:flex;align-items:center;justify-content:space-between;gap:12px;flex-wrap:wrap;background:var(--td-surface2);border:1px solid var(--td-border);border-radius:14px;padding:12px 16px;">
									<div style="min-width:0;flex:1;">
										<div><span style="font-weight:600;font-size:14px;">{t.name}</span> <span style="font-size:10px;letter-spacing:.08em;text-transform:uppercase;color:var(--td-muted-3);margin-left:6px;">{t.scopes}</span></div>
										<div style="font-size:12px;color:var(--td-muted-2);margin-top:2px;">Created {formatDateTime(t.created_at)} · {t.last_used_at ? `Last used ${formatDateTime(t.last_used_at)}` : 'Never used'}</div>
									</div>
									<select class="input" style="width:auto;min-width:170px;font-size:12.5px;" value={t.default_chain_id ?? ''}
										onchange={(e) => setTokenChain(t, e.currentTarget.value)} aria-label="Default signal chain">
										<option value="">— no chain —</option>
										{#each chains as c}<option value={c.id}>{c.name}</option>{/each}
									</select>
									<label style="display:flex;align-items:center;gap:7px;font-size:12.5px;color:var(--td-muted);white-space:nowrap;" title="Some players send every scrobble as listen_type: import. Tick this if this client's listens should be forwarded on to Last.fm and ListenBrainz.">
										<input type="checkbox" checked={t.imports_are_live} onchange={(e) => setTokenLiveImports(t, e.currentTarget.checked)} style="width:16px;height:16px;accent-color:var(--td-accent);cursor:pointer;">
										Relay listens
									</label>
									<button class="btn btn-secondary" style="font-size:12.5px;" onclick={() => resetToken(t)}>Reset</button>
									<button class="btn btn-danger" style="font-size:12.5px;" onclick={() => revokeToken(t.id)}>Revoke</button>
								</div>
							{/each}
						</div>
						<p style="font-size:12px;color:var(--td-muted-2);margin:-6px 0 16px;">
							Changing a chain here takes effect immediately — the token itself doesn't change, so there's nothing to re-paste into the app.
							<strong>Reset</strong> is for a token you've lost: only its hash is stored, so it can't be shown again — it's re-issued instead, and the old one stops working.
							{#if !chains.length}<a href="/chains">Create a chain first →</a>{/if}
						</p>
					{/if}

					{#if createdToken}
						<div style="background:var(--td-panel);border-radius:16px;padding:16px;margin-bottom:16px;">
							<div style="font-size:10.5px;letter-spacing:.1em;text-transform:uppercase;color:#e0a06a;margin-bottom:8px;">Copy it now — it won't be shown again</div>
							<div style="display:flex;gap:8px;align-items:center;">
								<code style="flex:1;background:var(--td-panel2);color:#a9c48a;border-radius:10px;padding:10px 12px;font-size:13px;word-break:break-all;">{createdToken}</code>
								<button class="btn btn-primary" onclick={copyToken}>{tokenCopied ? '✓ Copied' : 'Copy'}</button>
							</div>
						</div>
					{/if}

					<div style="display:flex;gap:8px;flex-wrap:wrap;">
						<input class="input" style="flex:1;min-width:180px;" bind:value={newTokenName} placeholder="Token name (e.g. fooyin, Pano on Android)">
						{#if chains.length}
							<select class="input" style="width:auto;min-width:170px;" bind:value={newTokenChain} aria-label="Default signal chain for the new token">
								<option value="">— no chain —</option>
								{#each chains as c}<option value={String(c.id)}>{c.name}</option>{/each}
							</select>
						{/if}
						<label style="display:flex;align-items:center;gap:7px;font-size:13px;color:var(--td-muted);white-space:nowrap;">
							<input type="checkbox" bind:checked={newTokenRead} style="width:16px;height:16px;accent-color:var(--td-accent);cursor:pointer;">
							Allow reading
						</label>
						<label style="display:flex;align-items:center;gap:7px;font-size:13px;color:var(--td-muted);white-space:nowrap;">
							<input type="checkbox" bind:checked={newTokenWrite} style="width:16px;height:16px;accent-color:var(--td-accent);cursor:pointer;">
							Allow writing
						</label>
						<label style="display:flex;align-items:center;gap:7px;font-size:13px;color:var(--td-muted);white-space:nowrap;">
							<input type="checkbox" bind:checked={newTokenLiveImports} style="width:16px;height:16px;accent-color:var(--td-accent);cursor:pointer;">
							Relay listens
						</label>
						<button class="btn btn-primary" onclick={createToken} disabled={creating || !newTokenName.trim()}>{creating ? '…' : 'Create'}</button>
					</div>
					<p style="font-size:12px;color:var(--td-muted-2);margin:10px 0 0;">
						One token per app is the idea: give it a chain here and every listen it submits is attributed to that chain, with nothing to configure in the app itself.
						A listen that carries its own chain, or arrives through a mapped output, still wins.
						<br>
						<strong>Allow reading</strong> additionally lets the app list your chains, devices, gear and what's playing — so it can offer a chain picker instead of asking you to type a name. It can still only read your own data, and can't change anything.
						<br>
						<strong>Relay listens</strong> is for players that label every scrobble as an import — fooyin does, and so do others. Tapedeck stores those but doesn't pass them on, because an import normally means a chunk of old history and forwarding that would rewrite your Last.fm. Tick this and the client's listens are forwarded like any other, as long as they happened in the last day; anything older is still stored only, so a genuine backfill from the same app can't overwrite your history. Leave it off for anything importing your past.
						<br>
						<strong>Allow writing</strong> lets it edit and delete your listens, and save loves and liner notes. The two are separate grants and neither implies the other, so give an app only what it needs. Neither one reaches your sources, your forwarding connections, an export of your data, or anything under user management — those stay signed-in-browser only. If a device is lost, revoke its token here.
					</p>
					<p style="font-size:12px;color:var(--td-muted-2);margin:8px 0 0;">Writes and admin actions always require signing in here — a token can never do either.</p>
				{/if}
			</div>

			<div class="panel" style="border-radius:22px;padding:24px;margin-bottom:18px;">
				<h3 class="h-display" style="font-size:19px;margin-bottom:4px;">Pair a device</h3>
				<p style="font-size:13px;color:var(--td-muted);margin:0 0 14px;">
					For players with no browser — a DAP, a TV app, a headless box. It shows a code;
					type it here and it collects its own token. Codes last five minutes.
				</p>
				<div style="display:flex;gap:10px;align-items:center;flex-wrap:wrap;">
					<input class="input" bind:value={pairCode} placeholder="XXXX-XXXX"
						style="max-width:180px;text-transform:uppercase;letter-spacing:.1em;font-family:ui-monospace,monospace;"
						onkeydown={(e) => e.key === 'Enter' && lookupPairing()}>
					<button class="btn btn-secondary" onclick={lookupPairing} disabled={pairBusy || !pairCode.trim()}>
						Look up
					</button>
				</div>

				{#if pairInfo && !pairInfo.approved}
					<div style="margin-top:16px;padding:14px;border-radius:14px;background:var(--td-track);">
						<div style="font-size:14px;font-weight:600;margin-bottom:6px;">{pairInfo.client_name}</div>
						<div style="font-size:12.5px;color:var(--td-muted-2);margin-bottom:12px;">
							Will be able to submit listens{pairInfo.can_read ? ' and read your chains, devices, gear and what\'s playing' : ''}{pairInfo.can_write ? ', and change your own data — loves, notes, lyrics and cover art' : ''}.
							It can never reach your sources, connections or admin actions.
						</div>
						{#if pairInfo.started_by_other}
							<!-- Approving mints the token for you and hands it to whoever holds
							     the device, so another account's request is never approvable. -->
							<div style="font-size:12.5px;color:var(--td-bad-fg);">
								{pairInfo.started_by} started this pairing, so only {pairInfo.started_by} can approve it.
								Approving it here would give them access to your account.
							</div>
						{:else}
						<div style="font-size:12.5px;color:var(--td-muted-2);margin-bottom:12px;">
							Requested {pairInfo.started_secs_ago < 60 ? `${pairInfo.started_secs_ago}s` : `${Math.floor(pairInfo.started_secs_ago / 60)} min`} ago{pairInfo.started_by ? ' from your own session' : ''}.
							{#if !pairInfo.started_by}
								Only approve a code showing on a device in front of you — whoever holds that device gets this access to your account.
							{/if}
						</div>
						<div style="display:flex;gap:10px;align-items:center;flex-wrap:wrap;">
							{#if chains.length}
								<select class="input" style="width:auto;min-width:170px;" bind:value={pairChain} aria-label="Default signal chain for this device">
									<option value="">No default chain</option>
									{#each chains as c}<option value={String(c.id)}>{c.name}</option>{/each}
								</select>
							{/if}
							<button class="btn btn-primary" onclick={approvePairing} disabled={pairBusy}>
								{pairBusy ? '…' : 'Approve'}
							</button>
						</div>
						{/if}
					</div>
				{/if}
				{#if pairMsg}
					<p style="font-size:13px;color:var(--td-good-fg);margin:12px 0 0;">{pairMsg}</p>
				{/if}
			</div>

			<div class="panel" style="border-radius:22px;padding:24px;margin-bottom:18px;">
				<h3 class="h-display" style="font-size:19px;margin-bottom:4px;">Pano Scrobbler Setup</h3>
				<p style="font-size:13px;color:var(--td-muted);margin:0 0 16px;">Point every device at your instance in one step.</p>
				<ol style="margin:0;padding-left:22px;font-size:14px;color:var(--td-nav-fg);display:flex;flex-direction:column;gap:8px;">
					<li>Open Pano Scrobbler → Settings → Scrobble services</li>
					<li>Add a custom ListenBrainz server</li>
					<li>URL: <code class="chip">{origin}</code></li>
					<li>Token: one of your <code class="chip">td_…</code> tokens above</li>
				</ol>
			</div>
		{/if}

		{#if section === 'ai'}
			<div class="panel" style="border-radius:22px;padding:24px;margin-bottom:18px;">
				<h3 class="h-display" style="font-size:19px;margin-bottom:4px;">AI Connections</h3>
				<p style="font-size:13px;color:var(--td-muted);margin:0 0 4px;">
					Tapedeck speaks the Model Context Protocol, so a chatbot can read your listening and hand playlists back.
					Nothing reaches your data until you authorise it here.
				</p>
				<p style="font-size:12.5px;color:var(--td-muted-2);margin:0 0 16px;">
					Endpoint: <code class="chip">{mcpEndpoint}</code>
				</p>

				{#if mcpLoading}
					<div style="display:flex;justify-content:center;padding:16px;"><div class="spin" style="width:18px;height:18px;border:2px solid var(--td-track);border-top-color:var(--td-accent);border-radius:50%;"></div></div>
				{:else}
					{#if mcpConnections.length}
						<div style="display:flex;flex-direction:column;gap:8px;margin-bottom:16px;">
							{#each mcpConnections as c (c.id)}
								<div style="display:flex;align-items:center;justify-content:space-between;gap:12px;flex-wrap:wrap;background:var(--td-surface2);border:1px solid var(--td-border);border-radius:14px;padding:12px 16px;">
									<div style="min-width:0;flex:1;">
										<div>
											<span style="font-weight:600;font-size:14px;">{c.name}</span>
											{#if c.client_id}<span style="font-size:10px;letter-spacing:.08em;text-transform:uppercase;color:var(--td-muted-3);margin-left:6px;">via OAuth</span>{/if}
										</div>
										<div style="display:flex;gap:5px;flex-wrap:wrap;margin-top:5px;">
											{#each c.scopes.split(' ').filter(Boolean) as sc}
												<span class="chip" style="font-size:10.5px;">{sc}</span>
											{/each}
										</div>
										<div style="font-size:12px;color:var(--td-muted-2);margin-top:6px;">
											Added {formatDateTime(c.created_at)} ·
											{c.last_used_at ? `last used ${formatDateTime(c.last_used_at)}` : 'never used'} ·
											{c.calls} call{c.calls === 1 ? '' : 's'}
											{#if c.expires_at} · expires {formatDateTime(c.expires_at)}{/if}
										</div>
									</div>
									<button class="btn btn-secondary" style="font-size:12.5px;color:#b2622d;" onclick={() => revokeMcp(c)}>Revoke</button>
								</div>
							{/each}
						</div>
					{:else}
						<p style="font-size:13px;color:var(--td-muted-2);margin:0 0 16px;">No assistant is connected.</p>
					{/if}

					{#if createdMcpToken}
						<div style="background:var(--td-panel);border-radius:16px;padding:16px;margin-bottom:16px;">
							<div style="font-size:10.5px;letter-spacing:.1em;text-transform:uppercase;color:#e0a06a;margin-bottom:8px;">Copy it now — it won't be shown again</div>
							<div style="display:flex;gap:8px;align-items:center;">
								<code style="flex:1;background:var(--td-panel2);color:#a9c48a;border-radius:10px;padding:10px 12px;font-size:13px;word-break:break-all;">{createdMcpToken}</code>
								<button class="btn btn-primary" onclick={copyMcpToken}>{mcpCopied ? '✓ Copied' : 'Copy'}</button>
							</div>
							<p style="font-size:12px;color:var(--td-muted-2);margin:10px 0 0;">
								Point the client at <code class="chip">{mcpEndpoint}</code> and send it as
								<code class="chip">Authorization: Bearer …</code>
							</p>
						</div>
					{/if}

					<div style="border-top:1px solid var(--td-border);padding-top:16px;">
						<div style="font-size:10.5px;letter-spacing:.1em;text-transform:uppercase;color:var(--td-muted-3);margin-bottom:10px;">Connect a local client</div>
						<input class="input" style="width:100%;margin-bottom:12px;" bind:value={newMcpName} placeholder="What is it? (e.g. Claude Desktop, my agent)">
						<div style="display:flex;flex-direction:column;gap:7px;margin-bottom:14px;">
							{#each mcpScopeCatalogue as sc}
								<label style="display:flex;align-items:flex-start;gap:9px;font-size:13px;color:var(--td-nav-fg);cursor:pointer;">
									<input type="checkbox" checked={newMcpScopes.has(sc.scope)} onchange={() => toggleMcpScope(sc.scope)} style="width:16px;height:16px;margin-top:1px;accent-color:var(--td-accent);cursor:pointer;">
									<span>{sc.description}</span>
								</label>
							{/each}
						</div>
						<button class="btn btn-primary" disabled={!newMcpName.trim() || !newMcpScopes.size} onclick={createMcp}>Create connection</button>
						<p style="font-size:12px;color:var(--td-muted-2);margin:12px 0 0;">
							A hosted assistant (claude.ai and the like) connects through OAuth instead — give it the endpoint above and
							approve the request when it appears. Either way, every call is recorded below.
						</p>
					</div>
				{/if}
			</div>

			<div class="panel" style="border-radius:22px;padding:24px;margin-bottom:18px;">
				<div style="display:flex;align-items:center;justify-content:space-between;gap:12px;">
					<div>
						<h3 class="h-display" style="font-size:19px;margin-bottom:4px;">Activity</h3>
						<p style="font-size:13px;color:var(--td-muted);margin:0;">Every call an assistant has made, and how much came back.</p>
					</div>
					<button class="btn btn-secondary" onclick={loadMcpAudit}>{mcpAuditOpen ? 'Hide' : 'Show'}</button>
				</div>
				{#if mcpAuditOpen}
					{#if mcpAudit.length}
						<div class="tablewrap" style="margin-top:16px;overflow-x:auto;">
							<table style="width:100%;border-collapse:collapse;font-size:12.5px;">
								<thead>
									<tr style="text-align:left;color:var(--td-muted-3);font-size:10.5px;letter-spacing:.08em;text-transform:uppercase;">
										<th style="padding:6px 10px 6px 0;">When</th>
										<th style="padding:6px 10px;">Connection</th>
										<th style="padding:6px 10px;">Tool</th>
										<th style="padding:6px 10px;">Rows</th>
										<th style="padding:6px 0 6px 10px;">Time</th>
									</tr>
								</thead>
								<tbody>
									{#each mcpAudit as a (a.id)}
										<tr style="border-top:1px solid var(--td-border);">
											<td style="padding:7px 10px 7px 0;color:var(--td-muted-2);white-space:nowrap;">{formatDateTime(a.at)}</td>
											<td style="padding:7px 10px;">{a.connection_name ?? '—'}</td>
											<td style="padding:7px 10px;">
												<code class="chip" style="font-size:10.5px;">{a.tool ?? a.method}</code>
												{#if !a.ok}<span style="color:#b2622d;margin-left:6px;">failed</span>{/if}
											</td>
											<td style="padding:7px 10px;color:var(--td-muted-2);">{a.rows_returned ?? '—'}</td>
											<td style="padding:7px 0 7px 10px;color:var(--td-muted-2);white-space:nowrap;">{a.ms ?? '—'}ms</td>
										</tr>
									{/each}
								</tbody>
							</table>
						</div>
					{:else}
						<p style="font-size:13px;color:var(--td-muted-2);margin:16px 0 0;">Nothing yet.</p>
					{/if}
				{/if}
			</div>
		{/if}

		{#if section === 'data'}
			<div class="panel" style="border-radius:22px;padding:24px;margin-bottom:18px;">
				<h3 class="h-display" style="font-size:19px;margin-bottom:4px;">Data &amp; Backups</h3>
				<p style="font-size:13px;color:var(--td-muted);margin:0 0 16px;">{listenCount} listens recorded. Export a full backup or wipe the deck clean.</p>
				<div style="display:flex;gap:10px;flex-wrap:wrap;align-items:center;">
					<button class="btn btn-secondary" onclick={() => doExport('json')}>Export JSON</button>
					<button class="btn btn-secondary" onclick={() => doExport('csv')}>Export CSV</button>
					<button class="btn btn-secondary" onclick={doBackup}>Download DB backup</button>
					<span style="flex:1;"></span>
					<button class="btn btn-ghost" style="color:#b2622d;" onclick={() => (confirmClear = true)}>Clear history</button>
				</div>
				{#if exportMsg}
					<div style="margin-top:14px;display:inline-flex;align-items:center;gap:8px;font-size:13px;color:var(--td-good-fg);background:var(--td-good-bg);padding:7px 14px;border-radius:999px;">✓ {exportMsg}</div>
				{/if}
				{#if backupErr}
					<div role="alert" style="margin-top:14px;font-size:13px;color:var(--td-bad-fg);background:var(--td-bad-bg);padding:9px 14px;border-radius:12px;max-width:62ch;">{backupErr}</div>
				{/if}
				<div style="margin-top:18px;padding-top:16px;border-top:1px solid var(--td-border);">
					<DeleteLast ondeleted={(detail) => (listenCount = Math.max(0, listenCount - detail))} />
				</div>
			<p style="font-size:12px;color:var(--td-muted-2);margin:14px 0 0;">
					The DB backup contains every user's listens and their encrypted credentials — treat it
					like a password file. The encryption key is kept outside the database and is
					<em>not</em> in the backup, so a leaked copy alone won't hand over your tokens.
				</p>
			</div>

			<div class="panel" style="border-radius:22px;padding:24px;margin-bottom:18px;">
				<h3 class="h-display" style="font-size:19px;margin-bottom:4px;">Liner notes</h3>
				<p style="font-size:13px;color:var(--td-muted);margin:0 0 16px;">
					{noteCount} note{noteCount === 1 ? '' : 's'} written. Take them out as Markdown —
					for Obsidian, Logseq, or just a folder that still opens in ten years.
				</p>
				<div style="display:flex;gap:10px;flex-wrap:wrap;align-items:center;">
					<button class="btn btn-secondary" disabled={!noteCount} onclick={() => doNotesExport('zip')}>
						Export as a folder (.zip)
					</button>
					<button class="btn btn-secondary" disabled={!noteCount} onclick={() => doNotesExport('md')}>
						Export as one file (.md)
					</button>
				</div>
				<p style="font-size:12px;color:var(--td-muted-2);margin:14px 0 0;">
					One file per note, with YAML frontmatter carrying the artist, kind, MBID and dates.
					Your <code>[[track:…]]</code> references become ordinary
					<code>[[wikilinks]]</code> pointing at the matching file — Tapedeck's shortcode
					syntax and Obsidian's link syntax are the same brackets, so they have to be
					rewritten or every one of them would dangle. A reference that never resolved is
					left exactly as you wrote it.
				</p>
			</div>

			<!-- Listen imports live here, beside every other way in and out of
			     Tapedeck. The job runs server-side, so leaving the section does not
			     stop it; coming back re-attaches to the progress bar. -->
			<ImportPanel />

			<!-- The shelf. Its export used to live only on the shelf page and its
			     import did not exist at all — so "how do I get my collection out
			     and back" had two different answers in two different places. Every
			     way in and out of Tapedeck is here now. -->
			<div class="panel" style="border-radius:22px;padding:24px;margin-bottom:18px;">
				<h3 class="h-display" style="font-size:19px;margin-bottom:4px;">The shelf</h3>
				<p style="font-size:13px;color:var(--td-muted);margin:0 0 16px;">
					Your pressings, the sides you have played, the gear, and the scans you
					uploaded — as a zip.
				</p>
				<div style="display:flex;gap:10px;flex-wrap:wrap;align-items:center;">
					<a class="btn btn-secondary" href="/api/v1/physical/export">Export the shelf</a>
					<label class="btn btn-secondary" style="cursor:pointer;">
						{shelfImporting ? 'Importing…' : 'Import a shelf'}
						<input type="file" accept=".zip,application/zip" style="display:none;"
							disabled={shelfImporting} onchange={onShelfImport} />
					</label>
				</div>
				{#if shelfMsg}
					<p style="font-size:13px;color:var(--td-good-fg);background:var(--td-good-bg);padding:9px 14px;border-radius:12px;margin:14px 0 0;">
						{shelfMsg}
					</p>
				{/if}
				{#if shelfErr}
					<p style="font-size:13px;color:#b2622d;margin:14px 0 0;">{shelfErr}</p>
				{/if}
				<p style="font-size:12px;color:var(--td-muted-2);margin:14px 0 0;">
					An import brings back the <em>objects</em>. The listens those sides
					generated are not in a shelf export — they live in the database, so
					restore a backup for the history and the chain hours derived from it.
					Everything is matched before it is added, so importing the same archive
					twice changes nothing the second time.
				</p>
			</div>

			<!-- DVinyl has no API to sync against, so its collection export is
			     the way in. A preview first: this can be hundreds of records. -->
			<div class="panel" style="border-radius:22px;padding:24px;margin-bottom:18px;">
				<h3 class="h-display" style="font-size:19px;margin-bottom:4px;">From DVinyl</h3>
				<p style="font-size:13px;color:var(--td-muted);margin:0 0 16px;">
					Bring your records, tapes and discs over from a DVinyl collection. In DVinyl,
					open Settings → Backup and export the collection — the archive (.zip) carries
					the images you uploaded, the JSON does not.
				</p>
				{#if dvinylPreview}
					<p style="font-size:13px;margin:0 0 12px;">
						<strong>{dvinylPreview.collection}</strong>{#if dvinylPreview.dvinyl_version}<span
								style="color:var(--td-muted);">{` · DVinyl ${dvinylPreview.dvinyl_version}`}</span>{/if}:
						{dvinylSummary(dvinylPreview)}.
					</p>
					<div style="display:flex;gap:10px;flex-wrap:wrap;align-items:center;">
						<button class="btn btn-primary" disabled={dvinylBusy || (!dvinylPreview.releases && !dvinylPreview.wants)}
							onclick={runDvinylImport}>
							{dvinylBusy ? 'Importing…' : 'Import'}
						</button>
						<button class="btn btn-secondary" disabled={dvinylBusy} onclick={cancelDvinyl}>Cancel</button>
					</div>
				{:else}
					<label class="btn btn-secondary" style="cursor:pointer;">
						{dvinylBusy ? 'Reading…' : 'Choose a DVinyl export'}
						<input type="file" accept=".zip,.json,application/zip,application/json" style="display:none;"
							disabled={dvinylBusy} onchange={onDvinylChosen} />
					</label>
				{/if}
				{#if dvinylMsg}
					<p style="font-size:13px;color:var(--td-good-fg);background:var(--td-good-bg);padding:9px 14px;border-radius:12px;margin:14px 0 0;">
						{dvinylMsg}
					</p>
				{/if}
				{#if dvinylErr}
					<p style="font-size:13px;color:var(--td-bad-fg);margin:14px 0 0;">{dvinylErr}</p>
				{/if}
				<p style="font-size:12px;color:var(--td-muted-2);margin:14px 0 0;">
					Side letters, label, catalogue number, country, edition and where each record
					lives come across; your comments, sleeve condition and own fields go into its
					note. The wishlist goes into the <a href="/crate">Crate</a>. Digital releases,
					books and films are left out, and so are DVinyl's lists and market value. Matched
					before anything is added, so importing twice changes nothing.
				</p>
			</div>
		{/if}

		{#if section === 'sanitiser'}
			<div class="panel" style="border-radius:22px;padding:24px;margin-bottom:18px;">
				<h3 class="h-display" style="font-size:19px;margin-bottom:4px;">Artist credits</h3>
				<p style="font-size:13px;color:var(--td-muted);margin:0;max-width:64ch;">
					Everyone credited on a listen is counted on their own. These decide only who it
					leads with.
				</p>
				<div class="row">
					<div class="row-main">
						<div class="row-title">Classical records lead with</div>
						<div class="row-sub">
							MusicBrainz credits a recording to its performers and names the composer on the
							work. When your library names the composer too, both are credited and counted.
							Changing it re-files those listens in the background.
						</div>
					</div>
					<div style="display:flex;gap:8px;align-items:center;">
						{#if creditSaved}<span style="color:var(--td-good-fg);">✓</span>{/if}
						<div style="display:flex;background:var(--td-sidebar);border-radius:999px;padding:4px;gap:2px;">
							<button class="seg-btn" class:on={creditPrimary === 'performer'}
								onclick={() => { if (creditPrimary !== 'performer') { creditPrimary = 'performer'; saveCreditPrimary(); } }}>The performer</button>
							<button class="seg-btn" class:on={creditPrimary === 'composer'}
								onclick={() => { if (creditPrimary !== 'composer') { creditPrimary = 'composer'; saveCreditPrimary(); } }}>The composer</button>
						</div>
					</div>
				</div>
				<div class="row">
					<div class="row-main">
						<div class="row-title">Artists with several names show</div>
						<div class="row-sub">
							For an artist MusicBrainz knows by more than one name — 王羽佳 and Yuja Wang. The
							English name is MusicBrainz's own, or else the name you played most. Changing it
							re-files those credits in the background.
						</div>
					</div>
					<div style="display:flex;gap:8px;align-items:center;">
						{#if namesSaved}<span style="color:var(--td-good-fg);">✓</span>{/if}
						<div style="display:flex;background:var(--td-sidebar);border-radius:999px;padding:4px;gap:2px;">
							<button class="seg-btn" class:on={artistNames === 'english'}
								onclick={() => { if (artistNames !== 'english') { artistNames = 'english'; saveArtistNames(); } }}>The English name</button>
							<button class="seg-btn" class:on={artistNames === 'original'}
								onclick={() => { if (artistNames !== 'original') { artistNames = 'original'; saveArtistNames(); } }}>The original</button>
						</div>
					</div>
				</div>
			</div>
			<ArtistAliases />
			<ListenPreprocessing />
			<MatchFixes />
			{#if spotifyDupes?.copies || dupesMsg}
				<div class="panel" style="border-radius:22px;padding:24px;margin-bottom:18px;">
					<h3 class="h-display" style="font-size:19px;margin-bottom:4px;">Spotify plays counted twice</h3>
					<p style="font-size:13px;color:var(--td-muted);margin:0 0 16px;">
						Your Spotify history came in twice: once from Spotify's own export, and again inside a
						ListenBrainz archive whose listens ListenBrainz had imported from that same export.
						ListenBrainz dated each play by when it ended, so the two copies never matched up.
						Removing the copies keeps every Spotify play, and anything a copy knew that the play
						didn't — the recording, the release, the cover — is kept on the play.
					</p>
					{#if spotifyDupes?.copies}
						<div class="san-bar">
							<span style="font-weight:600;font-size:14px;">
								{spotifyDupes.copies.toLocaleString()} duplicate listen{spotifyDupes.copies === 1 ? '' : 's'}
							</span>
							<span style="font-size:12.5px;color:var(--td-muted-2);">
								{spotifyDupes.by_year.map((y) => `${y.year}: ${y.copies.toLocaleString()}`).join(' · ')}
							</span>
						</div>
						{#if spotifyDupes.of_skips}
							<p style="font-size:12.5px;color:var(--td-muted-2);margin:10px 0 0;">
								{spotifyDupes.of_skips.toLocaleString()} of them are copies of plays Spotify recorded as skips,
								so they were counting a skip as a listen.
							</p>
						{/if}
						<div class="san-group">The first few</div>
						{#each spotifyDupes.sample.slice(0, 8) as d (d.copy_id)}
							<div class="san-row" style="cursor:default;">
								<span style="flex:1;min-width:0;">
									<span class="san-name">{d.title}</span>
									<span class="san-sub">
										{d.artist} · played {formatDateTime(d.kept_at)}{#if d.kept_is_skip} (a skip){/if},
										copy dated {formatDuration(d.copy_at - d.kept_at)} later
									</span>
								</span>
							</div>
						{/each}
						<button class="btn btn-primary" style="margin-top:16px;" onclick={removeSpotifyDupes}
							disabled={removingDupes}>
							{removingDupes ? 'Removing…' : `Remove ${spotifyDupes.copies.toLocaleString()} duplicate${spotifyDupes.copies === 1 ? '' : 's'}`}
						</button>
					{/if}
					{#if dupesMsg}
						<p style="font-size:13px;color:var(--td-good-fg);margin:12px 0 0;">{dupesMsg}</p>
					{/if}
				</div>
			{/if}
			<div class="panel" style="border-radius:22px;padding:24px;margin-bottom:18px;">
				<h3 class="h-display" style="font-size:19px;margin-bottom:4px;">Metadata Sanitiser</h3>
				<p style="font-size:13px;color:var(--td-muted);margin:0 0 16px;">
					Scrobble clients tag each track on its own, so one song from an album routinely arrives
					carrying a compilation's release — wrong cover, and it drops out of the album's stats.
					This finds those and puts them back on the release the rest of the album agrees on.
				</p>

				{#if sanitize}
					{@const total = sanitize.mixed_albums.length + sanitize.featured_artists.length + sanitize.artist_variants.length + sanitize.split_attributions.reduce((n, sp) => n + sp.folding.length, 0) + sanitize.joined_credits.filter((j) => j.names.length).length}
					{#if total || sanitize.joined_credits.length}
						<div class="san-bar">
							<span style="font-weight:600;font-size:14px;">{pickedCount} of {total} on these pages selected</span>
							<span style="flex:1;"></span>
							<button class="btn btn-ghost" style="font-size:12.5px;" onclick={() => selectAll(true)}>Select all on these pages</button>
							<button class="btn btn-ghost" style="font-size:12.5px;" onclick={() => selectAll(false)}>None</button>
						</div>

						{#if sanitize.mixed_albums.length}
							<div class="san-group">Albums on more than one release</div>
							{#each sanitize.mixed_albums as a (albumKey(a))}
								{@const key = albumKey(a)}
								{@const chosen = albumChoice[key]}
								{@const chosenPlays = a.candidates.find((c) => c.mbid === chosen)?.plays ?? 0}
								{@const weak = chosenPlays * 2 <= a.plays}
								<label class="san-row" class:on={pickedAlbums.has(key)}>
									<input type="checkbox" checked={pickedAlbums.has(key)}
										onchange={() => (pickedAlbums = toggle(pickedAlbums, key))}>
									<span style="flex:1;min-width:0;">
										<span class="san-name">{a.album}</span>
										<span class="san-sub">
											{a.artist} · {a.plays} plays across {a.variants} releases{#if a.untagged}, {a.untagged} with none{/if}
										</span>
										<span class="san-controls">
											<select class="input san-select" value={chosen ?? ''}
												onchange={(e) => (albumChoice = { ...albumChoice, [key]: e.currentTarget.value })}
												aria-label="Release to unify onto">
												{#each a.candidates as c}
													<option value={c.mbid}>{c.mbid.slice(0, 8)}… — {c.plays} play{c.plays === 1 ? '' : 's'}</option>
												{/each}
											</select>
											{#if weak}
												<span class="san-warn" title="No release has a clear majority — worth checking on MusicBrainz first">
													weak majority
												</span>
											{/if}
											{#if chosen}
												<a class="san-link" href={`https://musicbrainz.org/release/${chosen}`} target="_blank" rel="noopener noreferrer">check →</a>
											{/if}
											<button class="btn btn-ghost" style="font-size:12.5px;" aria-expanded={!!sanFixing[key]}
												onclick={(e) => { e.preventDefault(); sanFixing = { ...sanFixing, [key]: !sanFixing[key] }; }}>
												Fix IDs
											</button>
										</span>
									</span>
								</label>
								{#if sanFixing[key]}
									<div style="padding:0 12px 12px 40px;">
										<FixIds artist={a.artist} album={a.album} onapplied={loadSanitize} />
									</div>
								{/if}
							{/each}
							<SanitiseSection name="Albums on more than one release" picked={pickedAlbums.size} busy={sanitizing}
								onall={() => selectGroup('mixed_albums', true)} onnone={() => selectGroup('mixed_albums', false)} onapply={() => runSanitize('mixed_albums')} />
							<GroupPager page={sanPage('mixed_albums')} from={sanFrom('mixed_albums')} shown={sanitize.mixed_albums.length}
								canBack={!!sanTrail['mixed_albums']?.length}
								onnext={(detail) => sanGo('mixed_albums', detail)} onprev={() => sanGo('mixed_albums', sanTrail['mixed_albums']?.at(-1), true)} />
						{/if}

						{#if sanitize.featured_artists.length}
							<div class="san-group">Featured credits splitting an artist</div>
							{#each sanitize.featured_artists as a (a.artist)}
								<label class="san-row" class:on={pickedCredits.has(a.artist)}>
									<input type="checkbox" checked={pickedCredits.has(a.artist)}
										onchange={() => (pickedCredits = toggle(pickedCredits, a.artist))}>
									<span style="flex:1;min-width:0;">
										<span class="san-name">{a.artist}</span>
										<span class="san-sub">→ {a.primary} · {a.plays} play{a.plays === 1 ? '' : 's'} · full credit is kept</span>
									</span>
								</label>
							{/each}
							<SanitiseSection name="Featured credits splitting an artist" picked={pickedCredits.size} busy={sanitizing}
								onall={() => selectGroup('featured_artists', true)} onnone={() => selectGroup('featured_artists', false)} onapply={() => runSanitize('featured_artists')} />
							<GroupPager page={sanPage('featured_artists')} from={sanFrom('featured_artists')} shown={sanitize.featured_artists.length}
								canBack={!!sanTrail['featured_artists']?.length}
								onnext={(detail) => sanGo('featured_artists', detail)} onprev={() => sanGo('featured_artists', sanTrail['featured_artists']?.at(-1), true)} />
						{/if}

						{#if sanitize.artist_variants.length}
							<div class="san-group">One artist spelled several ways</div>
							<p style="font-size:12.5px;color:var(--td-muted);margin:0 0 10px;">
								Everywhere a listen names the artist, the most played spelling
								replaces the others. What it was called is kept with the listen, but
								there is <strong>no undo</strong>. The ones marked
								<em>counts split</em> are the ones that
								matter: those spellings are separate artists to every chart. The
								rest only display inconsistently, since every counting query already
								lowercases.
							</p>
							{#each sanitize.artist_variants as v}
								{#each v.variants as x}
									{@const key = variantKey(x[0], v.primary)}
									<label class="san-row" class:on={pickedVariants.has(key)}>
										<input type="checkbox" checked={pickedVariants.has(key)}
											onchange={() => (pickedVariants = toggle(pickedVariants, key))}>
										<span style="flex:1;min-width:0;">
											<span class="san-name">{x[0]}</span>
											<span class="san-sub">
												→ {v.primary} · {x[1]} play{x[1] === 1 ? '' : 's'} moved to the spelling with {v.primary_plays}
												{#if v.case_only}
													· <span style="color:var(--td-muted-3);">capitalisation only — counts are already correct</span>
												{:else}
													· <span style="color:#b2622d;font-weight:600;">counts split</span>
												{/if}
											</span>
										</span>
									</label>
								{/each}
							{/each}
							<SanitiseSection name="One artist spelled several ways" picked={pickedVariants.size} busy={sanitizing}
								onall={() => selectGroup('artist_variants', true)} onnone={() => selectGroup('artist_variants', false)} onapply={() => runSanitize('artist_variants')} />
							<GroupPager page={sanPage('artist_variants')} from={sanFrom('artist_variants')} shown={sanitize.artist_variants.length}
								canBack={!!sanTrail['artist_variants']?.length}
								onnext={(detail) => sanGo('artist_variants', detail)} onprev={() => sanGo('artist_variants', sanTrail['artist_variants']?.at(-1), true)} />
						{/if}

						{#if sanitize.split_attributions.length}
							<div class="san-group">One track credited two ways on the same record</div>
							<p style="font-size:12.5px;color:var(--td-muted);margin:0 0 10px;">
								A film soundtrack is filed under its music director while each track is
								tagged with its singers, so the same song ends up split between them —
								halving its plays and resolving to two different MusicBrainz recordings.
								The record's own artist wins; every folded name is kept in the credit.
							</p>
							{#each sanitize.split_attributions as sp}
								{#each sp.folding as f}
									{@const key = splitKey(sp.title, sp.album, f[0])}
									<label class="san-row" class:on={pickedSplits.has(key)}>
										<input type="checkbox" checked={pickedSplits.has(key)}
											onchange={() => (pickedSplits = toggle(pickedSplits, key))}>
										<span style="flex:1;min-width:0;">
											<span class="san-name">{f[0]}</span>
											<span class="san-sub">
												→ {sp.primary} · {f[1]} play{f[1] === 1 ? '' : 's'} on “{sp.title}”
												({sp.album})
												{#if sp.primary_album_tracks >= 3}
													· credited on {sp.primary_album_tracks} tracks of this record
												{:else}
													· <span style="color:#b2622d;">weak — only on {sp.primary_album_tracks} track{sp.primary_album_tracks === 1 ? '' : 's'} of this record</span>
												{/if}
											</span>
										</span>
									</label>
								{/each}
							{/each}
							<SanitiseSection name="One track credited two ways on the same record" picked={pickedSplits.size} busy={sanitizing}
								onall={() => selectGroup('split_attributions', true)} onnone={() => selectGroup('split_attributions', false)} onapply={() => runSanitize('split_attributions')} />
							<GroupPager page={sanPage('split_attributions')} from={sanFrom('split_attributions')} shown={sanitize.split_attributions.length}
								canBack={!!sanTrail['split_attributions']?.length}
								onnext={(detail) => sanGo('split_attributions', detail)} onprev={() => sanGo('split_attributions', sanTrail['split_attributions']?.at(-1), true)} />
						{/if}

						{#if sanitize.joined_credits.some((j) => j.names.length)}
							<div class="san-group">Several artists stored as one</div>
							<p style="font-size:12.5px;color:var(--td-muted);margin:0 0 10px;">
								Older listens kept a joined name like “A, B” as if it were one artist, so it
								shows up in history, search and the charts as somebody who doesn't exist.
								Splitting files the listen under the first name and credits everyone. The
								original string is kept, and listens not yet sent to Last.fm still go out as
								it — but there is <strong>no undo</strong>, and loves or liner notes made
								under the joined name stay with it.
							</p>
							{#each sanitize.joined_credits.filter((j) => j.names.length) as j (joinedKey(j))}
								{@const key = joinedKey(j)}
								<label class="san-row" class:on={pickedJoined.has(key)}>
									<input type="checkbox" checked={pickedJoined.has(key)}
										onchange={() => (pickedJoined = toggle(pickedJoined, key))}>
									<span style="flex:1;min-width:0;">
										<span class="san-name">{j.credit && j.artist === j.names[0] ? j.credit : j.artist}</span>
										<span class="san-sub">
											→ {j.names.join(' + ')} · {j.plays} play{j.plays === 1 ? '' : 's'} · filed under {j.names[0]}
										</span>
									</span>
								</label>
							{/each}
						{/if}

						{#if sanitize.joined_credits.some((j) => !j.names.length)}
							{@const hands = sanitize.joined_credits.filter((j) => !j.names.length)}
							<details style="margin-top:14px;">
								<summary class="san-group" style="cursor:pointer;">
									Might be several artists — split by hand ({hands.length})
								</summary>
								<p style="font-size:12.5px;color:var(--td-muted);margin:6px 0 10px;">
									These contain a comma, “&amp;”, “x” or “and”, which are also part of real
									names — “Simon &amp; Garfunkel” is one artist — so nothing is proposed.
									Edit the names (separated by <code>;</code>) and tick only the ones that
									really are several people. Every name has to appear in the original.
									A row “filed under” someone was split before, but one part of it still
									holds several names; its split has to name everyone in the credit.
								</p>
								{#each hands as j (joinedKey(j))}
									{@const key = joinedKey(j)}
									{@const handNames = parseSplit(handSplit[key] ?? '')}
									<label class="san-row" class:on={pickedJoined.has(key)}>
										<input type="checkbox" checked={pickedJoined.has(key)}
											disabled={handNames.length < 2}
											onchange={() => (pickedJoined = toggle(pickedJoined, key))}>
										<span style="flex:1;min-width:0;">
											<span class="san-name">{handSubject(j)}</span>
											<span class="san-sub">
												{j.plays} play{j.plays === 1 ? '' : 's'}{j.credit ? ` · filed under ${j.artist}` : ''}
											</span>
											<span class="san-controls">
												<input class="input san-select" style="min-width:16rem;"
													value={handSplit[key] ?? ''}
													aria-label={`Artists in ${handSubject(j)}, separated by semicolons`}
													oninput={(e) => (handSplit = { ...handSplit, [key]: e.currentTarget.value })}>
												{#if handNames.length >= 2}
													<span class="san-sub" style="margin:0;">→ {handNames.join(' + ')}</span>
												{/if}
											</span>
										</span>
									</label>
								{/each}
							</details>
						{/if}

						{#if sanitize.joined_credits.length}
							<SanitiseSection name="Several artists stored as one" picked={pickedJoined.size} busy={sanitizing}
								onall={() => selectGroup('joined_credits', true)} onnone={() => selectGroup('joined_credits', false)} onapply={() => runSanitize('joined_credits')} />
						{/if}
						<GroupPager page={sanPage('joined_credits')} from={sanFrom('joined_credits')} shown={sanitize.joined_credits.length}
								canBack={!!sanTrail['joined_credits']?.length}
								onnext={(detail) => sanGo('joined_credits', detail)} onprev={() => sanGo('joined_credits', sanTrail['joined_credits']?.at(-1), true)} />
						<button class="btn btn-primary" style="margin-top:16px;" onclick={() => runSanitize()}
							disabled={sanitizing || !pickedCount}>
							{sanitizing ? 'Sanitising…' : `Apply ${pickedCount} change${pickedCount === 1 ? '' : 's'} on these pages`}
						</button>
					{:else}
						<p style="font-size:14px;color:var(--td-muted);margin:0;">Nothing to fix — every album agrees with itself.</p>
					{/if}
				{:else}
					<p style="font-size:14px;color:var(--td-muted);margin:0;">Checking…</p>
				{/if}
				{#if sanitizeMsg}
					<p style="font-size:13px;color:var(--td-good-fg);margin:12px 0 0;">{sanitizeMsg}</p>
				{/if}
			</div>
		{/if}

		{#if section === 'maintenance'}
			<div class="panel" style="border-radius:22px;padding:24px;margin-bottom:18px;">
				<h3 class="h-display" style="font-size:19px;margin-bottom:4px;">Listening Sessions</h3>
				<p style="font-size:13px;color:var(--td-muted);margin:0 0 16px;max-width:66ch;">
					Listens are grouped into sessions as they arrive: a silence longer than the gap below
					starts a new one, and so does switching to another device. A change here regroups
					your whole history in the background. Sessions you merged, split, named or wrote
					about keep that.
				</p>
				<div style="display:flex;align-items:center;gap:12px;flex-wrap:wrap;">
					<label style="font-size:13px;color:var(--td-muted);display:flex;align-items:center;gap:8px;">
						New session after
						<input class="input" type="number" min="5" max="240" step="1" bind:value={gapMinutes}
							oninput={gapChanged} style="width:80px;" aria-label="Session gap in minutes">
						minutes of silence
					</label>
					<button class="btn btn-secondary" onclick={saveGap}
						disabled={savingGap || !gapValid || gapMinutes === savedGapMinutes}>
						{savingGap ? 'Saving…' : 'Save'}
					</button>
				</div>
				{#if !gapValid}
					<p style="font-size:12px;color:var(--td-bad-fg);margin:8px 0 0;">A whole number of minutes from 5 to 240.</p>
				{/if}

				{#if gapPreviewError}
					<p style="font-size:13px;color:var(--td-bad-fg);margin:14px 0 0;">Could not preview: {gapPreviewError}</p>
				{:else if gapPreview}
					<div class="gap-preview" class:gap-stale={gapPreviewing}>
						<div class="gap-shapes">
							{#each [gapPreview.current, gapPreview.preview] as shape, i}
								{#if i === 0 || shape.gap_seconds !== gapPreview.current.gap_seconds}
									<div class="gap-shape">
										<div class="gap-shape-label">{i === 0 ? 'Now' : 'With'} · {pause(shape.gap_seconds)}</div>
										<div class="gap-shape-big">{shape.sessions.toLocaleString()} sessions</div>
										<div class="gap-shape-small">
											median {shape.median_listens} listens · longest {shape.longest_listens}
										</div>
										<div class="gap-shape-small">
											{shape.fragile_breaks.toLocaleString()} breaks within 5 min of the line
										</div>
									</div>
								{/if}
							{/each}
						</div>

						<p class="gap-verdict">{gapPreview.verdict}</p>
						{#if gapPreview.suggestion && Math.round(gapPreview.suggestion.gap_seconds / 60) !== gapMinutes}
							<button class="btn btn-ghost" style="font-size:13px;" onclick={useSuggestion}>
								Try {Math.round(gapPreview.suggestion.gap_seconds / 60)} minutes
							</button>
						{/if}

						{#if gapPreview.preview.gap_seconds !== gapPreview.current.gap_seconds}
							{#if gapPreview.changes.length}
								<h4 class="gap-h">
									In the last 90 days: {gapPreview.changes_recent} change{gapPreview.changes_recent === 1 ? '' : 's'}{gapPreview.changes_recent > gapPreview.changes.length ? ', the newest:' : ''}
								</h4>
								<ul class="gap-changes">
									{#each gapPreview.changes as c}
										<li>
											<span class="gap-kind" class:gap-split={c.kind === 'split'}>{c.kind === 'split' ? 'Splits' : 'Joins'}</span>
											<span class="gap-when">{formatDateTime(c.after.at)}</span>
											after a {pause(c.pause_seconds)} pause:
											<em>{c.before.title}</em> → <em>{c.after.title}</em>
											<span class="gap-when">({c.listens} listens{c.named ? ` · “${c.named}”` : ''})</span>
										</li>
									{/each}
								</ul>
							{:else}
								<p class="gap-shape-small" style="margin-top:12px;">Nothing in the last 90 days would change.</p>
							{/if}
							{#if gapPreview.named.length}
								<p class="gap-shape-small" style="margin-top:10px;">
									Named sessions this touches: {gapPreview.named.slice(0, 6).join(', ')}{gapPreview.named.length > 6 ? ` and ${gapPreview.named.length - 6} more` : ''}.
									They keep their names; two named sessions are never folded into one unless you merge them.
								</p>
							{/if}
						{/if}
					</div>
				{/if}
				{#if sessionMsg}
					<p style="font-size:13px;color:var(--td-good-fg);margin:12px 0 0;">{sessionMsg}</p>
				{/if}
			</div>

			<div class="panel" style="border-radius:22px;padding:24px;margin-bottom:18px;">
				<h3 class="h-display" style="font-size:19px;margin-bottom:4px;">Session statistics</h3>
				<p style="font-size:13px;color:var(--td-muted);margin:0 0 16px;max-width:66ch;">
					Each session is compared with all your listening before it and with a recent window.
					Its page leads with up to five headlines; pin the kinds you want first, hide the ones
					you don't care for.
				</p>
				<div style="display:flex;align-items:center;gap:12px;flex-wrap:wrap;margin-bottom:18px;">
					<label style="font-size:13px;color:var(--td-muted);display:flex;align-items:center;gap:8px;">
						"Lately" means the last
						<input class="input" type="number" min="7" max="365" step="1" bind:value={baselineDays}
							style="width:80px;" aria-label="Recent window in days">
						days
					</label>
					<button class="btn btn-secondary" onclick={saveBaseline} aria-label="Save the recent window"
						disabled={!baselineValid || baselineDays === savedBaselineDays}>Save</button>
				</div>
				{#if !baselineValid}
					<p style="font-size:12px;color:var(--td-bad-fg);margin:-10px 0 12px;">A whole number of days from 7 to 365.</p>
				{/if}
				<label style="font-size:13px;color:var(--td-muted);display:flex;align-items:flex-start;gap:8px;margin:0 0 18px;max-width:66ch;">
					<input type="checkbox" bind:checked={keepJoint} onchange={saveKeepJoint} style="margin-top:3px;">
					<span>Count Shared Spool listens in what later sessions are compared with. Off, a friend's
						picks in a Spool don't change what "usual" means for you.</span>
				</label>
				<div class="hl-list">
					{#each HEADLINES as h}
						<div class="hl-row" class:hl-hidden={hidden.includes(h.id)}>
							<span class="hl-text">{h.text}{#if pinned.includes(h.id)} <span class="hl-tag">pinned {pinned.indexOf(h.id) + 1}</span>{/if}</span>
							<button class="btn btn-ghost hl-btn" aria-pressed={pinned.includes(h.id)} onclick={() => togglePin(h.id)}>
								{pinned.includes(h.id) ? 'Unpin' : 'Pin'}
							</button>
							<button class="btn btn-ghost hl-btn" aria-pressed={hidden.includes(h.id)} onclick={() => toggleHide(h.id)}>
								{hidden.includes(h.id) ? 'Show' : 'Hide'}
							</button>
						</div>
					{/each}
				</div>
				{#if statsMsg}
					<p style="font-size:13px;color:{statsMsg.startsWith('Failed') ? 'var(--td-bad-fg)' : 'var(--td-good-fg)'};margin:12px 0 0;">{statsMsg}</p>
				{/if}
			</div>

			<!-- #162: the score is delivery, medium first. Vinyl and cassette
			     have no digital delivery to grade, so they stay out of the
			     averages unless the listener counts them in. -->
			<div class="panel" style="border-radius:22px;padding:24px;margin-bottom:18px;">
				<h3 class="h-display" style="font-size:19px;margin-bottom:4px;">Audio quality</h3>
				<p style="font-size:13px;color:var(--td-muted);margin:0 0 16px;max-width:66ch;">
					A listen's score is how faithfully it reached you: 100 for lossless at any resolution,
					less for lossy codecs, with Bluetooth and server transcodes counted as the weakest link.
					A concert is never scored. Records and tapes have their own <strong>Analog</strong>
					bucket in the Fidelity Mix, and stay out of the averages unless you count them in.
				</p>
				<label style="font-size:13px;color:var(--td-muted);display:flex;align-items:flex-start;gap:8px;margin:0 0 14px;max-width:66ch;">
					<input type="checkbox" bind:checked={countAnalog} onchange={saveScoring} style="margin-top:3px;">
					<span>Count vinyl and cassette listens in the averages, at the scores below.</span>
				</label>
				{#if countAnalog}
					<div style="display:flex;gap:18px;flex-wrap:wrap;align-items:center;">
						<label style="font-size:13px;color:var(--td-muted);display:flex;align-items:center;gap:8px;">
							Vinyl
							<select class="input" style="width:90px;" bind:value={vinylW} onchange={saveScoring} aria-label="Vinyl score">
								{#each [1, 0.95, 0.9, 0.85, 0.8, 0.75, 0.7, 0.6, 0.5] as w}
									<option value={w}>{Math.round(w * 100)}</option>
								{/each}
							</select>
						</label>
						<label style="font-size:13px;color:var(--td-muted);display:flex;align-items:center;gap:8px;">
							Cassette
							<select class="input" style="width:90px;" bind:value={cassetteW} onchange={saveScoring} aria-label="Cassette score">
								{#each [1, 0.95, 0.9, 0.85, 0.8, 0.75, 0.7, 0.6, 0.5] as w}
									<option value={w}>{Math.round(w * 100)}</option>
								{/each}
							</select>
						</label>
					</div>
				{/if}
				{#if scoringMsg}
					<p style="font-size:13px;color:{scoringMsg.startsWith('Failed') ? 'var(--td-bad-fg)' : 'var(--td-good-fg)'};margin:12px 0 0;">{scoringMsg}</p>
				{/if}
			</div>

			<CustomScoring {isAdmin} />

			<!-- Above Album Art on purpose: this is the pass the others key off.
			     The ISRC, work-language and release-year lookups all need a
			     recording MBID, and an imported listen never had one. -->
			<div class="panel" style="border-radius:22px;padding:24px;margin-bottom:18px;">
				<h3 class="h-display" style="font-size:19px;margin-bottom:4px;">MusicBrainz Recordings</h3>
				<p style="font-size:13px;color:var(--td-muted);margin:0 0 16px;max-width:66ch;">
					Identifying a listen's <em>recording</em> is what unlocks the rest — its ISRC, the
					language it is sung in, its release year. Listens that arrived from a scrobble
					client got one on the way out; <strong>imported listens never did</strong>, so on a
					history that came from an export most of it is unidentified until this runs.
				</p>
				{#if mbidStatus}
					<div style="display:flex;align-items:center;gap:12px;flex-wrap:wrap;">
						<div style="flex:1;min-width:180px;">
							<div style="height:8px;border-radius:999px;background:var(--td-track);overflow:hidden;">
								<div style="height:100%;width:{mbidStatus.total ? (mbidStatus.resolved / mbidStatus.total) * 100 : 0}%;background:linear-gradient(90deg,var(--td-accent-2),var(--td-accent));border-radius:999px;transition:width .4s;"></div>
							</div>
							<div style="font-size:12.5px;color:var(--td-muted-2);margin-top:6px;">
								{mbidStatus.resolved} / {mbidStatus.total} listens identified
								<!-- Said plainly, because otherwise a bar that stops short
								     looks like a stall rather than an answer. -->
								{#if mbidStatus.unmatched_tracks > 0}
									· {mbidStatus.unmatched_tracks} track{mbidStatus.unmatched_tracks === 1 ? '' : 's'}
									MusicBrainz doesn't have
								{/if}
							</div>
						</div>
						{#if isAdmin}
							<button class="btn btn-secondary" onclick={runMbidBackfill} disabled={fetchingMbids || mbidStatus.pending === 0}>
								{fetchingMbids ? 'Identifying…' : mbidStatus.pending === 0 ? 'All identified' : 'Identify the rest'}
							</button>
						{/if}
					</div>
					{#if fetchingMbids}
						<p style="font-size:12px;color:var(--td-muted-3);margin:10px 0 0;">
							One rate-limited lookup per track, so a large history takes hours rather than
							minutes. You can leave this page — it keeps going.
						</p>
					{/if}
				{:else}
					<p style="font-size:13px;color:var(--td-muted-3);margin:0;">No status available.</p>
				{/if}
			</div>

			<div class="panel" style="border-radius:22px;padding:24px;margin-bottom:18px;">
				<h3 class="h-display" style="font-size:19px;margin-bottom:4px;">Album Art</h3>
				<p style="font-size:13px;color:var(--td-muted);margin:0 0 16px;">
					Art is resolved in order: your own library (free and exact), then Deezer, then the Cover
					Art Archive. It runs in the background — this fills the backlog now.
				</p>
				{#if artStatus}
					<div style="display:flex;align-items:center;gap:12px;flex-wrap:wrap;">
						<div style="flex:1;min-width:180px;">
							<div style="height:8px;border-radius:999px;background:var(--td-track);overflow:hidden;">
								<div style="height:100%;width:{artStatus.total ? (artStatus.resolved / artStatus.total) * 100 : 0}%;background:linear-gradient(90deg,var(--td-accent-2),var(--td-accent));border-radius:999px;transition:width .4s;"></div>
							</div>
							<div style="font-size:12.5px;color:var(--td-muted-2);margin-top:6px;">
								{artStatus.resolved} / {artStatus.total} listens have artwork{#if artStatus.none_found}
									· {artStatus.none_found} with none found anywhere{/if}{#if artStatus.pending}
									· {artStatus.pending} still to look for{/if}
							</div>
						</div>
						{#if isAdmin}
							<button class="btn btn-secondary" onclick={runArtworkBackfill} disabled={fetchingArt || artStatus.pending === 0}>
								{fetchingArt ? 'Fetching…' : artStatus.pending === 0 ? 'All fetched' : 'Fetch missing art'}
							</button>
						{/if}
					</div>
					{#if fetchingArt}
						<p style="font-size:12px;color:var(--td-muted-3);margin:10px 0 0;">
							MusicBrainz is rate-limited, so a large history takes a while. You can leave this page.
						</p>
					{/if}
				{:else}
					<p style="font-size:13px;color:var(--td-muted-3);margin:0;">No status available.</p>
				{/if}
			</div>

			<!-- Immediately above Language Enrichment because it feeds it: a
			     romanised title tells `script_language` nothing, and the lyric is
			     where that title's own script went.

			     No button, unlike every other card in this section. Lyrics are
			     fetched on the engine tick alone, at the pace LRCLIB asks for; a
			     control here would let a page refresh drive an unbounded number of
			     requests at a free service that charges nothing and asks only that.

			     And no progress bar, which is the tempting thing to draw. `asked`
			     and `unresolved` do not share a population — a track asked about
			     whose lyric came back in Latin script is counted in both — so a bar
			     dividing one into the other could never reach the end, and would
			     report an answer as a stall. Two counts, each saying what it is of. -->
			<div class="panel" style="border-radius:22px;padding:24px;margin-bottom:18px;">
				<h3 class="h-display" style="font-size:19px;margin-bottom:4px;">Lyrics</h3>
				<p style="font-size:13px;color:var(--td-muted);margin:0 0 16px;max-width:66ch;">
					Words come from <a href="https://lrclib.net" target="_blank" rel="noreferrer noopener">LRCLIB</a>,
					and they are what settles the language of a <strong>romanised</strong> title — a Korean
					track written in Latin letters gives the script test nothing to read, and its lyric
					gives it everything. They are also what the reader and <code>[[line:…]]</code> quotes are
					made of. Fetched in the background, a few tracks a minute, most-played first.
				</p>
				{#if lyricStatus?.available}
					<div style="font-size:12.5px;color:var(--td-muted-2);">
						{lyricStatus.asked ?? 0} track{(lyricStatus.asked ?? 0) === 1 ? '' : 's'} asked about —
						{lyricStatus.with_lyrics ?? 0} with words
						· {lyricStatus.instrumental ?? 0} instrumental
						<!-- Named rather than left as the gap between two numbers: a track
						     LRCLIB has never heard of is a finished lookup, not a pending one. -->
						· {Math.max(0, (lyricStatus.asked ?? 0) - (lyricStatus.with_lyrics ?? 0) - (lyricStatus.instrumental ?? 0))}
						LRCLIB doesn't have
					</div>
					<div style="font-size:12.5px;color:var(--td-muted-2);margin-top:6px;">
						{lyricStatus.unresolved} track{lyricStatus.unresolved === 1 ? '' : 's'} still filed under
						English/Other
					</div>
					<p style="font-size:12px;color:var(--td-muted-3);margin:10px 0 0;max-width:66ch;">
						Those two counts overlap and are not a fraction of one another: some of what is
						still English/Other has already been asked about and came back in Latin script,
						which this pass cannot settle either way. Telling French from English needs a
						detector Tapedeck doesn't have yet.
					</p>
				{:else if lyricStatus}
					<p style="font-size:13px;color:var(--td-muted-3);margin:0;">
						{lyricStatus.why ?? 'The lyrics cache is unavailable, so the language pass is skipped.'}
					</p>
				{:else}
					<p style="font-size:13px;color:var(--td-muted-3);margin:0;">No status available.</p>
				{/if}

				<!-- Romanization. The reader's own toggle chooses whether to show it;
				     this chooses how Indian scripts are spelled when it does. -->
				<div style="border-top:1px solid var(--td-border);margin-top:16px;padding-top:14px;">
					<label for="indic-style" style="display:block;font-size:13px;font-weight:600;margin-bottom:6px;">
						Romanizing Indian scripts
					</label>
					<div style="display:flex;align-items:center;gap:10px;flex-wrap:wrap;">
						<select id="indic-style" class="input" style="max-width:340px;" bind:value={indicStyle} onchange={saveIndicStyle}>
							<option value="readable">Readable — as lyric sites spell it (nilaave vaa, tum paas aaye)</option>
							<option value="iso">ISO 15919 — exact, with diacritics (nilāvē vā, tuma pāsa āyē)</option>
						</select>
						{#if indicSaved}<span style="font-size:12px;color:var(--td-muted-3);">Saved</span>{/if}
					</div>
					<p style="font-size:12px;color:var(--td-muted-3);margin:8px 0 0;max-width:66ch;">
						Tamil, Malayalam, Telugu, Kannada, Hindi, Bengali, Gujarati and Punjabi. Korean is written
						as it is sung, Japanese in Hepburn (macrons are a toggle in the reader) and Chinese in
						pinyin. Choose what the reader shows — the original, Latin letters, or both — in the
						reader itself.
					</p>

					<label for="cyrillic-style" style="display:block;font-size:13px;font-weight:600;margin:14px 0 6px;">
						Romanizing Russian
					</label>
					<div style="display:flex;align-items:center;gap:10px;flex-wrap:wrap;">
						<select id="cyrillic-style" class="input" style="max-width:340px;" bind:value={cyrillicStyle} onchange={saveCyrillicStyle}>
							<option value="readable">Readable — as lyric sites spell it (moy marmeladny)</option>
							<option value="iso">ISO 9 — one letter for each, with diacritics (moj marmeladnyj)</option>
						</select>
						{#if cyrillicSaved}<span style="font-size:12px;color:var(--td-muted-3);">Saved</span>{/if}
					</div>
					<p style="font-size:12px;color:var(--td-muted-3);margin:8px 0 0;max-width:66ch;">
						Spelled as written, not as sung. Ukrainian, Serbian and other languages written in
						Cyrillic are left as they are rather than read with Russian's rules.
					</p>
				</div>
			</div>

			{#if isAdmin}
				<div class="panel" style="border-radius:22px;padding:24px;margin-bottom:18px;">
					<h3 class="h-display" style="font-size:19px;margin-bottom:4px;">Language Enrichment</h3>
					<p style="font-size:13px;color:var(--td-muted);margin:0 0 16px;">Classify listens by language for the Analytics breakdown — instant for non-Latin scripts, MusicBrainz (rate-limited) for the rest. Runs automatically in the background; use this to fill the backlog now.</p>
					<div style="display:flex;align-items:center;gap:14px;flex-wrap:wrap;">
						<button class="btn btn-primary" onclick={runEnrichment} disabled={enriching}>{enriching ? 'Enriching…' : 'Enrich languages'}</button>
						{#if langStatus}
							<span style="font-size:13.5px;color:var(--td-muted);">{langStatus.resolved} / {langStatus.total} classified{langStatus.pending ? ` · ${langStatus.pending} pending` : ''}</span>
						{/if}
					</div>
				</div>
			{/if}

			<div class="panel" style="border-radius:22px;padding:24px;margin-bottom:18px;">
				<h3 class="h-display" style="font-size:19px;margin-bottom:4px;">Connection</h3>
				<p style="font-size:13px;color:var(--td-muted);margin:0 0 16px;">Test connectivity to the Tapedeck backend.</p>
				<div style="display:flex;align-items:center;gap:14px;">
					<button class="btn btn-secondary" onclick={checkConnection} disabled={checking}>{checking ? 'Checking…' : 'Test connection'}</button>
					{#if healthStatus}<span style="font-size:14px;font-weight:600;color:{healthStatus.startsWith('✓') ? 'var(--td-good-fg)' : '#b2622d'};">{healthStatus}</span>{/if}
				</div>
			</div>
		{/if}

		{#if section === 'ops'}
			{#if !isAdmin}
				<div class="panel" style="border-radius:22px;padding:24px;">
					<p style="font-size:13px;color:var(--td-muted);margin:0;">Admin only.</p>
				</div>
			{:else}
				{#if opsErr}
					<div class="panel" style="border-radius:22px;padding:16px 20px;margin-bottom:18px;">
						<p style="font-size:13px;color:var(--td-bad-fg);margin:0;">{opsErr}</p>
					</div>
				{/if}

				<!-- The engine, first. A tick that cannot keep its own schedule is the
				     one number that says this instance is in trouble whatever the
				     cause, and on 2026-08-24 it was true all day and visible nowhere. -->
				<div class="panel" style="border-radius:22px;padding:24px;margin-bottom:18px;">
					<div style="display:flex;align-items:baseline;justify-content:space-between;gap:12px;flex-wrap:wrap;">
						<h3 class="h-display" style="font-size:19px;margin:0 0 4px;">The engine</h3>
						{#if ops}
							<span class="opspill" class:bad={ops.tick.behind} class:good={!ops.tick.behind}>
								{ops.tick.behind ? 'Behind schedule' : 'Keeping up'}
							</span>
						{/if}
					</div>
					<p style="font-size:13px;color:var(--td-muted);margin:0 0 16px;">
						One poll tick reads every due source, updates the deck, and forwards whatever is
						waiting. A tick longer than its own interval means sources and the deck are that
						late — which is what every &ldquo;Plex isn't syncing&rdquo; report has turned out to be.
					</p>
					{#if ops}
						<div class="opsgrid">
							{#each [
								['Interval', `${ops.tick.interval_secs}s`, 'how often it should run'],
								['Last tick', dur(ops.tick.last_duration_ms), ago(ops.tick.last_started, nowSec)],
								['Worst tick', dur(ops.tick.longest_ms), `${ops.tick.overruns} overrun${ops.tick.overruns === 1 ? '' : 's'}`],
								['Uptime', dur(ops.uptime_secs * 1000), `v${ops.version}`]
							] as [label, value, sub]}
								<div class="opstile">
									<div class="opslabel">{label}</div>
									<div class="opsvalue">{value}</div>
									<div class="opssub">{sub}</div>
								</div>
							{/each}
						</div>
						{#if ops.tick.deferred_listens > 0}
							<p style="font-size:12.5px;color:var(--td-muted-2);margin:14px 0 0;">
								{ops.tick.deferred_listens} listen{ops.tick.deferred_listens === 1 ? '' : 's'} have been
								held over by the flush budget since this process started. Nothing is lost — they
								stay pending and go out on a later tick — but it means forwarding is running behind,
								which usually means a service below is unhappy.
							</p>
						{/if}
					{:else}
						<p style="font-size:13px;color:var(--td-muted-3);margin:0;">Loading…</p>
					{/if}
				</div>

				<!-- The three enrichment workers (v0.139.0). Each is a pass inside the
				     engine's backfill round; until now the log was the only way to
				     tell whether one was getting anywhere. -->
				{#if ops?.heartbeats?.length}
					<div class="panel" style="border-radius:22px;padding:24px;margin-bottom:18px;">
						<h3 class="h-display" style="font-size:19px;margin:0 0 4px;">Enrichment</h3>
						<p style="font-size:13px;color:var(--td-muted);margin:0 0 16px;">
							The workers that fill in what a listen arrived without. Each runs a short pass
							every round; <em>found</em> and <em>nothing</em> count what the service answered in
							the last hour, and <em>waiting</em> is recounted every five minutes.
						</p>
						<div class="beats">
							{#each ops.heartbeats as h (h.worker)}
								{@const st = beatState(h, nowSec)}
								<div class="beat">
									<div class="beathead">
										<span class="opsname">{h.label}</span>
										<span class="opspill" class:good={st[1] === 'good'} class:warn={st[1] === 'warn'} class:bad={st[1] === 'bad'}>{st[0]}</span>
									</div>
									{#if h.off}
										<div class="opssub">{h.off}</div>
									{/if}
									<dl class="beatfacts">
										<div><dt>Last pass</dt><dd>{h.last_tick == null ? '—' : ago(h.last_tick, nowSec)}</dd>{#if h.last_tick != null}<dd class="opssub">took {dur(h.last_tick_ms)}</dd>{/if}</div>
										<div><dt>Waiting</dt><dd>{h.queue == null ? 'counting…' : h.queue.toLocaleString()}</dd>{#if h.queue_settled != null}<dd class="opssub" title="Looked up already: the words are in Latin script, or LRCLIB has none yet, so they decide no language">{h.queue_settled.toLocaleString()} looked up, no language</dd>{/if}</div>
										<div><dt>Last hour</dt><dd>{h.hits_hour.toLocaleString()} found</dd><dd class="opssub">{h.misses_hour.toLocaleString()} nothing</dd></div>
									</dl>
									{#if h.rate_limit_note && h.rate_limited_at && (h.rate_limited || nowSec - h.rate_limited_at < 3600)}
										<div class="opssub">
											Asked to slow down {ago(h.rate_limited_at, nowSec)}: {h.rate_limit_note}{#if h.rate_limited && h.rate_limited_until} · waiting until {new Date(h.rate_limited_until * 1000).toLocaleTimeString()}{/if}
										</div>
									{/if}
									{#if h.last_error}
										<div class="opserr" title={h.last_error}>{ago(h.last_error_at, nowSec)}: {h.last_error}</div>
									{/if}
								</div>
							{/each}
						</div>
					</div>
				{/if}

				<!-- Artwork lookups (#106): the switch on every request for a picture.
				     A large library asked Deezer and MusicBrainz more than its owner
				     was comfortable with, and stopping the server was the only off. -->
				{#if ops}
					<div class="panel" style="border-radius:22px;padding:24px;margin-bottom:18px;">
						<div style="display:flex;align-items:baseline;justify-content:space-between;gap:12px;flex-wrap:wrap;">
							<h3 class="h-display" style="font-size:19px;margin:0 0 4px;">Artwork lookups</h3>
							<span class="opspill" class:good={ops.artwork_lookups.enabled} class:bad={!ops.artwork_lookups.enabled}>
								{ops.artwork_lookups.enabled ? 'On' : 'Off'}
							</span>
						</div>
						<p style="font-size:13px;color:var(--td-muted);margin:0 0 16px;">
							Covers and artist portraits are looked up from Deezer, the Cover Art Archive (through
							MusicBrainz) and your media servers, once per record and once per artist; a miss is
							asked again after a month. Off, nobody is asked anything: covers your library serves,
							and ones already identified, still fill in.
						</p>
						{#if ops.artwork_lookups.off_by_environment}
							<p style="font-size:12.5px;color:var(--td-muted-2);margin:0;">
								Kept off by <code>TAPEDECK_ARTWORK_LOOKUPS=off</code> on the server. Remove it and
								restart to switch them from here.
							</p>
						{:else}
							<button class="btn btn-secondary" onclick={toggleArtworkLookups} disabled={lookupsBusy}
								aria-pressed={ops.artwork_lookups.enabled}>
								{lookupsBusy ? 'Saving…' : ops.artwork_lookups.enabled ? 'Switch off' : 'Switch on'}
							</button>
						{/if}
					</div>
				{/if}

				<!-- Sources: last poll against each one's own interval. -->
				<div class="panel" style="border-radius:22px;padding:24px;margin-bottom:18px;">
					<h3 class="h-display" style="font-size:19px;margin-bottom:4px;">Sources</h3>
					<p style="font-size:13px;color:var(--td-muted);margin:0 0 16px;">
						Every source on this instance, and when it was last read. Late is measured against
						each source's own interval, since thirty minutes is normal for one and an outage
						for another.
					</p>
					{#if ops && ops.sources.length}
						<div class="opsrows">
							{#each ops.sources as src (src.id)}
								<div class="opsrow">
									<div style="min-width:0;">
										<div class="opsname">
											{src.label || src.kind}
											<span class="opsdim">· {src.username}</span>
										</div>
										<div class="opssub">
											{#if !src.enabled}
												Switched off
											{:else if src.plugin}
												not polled · a plugin sends its listens
											{:else}
												polled {ago(src.last_polled_at, nowSec)} · every {src.poll_interval_secs ?? 30}s
											{/if}
											{#if src.last_error && !src.plugin}<span class="opserr">· {src.last_error}</span>{/if}
										</div>
									</div>
									<span
										class="opspill"
										class:bad={sourceLate(src, nowSec)}
										class:good={src.enabled && !sourceLate(src, nowSec)}
									>
										{!src.enabled ? 'Off' : sourceLate(src, nowSec) ? 'Overdue' : 'OK'}
									</span>
								</div>
							{/each}
						</div>
					{:else if ops}
						<p style="font-size:13px;color:var(--td-muted-3);margin:0;">No sources configured.</p>
					{/if}
				</div>

				<!-- Sinks, with the breaker's state. -->
				<div class="panel" style="border-radius:22px;padding:24px;margin-bottom:18px;">
					<h3 class="h-display" style="font-size:19px;margin-bottom:4px;">Outbound services</h3>
					<p style="font-size:13px;color:var(--td-muted);margin:0 0 16px;">
						Everything this instance has spoken to since it started — the services your
						listens are forwarded to, and the ones it looks metadata up in. When one fails
						repeatedly it is skipped for a while rather than retried per listen, which is
						what stops a single service's outage from holding up the engine.
					</p>
					{#if ops && ops.sinks.length}
						<div class="opsrows">
							{#each ops.sinks as sink (sink.name)}
								<div class="opsrow">
									<div style="min-width:0;">
										<div class="opsname">{sink.name}</div>
										<div class="opssub">
											last answered {ago(sink.last_ok, nowSec)}
											· {sink.total_successes} ok, {sink.total_failures} failed
										</div>
										{#if sink.last_error}
											<!-- Once, verbatim. The alternative is what the log did on
											     2026-08-24: 6,096 copies of one sentence. -->
											<div class="opserr">{sink.last_error}</div>
										{/if}
									</div>
									<span
										class="opspill"
										class:bad={sink.skipping_for != null}
										class:warn={sink.skipping_for == null && sink.failures > 0}
										class:good={sink.skipping_for == null && sink.failures === 0}
									>
										{sink.skipping_for != null
											? `Skipping ${sink.skipping_for}s`
											: sink.failures > 0
												? `${sink.failures} failing`
												: 'OK'}
									</span>
								</div>
							{/each}
						</div>
					{:else if ops}
						<p style="font-size:13px;color:var(--td-muted-3);margin:0;">
							Nothing has been called yet this run. A service appears here the first time
							this instance speaks to it.
						</p>
					{/if}
				</div>

				<!-- The log. -->
				<div class="panel" style="border-radius:22px;padding:24px;margin-bottom:18px;">
					<h3 class="h-display" style="font-size:19px;margin-bottom:4px;">Log</h3>
					<p style="font-size:13px;color:var(--td-muted);margin:0 0 16px;">
						Seven days are kept. A level means that and worse, so <strong>Warnings</strong>
						includes errors.
					</p>
					{#if ops && !ops.logs_enabled}
						<p style="font-size:13px;color:var(--td-muted-3);margin:0;">
							File logging is switched off on this instance, so there is nothing to show here.
						</p>
					{:else}
						<div class="logbar">
							<select class="input" bind:value={logLevel} onchange={loadLog} aria-label="Level">
								<option value="">Everything</option>
								<option value="info">Info and worse</option>
								<option value="warn">Warnings and errors</option>
								<option value="error">Errors only</option>
							</select>
							{#if logTail && logTail.files.length > 1}
								<select class="input" bind:value={logFile} onchange={loadLog} aria-label="Day">
									{#each logTail.files as f}<option value={f}>{f}</option>{/each}
								</select>
							{/if}
							<input
								class="input"
								placeholder={logRegex ? 'Pattern, e.g. lrclib|deezer' : 'Filter…'}
								bind:value={logQuery}
								onkeydown={(e) => e.key === 'Enter' && loadLog()}
								style="flex:1;min-width:140px;"
								aria-label="Filter the log"
								spellcheck="false"
							/>
							<label class="logre" title="Read the filter as a regular expression">
								<input type="checkbox" bind:checked={logRegex} onchange={() => logQuery && loadLog()} />
								Regex
							</label>
							<button class="btn btn-secondary" onclick={loadLog} disabled={logBusy}>
								{logBusy ? '…' : 'Refresh'}
							</button>
							<a class="btn btn-secondary" href={api.logDownloadUrl(logFile || undefined)} download>
								Download
							</a>
							<button class="btn btn-secondary" onclick={copyLogForIssue} disabled={!logTail?.lines.length}
								title="Copy the lines shown, with the version and filter, as a block to paste into an issue">
								{logCopied ? 'Copied' : 'Copy for an issue'}
							</button>
						</div>
						{#if logTail?.targets?.length}
							<div class="logchips" role="group" aria-label="Targets">
								{#each logTail.targets.slice(0, 16) as t (t.target)}
									<button class="logchip" class:on={logTargets.includes(t.target)} aria-pressed={logTargets.includes(t.target)}
										title={t.target} onclick={() => toggleTarget(t.target)}>
										{shortTarget(t.target)} <span>{t.lines.toLocaleString()}</span>
									</button>
								{/each}
								{#if logTargets.length}
									<button class="logchip clear" onclick={() => { logTargets = []; loadLog(); }}>Every target</button>
								{/if}
							</div>
						{/if}
						{#if logTail}
							<div class="logview">
								{#each logTail.lines as line}
									<div
										class="logline"
										class:err={line.includes(' ERROR ')}
										class:warn={line.includes(' WARN ')}
									>{line}</div>
								{:else}
									<div class="logline" style="opacity:.6;">Nothing matched.</div>
								{/each}
							</div>
							<p style="font-size:12px;color:var(--td-muted-3);margin:8px 0 0;">
								<!-- What the filter found against what is shown, so a capped tail
								     cannot be mistaken for the whole answer. -->
								Showing the last {logTail.shown} of {logTail.matched} matching line{logTail.matched === 1 ? '' : 's'}
								in {logTail.file}.{logTail.truncated ? ' Download the file for the rest.' : ''}
							</p>
						{/if}
					{/if}
				</div>

				<InstanceConfig focus={focusConfig} />

				<!-- Restart, last and visually apart: it is the destructive one. -->
				<div class="panel" style="border-radius:22px;padding:24px;margin-bottom:18px;">
					<h3 class="h-display" style="font-size:19px;margin-bottom:4px;">Restart</h3>
					<p style="font-size:13px;color:var(--td-muted);margin:0 0 16px;">
						In-flight requests finish and the engine completes its current tick before the
						process stops, so nothing is cut in half — gentler than killing it from a shell.
						It comes back only if something is supervising the process; under the systemd unit
						in <code>deploy/</code> it does.
					</p>
					<button class="btn btn-danger" onclick={doRestart} disabled={restarting}>
						{restarting ? 'Draining…' : 'Restart Tapedeck'}
					</button>
					{#if restarting}
						<p style="font-size:12.5px;color:var(--td-muted-2);margin:12px 0 0;">
							Draining. This page will fail to reach the server for a few seconds — reload once
							it is back.
						</p>
					{/if}
				</div>
			{/if}
		{/if}

		{#if section === 'genremap'}
			<div class="panel" style="border-radius:22px;padding:24px;margin-bottom:18px;">
				<h3 class="h-display" style="font-size:19px;margin-bottom:4px;">Every Noise at Once</h3>
				<p style="font-size:13px;color:var(--td-muted);margin:0 0 16px;">
					Glenn McDonald's map of ~6,300 genres, where each one has a position, a colour and a
					prominence. It's been frozen since December 2023, so this is a one-time fetch — there's
					nothing to keep in sync. Your instance reads it directly rather than being shipped a
					copy.
				</p>

				<label for="en-contact" style="display:block;font-size:13px;color:var(--td-muted);margin-bottom:6px;">
					Contact email
				</label>
				<div style="display:flex;gap:10px;flex-wrap:wrap;align-items:center;">
					<input id="en-contact" class="input" type="email" bind:value={enContact}
						placeholder="you@example.com" style="flex:1;min-width:220px;">
					<button class="btn btn-secondary" onclick={saveEnContact}>Save</button>
				</div>
				<p style="font-size:12px;color:var(--td-muted-3);margin:8px 0 0;">
					Sent in the request header so the site's owner can see who is asking. Required — a
					personal site being read a few thousand times deserves to know by whom.
				</p>
				{#if enMsg}
					<p style="font-size:13px;color:var(--td-good-fg);margin:10px 0 0;">{enMsg}</p>
				{/if}
			</div>

			<div class="panel" style="border-radius:22px;padding:24px;margin-bottom:18px;">
				<h3 class="h-display" style="font-size:19px;margin-bottom:12px;">What's stored</h3>
				{#if enStatus}
					<div style="display:grid;grid-template-columns:repeat(auto-fit,minmax(120px,1fr));gap:14px;margin-bottom:16px;">
						<div>
							<div style="font-size:22px;font-weight:600;">{enStatus.summary.genres.toLocaleString()}</div>
							<div style="font-size:12px;color:var(--td-muted-2);">genres</div>
						</div>
						<div>
							<div style="font-size:22px;font-weight:600;">{enStatus.summary.artists.toLocaleString()}</div>
							<div style="font-size:12px;color:var(--td-muted-2);">artist placements</div>
						</div>
						<div>
							<div style="font-size:22px;font-weight:600;">{enStatus.summary.edges.toLocaleString()}</div>
							<div style="font-size:12px;color:var(--td-muted-2);">genre links</div>
						</div>
						<div>
							<div style="font-size:22px;font-weight:600;">
								{enStatus.summary.pages_scraped.toLocaleString()}<span style="font-size:14px;color:var(--td-muted-3);">/{enStatus.summary.genres.toLocaleString()}</span>
							</div>
							<div style="font-size:12px;color:var(--td-muted-2);">pages walked</div>
						</div>
					</div>

					{#if enStatus.progress && enStatus.progress.state === 'running'}
						<div style="margin-bottom:14px;">
							<div style="height:8px;border-radius:999px;background:var(--td-track);overflow:hidden;">
								<div style="height:100%;width:{enStatus.progress.total ? (enStatus.progress.done / enStatus.progress.total) * 100 : 0}%;background:linear-gradient(90deg,var(--td-accent-2),var(--td-accent));border-radius:999px;transition:width .4s;"></div>
							</div>
							<div style="font-size:12.5px;color:var(--td-muted-2);margin-top:6px;">
								{enStatus.progress.done.toLocaleString()} / {enStatus.progress.total.toLocaleString()}
								{#if enStatus.progress.current}· {enStatus.progress.current}{/if}
							</div>
						</div>
					{:else if enStatus.progress?.message}
						<p style="font-size:13px;color:{enStatus.progress.state === 'failed' ? 'var(--td-bad-fg)' : 'var(--td-good-fg)'};margin:0 0 14px;">
							{enStatus.progress.message}
						</p>
					{/if}

					<div style="display:flex;gap:10px;flex-wrap:wrap;">
						<button class="btn btn-secondary" onclick={() => startEnScrape('map')}
							disabled={enBusy || enStatus.progress?.state === 'running'}>
							Fetch genre map — 1 request
						</button>
						<button class="btn btn-secondary" onclick={() => startEnScrape('pages')}
							disabled={enBusy || enStatus.progress?.state === 'running' || !enStatus.summary.genres}>
							Walk every genre page — ~2 hours
						</button>
						{#if enStatus.progress?.state === 'running'}
							<button class="btn btn-secondary" onclick={cancelEnScrape}>Stop</button>
						{/if}
						{#if enStatus.summary.genres > 0}
							<button class="btn btn-secondary" onclick={clearEveryNoise}
								disabled={enStatus.progress?.state === 'running'}>Delete local copy</button>
						{/if}
					</div>

					<p style="font-size:12px;color:var(--td-muted-3);margin:12px 0 0;">
						The map is a single page load and gives every genre a position. Walking the
						per-genre pages adds the artists in each one and the nearby/opposite links, at one
						request per second — it resumes where it stops, so interrupting it costs nothing.
					</p>
					{#if enStatus.summary.last_scraped_at}
						<p style="font-size:12px;color:var(--td-muted-3);margin:6px 0 0;">
							Last updated {formatDateTime(enStatus.summary.last_scraped_at)}.
						</p>
					{/if}
				{:else}
					<p style="font-size:13px;color:var(--td-muted);margin:0;">
						{loading ? 'Loading…' : 'Only an admin can manage the genre map.'}
					</p>
				{/if}
			</div>
		{/if}

		{#if section === 'about'}
			<div class="panel" style="border-radius:22px;padding:24px;display:flex;align-items:flex-start;justify-content:space-between;gap:16px;">
				<div>
					<h3 class="h-display" style="font-size:19px;margin-bottom:6px;">About</h3>
					<div style="font-size:13px;color:var(--td-muted);display:flex;flex-direction:column;gap:3px;">
						<!-- See the sidebar footer: one artifact, so one version,
						     and the UI's is only named when it disagrees. -->
						<span>Tapedeck v{backendVersion}{#if backendVersion !== '…' && backendVersion !== uiVersion}{` · UI built from v${uiVersion}`}{/if}</span>
						<span>A self-hosted music listening journal.</span>
						<span style="display:flex;gap:16px;flex-wrap:wrap;">
							<a href="https://tapedeck.cc" target="_blank" rel="noopener">Website →</a>
							<a href="https://docs.tapedeck.cc" target="_blank" rel="noopener">Documentation →</a>
							<a href="https://codeberg.org/abksh/tapedeck" target="_blank" rel="noopener">View on Codeberg →</a>
						</span>
					</div>
				</div>
				<button class="btn btn-secondary" style="color:var(--td-accent);" onclick={handleLogout}>Sign out</button>
			</div>
		{/if}
	</div>
</div>

{#if confirmClear}
	<div class="dialog-backdrop" onclick={() => (confirmClear = false)} onkeydown={() => {}} role="presentation">
		<div class="dialog" onclick={(e) => e.stopPropagation()} onkeydown={(e) => e.stopPropagation()} role="presentation">
			<div class="dialog-title">Clear listen history?</div>
			<div class="dialog-body" style="color:var(--td-nav-fg);">This permanently deletes all {listenCount} recorded listens from this instance. Export a backup first if you might want them back — this can't be undone.</div>
			<div class="dialog-actions">
				<button class="btn btn-secondary" onclick={() => (confirmClear = false)}>Cancel</button>
				<button class="btn btn-primary" style="background:#b2622d;" onclick={doClear} disabled={clearing}>{clearing ? 'Clearing…' : 'Clear everything'}</button>
			</div>
		</div>
	</div>
{/if}

<style>
	.san-bar {
		display: flex; align-items: center; gap: 8px; flex-wrap: wrap;
		padding: 10px 0 12px; border-bottom: 1px solid var(--td-border);
	}
	.san-group {
		font-size: 11px; letter-spacing: .1em; text-transform: uppercase;
		color: var(--td-muted-3); margin: 16px 0 6px;
	}
	.san-row {
		display: flex; align-items: flex-start; gap: 10px;
		padding: 9px 10px; border-radius: 12px; cursor: pointer;
	}
	.san-row:hover { background: var(--td-nav-hover); }
	.san-row.on { background: color-mix(in srgb, var(--td-accent) 7%, transparent); }
	.san-row input { width: 16px; height: 16px; margin-top: 2px; accent-color: var(--td-accent); cursor: pointer; flex: none; }
	.san-name { display: block; font-size: 14px; font-weight: 600; overflow-wrap: anywhere; }
	.san-sub { display: block; font-size: 12.5px; color: var(--td-muted-2); margin-top: 2px; }
	.san-controls { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; margin-top: 7px; }
	.san-select { width: auto; font-size: 12px; padding: 4px 10px; }
	/* Named rather than coloured-only: "the plurality is a minority" is the one
	   thing the operator most needs to notice before applying. */
	.san-warn {
		font-size: 11px; font-weight: 600; color: #b2622d;
		background: color-mix(in srgb, #b2622d 12%, transparent);
		padding: 3px 8px; border-radius: 999px; white-space: nowrap;
	}
	.san-link { font-size: 11.5px; }

	.settings-layout {
		display: grid;
		grid-template-columns: 208px minmax(0, 1fr);
		gap: 24px;
		align-items: start;
	}
	.settings-nav {
		display: flex;
		flex-direction: column;
		gap: 2px;
		position: sticky;
		top: 24px;
	}
	.nav-item {
		display: flex;
		flex-direction: column;
		gap: 2px;
		text-align: left;
		border: none;
		background: transparent;
		font: inherit;
		cursor: pointer;
		padding: 9px 14px;
		border-radius: 12px;
		color: var(--td-nav-fg);
	}
	.nav-item:hover { background: var(--td-nav-hover); }
	.nav-item.on { background: var(--td-sidebar); color: var(--td-text); }
	.nav-label { font-size: 14px; font-weight: 600; }
	.nav-hint { font-size: 11.5px; color: var(--td-muted-3); }
	.nav-item.on .nav-hint { color: var(--td-muted-2); }

	/* Narrow screens get the same list as a scrolling strip above the content —
	   a 208px rail would eat half a phone. */
	@media (max-width: 720px) {
		.settings-layout { grid-template-columns: minmax(0, 1fr); gap: 16px; }
		.settings-nav {
			position: static;
			flex-direction: row;
			gap: 6px;
			overflow-x: auto;
			padding-bottom: 4px;
		}
		.nav-item { flex: none; padding: 7px 14px; border-radius: 999px; background: var(--td-surface2); }
		/* The rail's subtle tint isn't enough to read as "selected" on a row of
		   pills, so the active one takes the accent outright. */
		.nav-item.on { background: var(--td-accent); color: #fbf5ea; }
		.nav-hint { display: none; }
	}

	/* The Time section used `.row` / `.row-main` / `.row-title` / `.row-sub`,
	   which were defined *nowhere* — this is the only place in the app that uses
	   them. Svelte scopes styles, so they rendered as bare divs: the heading came
	   out at body size, the explanation ran the full width at full weight, and
	   the select dropped underneath instead of sitting beside it. Nothing errors
	   when a class doesn't exist, which is why it survived. */
	.row {
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: 16px;
		flex-wrap: wrap;
		background: var(--td-surface2);
		border: 1px solid var(--td-border);
		border-radius: 14px;
		padding: 14px 16px;
		margin-top: 18px;
	}
	.row-main { min-width: 0; flex: 1 1 260px; }
	.row-title { font-size: 14px; font-weight: 600; margin-bottom: 3px; }
	.row-sub { font-size: 12.5px; color: var(--td-muted); line-height: 1.45; max-width: 52ch; }

	/* An address you are meant to copy, not read. `min-width: 0` on the code is
	   load-bearing: a flex item defaults to `min-width: auto`, so a long URL
	   would refuse to shrink and push the Copy button off the panel instead of
	   scrolling inside its own box. */
	.copyrow {
		display: flex;
		align-items: center;
		gap: 10px;
		background: var(--td-surface2);
		border: 1px solid var(--td-border);
		border-radius: 12px;
		padding: 10px 12px;
	}
	.copyrow code {
		flex: 1 1 auto;
		min-width: 0;
		overflow-x: auto;
		white-space: nowrap;
		font-size: 12.5px;
	}

	/* Sized to sit in the same slot the `.row` selects and buttons use, so the
	   Scrobbling rows line up with the Time ones above them. */
	.slider { width: 200px; max-width: 100%; accent-color: var(--td-accent); cursor: pointer; }

	.examples {
		display: flex; gap: 10px; flex-wrap: wrap; margin-top: 18px;
		padding-top: 16px; border-top: 1px solid var(--td-border);
	}
	.ex {
		display: flex; flex-direction: column; gap: 3px;
		padding: 10px 14px; border-radius: 12px; background: var(--td-surface2); min-width: 118px;
	}
	.ex span { font-size: 11.5px; color: var(--td-muted); }
	.ex strong { font-size: 16px; font-variant-numeric: tabular-nums; }

	/* Sat directly under the input on a negative margin, which put it against
	   the field's bottom edge with no room to breathe. */
	.tz-note {
		font-size: 12.5px;
		color: var(--td-muted);
		line-height: 1.5;
		margin: 10px 0 0;
		max-width: 62ch;
	}

	.tz-list {
		position: absolute;
		z-index: 30;
		top: calc(100% + 4px);
		left: 0;
		right: 0;
		max-height: 240px;
		overflow-y: auto;
		margin: 0;
		padding: 5px;
		list-style: none;
		background: var(--td-surface);
		border: 1px solid var(--td-border);
		border-radius: 16px;
		box-shadow: 0 12px 28px rgba(46, 43, 37, 0.18);
	}
	.tz-option {
		display: block;
		width: 100%;
		text-align: left;
		border: none;
		background: transparent;
		cursor: pointer;
		font: inherit;
		font-size: 13.5px;
		color: var(--td-text);
		padding: 7px 12px;
		border-radius: 10px;
	}
	.tz-option.active {
		background: var(--td-nav-hover);
	}
	.spin { animation: td-spin 0.7s linear infinite; }
	.seg-btn { border: none; background: transparent; cursor: pointer; color: var(--td-nav-fg); font-size: 13px; padding: 7px 14px; border-radius: 999px; font-family: inherit; }
	.seg-btn.on { background: var(--td-accent); color: #fbf5ea; }
	.chip { background: var(--td-sidebar); padding: 2px 6px; border-radius: 6px; font-size: 12px; }
	/* — Operations —
	   `--td-surface`, never `--td-panel`: the latter is the *dark card* in both
	   themes, and using it without also restating the text colours reads
	   correctly in exactly one of them (the v0.70.8 trap). */
	.opsgrid {
		display: grid;
		grid-template-columns: repeat(auto-fit, minmax(150px, 1fr));
		gap: 12px;
	}
	.opstile {
		background: var(--td-surface);
		border: 1px solid var(--td-border);
		border-radius: 14px;
		padding: 14px 16px;
	}
	.opslabel {
		font-size: 11px;
		letter-spacing: .09em;
		text-transform: uppercase;
		color: var(--td-muted-2);
	}
	.opsvalue {
		font-size: 22px;
		font-weight: 700;
		font-variant-numeric: tabular-nums;
		color: var(--td-text);
		margin-top: 2px;
	}
	.opssub {
		font-size: 12px;
		color: var(--td-muted-2);
		margin-top: 2px;
	}
	.opsrows { display: flex; flex-direction: column; gap: 10px; }
	.opsrow {
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: 14px;
		background: var(--td-surface);
		border: 1px solid var(--td-border);
		border-radius: 14px;
		padding: 12px 16px;
	}
	.opsname { font-size: 14px; font-weight: 600; color: var(--td-text); }
	.opsdim { font-weight: 400; color: var(--td-muted-2); }
	.opserr {
		font-size: 12px;
		color: var(--td-bad-fg);
		margin-top: 3px;
		overflow-wrap: anywhere;
	}
	.opspill {
		flex: none;
		font-size: 11.5px;
		font-weight: 600;
		letter-spacing: .03em;
		border-radius: 999px;
		padding: 3px 10px;
		white-space: nowrap;
		background: var(--td-surface2);
		color: var(--td-muted-2);
	}
	.opspill.good { background: var(--td-good-bg); color: var(--td-good-fg); }
	.opspill.bad { background: var(--td-bad-bg); color: var(--td-bad-fg); }
	.opspill.warn {
		background: color-mix(in srgb, var(--td-accent) 16%, transparent);
		color: var(--td-accent);
	}

	.beats { display: grid; grid-template-columns: repeat(auto-fit, minmax(230px, 1fr)); gap: 12px; }
	.beat { background: var(--td-sidebar); border-radius: 14px; padding: 14px; display: flex; flex-direction: column; gap: 8px; min-width: 0; }
	.beathead { display: flex; justify-content: space-between; align-items: center; gap: 8px; }
	.beatfacts { display: grid; grid-template-columns: repeat(3, 1fr); gap: 8px; margin: 0; }
	.beatfacts dt { font-size: 11px; text-transform: uppercase; letter-spacing: .06em; color: var(--td-muted-3); }
	.beatfacts dd { margin: 2px 0 0; font-size: 14px; font-weight: 600; }
	.beatfacts dd.opssub { font-weight: 400; margin-top: 0; }
	.beat .opserr { overflow: hidden; text-overflow: ellipsis; display: -webkit-box; -webkit-line-clamp: 2; line-clamp: 2; -webkit-box-orient: vertical; }
	.logre { display: flex; align-items: center; gap: 6px; font-size: 13px; color: var(--td-muted); white-space: nowrap; }
	.logchips { display: flex; flex-wrap: wrap; gap: 6px; margin: 0 0 10px; }
	.logchip {
		border: 1px solid var(--td-border); background: transparent; color: var(--td-muted);
		border-radius: 999px; padding: 3px 10px; font-size: 12px; cursor: pointer; font-family: inherit;
	}
	.logchip span { color: var(--td-muted-3); margin-left: 4px; }
	.logchip.on { background: var(--td-accent); color: var(--td-on-accent); border-color: transparent; }
	.logchip.on span { color: inherit; opacity: .8; }
	.logchip.clear { border-style: dashed; }
	.logbar {
		display: flex;
		gap: 10px;
		flex-wrap: wrap;
		align-items: center;
		margin-bottom: 12px;
	}
	.logview {
		background: var(--td-surface2);
		border: 1px solid var(--td-border);
		border-radius: 14px;
		padding: 10px 12px;
		max-height: 460px;
		/* Both axes scroll *inside* the box: a log line is arbitrarily long and
		   must not make the settings page scroll sideways. */
		overflow: auto;
	}
	.logline {
		font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
		font-size: 11.5px;
		line-height: 1.55;
		white-space: pre;
		color: var(--td-muted);
	}
	.logline.warn { color: var(--td-accent); }
	.logline.err { color: var(--td-bad-fg); }
	.gap-preview { margin-top: 18px; transition: opacity 0.15s; }
	.gap-stale { opacity: 0.6; }
	.gap-shapes { display: flex; gap: 14px; flex-wrap: wrap; }
	.gap-shape {
		flex: 1 1 200px;
		border: 1px solid var(--td-border, rgba(127, 127, 127, 0.25));
		border-radius: 14px;
		padding: 12px 14px;
	}
	.gap-shape-label { font-size: 12px; color: var(--td-muted-3); text-transform: uppercase; letter-spacing: 0.04em; }
	.gap-shape-big { font-size: 18px; margin: 2px 0; }
	.gap-shape-small { font-size: 12px; color: var(--td-muted); }
	.gap-verdict { font-size: 13px; color: var(--td-muted); margin: 14px 0 8px; max-width: 70ch; }
	.gap-h { font-size: 13px; margin: 16px 0 6px; font-weight: 600; }
	.gap-changes { list-style: none; padding: 0; margin: 0; font-size: 13px; }
	.gap-changes li { padding: 4px 0; }
	.gap-kind { font-size: 11px; padding: 1px 7px; border-radius: 999px; margin-right: 6px; background: var(--td-good-bg, rgba(127, 127, 127, 0.15)); }
	.gap-split { background: var(--td-warn-bg, rgba(127, 127, 127, 0.15)); }
	.gap-when { color: var(--td-muted-3); font-size: 12px; }
	.hl-list { display: flex; flex-direction: column; gap: 2px; max-width: 640px; }
	.hl-row { display: flex; align-items: center; gap: 8px; padding: 5px 0; border-bottom: 1px solid var(--td-border); }
	.hl-text { flex: 1; font-size: 13.5px; }
	.hl-hidden .hl-text { color: var(--td-muted-2); text-decoration: line-through; }
	.hl-tag { font-size: 11px; color: var(--td-accent); margin-left: 4px; }
	.hl-btn { font-size: 12.5px; padding: 4px 10px; }
</style>
