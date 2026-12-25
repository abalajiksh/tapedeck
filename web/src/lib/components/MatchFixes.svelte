<script lang="ts">
	// The Sanitiser's MusicBrainz panels (v0.139.0): matches waiting for a
	// person, albums MusicBrainz does not have, and the ID fixes that can be
	// undone. Each list is 25 to a page, read from the server a page at a time.
	import { onMount } from 'svelte';
	import {
		api,
		type MatchReview,
		type MbidEditBatch,
		type MusicBrainzMiss
	} from '#lib/api.js';
	import { ApiError } from '#lib/errors.js';
	import FixIds from './FixIds.svelte';

	const PAGE = 25;
	const say = (e: unknown) => (e instanceof ApiError && e.reason ? e.reason : String(e));
	const pct = (n: number) => `${Math.round(n * 100)}%`;
	const mins = (s?: number) => (s ? `${Math.floor(s / 60)}:${String(s % 60).padStart(2, '0')}` : '');

	// ── Matches waiting for you ──
	let reviews = $state<MatchReview[]>([]);
	let reviewNext = $state<number | undefined>();
	let reviewAfter = 0;
	/** The `after` each earlier page was read with, so Previous can go back. */
	let reviewTrail = $state<number[]>([]);
	let reviewMsg = $state<Record<number, string>>({});
	let reviewBusy = $state<Record<number, boolean>>({});
	let reviewError = $state('');

	async function loadReviews(after = 0) {
		try {
			const r = await api.matchReviews(after || undefined, PAGE);
			reviews = r.reviews;
			reviewAfter = after;
			reviewNext = r.next_after;
			reviewError = '';
		} catch (e) {
			reviewError = say(e);
		}
	}
	async function nextReviews() {
		if (reviewNext === undefined) return;
		reviewTrail = [...reviewTrail, reviewAfter];
		await loadReviews(reviewNext);
	}
	async function prevReviews() {
		const back = reviewTrail.pop() ?? 0;
		await loadReviews(back);
	}
	async function accept(r: MatchReview, mbid: string) {
		reviewBusy = { ...reviewBusy, [r.id]: true };
		try {
			const done = await api.acceptMatchReview(r.id, mbid);
			reviewMsg = { ...reviewMsg, [r.id]: `Set on ${done.set} listen${done.set === 1 ? '' : 's'}.` };
			await loadBatches();
		} catch (e) {
			reviewMsg = { ...reviewMsg, [r.id]: say(e) };
		}
		reviewBusy = { ...reviewBusy, [r.id]: false };
	}
	async function dismiss(r: MatchReview) {
		reviewBusy = { ...reviewBusy, [r.id]: true };
		try {
			await api.dismissMatchReview(r.id);
			reviewMsg = { ...reviewMsg, [r.id]: r.kind === 'release' ? 'Moved to Not on MusicBrainz.' : 'Hidden.' };
			if (r.kind === 'release') await loadMisses(missAfter);
		} catch (e) {
			reviewMsg = { ...reviewMsg, [r.id]: say(e) };
		}
		reviewBusy = { ...reviewBusy, [r.id]: false };
	}

	// ── Not on MusicBrainz ──
	let misses = $state<MusicBrainzMiss[]>([]);
	let missTotal = $state(0);
	let missAfter: string | undefined;
	let missNext = $state<string | undefined>();
	let missTrail = $state<(string | undefined)[]>([]);
	let retried = $state<Record<string, boolean>>({});
	let fixing = $state<Record<string, boolean>>({});
	let retryingPage = $state(false);
	const missKey = (m: { artist: string; album: string }) => `${m.artist}\u0000${m.album}`;
	const mbSearchUrl = (m: { artist: string; album: string }) =>
		`https://musicbrainz.org/search?type=release&method=indexed&query=${encodeURIComponent(`release:"${m.album}" AND artist:"${m.artist}"`)}`;

	async function loadMisses(after?: string) {
		try {
			const r = await api.musicbrainzMisses(PAGE, after);
			misses = r.albums;
			missTotal = r.total ?? r.albums.length;
			missAfter = after;
			missNext = r.next;
		} catch {
			misses = [];
		}
	}
	async function nextMisses() {
		if (!missNext) return;
		missTrail = [...missTrail, missAfter];
		await loadMisses(missNext);
	}
	async function prevMisses() {
		const back = missTrail.pop();
		await loadMisses(back);
	}
	async function retry(m: MusicBrainzMiss) {
		try {
			await api.retryMusicbrainzMiss(m.artist, m.album);
			retried = { ...retried, [missKey(m)]: true };
		} catch { /* the row stays as it was */ }
	}
	/** "Look again" for every album on this page. */
	async function retryPage() {
		retryingPage = true;
		for (const m of misses) if (!retried[missKey(m)]) await retry(m);
		retryingPage = false;
	}

	// ── Recent ID fixes ──
	let batches = $state<MbidEditBatch[]>([]);
	let undoMsg = $state<Record<string, string>>({});
	async function loadBatches() {
		try { batches = (await api.mbidEdits()).batches; } catch { batches = []; }
	}
	async function undo(b: MbidEditBatch) {
		try {
			const r = await api.undoMbidEdit(b.batch);
			undoMsg = {
				...undoMsg,
				[b.batch]: `Put ${r.restored} back${r.changed_since ? `; ${r.changed_since} changed since, left alone` : ''}.`
			};
			await loadBatches();
		} catch (e) {
			undoMsg = { ...undoMsg, [b.batch]: say(e) };
		}
	}
	const when = (t: number) => new Date(t * 1000).toLocaleString();

	onMount(() => {
		loadReviews();
		loadMisses();
		loadBatches();
	});
</script>

{#if reviews.length || reviewTrail.length || reviewError}
	<div class="panel" style="border-radius:22px;padding:24px;margin-bottom:18px;">
		<h3 class="h-display" style="font-size:19px;margin-bottom:4px;">Matches waiting for you</h3>
		<p class="lede">
			MusicBrainz answers the lookup was not sure enough to use on its own: an edition that holds
			only some of your titles, a recording with another length or a slightly different title.
			Nothing here has touched a listen. Pick the right one, or say none of them is.
		</p>
		{#if reviewError}<p class="bad" role="alert">{reviewError}</p>{/if}
		{#each reviews as r (r.id)}
			<div class="item">
				<div class="name">{r.kind === 'release' ? r.album : r.title}</div>
				<div class="sub">
					{r.artist} · {r.plays} {r.plays === 1 ? 'play' : 'plays'} · {r.kind === 'release' ? 'album' : 'track'}
				</div>
				{#if reviewMsg[r.id]}
					<p class="ok">{reviewMsg[r.id]}</p>
				{:else}
					<ul class="cands">
						{#each r.candidates as c (c.mbid)}
							<li>
								<div class="cand">
									<span class="t">
										<a href={`https://musicbrainz.org/${r.kind}/${c.mbid}`} target="_blank" rel="noopener noreferrer">{c.title}</a>
									</span>
									<span class="s">
										{c.artist}{#if c.album} · on {c.album}{/if}{#if c.date} · {c.date}{/if}{#if c.country} · {c.country}{/if}{#if c.format} · {c.format}{/if}{#if c.track_count} · {c.track_count} tracks{/if}{#if c.length_secs} · {mins(c.length_secs)}{/if}
									</span>
									<span class="s dim">{pct(c.score)}{#if c.why.length} · {c.why.join(' · ')}{/if}</span>
								</div>
								<button class="btn btn-secondary" disabled={reviewBusy[r.id]} onclick={() => accept(r, c.mbid)}>Use this</button>
							</li>
						{/each}
					</ul>
					<button class="btn btn-ghost" disabled={reviewBusy[r.id]} onclick={() => dismiss(r)}>None of these</button>
				{/if}
			</div>
		{/each}
		{#if reviewTrail.length || reviewNext !== undefined}
			<div class="pager">
				<button class="btn btn-secondary" disabled={!reviewTrail.length} onclick={prevReviews}>‹ Previous</button>
				<button class="btn btn-secondary" disabled={reviewNext === undefined} onclick={nextReviews}>Next ›</button>
			</div>
		{/if}
	</div>
{/if}

{#if misses.length || missTrail.length}
	<div class="panel" style="border-radius:22px;padding:24px;margin-bottom:18px;">
		<h3 class="h-display" style="font-size:19px;margin-bottom:4px;">Not on MusicBrainz</h3>
		<p class="lede">
			Albums Tapedeck looked for and MusicBrainz doesn't have — often a record sold on Qobuz or
			Bandcamp that nobody has added yet. Until it's there, its listens keep the credits your
			sources sent. If it <em>is</em> there under another name, <em>Fix IDs</em> puts it on
			your listens directly.
		</p>
		<p class="lede small">
			Anyone can add a release to MusicBrainz; Harmony imports one from a Qobuz, Bandcamp or
			Spotify link. Once it's there, <em>Look again</em> asks on the next pass.
		</p>
		<div class="bar">
			<span class="count">
				{(missTrail.length * PAGE + 1).toLocaleString()}–{(missTrail.length * PAGE + misses.length).toLocaleString()} of {missTotal.toLocaleString()}
			</span>
			<span style="flex:1;"></span>
			<button class="btn btn-ghost" disabled={retryingPage} onclick={retryPage}>
				{retryingPage ? 'Queueing…' : 'Look again for this page'}
			</button>
		</div>
		{#each misses as m (missKey(m))}
			<div class="item">
				<div class="row">
					<div style="flex:1;min-width:0;">
						<div class="name">{m.album}</div>
						<div class="sub">{m.artist} · {m.plays.toLocaleString()} {m.plays === 1 ? 'play' : 'plays'}</div>
					</div>
					<div class="actions">
						<a href={mbSearchUrl(m)} target="_blank" rel="noopener noreferrer">Search MusicBrainz ↗</a>
						<a href="https://harmony.pulsewidth.org.uk/" target="_blank" rel="noopener noreferrer">Add with Harmony ↗</a>
						<button class="btn btn-ghost" aria-expanded={!!fixing[missKey(m)]}
							onclick={() => (fixing = { ...fixing, [missKey(m)]: !fixing[missKey(m)] })}>Fix IDs</button>
						{#if retried[missKey(m)]}
							<span class="ok">Queued ✓</span>
						{:else}
							<button class="btn btn-secondary" onclick={() => retry(m)}>Look again</button>
						{/if}
					</div>
				</div>
				{#if fixing[missKey(m)]}
					<FixIds artist={m.artist} album={m.album} onapplied={loadBatches} />
				{/if}
			</div>
		{/each}
		{#if missTrail.length || missNext}
			<div class="pager">
				<button class="btn btn-secondary" disabled={!missTrail.length} onclick={prevMisses}>‹ Previous 25</button>
				<button class="btn btn-secondary" disabled={!missNext} onclick={nextMisses}>Next 25 ›</button>
			</div>
		{/if}
	</div>
{/if}

{#if batches.length}
	<div class="panel" style="border-radius:22px;padding:24px;margin-bottom:18px;">
		<h3 class="h-display" style="font-size:19px;margin-bottom:4px;">Recent ID fixes</h3>
		<p class="lede">
			Every Fix IDs, pasted release and accepted match. Undo puts those listens back exactly as
			they were, credits included; a listen changed again since is left alone.
		</p>
		{#each batches as b (b.batch)}
			<div class="item row">
				<div style="flex:1;min-width:0;">
					<div class="name">{b.label}</div>
					<div class="sub">{b.listens} listen{b.listens === 1 ? '' : 's'} · {when(b.created_at)}{#if b.undone_at} · undone{/if}</div>
				</div>
				{#if undoMsg[b.batch]}
					<span class="ok">{undoMsg[b.batch]}</span>
				{:else if !b.undone_at}
					<button class="btn btn-ghost" onclick={() => undo(b)}>Undo</button>
				{/if}
			</div>
		{/each}
	</div>
{/if}

<style>
	.lede { font-size: 13px; color: var(--td-muted); margin: 0 0 10px; max-width: 64ch; }
	.lede.small { font-size: 12.5px; color: var(--td-muted-3); }
	.item { padding: 12px 0; border-top: 1px solid var(--td-border); display: flex; flex-direction: column; gap: 6px; }
	.row { display: flex; flex-direction: row; gap: 12px; align-items: center; flex-wrap: wrap; }
	.name { font-size: 14px; font-weight: 600; }
	.sub { font-size: 12.5px; color: var(--td-muted); }
	.actions { display: flex; gap: 14px; align-items: center; flex-wrap: wrap; font-size: 13px; }
	.cands { list-style: none; margin: 0; padding: 0; display: flex; flex-direction: column; gap: 6px; }
	.cands li { display: flex; gap: 10px; align-items: center; justify-content: space-between; flex-wrap: wrap; }
	.cand { display: flex; flex-direction: column; gap: 2px; min-width: 0; flex: 1; }
	.t { font-size: 13.5px; font-weight: 600; }
	.s { font-size: 12px; color: var(--td-muted); }
	.dim { color: var(--td-muted-2); }
	.bar { display: flex; align-items: center; gap: 10px; margin: 6px 0; }
	.count { font-size: 13px; color: var(--td-muted); }
	.pager { display: flex; gap: 8px; justify-content: flex-end; margin-top: 12px; }
	.ok { font-size: 13px; color: var(--td-good-fg); margin: 0; }
	.bad { font-size: 13px; color: var(--td-bad-fg); background: var(--td-bad-bg); padding: 8px 10px; border-radius: 10px; }
</style>
