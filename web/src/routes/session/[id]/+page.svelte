<script lang="ts">
	import { untrack } from 'svelte';
	// One sitting (item 21): what it was, how it went, and how it compares with
	// everything before it. The statistics come from the background worker once
	// the sitting has settled; until then the page shows the listens alone.
	// Every figure names what it is a share of, and a figure the sample cannot
	// support says why instead of guessing.
	import { page } from '#lib/page.js';
	import { api, type Session, type Scrobble, type SessionStatsResponse, type Stat, type StatCard } from '#lib/api.js';
	import { formatDuration } from '#lib/utils.js';
	import ScrobbleRow from '#lib/components/ScrobbleRow.svelte';
	import StatStrip from '#lib/components/StatStrip.svelte';
	import { errorText } from '#lib/errors.js';

	let session = $state<Session | null>(null);
	let scrobbles = $state<Scrobble[]>([]);
	let st = $state<SessionStatsResponse | null>(null);
	let chains = $state<Record<number, { name: string; icon?: string | null }>>({});
	let loading = $state(true);
	let error = $state('');

	async function load(sid: number) {
		loading = true;
		error = '';
		try {
			const [d, s] = await Promise.all([api.getSession(sid), api.getSessionStats(sid)]);
			session = d.session;
			scrobbles = [...d.scrobbles].sort((a, b) => a.timestamp - b.timestamp);
			st = s;
		} catch (e) {
			error = errorText(e);
			session = null;
		}
		loading = false;
		if (!Object.keys(chains).length) {
			try {
				const cs = await api.getChains();
				chains = Object.fromEntries(cs.chains.map((c) => [c.id, { name: c.name, icon: c.icon }]));
			} catch { /* chain names are a nicety */ }
		}
	}

	const pct = (v: number | null | undefined, digits = 0) =>
		v == null ? '—' : `${(v * 100).toFixed(digits)}%`;
	/** A statistic's value, or a dash that says why on hover. */
	function show(s: Stat | undefined, f: (v: number) => string): string {
		if (!s || s.suppressed || s.value == null) return '—';
		return f(s.value);
	}
	const why = (s: Stat | undefined) =>
		!s ? '' : s.suppressed ? `Not shown: ${s.reason}` : `Over ${s.k} of ${s.n} ${s.population}`;
	const hhmm = (iso: string) => (iso ? iso.slice(11, 16) : '');
	const MODE: Record<string, string> = {
		loop: 'On a loop', album: 'Albums', artist: 'Artist dive', mix: 'Mix'
	};
	const FLAG: Record<string, string> = {
		split_artist: 'One artist under two names',
		suspect_version: 'Possibly a karaoke or tribute version',
		duplicate_catalogue: 'Skipped one release, played another',
		unmatched: 'Listens with no MusicBrainz match or genres'
	};
	function flagText(kind: string, s: Record<string, unknown>): string {
		switch (kind) {
			case 'split_artist': return `${s.a} (${s.plays_a}) and ${s.b} (${s.plays_b})`;
			case 'suspect_version': return `${s.title} — ${s.artist}`;
			case 'duplicate_catalogue': return `${s.title}: skipped on ${s.skipped_release ?? '?'}, played on ${s.played_release ?? '?'}`;
			case 'unmatched': return `${s.listens} of ${s.of} listens`;
			default: return JSON.stringify(s);
		}
	}

	const clockOf = (t: number) =>
		new Date(t * 1000).toLocaleTimeString('en-GB', { hour: '2-digit', minute: '2-digit' });
	const namesList = (n: string[]) =>
		n.length < 2 ? (n[0] ?? '') : `${n.slice(0, -1).join(', ')} and ${n[n.length - 1]}`;
	let id = $derived(Number($page.params.id));
	$effect.pre(() => {
		if (Number.isFinite(id)) untrack(() => load(id));
	});
	let stats = $derived(st?.stats ?? null);
	let span = $derived.by(() => {
		if (!session) return '';
		const a = new Date(session.started_at * 1000);
		const b = session.ended_at ? new Date(session.ended_at * 1000) : null;
		const t = (d: Date) => d.toLocaleTimeString('en-GB', { hour: '2-digit', minute: '2-digit' });
		const day = a.toLocaleDateString('en-GB', { weekday: 'long', day: 'numeric', month: 'long', year: 'numeric' });
		return b ? `${day} · ${t(a)}–${t(b)}` : `${day} · ${t(a)}`;
	});
	let tiles = $derived((stats && st ? [
		{ k: 'Length', v: formatDuration(stats.shape.wall_time_s),
			sub: st.standing.rank_length_pct == null ? undefined
				: st.standing.rank_length_pct >= 0.5 ? `longer than ${pct(st.standing.rank_length_pct)} of your sessions`
				: `shorter than ${pct(1 - st.standing.rank_length_pct)} of your sessions` },
		{ k: 'Tracks', v: String(stats.n),
			sub: show(stats.shape.tracks_per_hour, (v) => `${v.toFixed(1)} an hour`) },
		{ k: 'Played through', v: show(stats.shape.continuity, (v) => pct(v)),
			sub: stats.shape.continuity.suppressed ? 'too few track lengths' : 'of the time, music playing' },
		{ k: 'How you listened', v: stats.mode ? MODE[stats.mode] : '—',
			sub: stats.attention.album_release ?? undefined },
		{ k: 'Unusual', v: st.standing.typicality_pct != null ? pct(st.standing.typicality_pct) : '—',
			sub: st.standing.typicality_pct != null ? 'of your sessions are more typical' : 'needs 30 sessions to compare', tone: 'dark' as const },
		{ k: 'First listens', v: show(stats.contrast.first_listen_share, (v) => pct(v)),
			sub: show(stats.contrast.new_artist_share, (v) => `${pct(v)} new artists`) }
	] : []).map((t) => ({ ...t, sub: t.sub ?? '' })) as StatCard[]);
	// Chapters drawn over the sitting's length, by listen index.
	let n = $derived(stats?.n ?? 0);
	// Same tracks, two chains (#166). With two chains in the sitting, the
	// sitting's own span; with one, its whole day, since an A/B across two
	// sources is cut into several sittings at each device change.
	let sittingChains = $derived([...new Set(scrobbles.map((s) => s.chain_id).filter((c): c is number => c != null))]);
	let compareHref = $derived(((): string | null => {
		if (!session || !sittingChains.length) return null;
		const p = new URLSearchParams({ a: `chain:${sittingChains[0]}` });
		if (sittingChains.length > 1) {
			p.set('b', `chain:${sittingChains[1]}`);
			p.set('since', String(session.started_at));
			p.set('until', String((session.ended_at ?? session.started_at) + 1));
		} else {
			const d = new Date(session.started_at * 1000);
			d.setHours(0, 0, 0, 0);
			const start = Math.floor(d.getTime() / 1000);
			p.set('since', String(start));
			p.set('until', String(start + 86_400));
		}
		return `/chains/compare?${p}`;
	})());
	let openFlags = $derived((st?.hygiene ?? []).filter((h) => h.resolved_at == null));
</script>

<svelte:head><title>{session?.title ?? 'Session'} — Tapedeck</title></svelte:head>

<a class="back" href="/history?view=session">← Sessions</a>

{#if loading && !session}
	<div class="center"><div class="spin"></div></div>
{:else if error}
	<div class="panel empty">{error}</div>
{:else if session}
	<header>
		<h1 class="h-display">{session.title ?? span}</h1>
		<p class="meta">
			{#if session.title}{span} · {/if}
			{session.track_count} track{session.track_count === 1 ? '' : 's'}
			{#if session.chain_name}· {session.chain_name}{#if session.chain_variant_name} ({session.chain_variant_name}){/if}{/if}
			{#if session.clients}· {session.clients}{/if}
			{#if stats?.joint}{#if stats.spool}· <a href={`/spool/${stats.spool.uuid}`}>part of a Shared Spool</a>{:else}· part of a Shared Spool{/if}{/if}
		</p>
		{#if session.notes}<p class="notes">{session.notes}</p>{/if}
		{#if compareHref}
			<p class="meta"><a href={compareHref}>{sittingChains.length > 1 ? 'Compare its two chains on the same tracks' : 'Compare this chain with another on the same tracks'} →</a></p>
		{/if}
	</header>

	{#if !st?.ready || !stats}
		<p class="panel empty">
			Statistics appear a few minutes after a session ends and has settled. The listens are below.
		</p>
	{:else}
		{#if st.headlines.length || st.badge}
			<ul class="headlines">
				{#each st.headlines as h (h.id)}<li>{h.text}</li>{/each}
				{#if st.badge}<li class="badge"><a href="#fix">{st.badge.text}</a></li>{/if}
			</ul>
		{/if}

		<StatStrip stats={tiles} />

		{#if stats.flow.chapters.length && n}
			<section>
				<h2>Chapters</h2>
				<div class="chapters" aria-label="Chapters across the session">
					{#each stats.flow.chapters as c}
						<div class="chap" style="left:{(c.start_idx / n) * 100}%;width:{((c.end_idx - c.start_idx + 1) / n) * 100}%;"
							title={`${c.label}: ${hhmm(c.start_local)}–${hhmm(c.end_local)} · ${c.n} tracks`}>
							<span>{c.label}</span>
						</div>
					{/each}
				</div>
				<p class="cap">Runs of five or more tracks in one {stats.flow.chapters[0].label_feature}, one stray track allowed.</p>
			</section>
		{/if}

		{#if stats.spool}
			{@const sp = stats.spool}
			<section class="panel card spool">
				<h2>Shared Spool</h2>
				<p class="sub">
					{clockOf(sp.started_at)}–{clockOf(sp.ended_at)}{sp.company.length ? ` · with ${namesList(sp.company)}` : ''}
					· {sp.share >= 0.995 ? 'the whole session' : `${pct(sp.share)} of the session`}
					· <a href={`/spool/${sp.uuid}`}>the Spool's page →</a>
				</p>
				<table>
					<thead><tr><th></th><th>Together</th>{#if sp.solo}<th>On your own</th>{/if}</tr></thead>
					<tbody>
						<tr><td class="dim">Tracks</td><td>{sp.together.listens}</td>{#if sp.solo}<td>{sp.solo.listens}</td>{/if}</tr>
						<tr><td class="dim">Artists</td><td>{sp.together.artists}</td>{#if sp.solo}<td>{sp.solo.artists}</td>{/if}</tr>
						<tr><td class="dim">Most played</td><td>{sp.together.main_artist ?? '—'}</td>{#if sp.solo}<td>{sp.solo.main_artist ?? '—'}</td>{/if}</tr>
						<tr><td class="dim">Top genre</td><td>{sp.together.main_genre ?? '—'}</td>{#if sp.solo}<td>{sp.solo.main_genre ?? '—'}</td>{/if}</tr>
						<tr><td class="dim">First listens</td><td>{sp.together.first_listens}</td>{#if sp.solo}<td>{sp.solo.first_listens}</td>{/if}</tr>
					</tbody>
				</table>
				<p class="cap">Who queued each track isn't recorded, so nothing here says whose picks they were.</p>
			</section>
		{/if}

		<div class="grid">
			<section class="panel card">
				<h2>Against your history</h2>
				{#if stats.contrast.lifts.length}
					<table>
						<thead><tr><th>More than usual</th><th>Tracks</th><th title="Against everything before this session">All time</th><th title="Against the trailing window">Lately</th></tr></thead>
						<tbody>
							{#each stats.contrast.lifts as l}
								<tr>
									<td>{l.value} <span class="dim">{l.feature}{l.feature === 'genre' ? ', artist-level' : ''}</span></td>
									<td>{l.count.toFixed(l.count % 1 ? 1 : 0)} of {l.k.toFixed(0)}</td>
									<td>{l.lift_a.toFixed(1)}×</td>
									<td>{l.lift_w != null ? `${l.lift_w.toFixed(1)}×` : '—'}</td>
								</tr>
							{/each}
						</tbody>
					</table>
				{:else}
					<p class="dim">{why(stats.contrast.typicality_a)}</p>
				{/if}
				{#if stats.contrast.absences.length}
					<p class="sub">Missing this time:
						{#each stats.contrast.absences as a, i}{i ? ', ' : ''}<strong>{a.label || a.value}</strong> <span class="dim">(your #{a.rank} {a.feature}, ~{a.expected.toFixed(0)} expected)</span>{/each}
					</p>
				{/if}
				<p class="sub" title={why(stats.contrast.deep_cut_index)}>
					Median earlier plays of these tracks: <strong>{show(stats.contrast.deep_cut_index, (v) => v.toFixed(0))}</strong>
					· overlap with your top 50: <strong title={why(stats.contrast.canon_overlap)}>{show(stats.contrast.canon_overlap, (v) => pct(v))}</strong>
				</p>
				{#if stats.contrast.rediscoveries.length}
					<p class="sub">Back after a while:
						{#each stats.contrast.rediscoveries as r, i}{i ? ', ' : ''}{r.title} <span class="dim">({r.dormant_days} days)</span>{/each}
					</p>
				{/if}
			</section>

			<section class="panel card">
				<h2>Repeats and attention</h2>
				{#if stats.attention.anchor}
					<p><strong>{stats.attention.anchor.title}</strong> — {stats.attention.anchor.artist}, played {stats.attention.anchor.count}×
						at {stats.attention.anchor.local_times.map(hhmm).join(', ')}{stats.attention.anchor.is_closer ? ', and closed the session' : ''}.</p>
				{/if}
				<p class="sub" title={why(stats.attention.unique_track_ratio)}>Different tracks: <strong>{show(stats.attention.unique_track_ratio, (v) => pct(v))}</strong> of listens
					{#if stats.attention.max_artist_run}· longest run of one artist: <strong>{stats.attention.max_artist_run.length}</strong> ({stats.attention.max_artist_run.artist}){/if}</p>
				<p class="sub" title={why(stats.attention.album_mode_share)}>Next track of the same release: <strong>{show(stats.attention.album_mode_share, (v) => pct(v))}</strong> of transitions</p>
				<p class="sub" title={why(stats.attention.skip_rate)}>
					Skips: <strong>{stats.attention.skip_count}</strong>
					{#if stats.attention.skip_count}({show(stats.attention.skip_rate, (v) => pct(v))} of plays{#if !stats.attention.skip_rate_lift.suppressed}, {show(stats.attention.skip_rate_lift, (v) => `${v.toFixed(1)}×`)} your usual{/if}){/if}.
					<span class="dim">A skip says what was playing, never why.</span>
				</p>
				<p class="sub">Loved tracks played: <strong>{stats.contrast.loves_in_session}</strong></p>
			</section>

			<section class="panel card">
				<h2>Spread</h2>
				<table>
					<thead><tr><th></th><th title="The effective number of categories">Effectively</th><th>Known for</th></tr></thead>
					<tbody>
						{#each stats.flow.entropy as e}
							<tr title={why(e.effective)}>
								<td>{e.feature}s{e.feature === 'genre' ? ' (artist-level)' : ''}</td>
								<td>{show(e.effective, (v) => v.toFixed(1))}</td>
								<td>{pct(e.effective.coverage)}</td>
							</tr>
						{/each}
					</tbody>
				</table>
				{#if stats.flow.arc.first_label && stats.flow.arc.last_label && !stats.flow.arc.jsd.suppressed}
					<p class="sub">Began with <strong>{stats.flow.arc.first_label}</strong>, ended leaning <strong>{stats.flow.arc.last_label}</strong>
						<span class="dim">({stats.flow.arc.feature}, drift {show(stats.flow.arc.jsd, (v) => v.toFixed(2))})</span></p>
				{/if}
				<p class="sub" title={why(stats.flow.walk.path_length)}>Distance travelled on the genre map: <strong>{show(stats.flow.walk.path_length, (v) => `${v.toFixed(2)} map-widths`)}</strong> <span class="dim">(artist-level)</span></p>
			</section>

			<section class="panel card">
				<h2>Gear</h2>
				{#if stats.fidelity.chains.length}
					<p class="sub">{#each stats.fidelity.chains as c, i}{i ? ' · ' : ''}{c.chain_id != null ? chains[c.chain_id]?.name ?? `Chain ${c.chain_id}` : ''} <span class="dim">{c.listens} listens</span>{/each}</p>
				{/if}
				<p class="sub" title={why(stats.fidelity.lossless_share)}>Lossless: <strong>{show(stats.fidelity.lossless_share, (v) => pct(v))}</strong>
					<span class="dim">{stats.fidelity.lossless_share.suppressed ? stats.fidelity.lossless_share.reason : `of ${stats.fidelity.lossless_share.k} listens with a known format`}</span></p>
				{#if stats.fidelity.format_mix.length}
					<p class="sub">{#each stats.fidelity.format_mix.slice(0, 4) as f, i}{i ? ' · ' : ''}{f.codec ?? '?'}{f.bit_depth ? ` ${f.bit_depth}-bit` : ''}{f.sample_rate ? ` ${(f.sample_rate / 1000).toFixed(1)} kHz` : ''} <span class="dim">×{f.listens}</span>{/each}</p>
				{/if}
				{#if stats.fidelity.source_switches}<p class="sub">Switched source {stats.fidelity.source_switches}×</p>{/if}
			</section>
		</div>

		{#if stats.contrast.nearest.length}
			<section>
				<h2>Sessions like this one</h2>
				<p class="near">
					{#each stats.contrast.nearest as s}
						<a class="btn btn-ghost" href={`/session/${s.session_id}`}>Session {s.session_id} <span class="dim">{pct(s.similarity)}</span></a>
					{/each}
				</p>
			</section>
		{/if}

		{#if openFlags.length}
			<section id="fix" class="panel card">
				<h2>Metadata to fix</h2>
				<ul class="flags">
					{#each openFlags as f}
						<li><strong>{FLAG[f.kind] ?? f.kind}</strong>: {flagText(f.kind, f.subject)}</li>
					{/each}
				</ul>
				<a class="btn btn-secondary" href="/settings#sanitiser" style="text-decoration:none;">Open the Sanitiser</a>
				<p class="cap">Advisory: nothing changes until you decide in the Sanitiser.</p>
			</section>
		{/if}
	{/if}

	<section>
		<h2>Listens</h2>
		<div class="panel" style="border-radius:22px;overflow:hidden;">
			{#each scrobbles as s (s.id)}<ScrobbleRow scrobble={s} {chains} />{/each}
		</div>
	</section>
{/if}

<style>
	.back { font-size: 13px; color: var(--td-muted); text-decoration: none; }
	.back:hover { color: var(--td-accent); }
	header { margin: 10px 0 18px; }
	h1 { font-size: 30px; margin: 0 0 6px; }
	h2 { font-size: 15px; margin: 0 0 10px; }
	.meta { color: var(--td-muted); font-size: 13.5px; margin: 0; }
	.notes { margin: 10px 0 0; font-size: 14px; white-space: pre-wrap; }
	.center { display: flex; justify-content: center; padding: 60px; }
	.spin { width: 22px; height: 22px; border: 2px solid var(--td-track); border-top-color: var(--td-accent); border-radius: 50%; animation: spin 0.8s linear infinite; }
	@keyframes spin { to { transform: rotate(360deg); } }
	.empty { border-radius: 22px; padding: 28px; text-align: center; color: var(--td-muted); margin-bottom: 20px; }
	.headlines { list-style: none; padding: 0; margin: 0 0 20px; display: flex; flex-direction: column; gap: 6px; }
	.headlines li { font-size: 16px; }
	.headlines li::before { content: '— '; color: var(--td-accent); }
	.headlines .badge a { font-size: 13px; color: var(--td-accent); }
	section { margin-bottom: 24px; }
	.grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(340px, 1fr)); gap: 16px; margin-bottom: 24px; }
	.card { border-radius: 22px; padding: 18px 20px; margin: 0; }
	.spool { margin: 0 0 18px; }
	.chapters { position: relative; height: 34px; background: var(--td-track); border-radius: 10px; overflow: hidden; }
	.chap { position: absolute; top: 0; bottom: 0; background: var(--td-accent); opacity: 0.85; display: flex; align-items: center; padding: 0 8px; border-right: 2px solid var(--td-surface); }
	.chap span { font-size: 12px; color: var(--td-surface); white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
	.cap { font-size: 12px; color: var(--td-muted-2); margin: 6px 0 0; }
	table { width: 100%; border-collapse: collapse; font-size: 13px; }
	th { text-align: left; font-weight: 600; color: var(--td-muted); font-size: 11.5px; padding: 4px 6px 4px 0; }
	td { padding: 4px 6px 4px 0; border-top: 1px solid var(--td-border); }
	.sub { font-size: 13px; margin: 8px 0 0; }
	.dim { color: var(--td-muted-2); font-size: 12px; }
	.near { display: flex; flex-wrap: wrap; gap: 8px; margin: 0; }
	.flags { margin: 0 0 12px; padding-left: 18px; font-size: 13.5px; display: flex; flex-direction: column; gap: 4px; }
</style>
