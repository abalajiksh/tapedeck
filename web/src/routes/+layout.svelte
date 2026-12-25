<script lang="ts">
	import '../fonts.css';
	import '../app.css';
	import { onMount, untrack } from 'svelte';
	import { page } from '#lib/page.js';
	import { api } from '#lib/api.js';
	import { deck, watchNowPlaying } from '#lib/nowplaying.js';
	import { creditedNames } from '#lib/credits.js';
	import { initPrefs } from '#lib/prefs.js';
	import { theme, initTheme, setTheme, type ThemeMode } from '#lib/theme.js';
	import TapedeckLogo from '#lib/components/TapedeckLogo.svelte';
	import SectionTabs from '#lib/components/SectionTabs.svelte';
	import ErrorDialog from '#lib/components/ErrorDialog.svelte';
	interface Props {
		children?: import('svelte').Snippet;
	}

	let { children }: Props = $props();

	let phase = $state<'loading' | 'public' | 'authenticated' | 'error'>('loading');
	let errorMsg = $state('');
	let navOpen = $state(false);
	let isMobile = $state(false);
	let isAdmin = $state(false);
	let serverVersion = $state('');

	// Check path immediately (before onMount) so public pages don't flash a spinner
	const path = typeof window !== 'undefined' ? window.location.pathname : '/';
	// `/authorize` is public *to the layout gate only* — the OAuth consent page
	// gates itself. Letting the gate hard-redirect would throw away the query
	// string the whole authorization request lives in.
	const isPublic = path === '/login' || path === '/setup' || path === '/authorize' || path.startsWith('/u/');
	if (isPublic) phase = 'public';

	// Pages that share one sidebar entry. Each keeps its own URL; the group
	// shows a tab strip (SectionTabs) above the page to move between them.
	type Group = { id: string; label: string; tabs: { href: string; label: string }[] };
	// A season's tab comes out while it is on — Christmas from 1 September to
	// 6 January, Halloween in October, Easter in Holy Week — and lives in
	// B-Sides the rest of the year. The server decides "on", in your timezone.
	let seasonal = $state<{ href: string; label: string }[]>([]);
	let GROUPS = $derived([
		{
			id: 'insights',
			label: 'Insights',
			tabs: [
				{ href: '/charts', label: 'Top Charts' },
				{ href: '/classical', label: 'Classical' },
				{ href: '/scores', label: 'Scores & Ambient' },
				...seasonal,
				{ href: '/stats', label: 'Statistics' },
				{ href: '/reports', label: 'Reports' },
				{ href: '/b-sides', label: 'B-Sides' }
			]
		},
		{
			id: 'discover',
			label: 'Discover',
			tabs: [
				{ href: '/rediscover', label: 'Rediscovery' },
				{ href: '/radar', label: 'Radar' },
				{ href: '/playlists/saved', label: 'Playlists' },
				{ href: '/playlists', label: 'Playlist Lab' },
				{ href: '/map', label: 'Genre Map' },
				{ href: '/artists', label: 'Artists' },
				{ href: '/artist-map', label: 'Artist Map' }
			]
		}
	]);

	type NavItem = { href: string; label: string; icon: string; badge?: string; group?: string };
	const nav: NavItem[] = [
		{ href: '/', label: 'Dashboard', icon: 'dashboard' },
		{ href: '/history', label: 'History', icon: 'history' },
		{ href: '/search', label: 'Search', icon: 'search' },
		{ href: '/charts', label: 'Insights', icon: 'stats', group: 'insights' },
		{ href: '/loved', label: 'Loved', icon: 'loved' },
		{ href: '/notes', label: 'Liner Notes', icon: 'notes' },
		{ href: '/shelf', label: 'The Shelf', icon: 'shelf' },
		{ href: '/radio', label: 'Radio', icon: 'radio' },
		{ href: '/crate', label: 'The Crate', icon: 'crate' },
		{ href: '/rediscover', label: 'Discover', icon: 'discover', group: 'discover' },
		{ href: '/concerts', label: 'Concerts', icon: 'concerts' },
		{ href: '/patch', label: 'Patch', icon: 'patch', badge: 'patch' },
		{ href: '/chains', label: 'Signal Chains', icon: 'chains' },
		{ href: '/settings', label: 'Settings', icon: 'settings' }
	];

	// Segment-boundary match, so /chartsomething never counts as /charts.
	const onPath = (p: string, h: string) => p === h || p.startsWith(h + '/');

	/** The tab of a group the path is on. Most specific wins, so
	 *  /playlists/saved is "Playlists" and not also "Playlist Lab". */
	function tabFor(p: string, g: Group): string | null {
		let best: string | null = null;
		for (const t of g.tabs) if (onPath(p, t.href) && (!best || t.href.length > best.length)) best = t.href;
		return best;
	}

	// The group entry in the sidebar takes you back to the tab you last had
	// open in that group, rather than always to its first one.
	// Reactive rather than a plain function: the template only re-runs a call
	// when something it can see changes, and `lastTab` is hidden inside one.
	let lastTab = $state<Record<string, string>>({});
	const groupHref = (item: NavItem): string => (item.group && lastTab[item.group]) || item.href;

	// What is waiting on you in Patch. One request, refreshed when the tab comes
	// back and when you navigate — a poll would be a request per interval on
	// every page for a number that changes when somebody else does something.
	let patchWaiting = $state(0);
	async function refreshPatchBadge() {
		try {
			patchWaiting = (await api.getPatchInboxCount()).waiting;
		} catch {
			/* a badge is decoration; a failure simply leaves it off */
		}
	}

	let current = $derived($page.url.pathname);
	let activeGroup = $derived(GROUPS.find((g) => tabFor(current, g)) ?? null);
	let activeTab = $derived(activeGroup ? tabFor(current, activeGroup) : null);
	$effect.pre(() => {
		if (activeGroup && activeTab) lastTab[activeGroup.id] = activeTab;
	});
	// Re-read on navigation and on focus. Settling something in the inbox is the
	// moment the badge is most obviously stale, and leaving the Patch page is
	// what follows it — so the two triggers between them cover it without a
	// timer running on every screen. Guarded on `phase` so it does not fire
	// before the session is known.
	$effect.pre(() => {
		if (phase === 'authenticated' && current) untrack(() => void refreshPatchBadge());
	});
	function isActive(item: NavItem | string) {
		const it = typeof item === 'string' ? { href: item } as NavItem : item;
		if (it.group) return activeGroup?.id === it.group;
		if (it.href === '/') return current === '/';
		// A page that belongs to a group lights only the group entry.
		if (activeGroup) return false;
		return onPath(current, it.href);
	}

	function toggleTheme() {
		// cycle light ↔ dark from whatever is currently showing
		const dark = document.documentElement.dataset.theme === 'dark';
		setTheme(dark ? 'light' : 'dark');
	}

	onMount(() => {
		initTheme();
		const mq = matchMedia('(max-width: 900px)');
		isMobile = mq.matches;
		mq.addEventListener('change', (e) => (isMobile = e.matches));

		if (isPublic) return;

		// The sidebar card polls alongside whatever the page does; the store
		// reference-counts so this and the dashboard share one request.
		const stopDeck = watchNowPlaying();
		const onFocus = () => {
			if (!document.hidden && phase === 'authenticated') void refreshPatchBadge();
		};
		document.addEventListener('visibilitychange', onFocus);
		window.addEventListener('focus', onFocus);

		(async () => {
			try {
				// Through api.ts like every other call (CLAUDE.md, Frontend), and
				// typed: this was the one bare fetch of an endpoint api.ts already had.
				const data = await api.authStatus();
				if (data.needs_setup) return (window.location.href = '/setup');
				// Carry the page asked for, so signing in lands back on it
				// (#99). /login honours only a same-site path.
				if (!data.authenticated) {
					const here = window.location.pathname + window.location.search + window.location.hash;
					const next = here === '/' ? '' : `?next=${encodeURIComponent(here)}`;
					return (window.location.href = `/login${next}`);
				}
				isAdmin = !!data.is_admin;
				phase = 'authenticated';

				try {
					serverVersion = (await api.health()).version;
				} catch { /* footer just shows the UI version */ }

				initPrefs();
				void refreshPatchBadge();
				try {
					seasonal = (await api.getLenses()).lenses
						.filter((l) => l.in_season)
						.map((l) => ({ href: `/b-sides/${l.id}`, label: l.label }));
				} catch { /* no seasonal tab is the quiet failure */ }

				// Record the browser timezone once, so analytics use local time.
				try {
					const prefs = await api.getPreferences();
					if (!prefs.timezone) {
						const tz = Intl.DateTimeFormat().resolvedOptions().timeZone;
						if (tz) await api.putPreferences({ timezone: tz });
					}
				} catch { /* non-fatal */ }
			} catch (err) {
				phase = 'error';
				errorMsg = err instanceof Error ? err.message : String(err);
			}
		})();

		// Both listeners cleared with the deck watcher. `onMount` here is
		// synchronous, so returning a teardown really works — unlike the async
		// one on the Patch page, which had to use `onDestroy`.
		return () => {
			stopDeck();
			document.removeEventListener('visibilitychange', onFocus);
			window.removeEventListener('focus', onFocus);
		};
	});
</script>

{#if phase === 'public'}
	{@render children?.()}
{:else if phase === 'loading'}
	<div style="min-height:100vh;display:flex;align-items:center;justify-content:center;">
		<div class="spin" style="width:22px;height:22px;border:2px solid var(--td-track);border-top-color:var(--td-accent);border-radius:50%;"></div>
	</div>
{:else if phase === 'error'}
	<div style="min-height:100vh;display:flex;align-items:center;justify-content:center;padding:16px;">
		<div class="panel" style="max-width:28rem;padding:24px;text-align:center;">
			<p style="color:var(--td-accent-hi);font-size:14px;margin:0 0 8px;">Auth error</p>
			<p style="color:var(--td-muted);font-size:12px;font-family:monospace;word-break:break-all;">{errorMsg}</p>
			<div style="display:flex;gap:12px;justify-content:center;margin-top:16px;">
				<a href="/login" style="font-size:13px;">Go to Login</a>
				<a href="/setup" style="font-size:13px;">Go to Setup</a>
			</div>
		</div>
	</div>
{:else}
	<div style="display:flex;min-height:100vh;">
		<!-- SIDEBAR -->
		<!-- `overflow:hidden` plus a scrolling `nav` is what makes this usable on a
		     short screen. The aside is a fixed `100vh` flex column, so before this
		     anything past the fold simply painted outside it with no way to reach
		     it — on a 1366×768 laptop that was the version line and the theme
		     toggle. Only the nav scrolls: the brand stays put at the top and the
		     footer stays put at the bottom, which is where people look for them. -->
		<aside
			style="background:var(--td-sidebar);border-right:1px solid var(--td-border);display:flex;flex-direction:column;overflow:hidden;
			{isMobile
				? `position:fixed;top:0;left:0;z-index:60;width:260px;max-width:82vw;height:100vh;transform:translateX(${navOpen ? '0' : '-102%'});transition:transform .3s cubic-bezier(.4,0,.2,1);box-shadow:${navOpen ? '0 0 40px rgba(46,43,37,.3)' : 'none'};`
				: 'width:250px;flex:none;position:sticky;top:0;height:100vh;'}"
		>
			<div style="flex:none;display:flex;align-items:center;gap:12px;padding:22px 22px 18px;">
				<span style="display:flex;color:var(--td-text);"><TapedeckLogo width={48} /></span>
				<div style="flex:1;min-width:0;">
					<div style="font-family:'Caprasimo',serif;font-size:21px;line-height:1;letter-spacing:-.02em;">Tapedeck</div>
					<div style="font-size:11px;color:var(--td-muted-2);margin-top:3px;">listening journal</div>
				</div>
				{#if isMobile}
					<button onclick={() => (navOpen = false)} aria-label="Close menu" style="border:none;background:transparent;cursor:pointer;color:var(--td-nav-fg);padding:4px;display:flex;">
						<svg viewBox="0 0 24 24" width="22" fill="none" stroke="currentColor" stroke-width="2.75" stroke-linecap="round"><path d="M6 6l12 12M18 6L6 18"/></svg>
					</button>
				{/if}
			</div>

			<!-- `min-height:0` is the load-bearing half: without it a flex child
			     refuses to shrink below its content, so `overflow-y:auto` never
			     engages and the links still overflow the column. -->
			<nav class="nav-scroll" style="display:flex;flex-direction:column;gap:3px;padding:8px 12px;flex:1;min-height:0;overflow-y:auto;">
				{#each nav as item}
					<a
						href={groupHref(item)}
						onclick={() => (navOpen = false)}
						class="navlink"
						class:active={isActive(item)}
					>
						{#if item.icon === 'dashboard'}<svg viewBox="0 0 24 24" width="20" fill="none" stroke="currentColor" stroke-width="2.6" stroke-linecap="round"><circle cx="12" cy="12" r="9"/><circle cx="12" cy="12" r="2.4"/></svg>
						{:else if item.icon === 'history'}<svg viewBox="0 0 24 24" width="20" fill="none" stroke="currentColor" stroke-width="2.6" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="9"/><path d="M12 7v5l3.5 2"/></svg>
						{:else if item.icon === 'search'}<svg viewBox="0 0 24 24" width="20" fill="none" stroke="currentColor" stroke-width="2.6" stroke-linecap="round" stroke-linejoin="round"><circle cx="11" cy="11" r="7"/><path d="M20 20l-3.6-3.6"/></svg>
						{:else if item.icon === 'stats'}<svg viewBox="0 0 24 24" width="20" fill="none" stroke="currentColor" stroke-width="2.6" stroke-linecap="round" stroke-linejoin="round"><path d="M4 20V4"/><path d="M4 20h16"/><rect x="7" y="11" width="3.2" height="6" rx="1"/><rect x="13.5" y="7" width="3.2" height="10" rx="1"/></svg>
						{:else if item.icon === 'notes'}<svg viewBox="0 0 24 24" width="20" fill="none" stroke="currentColor" stroke-width="2.6" stroke-linecap="round" stroke-linejoin="round"><path d="M6 4h9l4 4v12H6z"/><path d="M9 12h7"/><path d="M9 16h5"/></svg>
						{:else if item.icon === 'loved'}<svg viewBox="0 0 24 24" width="20" fill="none" stroke="currentColor" stroke-width="2.6" stroke-linecap="round" stroke-linejoin="round"><path d="M20.8 6.6a5 5 0 0 0-7.3-.5L12 7.6l-1.5-1.5a5 5 0 0 0-7.3 6.8L12 21l8.8-8.1a5 5 0 0 0 0-6.3z"/></svg>
						{:else if item.icon === 'concerts'}<svg viewBox="0 0 24 24" width="20" fill="none" stroke="currentColor" stroke-width="2.6" stroke-linecap="round" stroke-linejoin="round"><path d="M3 8.5V6.6A1.6 1.6 0 0 1 4.6 5h14.8A1.6 1.6 0 0 1 21 6.6v1.9a3.5 3.5 0 0 0 0 7v1.9a1.6 1.6 0 0 1-1.6 1.6H4.6A1.6 1.6 0 0 1 3 17.4v-1.9a3.5 3.5 0 0 0 0-7z"/><path d="M14 9.5v5"/></svg>
						{:else if item.icon === 'patch'}<svg viewBox="0 0 24 24" width="20" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round"><circle cx="8" cy="12" r="4.4"/><circle cx="16" cy="12" r="4.4"/></svg>
						{:else if item.icon === 'shelf'}<svg viewBox="0 0 24 24" width="20" fill="none" stroke="currentColor" stroke-width="2.6" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="9"/><circle cx="12" cy="12" r="3"/></svg>
						{:else if item.icon === 'radio'}<svg viewBox="0 0 24 24" width="20" fill="none" stroke="currentColor" stroke-width="2.6" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="8" width="18" height="12" rx="2.5"/><path d="M7 8l9-5"/><circle cx="15.5" cy="14" r="2.6"/><path d="M6.5 12.5h3"/><path d="M6.5 15.5h3"/></svg>
						{:else if item.icon === 'crate'}<svg viewBox="0 0 24 24" width="20" fill="none" stroke="currentColor" stroke-width="2.6" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="7" width="18" height="12.6" rx="1.5"/><path d="M7.6 10.6v5.6"/><path d="M11.4 10.6v5.6"/><path d="M16.6 11l-2.2 5.2"/></svg>
						{:else if item.icon === 'discover'}<svg viewBox="0 0 24 24" width="20" fill="none" stroke="currentColor" stroke-width="2.6" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="9"/><path d="M15.6 8.4l-2.1 5.1-5.1 2.1 2.1-5.1z"/></svg>
						{:else if item.icon === 'chains'}<svg viewBox="0 0 24 24" width="20" fill="none" stroke="currentColor" stroke-width="2.6" stroke-linecap="round" stroke-linejoin="round"><path d="M9 12a3 3 0 0 1 3-3h2a3 3 0 0 1 0 6"/><path d="M15 12a3 3 0 0 1-3 3h-2a3 3 0 0 1 0-6"/></svg>
						{:else}<svg viewBox="0 0 24 24" width="20" fill="none" stroke="currentColor" stroke-width="2.6" stroke-linecap="round" stroke-linejoin="round"><line x1="4" y1="8" x2="20" y2="8"/><circle cx="15" cy="8" r="2.4" fill="var(--td-sidebar)"/><line x1="4" y1="16" x2="20" y2="16"/><circle cx="9" cy="16" r="2.4" fill="var(--td-sidebar)"/></svg>
						{/if}
						{item.label}
						{#if item.badge === 'patch' && patchWaiting > 0}
							<span class="navbadge" aria-label="{patchWaiting} waiting on you">{patchWaiting}</span>
						{/if}
					</a>
				{/each}
				{#if isAdmin}
					<a href="/users" onclick={() => (navOpen = false)} class="navlink" class:active={isActive('/users')}>
						<svg viewBox="0 0 24 24" width="20" fill="none" stroke="currentColor" stroke-width="2.6" stroke-linecap="round" stroke-linejoin="round"><path d="M17 21v-2a4 4 0 0 0-4-4H5a4 4 0 0 0-4 4v2"/><circle cx="9" cy="7" r="4"/><path d="M23 21v-2a4 4 0 0 0-3-3.87"/><path d="M16 3.13a4 4 0 0 1 0 7.75"/></svg>Users
					</a>
				{/if}
			</nav>

			{#if $deck.playing && $deck.track}
				<a
					href="/"
					onclick={() => (navOpen = false)}
					style="flex:none;margin:8px 12px 14px;padding:12px 14px;border-radius:18px;background:var(--td-panel);color:#f4e7cf;text-decoration:none;display:block;"
				>
					<div style="display:flex;align-items:center;gap:8px;margin-bottom:8px;">
						<span style="width:7px;height:7px;border-radius:50%;background:#e07a55;animation:td-blink 1.6s ease-in-out infinite;"></span>
						<span style="font-size:10px;letter-spacing:.14em;text-transform:uppercase;color:#c9a678;">Now Playing</span>
					</div>
					<div style="font-size:13.5px;font-weight:600;white-space:nowrap;overflow:hidden;text-overflow:ellipsis;">{$deck.track.title}</div>
					<div style="font-size:12px;color:#b3a487;white-space:nowrap;overflow:hidden;text-overflow:ellipsis;">{creditedNames($deck.track.artist, $deck.track.artist_credit).join(', ')}</div>
				</a>
			{/if}

			<div style="flex:none;padding:2px 12px 14px;display:flex;align-items:center;justify-content:space-between;gap:10px;border-top:1px solid var(--td-border);padding-top:10px;">
				<span style="font-size:11px;color:var(--td-muted-2);padding-left:10px;">
					<!-- One version, because there is one artifact: `build.rs` builds
					     this app into `static/` and the binary embeds it, so a
					     deployed instance cannot have a UI built from another
					     tree. `__UI_VERSION__` is derived from the crate's own
					     version for the same reason (see vite.config.ts).

					     The second number is kept for the one case where the two
					     really can disagree — `bun run dev` against a backend
					     built from a different tree — and is shown only then, so
					     it is a signal rather than a decoration. -->
					v{serverVersion || __UI_VERSION__}{#if serverVersion && serverVersion !== __UI_VERSION__}{` · ui v${__UI_VERSION__}`}{/if}
				</span>
				<button onclick={toggleTheme} aria-label="Toggle dark mode" class="theme-toggle">
					{#if $theme === 'dark' || (typeof document !== 'undefined' && document.documentElement.dataset.theme === 'dark')}
						<svg viewBox="0 0 24 24" width="18" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="4.2"/><path d="M12 2v2M12 20v2M4.9 4.9l1.4 1.4M17.7 17.7l1.4 1.4M2 12h2M20 12h2M4.9 19.1l1.4-1.4M17.7 6.3l1.4-1.4"/></svg>
					{:else}
						<svg viewBox="0 0 24 24" width="18" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><path d="M21 12.8A9 9 0 1 1 11.2 3a7 7 0 0 0 9.8 9.8z"/></svg>
					{/if}
				</button>
			</div>
		</aside>

		{#if isMobile && navOpen}
			<div onclick={() => (navOpen = false)} onkeydown={() => {}} role="presentation" style="position:fixed;inset:0;z-index:50;background:rgba(30,27,22,.4);"></div>
		{/if}

		<!-- MAIN -->
		<main style="flex:1;min-width:0;overflow-x:hidden;">
			{#if isMobile}
				<div style="position:sticky;top:0;z-index:40;display:flex;align-items:center;gap:12px;padding:12px 16px;background:var(--td-topbar);backdrop-filter:blur(8px);border-bottom:1px solid var(--td-border);">
					<button onclick={() => (navOpen = true)} aria-label="Open menu" style="border:none;background:var(--td-sidebar);cursor:pointer;color:var(--td-text);width:40px;height:40px;border-radius:12px;display:flex;align-items:center;justify-content:center;">
						<svg viewBox="0 0 24 24" width="22" fill="none" stroke="currentColor" stroke-width="2.75" stroke-linecap="round"><path d="M4 7h16M4 12h16M4 17h16"/></svg>
					</button>
					<span style="display:flex;color:var(--td-text);"><TapedeckLogo width={40} /></span>
					<div style="font-family:'Caprasimo',serif;font-size:19px;letter-spacing:-.02em;">Tapedeck</div>
				</div>
			{/if}
			<div style="max-width:1100px;margin:0 auto;padding:28px 22px 60px;">
				{#if activeGroup && activeTab}
					<SectionTabs label={activeGroup.label} tabs={activeGroup.tabs} active={activeTab} />
				{/if}
				{@render children?.()}
			</div>
		</main>
	</div>
{/if}

<!-- One dialog for failures a page hands over with `showError()`, outside the
     state branches so a public page can use it too. -->
<ErrorDialog />

<style>
	/* A visible scrollbar in a 250px sidebar is mostly noise, but it must not be
	   invisible either — the whole bug was not knowing there was more below.
	   A thin, muted track appears on hover and when scrolling. */
	.nav-scroll {
		scrollbar-width: thin;
		scrollbar-color: transparent transparent;
		transition: scrollbar-color 0.2s;
	}
	.nav-scroll:hover {
		scrollbar-color: var(--td-track) transparent;
	}
	.nav-scroll::-webkit-scrollbar {
		width: 8px;
	}
	.nav-scroll::-webkit-scrollbar-thumb {
		background: transparent;
		border-radius: 999px;
		border: 2px solid transparent;
		background-clip: content-box;
	}
	.nav-scroll:hover::-webkit-scrollbar-thumb {
		background: var(--td-track);
		background-clip: content-box;
	}

	/* Pushed to the end of the row rather than sitting after the word: the nav
	   is a column of varying label lengths, so a badge that follows the text
	   lands at a different x on every line. */
	.navbadge {
		margin-left: auto;
		flex: none;
		min-width: 20px;
		height: 20px;
		padding: 0 6px;
		border-radius: 999px;
		background: var(--td-accent);
		color: #fbf5ea;
		font-size: 11.5px;
		font-weight: 700;
		line-height: 20px;
		text-align: center;
		font-variant-numeric: tabular-nums;
	}

	.navlink {
		display: flex;
		align-items: center;
		gap: 12px;
		padding: 11px 14px;
		border-radius: 13px;
		font-size: 14.5px;
		font-weight: 500;
		color: var(--td-nav-fg);
		text-decoration: none;
	}
	.navlink:hover {
		background: var(--td-nav-hover);
		color: var(--td-text);
	}
	.navlink.active {
		background: var(--td-panel);
		color: #f4e7cf;
	}
	.theme-toggle {
		border: none;
		background: var(--td-sidebar);
		cursor: pointer;
		color: var(--td-nav-fg);
		width: 34px;
		height: 34px;
		border-radius: 10px;
		display: flex;
		align-items: center;
		justify-content: center;
		flex: none;
	}
	.theme-toggle:hover {
		background: var(--td-nav-hover);
		color: var(--td-text);
	}
	.spin {
		animation: td-spin 0.7s linear infinite;
	}
</style>
