<script lang="ts">
	import type { Scrobble } from '#lib/api.js';
	import { declaredLabel, qualityLabel, tierTagClass, mediumLabel, formatDuration, timeAgo } from '#lib/utils.js';
	import CoverArt from './CoverArt.svelte';
	import SourceIcon from './SourceIcon.svelte';
	import ChainIcon from './ChainIcon.svelte';
	import ArtistLinks from './ArtistLinks.svelte';
	import ScriptBadge from './ScriptBadge.svelte';
	import { lovedKeys, isLoved, toggleLove, albumArtistOf, notForMeKeys, isNotForMe, toggleNotForMe } from '#lib/loves.js';
	import { openAlbum, openTrack } from '#lib/entities.js';
	import { creditedNames } from '#lib/credits.js';
	import { serviceLink } from '#lib/service.js';

	interface Props {
		scrobble: Scrobble;
		showMenu?: boolean;
		selectable?: boolean;
		selected?: boolean;
		/** The heart is the point of the row for most people, but selection mode is
	 *  about bulk edits — a stray love there is a misclick, so it's hidden. */
		showLove?: boolean;
		/** Chains by id, so a row can show which setup it came out of. Optional —
	 *  a caller that doesn't have them simply shows no chain glyph. */
		chains?: Record<number, { name: string; icon?: string | null }>;
		onmenu?: (detail: { scrobble: Scrobble; rect: DOMRect }) => void;
		ontoggle?: (detail: Scrobble) => void;
	}

	let {
		scrobble,
		showMenu = false,
		selectable = false,
		selected = false,
		showLove = true,
		chains = {},
		onmenu,
		ontoggle
	}: Props = $props();
	let chainFor = $derived(scrobble.chain_id != null ? chains[scrobble.chain_id] : undefined);
	/** Off in selection mode, where a click is meant to select the row. */
	let linkable = $derived(!selectable);


	let q = $derived(qualityLabel(scrobble));
	/** Said by a rule or a profile (#155), so its badge says so. */
	let declared = $derived(!q.text && scrobble.declared_format ? declaredLabel(scrobble.declared_format) : '');
	// A side of vinyl has no codec, so the fidelity badge is empty for one and the
	// slot sat blank — a record and an unlabelled import looked the same. The two
	// never both apply: a listen either came off an object or out of a file.
	let medium = $derived(mediumLabel(scrobble));
	/** Their own scoring script has been over it (#181). */
	let scripted = $derived(scrobble.custom_version != null);
	let concert = $derived(scrobble.medium === 'live');
	/** Where it was, for the way back to the night itself. */
	let at = $derived(scrobble.concert && ([scrobble.concert.venue, scrobble.concert.city].filter(Boolean).join(', ') || scrobble.concert.title || 'the concert'));
	let seed = $derived(scrobble.artist || scrobble.title || '?');
	// One link per credited artist, primary first; a listen with no credit is
	// just its artist.
	let credited = $derived(creditedNames(scrobble.artist, scrobble.artist_credit));
	let time = $derived(new Date(scrobble.timestamp * 1000).toLocaleTimeString('en-GB', { hour: '2-digit', minute: '2-digit' }));

	// The bare heart means the *song*, matching Last.fm and ListenBrainz.
	// Album and artist stay in the row menu, where the distinction is explicit.
	// Any form the row can be recognised by — the same song from another player
	// spells its artist differently, so an exact match alone left the heart empty.
	let loved = $derived(isLoved($lovedKeys, scrobble, 'track'));
	// The other answer (#171), beside the heart (#184). Exclusive with it, as
	// on the server: a loved track never shows the mark.
	let notForMe = $derived(!loved && isNotForMe($notForMeKeys, scrobble, 'track'));
	// Where the client said it played, when it sent a page to open it on.
	let service = $derived(serviceLink(scrobble));
</script>

<div class="row" style="border-bottom:1px solid var(--td-border);{selected ? 'background:color-mix(in srgb, var(--td-accent) 8%, transparent);' : ''}">
	{#if selectable}
		<input type="checkbox" checked={selected} onchange={() => ontoggle?.(scrobble)}
			aria-label="Select listen" style="width:18px;height:18px;flex:none;accent-color:var(--td-accent);cursor:pointer;">
	{/if}
	<CoverArt url={scrobble.artwork_url} caaId={scrobble.caa_id} releaseMbid={scrobble.caa_release_mbid} {seed} />
	<div style="flex:1;min-width:0;">
		<div style="font-size:14.5px;font-weight:600;white-space:nowrap;overflow:hidden;text-overflow:ellipsis;">{#if linkable}<button class="s-name s-cut" onclick={(e) => { e.stopPropagation(); void openTrack({ name: scrobble.title, artist: scrobble.artist, album: scrobble.album, album_artist: albumArtistOf(scrobble) }); }}>{scrobble.title}</button>{:else}{scrobble.title}{/if}</div>
		<div class="subline">
			<SourceIcon source={scrobble.source_name} client={scrobble.submission_client} />
			{#if chainFor}<ChainIcon name={chainFor.icon} title={chainFor.name} />{/if}
			<span class="names">
				{#if linkable}
					<!-- Buttons rather than anchors: the row knows names, and an entity
					     id has to be resolved (and possibly created) before there is a
					     URL to go to. -->
					<ArtistLinks names={credited} />
					{#if scrobble.album}
						<span aria-hidden="true"> — </span>
						<button class="xref" onclick={(e) => { e.stopPropagation(); scrobble.album && openAlbum(albumArtistOf(scrobble), scrobble.album); }}>{scrobble.album}</button>
					{/if}
				{:else}
					{credited.join(', ')}{scrobble.album ? ` — ${scrobble.album}` : ''}
				{/if}
			</span>
			<!-- The same badge as the one in the row, shown only once: narrow
			     viewports move it down here so the title keeps the whole first
			     line. Rendering it twice and letting CSS choose is what avoids a
			     resize listener for something that is purely a layout question. -->
			{#if scripted}<span class="qtag-inline"><ScriptBadge score={scrobble.custom_score} badge={scrobble.custom_badge} reason={scrobble.custom_reason} fallback={scrobble.custom_version?.endsWith('!')} /></span>{/if}
			{#if medium}<span class="tag {concert ? 'tag-concert' : 'tag-medium'} qtag-inline">{medium}</span>
			{:else if q.text}<span class="{tierTagClass(q.tier)} qtag-inline">{q.text}</span>
			{:else if declared}<span class="tag tag-declared qtag-inline" title="Your player sent no format; a rule or listening profile says this">{declared}</span>{/if}
			<!--
				Who it was heard with. On the subline beside the source and chain
				icons, never on the title line — that line was only just rescued
				from being crushed on mobile.
			-->
			{#if scrobble.company}
				<span
					class="withwho"
					title={scrobble.joint_session_id
						? `Heard in a Shared Spool with ${scrobble.company}`
						: `Heard with ${scrobble.company}`}
				>
					<svg viewBox="0 0 24 24" width="11" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" aria-hidden="true">
						<circle cx="8" cy="12" r="4.4" /><circle cx="16" cy="12" r="4.4" />
					</svg>
					{scrobble.company}
				</span>
			{/if}
			{#if scrobble.concert && linkable}
				<a class="onservice" href={`/concerts/${scrobble.concert.id}`} onclick={(e) => e.stopPropagation()}>at {at}</a>
			{/if}
			{#if service && linkable}
				<a
					class="onservice"
					href={service.href}
					target="_blank"
					rel="noopener noreferrer"
					title={`Open on ${service.label}`}
					aria-label={`Open on ${service.label}`}
					onclick={(e) => e.stopPropagation()}
				>
					<svg viewBox="0 0 24 24" width="11" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
						<path d="M14 4h6v6" /><path d="M20 4l-9 9" /><path d="M18 14v5a1 1 0 0 1-1 1H5a1 1 0 0 1-1-1V7a1 1 0 0 1 1-1h5" />
					</svg>
					{service.label}
				</a>
			{/if}
		</div>
	</div>
	{#if showLove && !selectable}
		<button
			class="love"
			class:on={loved}
			onclick={(e) => { e.stopPropagation(); toggleLove(scrobble, 'track'); }}
			title={loved ? 'Loved — click to remove' : 'Love this track'}
			aria-label={loved ? 'Remove love' : 'Love this track'}
			aria-pressed={loved}
		>
			<svg viewBox="0 0 24 24" width="17" fill={loved ? 'currentColor' : 'none'} stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
				<path d="M20.8 4.6a5.5 5.5 0 0 0-7.8 0L12 5.7l-1-1.1a5.5 5.5 0 0 0-7.8 7.8l1.1 1L12 21l7.7-7.6 1.1-1a5.5 5.5 0 0 0 0-7.8z"/>
			</svg>
		</button>
		<button
			class="love nfm"
			class:on={notForMe}
			onclick={(e) => { e.stopPropagation(); toggleNotForMe(scrobble); }}
			title={notForMe ? 'Not for you — click to take back' : 'Not for me'}
			aria-label={notForMe ? 'Take back “not for me”' : 'Not for me'}
			aria-pressed={notForMe}
		>
			<svg viewBox="0 0 24 24" width="16" fill={notForMe ? 'currentColor' : 'none'} stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
				<path d="M10 15v4a3 3 0 0 0 3 3l4-9V2H5.7a2 2 0 0 0-2 1.7l-1.4 9a2 2 0 0 0 2 2.3z"/><path d="M17 2h2.7A2.3 2.3 0 0 1 22 4.3v7A2.3 2.3 0 0 1 19.7 13H17"/>
			</svg>
		</button>
	{/if}
	{#if scripted}<span class="qtag-row"><ScriptBadge score={scrobble.custom_score} badge={scrobble.custom_badge} reason={scrobble.custom_reason} fallback={scrobble.custom_version?.endsWith('!')} /></span>{/if}
	{#if medium}<span class="tag {concert ? 'tag-concert' : 'tag-medium'} qtag-row">{medium}</span>
	{:else if q.text}<span class="{tierTagClass(q.tier)} qtag-row">{q.text}</span>
			{:else if declared}<span class="tag tag-declared qtag-row" title="Your player sent no format; a rule or listening profile says this">{declared}</span>{/if}
	<span class="dur">{formatDuration(scrobble.duration)}</span>
	<span class="when">{showMenu ? time : timeAgo(scrobble.timestamp)}</span>
	{#if showMenu && !selectable}
		<button onclick={(e) => onmenu?.({ scrobble, rect: e.currentTarget.getBoundingClientRect() })} aria-label="Listen actions" style="border:none;background:transparent;cursor:pointer;color:var(--td-muted-3);padding:5px;border-radius:8px;flex:none;display:flex;">
			<svg viewBox="0 0 24 24" width="18" fill="currentColor"><circle cx="12" cy="5" r="1.7"/><circle cx="12" cy="12" r="1.7"/><circle cx="12" cy="19" r="1.7"/></svg>
		</button>
	{/if}
</div>

<style>
	.tag-declared { border: 1px dashed var(--td-border); color: var(--td-muted); }
	/* The page the client said it came from: as quiet as who it was heard
	   with, and only coloured on hover, so it never reads as a second title. */
	.onservice {
		display: inline-flex;
		align-items: center;
		gap: 4px;
		flex: none;
		color: var(--td-muted-2);
		text-decoration: none;
		font-size: 12px;
	}
	.onservice:hover { color: var(--td-accent); }
	.onservice svg { flex: none; }
	/* Deliberately quiet: it is context, not a rating. The same accent the
	   spool glyph uses elsewhere, at the subline's own size. */
	.withwho {
		display: inline-flex;
		align-items: center;
		gap: 4px;
		flex: none;
		max-width: 22ch;
		overflow: hidden;
		white-space: nowrap;
		text-overflow: ellipsis;
		color: var(--td-accent);
		font-size: 11.5px;
	}
	.withwho svg { flex: none; }

	.row {
		display: flex;
		align-items: center;
		gap: 14px;
		padding: 13px 18px;
	}
	.subline {
		display: flex;
		align-items: center;
		gap: 8px;
		font-size: 12.5px;
		color: var(--td-muted);
		min-width: 0;
	}
	.names {
		white-space: nowrap;
		overflow: hidden;
		text-overflow: ellipsis;
		min-width: 0;
	}
	.dur, .when {
		font-size: 12px;
		color: var(--td-muted-3);
		text-align: right;
		flex: none;
	}
	.dur { width: 54px; }
	.when { width: 52px; }

	/* One badge is shown at a time — the row's on wide viewports, the subline's
	   on narrow ones. */
	.qtag-inline { display: none; }
	.qtag-row { flex: none; }

	/* The row has seven fixed-width columns, and `.tag` is `white-space: nowrap`,
	   so the badge never gave any width back. Everything else is `flex:none`,
	   which left the title — the only `flex:1` item — absorbing the entire
	   shortfall: on a 360px viewport the fixed columns already overflow the row,
	   so the title was squeezed to a character or two. Below this width the
	   title takes the whole first line and the badge drops to the subline. */
	@media (max-width: 640px) {
		.row { gap: 10px; padding: 12px 14px; }
		.qtag-row { display: none; }
		.qtag-inline { display: inline-flex; flex: none; }
		/* Running time is the one column genuinely available elsewhere (the
		   album page lists it); the timestamp is what makes a history row mean
		   anything, so that stays. */
		.dur { display: none; }
		.when { width: 44px; }
	}

	/* Present but quiet until you go looking for it; a filled heart stays
	   visible, because that one is information rather than an affordance. */
	.love {
		border: none;
		background: transparent;
		cursor: pointer;
		color: var(--td-muted-3);
		padding: 4px;
		border-radius: 8px;
		flex: none;
		display: flex;
		opacity: 0;
		transition: opacity .15s, color .15s;
	}
	.row:hover .love,
	.love:focus-visible,
	.love.on {
		opacity: 1;
	}
	.love:hover { color: #b2622d; }
	.love.on { color: #b2622d; }
	/* The equaliser's green against Love's orange (#184). */
	.love.nfm:hover, .love.nfm.on { color: var(--td-accent-2); }
	/* Touch has no hover, so hiding it would put the heart out of reach. */
	@media (hover: none) {
		.love { opacity: 1; }
	}
	/* Reads as the secondary line it replaces until you point at it — the row
	   shouldn't look like two links stapled under every title. */
	.xref {
		border: none;
		background: transparent;
		padding: 0;
		cursor: pointer;
		font: inherit;
		color: inherit;
	}
	.xref:hover { color: var(--td-accent); text-decoration: underline; }
</style>
