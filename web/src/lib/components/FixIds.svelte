<script lang="ts">
	import { tidyMbid } from '#lib/mbid.js';
	// Fix IDs (#163): put the right MusicBrainz release on one album's listens.
	// Paste an MBID or a musicbrainz.org link, or Look up and pick one; the
	// preview says, title by title, what each listen would get; Apply writes
	// it to your listens only; Undo puts every one back exactly.
	import { api, type AlbumIdsPreview, type LookupStage, type MatchCandidate, type TrackPair } from '#lib/api.js';
	import { ApiError } from '#lib/errors.js';

	interface Props {
		/** The album as the Sanitiser lists it. */
		artist: string;
		album: string;
		onapplied?: (detail: { batch: string; set: number }) => void;
	}

	let { artist, album, onapplied }: Props = $props();


	let release = $state('');
	// A pasted link shows as the id it stands for (#173).
	$effect.pre(() => {
		release = tidyMbid(release, 'release');
	});
	let candidates = $state<MatchCandidate[] | null>(null);
	let looking = $state(false);
	let preview = $state<AlbumIdsPreview | null>(null);
	let previewing = $state(false);
	let applying = $state(false);
	let done = $state<{ batch: string; set: number; left: number } | null>(null);
	let undone = $state('');
	let error = $state('');
	// Titles paired with a release track by hand (#174), for the ones the
	// title match can't place: kept across re-previews of the same release.
	let pairs = $state<TrackPair[]>([]);

	const say = (e: unknown) => (e instanceof ApiError && e.reason ? e.reason : String(e));
	const pct = (n: number) => `${Math.round(n * 100)}%`;

	// Each stage is one MusicBrainz search, run only when picked (#163): a
	// wider one finds other editions and other credits, which may hold other
	// tracks, so nothing it finds is offered until someone asks.
	let stage = $state<LookupStage>('as_sent');
	let nextStages = $state<LookupStage[]>([]);
	const STAGE_LABEL: Record<LookupStage, string> = {
		as_sent: 'as named',
		no_edition: 'Try without the edition',
		one_artist: 'Try the first artist alone',
		title_only: 'Try the title alone'
	};
	async function lookUp(at: LookupStage = 'as_sent') {
		looking = true;
		error = '';
		try {
			const r = await api.releaseCandidates(artist, album, at);
			candidates = r.candidates;
			stage = r.stage;
			nextStages = r.next_stages;
		} catch (e) {
			error = say(e);
		}
		looking = false;
	}
	function pick(c: MatchCandidate) {
		release = c.mbid;
		showPreview();
	}
	function pair(title: string, recording: string) {
		pairs = [...pairs.filter((p) => p.title !== title), ...(recording ? [{ title, recording }] : [])];
		showPreview(true);
	}
	async function showPreview(keepPairs = false) {
		if (!release.trim()) return;
		if (!keepPairs) pairs = [];
		previewing = true;
		error = '';
		if (!keepPairs) preview = null;
		done = null;
		try {
			preview = await api.previewAlbumIds(artist, album, release.trim(), pairs);
		} catch (e) {
			error = say(e);
		}
		previewing = false;
	}
	async function apply() {
		if (!preview) return;
		applying = true;
		error = '';
		try {
			done = await api.setAlbumIds(artist, album, preview.release.mbid, pairs);
			onapplied?.({ batch: done.batch, set: done.set });
		} catch (e) {
			error = say(e);
		}
		applying = false;
	}
	async function undo() {
		if (!done) return;
		try {
			const r = await api.undoMbidEdit(done.batch);
			undone = `Put ${r.restored} listen${r.restored === 1 ? '' : 's'} back` +
				(r.changed_since ? `; ${r.changed_since} changed since and were left alone` : '') + '.';
			done = null;
			preview = null;
		} catch (e) {
			error = say(e);
		}
	}
</script>

<div class="fix">
	<div class="line">
		<input class="input" style="flex:1;min-width:16rem;" bind:value={release}
			placeholder="Release MBID or musicbrainz.org/release/… link"
			aria-label={`MusicBrainz release for ${album}`}
			onkeydown={(e) => e.key === 'Enter' && showPreview()}>
		<button class="btn btn-secondary" onclick={() => showPreview()} disabled={!release.trim() || previewing}>
			{previewing ? 'Reading…' : 'Preview'}
		</button>
		<button class="btn btn-ghost" onclick={() => lookUp('as_sent')} disabled={looking}>{looking ? 'Looking…' : 'Look up'}</button>
	</div>

	{#if candidates}
		{#if candidates.length}
			<ul class="cands" aria-label="Releases on MusicBrainz">
				{#each candidates as c (c.mbid)}
					<li>
						<button class="cand" class:on={release === c.mbid} onclick={() => pick(c)}>
							<span class="t">{c.title}</span>
							<span class="s">
								{c.artist}{#if c.date} · {c.date}{/if}{#if c.country} · {c.country}{/if}{#if c.format} · {c.format}{/if}{#if c.track_count} · {c.track_count} tracks{/if}
							</span>
							<span class="score" title="How well its title and credit fit">{pct(c.score)}{#if c.why.length} · {c.why.join(' · ')}{/if}</span>
						</button>
					</li>
				{/each}
			</ul>
		{:else}
			<p class="note">
				Nothing {stage === 'as_sent' ? 'under these names' : 'at this stage'}.
				{#if !nextStages.length}Add it to MusicBrainz (Harmony imports from a Qobuz, Bandcamp or Spotify link), then look again.{/if}
			</p>
		{/if}
		{#if nextStages.length}
			<div class="stages">
				<span class="s">Search wider — one search each; other editions can have other tracks:</span>
				{#each nextStages as s (s)}
					<button class="btn btn-ghost" onclick={() => lookUp(s)} disabled={looking}>{STAGE_LABEL[s]}</button>
				{/each}
			</div>
		{/if}
	{/if}

	{#if preview}
		<div class="preview">
			<div class="head">
				<a href={`https://musicbrainz.org/release/${preview.release.mbid}`} target="_blank" rel="noopener noreferrer">
					{preview.release.title}
				</a>
				<span class="s">{preview.release.artist} · {preview.release.tracks} tracks</span>
			</div>
			<ul class="plan">
				{#each preview.tracks as t (t.title)}
					<li class:miss={!t.recording}>
						<span class="t">{t.title}</span>
						<span class="s">
							{t.plays} play{t.plays === 1 ? '' : 's'} ·
							{#if !t.recording}not matched on this release, left as it is
							{:else if t.paired}paired by hand
							{:else if t.current_recording === t.recording}already right
							{:else if t.current_recording}gets another recording
							{:else}gets its recording{/if}
						</span>
						{#if !t.recording || t.paired}
							<select class="input pairsel" aria-label={`The track on this release that “${t.title}” is`}
								value={pairs.find((p) => p.title === t.title)?.recording ?? ''}
								onchange={(e) => pair(t.title, e.currentTarget.value)} disabled={previewing}>
								<option value="">{t.paired ? 'Unpair' : 'It’s this track…'}</option>
								{#each preview.release_tracks as rt, i (rt.recording + i)}
									<option value={rt.recording}>{i + 1}. {rt.title}</option>
								{/each}
							</select>
						{/if}
					</li>
				{/each}
			</ul>
			{#if done}
				<p class="ok">
					Set on {done.set} listen{done.set === 1 ? '' : 's'}{#if done.left}, {done.left} left as they were{/if}.
					Credits follow on the next pass.
					<button class="btn btn-ghost" onclick={undo}>Undo</button>
				</p>
			{:else}
				<button class="btn btn-primary" onclick={apply} disabled={applying || !preview.would_set}>
					{applying ? 'Writing…' : `Apply to ${preview.would_set} listen${preview.would_set === 1 ? '' : 's'}`}
				</button>
			{/if}
		</div>
	{/if}
	{#if undone}<p class="ok">{undone}</p>{/if}
	{#if error}<p class="bad" role="alert">{error}</p>{/if}
</div>

<style>
	.stages { display: flex; flex-wrap: wrap; align-items: center; gap: 0.4rem; margin-top: 0.4rem; }
	.fix { margin-top: 10px; display: flex; flex-direction: column; gap: 10px; }
	.line { display: flex; gap: 8px; flex-wrap: wrap; align-items: center; }
	.cands, .plan { list-style: none; margin: 0; padding: 0; display: flex; flex-direction: column; gap: 4px; }
	.cand {
		width: 100%; text-align: left; display: flex; flex-direction: column; gap: 2px;
		padding: 8px 10px; border-radius: 10px; border: 1px solid var(--td-border, transparent);
		background: var(--td-sidebar); color: inherit; cursor: pointer;
	}
	.cand.on { outline: 2px solid var(--td-accent, currentColor); }
	.t { font-size: 13.5px; font-weight: 600; }
	.s, .score { font-size: 12px; color: var(--td-muted); }
	.score { color: var(--td-muted-2); }
	.preview { padding: 10px 12px; border-radius: 12px; background: var(--td-sidebar); display: flex; flex-direction: column; gap: 8px; }
	.head { display: flex; flex-direction: column; gap: 2px; font-size: 13.5px; font-weight: 600; }
	.plan li { display: flex; justify-content: space-between; gap: 12px; flex-wrap: wrap; }
	.plan li.miss .t { color: var(--td-muted); font-weight: 400; }
	.pairsel { flex-basis: 100%; max-width: 24rem; font-size: 12.5px; padding: 4px 8px; }
	.note { font-size: 12.5px; color: var(--td-muted); margin: 0; }
	.ok { font-size: 13px; color: var(--td-good-fg); margin: 0; display: flex; gap: 10px; align-items: center; flex-wrap: wrap; }
	.bad { font-size: 13px; color: var(--td-bad-fg); background: var(--td-bad-bg); padding: 8px 10px; border-radius: 10px; margin: 0; }
</style>
